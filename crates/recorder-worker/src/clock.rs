use std::sync::{Arc, Mutex};

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

#[derive(Debug, Default)]
struct Timeline {
    paused_at: Option<i64>,
    paused_total: i64,
    resumed_at: i64,
    stopped_at: Option<i64>,
}

impl Timeline {
    fn pause(&mut self, now: i64) {
        if self.stopped_at.is_none() {
            self.paused_at.get_or_insert(now);
        }
    }

    fn resume(&mut self, now: i64) {
        if self.stopped_at.is_none() {
            if let Some(start) = self.paused_at.take() {
                self.paused_total += (now - start).max(0);
                self.resumed_at = now;
            }
        }
    }

    fn times(&self, now: i64) -> (i64, i64) {
        let end = self.stopped_at.unwrap_or(now);
        let paused = self.paused_total + self.paused_at.map_or(0, |start| (end - start).max(0));
        (end.saturating_sub(paused).max(0), paused)
    }
}

/// 所有生产线程共用一个 QPC 零点，暂停时冻结输出时间轴。
#[derive(Debug, Clone)]
pub struct SessionClock {
    freq: i64,
    start_qpc: i64,
    timeline: Arc<Mutex<Timeline>>,
}

impl SessionClock {
    pub fn start_now() -> Self {
        let mut freq = 0;
        let mut start_qpc = 0;
        unsafe {
            let _ = QueryPerformanceFrequency(&mut freq);
            let _ = QueryPerformanceCounter(&mut start_qpc);
        }
        Self::from_raw(freq, start_qpc)
    }

    fn from_raw(freq: i64, start_qpc: i64) -> Self {
        Self {
            freq: freq.max(1),
            start_qpc,
            timeline: Default::default(),
        }
    }

    fn now_qpc(&self) -> i64 {
        let mut now = 0;
        unsafe {
            let _ = QueryPerformanceCounter(&mut now);
        }
        now
    }

    fn qpc_to_100ns(&self, qpc: i64) -> i64 {
        (((qpc as i128 - self.start_qpc as i128).max(0) * 10_000_000) / self.freq as i128) as i64
    }

    pub fn now_100ns(&self) -> i64 {
        self.qpc_to_100ns(self.now_qpc())
    }

    pub fn pause(&self) {
        self.timeline.lock().unwrap().pause(self.now_100ns());
    }

    pub fn resume(&self) {
        self.timeline.lock().unwrap().resume(self.now_100ns());
    }

    pub fn stop(&self) {
        self.timeline
            .lock()
            .unwrap()
            .stopped_at
            .get_or_insert_with(|| self.now_100ns());
    }

    pub fn active_100ns(&self) -> i64 {
        self.timeline.lock().unwrap().times(self.now_100ns()).0
    }

    pub fn milliseconds(&self) -> (u64, u64) {
        let (active, paused) = self.timeline.lock().unwrap().times(self.now_100ns());
        ((active / 10_000) as u64, (paused / 10_000) as u64)
    }

    /// 捕获线程提交帧前再过一次时间轴门闩，避免暂停与提交交叉。
    pub fn while_active<T>(&self, submit: impl FnOnce() -> T) -> Option<T> {
        let timeline = self.timeline.lock().unwrap();
        (timeline.paused_at.is_none() && timeline.stopped_at.is_none()).then(submit)
    }

    pub fn while_active_in<T>(&self, resumed_at: i64, submit: impl FnOnce() -> T) -> Option<T> {
        let timeline = self.timeline.lock().unwrap();
        (timeline.paused_at.is_none()
            && timeline.stopped_at.is_none()
            && timeline.resumed_at == resumed_at)
            .then(submit)
    }

    /// 返回当前活动区间的起点，以及累计需要从原始时间里扣掉的暂停时长。
    pub fn active_segment(&self) -> Option<(i64, i64)> {
        let timeline = self.timeline.lock().unwrap();
        (timeline.paused_at.is_none() && timeline.stopped_at.is_none())
            .then_some((timeline.resumed_at, timeline.paused_total))
    }

    /// WASAPI 返回的 QPC 位置已经换算成 100ns 单位。
    pub fn abs_100ns_to_relative(&self, abs_100ns: u64) -> i64 {
        let start_100ns = self.start_qpc as i128 * 10_000_000 / self.freq as i128;
        (abs_100ns as i128 - start_100ns).max(0) as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_conversion_handles_large_ticks_without_overflow() {
        let start = 1_000_000_000_000;
        let clock = SessionClock::from_raw(10_000_000, start);
        assert_eq!(clock.qpc_to_100ns(start), 0);
        assert_eq!(clock.qpc_to_100ns(start + 25_000_000), 25_000_000);
    }

    #[test]
    fn clock_accumulates_pauses_and_freezes_at_stop() {
        let mut timeline = Timeline::default();
        timeline.pause(100);
        timeline.pause(120);
        assert_eq!(timeline.times(150), (100, 50));
        timeline.resume(200);
        timeline.resume(220);
        assert_eq!(timeline.times(250), (150, 100));
        timeline.pause(300);
        assert_eq!(timeline.times(350), (200, 150));
        timeline.resume(400);
        assert_eq!(timeline.times(430), (230, 200));
        timeline.pause(450);
        timeline.stopped_at = Some(500);
        assert_eq!(timeline.times(900), (250, 250));
    }
}
