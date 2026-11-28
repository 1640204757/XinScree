use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossbeam_channel::{Receiver, Sender, bounded, select, tick};
use recording_protocol::{
    CoordinateConvention, PROTOCOL_VERSION, RecorderErrorCode, RecorderErrorInfo, RecordingConfig,
    RecordingStats, SessionManifest, SessionSnapshot, SessionState, WorkerEvent,
    WorkerEventPayload,
};
use uuid::Uuid;

use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11DeviceContext};

use crate::audio::{AudioPcmChunk, run_wasapi_capture};

struct SendD3D11Device(ID3D11Device);
unsafe impl Send for SendD3D11Device {}
struct SendD3D11Context(ID3D11DeviceContext);
unsafe impl Send for SendD3D11Context {}
use crate::capture::{
    CaptureCounters, CapturedGpuFrame, create_d3d11_device_for_luid, resolve_capture_plan,
    run_wgc_capture_loop,
};
use crate::clock::SessionClock;
use crate::encode::{
    MfAudioEncoder, MfSessionGuard, MfVideoEncoder, extract_annexb_parameter_sets,
};
use crate::mux::{
    MkvMuxer, atomic_remux_publish, manifest_path_for_partial, partial_mkv_path_for_output,
    write_manifest_atomic,
};
use crate::serve::Outbound;

enum MuxItem {
    Video(crate::encode::EncodedVideoPacket),
    Audio {
        track_idx: usize,
        pkt: crate::encode::EncodedAudioPacket,
    },
}

const AUDIO_SOURCE_SYSTEM: usize = 0;
const AUDIO_SOURCE_MIC: usize = 1;
const MAX_AUDIO_SKEW_SAMPLES: usize = 48_000 * 2 / 4;

#[derive(Clone, Copy)]
struct AudioMeterStats {
    system_audio_packets: u64,
    mic_audio_packets: u64,
    system_peak_db: f32,
    mic_peak_db: f32,
}

impl Default for AudioMeterStats {
    fn default() -> Self {
        Self {
            system_audio_packets: 0,
            mic_audio_packets: 0,
            system_peak_db: -96.0,
            mic_peak_db: -96.0,
        }
    }
}

struct StereoPcmMixer {
    has_system: bool,
    has_mic: bool,
    sys_buf: VecDeque<i16>,
    mic_buf: VecDeque<i16>,
    emitted_frames: u64,
}

impl StereoPcmMixer {
    fn new(has_system: bool, has_mic: bool) -> Self {
        Self {
            has_system,
            has_mic,
            sys_buf: VecDeque::new(),
            mic_buf: VecDeque::new(),
            emitted_frames: 0,
        }
    }

    fn next_pts_and_advance(&mut self, sample_count: usize) -> i64 {
        let pts_100ns = (self.emitted_frames as i128 * 10_000_000i128 / 48_000i128) as i64;
        self.emitted_frames += (sample_count / 2) as u64;
        pts_100ns
    }

    fn push(&mut self, source_idx: usize, pcm_i16_stereo: &[i16]) -> Option<(Vec<i16>, i64)> {
        if pcm_i16_stereo.is_empty() {
            return None;
        }
        if !self.has_system || !self.has_mic {
            let even_len = pcm_i16_stereo.len() & !1;
            if even_len == 0 {
                return None;
            }
            let pts = self.next_pts_and_advance(even_len);
            return Some((pcm_i16_stereo[..even_len].to_vec(), pts));
        }

        if source_idx == AUDIO_SOURCE_SYSTEM {
            self.sys_buf.extend(pcm_i16_stereo.iter().copied());
        } else if source_idx == AUDIO_SOURCE_MIC {
            self.mic_buf.extend(pcm_i16_stereo.iter().copied());
        }

        let common = self.sys_buf.len().min(self.mic_buf.len()) & !1;
        let mut out = Vec::with_capacity(common);
        for _ in 0..common {
            let sys_s = self.sys_buf.pop_front().unwrap_or(0) as i32;
            let mic_s = self.mic_buf.pop_front().unwrap_or(0) as i32;
            out.push((sys_s + mic_s).clamp(i16::MIN as i32, i16::MAX as i32) as i16);
        }

        if self.sys_buf.len() > MAX_AUDIO_SKEW_SAMPLES && self.mic_buf.is_empty() {
            let excess = (self.sys_buf.len() - MAX_AUDIO_SKEW_SAMPLES) & !1;
            out.extend(self.sys_buf.drain(..excess));
        } else if self.mic_buf.len() > MAX_AUDIO_SKEW_SAMPLES && self.sys_buf.is_empty() {
            let excess = (self.mic_buf.len() - MAX_AUDIO_SKEW_SAMPLES) & !1;
            out.extend(self.mic_buf.drain(..excess));
        }

        if out.is_empty() {
            None
        } else {
            let pts = self.next_pts_and_advance(out.len());
            Some((out, pts))
        }
    }

    fn finish(&mut self) -> Option<(Vec<i16>, i64)> {
        let total = self.sys_buf.len().max(self.mic_buf.len()) & !1;
        if total == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(total);
        for _ in 0..total {
            let sys_s = self.sys_buf.pop_front().unwrap_or(0) as i32;
            let mic_s = self.mic_buf.pop_front().unwrap_or(0) as i32;
            out.push((sys_s + mic_s).clamp(i16::MIN as i32, i16::MAX as i32) as i16);
        }
        let pts = self.next_pts_and_advance(out.len());
        Some((out, pts))
    }
}

struct SessionStatus {
    snapshot: SessionSnapshot,
    clock: Option<SessionClock>,
    seq: u64,
}

pub struct SessionControl {
    stop: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    status: Mutex<SessionStatus>,
    events: Option<Sender<Outbound>>,
}

impl SessionControl {
    pub fn new(
        config: &RecordingConfig,
        stop: Arc<AtomicBool>,
        events: Option<Sender<Outbound>>,
    ) -> Self {
        Self {
            stop,
            pause: Arc::new(AtomicBool::new(false)),
            status: Mutex::new(SessionStatus {
                snapshot: SessionSnapshot {
                    session_id: Uuid::new_v4(),
                    state: SessionState::Starting,
                    adapter_name: None,
                    encoder_name: None,
                    output_width: 0,
                    output_height: 0,
                    fps: config.fps,
                    partial_mkv_path: None,
                    final_output_path: None,
                    stats: RecordingStats {
                        system_peak_db: -96.0,
                        mic_peak_db: -96.0,
                        ..Default::default()
                    },
                    error: None,
                },
                clock: None,
                seq: 0,
            }),
            events,
        }
    }

    fn emit(&self, status: &mut SessionStatus, payload: WorkerEventPayload) {
        if let Some(events) = &self.events {
            status.seq += 1;
            let _ = events.send(Outbound::Event(WorkerEvent {
                session_id: status.snapshot.session_id,
                seq: status.seq,
                payload,
            }));
        }
    }

    fn emit_state(&self, status: &mut SessionStatus) {
        self.emit(
            status,
            WorkerEventPayload::StateChanged {
                state: status.snapshot.state,
                snapshot: status.snapshot.clone(),
            },
        );
    }

    pub fn announce_start(&self) {
        self.emit_state(&mut self.status.lock().unwrap());
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        self.status.lock().unwrap().snapshot.clone()
    }

    fn transition(&self, status: &mut SessionStatus, next: SessionState) {
        debug_assert!(status.snapshot.state.can_transition_to(next));
        status.snapshot.state = next;
        self.emit_state(status);
    }

    pub fn change_state(&self, next: SessionState) -> Result<SessionSnapshot, RecorderErrorInfo> {
        let mut status = self.status.lock().unwrap();
        let current = status.snapshot.state;
        if current == next
            || (next == SessionState::Stopping
                && matches!(
                    current,
                    SessionState::Finalizing
                        | SessionState::Completed
                        | SessionState::Recoverable
                        | SessionState::Failed
                ))
        {
            return Ok(status.snapshot.clone());
        }
        if !current.can_transition_to(next) {
            return Err(RecorderErrorInfo {
                code: RecorderErrorCode::InvalidState,
                message: format!("Cannot transition from {current:?} to {next:?}"),
            });
        }
        if let Some(clock) = &status.clock {
            match next {
                SessionState::Paused => {
                    clock.pause();
                    self.pause.store(true, Ordering::Release);
                }
                SessionState::Recording => {
                    clock.resume();
                    self.pause.store(false, Ordering::Release);
                }
                SessionState::Stopping => clock.stop(),
                _ => {}
            }
            let (elapsed, paused) = clock.milliseconds();
            status.snapshot.stats.elapsed_ms = elapsed;
            status.snapshot.stats.paused_ms = paused;
        }
        if next == SessionState::Paused {
            status.snapshot.stats.system_peak_db = -96.0;
            status.snapshot.stats.mic_peak_db = -96.0;
        } else if next == SessionState::Stopping {
            self.stop.store(true, Ordering::Release);
        }
        self.transition(&mut status, next);
        Ok(status.snapshot.clone())
    }

    fn update_stats(&self, stats: &RecordingStats, first_commit: bool) {
        let mut status = self.status.lock().unwrap();
        if !matches!(
            status.snapshot.state,
            SessionState::Recording | SessionState::Paused | SessionState::Stopping
        ) {
            return;
        }
        let mut stats = stats.clone();
        if let Some(clock) = &status.clock {
            (stats.elapsed_ms, stats.paused_ms) = clock.milliseconds();
        }
        if status.snapshot.state == SessionState::Paused {
            stats.system_peak_db = -96.0;
            stats.mic_peak_db = -96.0;
        }
        status.snapshot.stats = stats.clone();
        if first_commit {
            self.emit(
                &mut status,
                WorkerEventPayload::FirstRecoveryPoint {
                    committed_pts_ms: stats.last_commit_ms,
                },
            );
        } else if matches!(
            status.snapshot.state,
            SessionState::Recording | SessionState::Paused
        ) {
            self.emit(&mut status, WorkerEventPayload::Stats { stats });
        }
    }
}

// 任一管线线程提前退出时，通知其它线程结束，避免等待永远不会关闭的队列。
struct StopOnExit(Arc<AtomicBool>);
impl Drop for StopOnExit {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

pub fn run_headless_recording(
    config: RecordingConfig,
    duration_secs: Option<u64>,
    external_stop: Arc<AtomicBool>,
) -> Result<SessionSnapshot> {
    let control = SessionControl::new(&config, external_stop, None);
    run_recording(config, duration_secs, &control)
}

pub fn run_recording(
    config: RecordingConfig,
    duration_secs: Option<u64>,
    control: &SessionControl,
) -> Result<SessionSnapshot> {
    let result = run_pipeline(config, duration_secs, control);
    let mut status = control.status.lock().unwrap();
    match &result {
        Ok(snapshot) => {
            status.snapshot = snapshot.clone();
            control.emit_state(&mut status);
        }
        Err(error) => {
            let recoverable = status
                .snapshot
                .partial_mkv_path
                .as_deref()
                .is_some_and(|path| {
                    crate::mux::probe_media(Path::new(path))
                        .is_ok_and(|p| p.video_streams > 0 && p.total_packets > 0)
                });
            let info = error
                .downcast_ref::<RecorderErrorInfo>()
                .cloned()
                .unwrap_or_else(|| RecorderErrorInfo {
                    code: if status.snapshot.state == SessionState::Finalizing {
                        RecorderErrorCode::RemuxFailed
                    } else {
                        RecorderErrorCode::InternalError
                    },
                    message: format!("{error:#}"),
                });
            status.snapshot.error = Some(info.clone());
            control.transition(
                &mut status,
                if recoverable {
                    SessionState::Recoverable
                } else {
                    SessionState::Failed
                },
            );
            control.emit(&mut status, WorkerEventPayload::Error { error: info });
        }
    }
    result
}

fn run_pipeline(
    config: RecordingConfig,
    duration_secs: Option<u64>,
    control: &SessionControl,
) -> Result<SessionSnapshot> {
    let com_hr = unsafe {
        windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        )
    };
    struct ComThreadGuard(bool);
    impl Drop for ComThreadGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { windows::Win32::System::Com::CoUninitialize(); }
            }
        }
    }
    let _com = ComThreadGuard(com_hr.is_ok());
    let external_stop = &control.stop;
    let session_id = control.snapshot().session_id;
    let _mf = MfSessionGuard::startup()?;

    let plan = resolve_capture_plan(&config.target, config.resolution)?;
    let (d3d11_device, d3d11_ctx) = create_d3d11_device_for_luid(
        plan.monitor.adapter_luid_low,
        plan.monitor.adapter_luid_high,
    )?;

    let mut video_encoder = MfVideoEncoder::new(
        &d3d11_device,
        config.codec,
        plan.output_width,
        plan.output_height,
        config.fps,
        config.video_bitrate_bps,
        config.gop_seconds,
    )?;

    let encoder_name = video_encoder.encoder_name.clone();
    let has_system_audio = config.audio.system_audio;
    let has_mic_audio = config.audio.mic_audio;
    let audio_track_count = usize::from(has_system_audio || has_mic_audio);

    let mut aac_encoder = if audio_track_count > 0 {
        Some(MfAudioEncoder::new(
            config.audio.sample_rate,
            config.audio.audio_bitrate_bps,
        )?)
    } else {
        None
    };

    let audio_extradata = aac_encoder
        .as_ref()
        .map(|enc| enc.extradata.clone())
        .unwrap_or_else(|| vec![0x11, 0x90]);

    let output_mp4 = PathBuf::from(&config.output_path);
    let partial_mkv = partial_mkv_path_for_output(&output_mp4);
    let manifest_path = manifest_path_for_partial(&partial_mkv);
    let initial_video_extradata = video_encoder.extradata.clone();

    let mut manifest = SessionManifest {
        protocol_version: PROTOCOL_VERSION,
        session_id,
        state: SessionState::Recording,
        partial_mkv_path: partial_mkv.to_string_lossy().into_owned(),
        target_mp4_path: output_mp4.to_string_lossy().into_owned(),
        codec: config.codec,
        fps: config.fps,
        width: plan.output_width,
        height: plan.output_height,
        has_system_audio: config.audio.system_audio,
        has_mic_audio: config.audio.mic_audio,
        sample_rate: config.audio.sample_rate,
        last_committed_pts_ms: 0,
        last_committed_bytes: 0,
        coordinate_convention: CoordinateConvention {
            source_bounds: [
                plan.monitor.x,
                plan.monitor.y,
                plan.monitor.width as i32,
                plan.monitor.height as i32,
            ],
            dpi_scale: plan.monitor.dpi_scale,
            canvas_size: [plan.output_width, plan.output_height],
            timebase: "qpc_100ns".to_string(),
        },
        sidecar_path: None,
    };
    write_manifest_atomic(&manifest_path, &manifest)?;

    let clock = SessionClock::start_now();
    {
        let mut status = control.status.lock().unwrap();
        if status.snapshot.state == SessionState::Stopping || external_stop.load(Ordering::Acquire)
        {
            anyhow::bail!("Recording stopped during startup");
        }
        status.clock = Some(clock.clone());
        status.snapshot.adapter_name = Some(plan.monitor.adapter_name.clone());
        status.snapshot.encoder_name = Some(encoder_name.clone());
        status.snapshot.output_width = plan.output_width;
        status.snapshot.output_height = plan.output_height;
        status.snapshot.partial_mkv_path = Some(partial_mkv.to_string_lossy().into_owned());
        control.transition(&mut status, SessionState::Recording);
    }
    let counters = Arc::new(Mutex::new(CaptureCounters::default()));
    let (frame_tx, frame_rx) = bounded::<CapturedGpuFrame>(8);
    let (audio_tx, audio_rx) = bounded::<AudioPcmChunk>(64);
    let (mux_tx, mux_rx): (crossbeam_channel::Sender<MuxItem>, Receiver<MuxItem>) = bounded(256);

    let capture_stop = external_stop.clone();
    let capture_counters = counters.clone();
    let capture_device = SendD3D11Device(d3d11_device.clone());
    let capture_ctx = SendD3D11Context(d3d11_ctx.clone());
    let capture_plan = plan.clone();
    let capture_fps = config.fps;
    let capture_clock = clock.clone();
    let capture_pause = control.pause.clone();
    let capture_handle = thread::spawn(move || {
        let _stop_on_exit = StopOnExit(capture_stop.clone());
        let dev = capture_device;
        let ctx = capture_ctx;
        run_wgc_capture_loop(
            capture_plan,
            dev.0,
            ctx.0,
            capture_fps,
            capture_clock,
            capture_stop,
            capture_pause,
            frame_tx,
            capture_counters,
        )
    });

    let mut audio_handles = Vec::new();
    if has_system_audio {
        let tx = audio_tx.clone();
        let stop = external_stop.clone();
        let dev_id = config.audio.system_device_id.clone();
        let clock = clock.clone();
        let pause = control.pause.clone();
        audio_handles.push(thread::spawn(move || {
            let _stop_on_exit = StopOnExit(stop.clone());
            run_wasapi_capture(AUDIO_SOURCE_SYSTEM, true, dev_id, clock, stop, pause, tx)
        }));
    }
    if has_mic_audio {
        let tx = audio_tx.clone();
        let stop = external_stop.clone();
        let dev_id = config.audio.mic_device_id.clone();
        let clock = clock.clone();
        let pause = control.pause.clone();
        audio_handles.push(thread::spawn(move || {
            let _stop_on_exit = StopOnExit(stop.clone());
            run_wasapi_capture(AUDIO_SOURCE_MIC, false, dev_id, clock, stop, pause, tx)
        }));
    }
    drop(audio_tx);

    let audio_meter = Arc::new(Mutex::new(AudioMeterStats::default()));
    let audio_meter_enc = audio_meter.clone();

    // Audio mixer + encoder thread (always outputs at most 1 AAC track for player compatibility)
    let mux_tx_audio = mux_tx.clone();
    let audio_enc_stop = external_stop.clone();
    let audio_enc_handle = thread::spawn(move || -> Result<()> {
        // 无音轨时队列一开始就关闭，属于正常退出。
        let _stop_on_exit = (audio_track_count > 0).then(|| StopOnExit(audio_enc_stop));
        let mut mixer = StereoPcmMixer::new(has_system_audio, has_mic_audio);
        while let Ok(chunk) = audio_rx.recv() {
            {
                let mut m = audio_meter_enc.lock().unwrap();
                if chunk.track_idx == AUDIO_SOURCE_SYSTEM {
                    m.system_audio_packets += 1;
                    m.system_peak_db = m.system_peak_db.max(chunk.peak_db);
                } else if chunk.track_idx == AUDIO_SOURCE_MIC {
                    m.mic_audio_packets += 1;
                    m.mic_peak_db = m.mic_peak_db.max(chunk.peak_db);
                }
            }
            if let (Some(enc), Some((mixed_pcm, pts_100ns))) = (
                aac_encoder.as_mut(),
                mixer.push(chunk.track_idx, &chunk.pcm_i16_stereo),
            ) {
                let pkts = enc.encode_pcm(&mixed_pcm, pts_100ns)?;
                for pkt in pkts {
                    let _ = mux_tx_audio.send(MuxItem::Audio { track_idx: 0, pkt });
                }
            }
        }
        if let Some(mut enc) = aac_encoder {
            if let Some((tail_pcm, pts_100ns)) = mixer.finish() {
                for pkt in enc.encode_pcm(&tail_pcm, pts_100ns)? {
                    let _ = mux_tx_audio.send(MuxItem::Audio { track_idx: 0, pkt });
                }
            }
            for pkt in enc.drain()? {
                let _ = mux_tx_audio.send(MuxItem::Audio { track_idx: 0, pkt });
            }
        }
        Ok(())
    });

    // Video encoder thread
    let mux_tx_video = mux_tx.clone();
    let video_enc_stop = external_stop.clone();
    let video_enc_handle = thread::spawn(move || -> Result<()> {
        let _stop_on_exit = StopOnExit(video_enc_stop);
        while let Ok(frame) = frame_rx.recv() {
            let pkts = video_encoder.encode_texture(
                &frame.nv12_texture,
                frame.pts_100ns,
                frame.duration_100ns,
            )?;
            for pkt in pkts {
                let _ = mux_tx_video.send(MuxItem::Video(pkt));
            }
        }
        for pkt in video_encoder.drain()? {
            let _ = mux_tx_video.send(MuxItem::Video(pkt));
        }
        Ok(())
    });
    drop(mux_tx);

    let deadline = duration_secs.map(|secs| Instant::now() + Duration::from_secs(secs));
    let result = (|| -> Result<RecordingStats> {
        let mut muxer: Option<MkvMuxer> = if !initial_video_extradata.is_empty() {
            Some(MkvMuxer::open(
                &partial_mkv,
                config.codec,
                plan.output_width,
                plan.output_height,
                config.fps,
                &initial_video_extradata,
                audio_track_count,
                config.audio.sample_rate,
                config.audio.audio_bitrate_bps,
                &audio_extradata,
            )?)
        } else {
            None
        };
        let mut pending_audio = Vec::<(usize, crate::encode::EncodedAudioPacket)>::new();

        let mut stats = RecordingStats {
            system_peak_db: -96.0,
            mic_peak_db: -96.0,
            ..Default::default()
        };
        let stats_tick = tick(Duration::from_millis(150));
        let mut committed = false;
        let mut last_flush = Instant::now();
        let mut last_video_pts_ms = 0u64;

        loop {
            if external_stop.load(Ordering::Acquire)
                || deadline.is_some_and(|end| Instant::now() >= end)
            {
                control.change_state(SessionState::Stopping)?;
            }
            select! {
                recv(stats_tick) -> _ => {
                    let capture = *counters.lock().unwrap();
                    stats.source_frames = capture.source_frames;
                    stats.duplicated_frames = capture.duplicated_frames;
                    stats.dropped_frames = capture.dropped_frames;
                    {
                        let mut m = audio_meter.lock().unwrap();
                        stats.system_audio_packets = m.system_audio_packets;
                        stats.mic_audio_packets = m.mic_audio_packets;
                        stats.system_peak_db = m.system_peak_db;
                        stats.mic_peak_db = m.mic_peak_db;
                        m.system_peak_db = -96.0;
                        m.mic_peak_db = -96.0;
                    }
                    stats.bytes_written = fs::metadata(&partial_mkv).map_or(stats.bytes_written, |m| m.len());
                    control.update_stats(&stats, false);
                }
                recv(mux_rx) -> msg => {
                    match msg {
                        Ok(MuxItem::Video(pkt)) => {
                            if muxer.is_none() {
                                let param_sets = extract_annexb_parameter_sets(config.codec, &pkt.data);
                                let extradata = if !param_sets.is_empty() {
                                    param_sets
                                } else {
                                    initial_video_extradata.clone()
                                };
                                tracing::info!(
                                    video_extradata_len = extradata.len(),
                                    audio_extradata_len = audio_extradata.len(),
                                    "Opening MKV muxer with extracted parameter sets"
                                );
                                let mut opened = MkvMuxer::open(
                                    &partial_mkv,
                                    config.codec,
                                    plan.output_width,
                                    plan.output_height,
                                    config.fps,
                                    &extradata,
                                    audio_track_count,
                                    config.audio.sample_rate,
                                    config.audio.audio_bitrate_bps,
                                    &audio_extradata,
                                )?;
                                for (track_idx, apkt) in pending_audio.drain(..) {
                                    opened.write_audio(track_idx, &apkt.data, apkt.pts_100ns, apkt.duration_100ns)?;
                                }
                                muxer = Some(opened);
                            }

                            let m = muxer.as_mut().unwrap();
                            let pts_ms = (pkt.pts_100ns.max(0) / 10_000) as u64;
                            last_video_pts_ms = last_video_pts_ms.max(pts_ms);
                            let is_kf = pkt.is_keyframe;
                            m.write_video(
                                &pkt.data,
                                pkt.pts_100ns,
                                pkt.dts_100ns,
                                pkt.duration_100ns,
                                is_kf,
                            )?;
                            stats.encoded_frames += 1;
                            if is_kf && last_flush.elapsed() >= Duration::from_secs(1) {
                                let bytes = m.flush()?;
                                stats.bytes_written = bytes;
                                stats.last_commit_ms = last_video_pts_ms;
                                manifest.last_committed_pts_ms = last_video_pts_ms;
                                manifest.last_committed_bytes = bytes;
                                manifest.state = control.snapshot().state;
                                let _ = write_manifest_atomic(&manifest_path, &manifest);
                                if !committed && bytes > 0 {
                                    committed = true;
                                    control.update_stats(&stats, true);
                                }
                                last_flush = Instant::now();
                            }
                        }
                        Ok(MuxItem::Audio { track_idx, pkt }) => {
                            if let Some(m) = muxer.as_mut() {
                                m.write_audio(track_idx, &pkt.data, pkt.pts_100ns, pkt.duration_100ns)?;
                            } else if pending_audio.len() < 512 {
                                pending_audio.push((track_idx, pkt));
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        }

        control.change_state(SessionState::Stopping)?;
        let bytes = if let Some(mut m) = muxer.filter(|_| stats.encoded_frames > 0) {
            m.flush()?;
            m.close()?;
            fs::metadata(&partial_mkv)?.len()
        } else {
            anyhow::bail!("No video frames were encoded before stop");
        };

        let c = *counters.lock().unwrap();
        let m = *audio_meter.lock().unwrap();
        (stats.elapsed_ms, stats.paused_ms) = clock.milliseconds();
        stats.source_frames = c.source_frames;
        stats.duplicated_frames = c.duplicated_frames;
        stats.dropped_frames = c.dropped_frames;
        stats.system_audio_packets = m.system_audio_packets;
        stats.mic_audio_packets = m.mic_audio_packets;
        if m.system_peak_db > -96.0 {
            stats.system_peak_db = m.system_peak_db;
        }
        if m.mic_peak_db > -96.0 {
            stats.mic_peak_db = m.mic_peak_db;
        }
        stats.bytes_written = bytes;
        stats.last_commit_ms = last_video_pts_ms;
        manifest.last_committed_pts_ms = last_video_pts_ms;
        manifest.last_committed_bytes = bytes;
        manifest.state = SessionState::Stopping;
        write_manifest_atomic(&manifest_path, &manifest)?;
        if !committed {
            control.update_stats(&stats, true);
        }
        Ok(stats)
    })();
    control.change_state(SessionState::Stopping)?;
    drop(mux_rx);
    let mut join_result = Ok(());
    for handle in std::iter::once(capture_handle)
        .chain(audio_handles)
        .chain([video_enc_handle, audio_enc_handle])
    {
        let result = handle
            .join()
            .map_err(|_| anyhow::anyhow!("Recording thread panicked"))
            .and_then(|result| result);
        join_result = join_result.and(result);
    }
    join_result?;
    let stats = result?;
    control.update_stats(&stats, false);
    control.change_state(SessionState::Finalizing)?;

    let final_output_path = if config.auto_remux_mp4 {
        manifest.state = SessionState::Finalizing;
        let _ = write_manifest_atomic(&manifest_path, &manifest);
        atomic_remux_publish(&partial_mkv, &output_mp4, true).with_context(|| {
            format!(
                "Failed to remux {} to {}",
                partial_mkv.display(),
                output_mp4.display()
            )
        })?;
        manifest.state = SessionState::Completed;
        let _ = fs::remove_file(&manifest_path);
        output_mp4
    } else {
        manifest.state = SessionState::Completed;
        let _ = write_manifest_atomic(&manifest_path, &manifest);
        partial_mkv.clone()
    };

    Ok(SessionSnapshot {
        session_id,
        state: SessionState::Completed,
        adapter_name: Some(plan.monitor.adapter_name),
        encoder_name: Some(encoder_name),
        output_width: plan.output_width,
        output_height: plan.output_height,
        fps: config.fps,
        partial_mkv_path: if Path::new(&partial_mkv).exists() {
            Some(partial_mkv.to_string_lossy().into_owned())
        } else {
            None
        },
        final_output_path: Some(final_output_path.to_string_lossy().into_owned()),
        stats,
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::{AUDIO_SOURCE_MIC, AUDIO_SOURCE_SYSTEM, StereoPcmMixer};

    #[test]
    fn single_source_passes_through_with_monotonic_pts() {
        let mut mixer = StereoPcmMixer::new(false, true);
        let (pcm1, pts1) = mixer.push(AUDIO_SOURCE_MIC, &[100, -100, 200, -200]).unwrap();
        assert_eq!(pcm1, vec![100, -100, 200, -200]);
        assert_eq!(pts1, 0);

        let (_pcm2, pts2) = mixer.push(AUDIO_SOURCE_MIC, &[300, -300]).unwrap();
        assert_eq!(pts2, (2i64 * 10_000_000) / 48_000);
        assert!(mixer.finish().is_none());
    }

    #[test]
    fn dual_sources_mix_with_saturation_and_drain_tail() {
        let mut mixer = StereoPcmMixer::new(true, true);
        assert!(mixer.push(AUDIO_SOURCE_SYSTEM, &[1000, 30000, -20000, 500]).is_none());

        let (mixed, pts) = mixer
            .push(AUDIO_SOURCE_MIC, &[500, 10000, -20000, -500, 123, 456])
            .unwrap();
        assert_eq!(pts, 0);
        assert_eq!(mixed, vec![1500, i16::MAX, i16::MIN, 0]);

        let (tail, tail_pts) = mixer.finish().unwrap();
        assert_eq!(tail, vec![123, 456]);
        assert_eq!(tail_pts, (2i64 * 10_000_000) / 48_000);
    }
}
