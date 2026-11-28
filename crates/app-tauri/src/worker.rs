use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use recording_protocol::{WorkerCommand, WorkerEnvelope, WorkerEvent, WorkerOutcome, WorkerResponse, WorkerResult};
use tauri::{AppHandle, Manager};
use uuid::Uuid;

type Reply = mpsc::Sender<Result<WorkerResult>>;
type Pending = Arc<Mutex<HashMap<Uuid, Reply>>>;

struct Process {
    child: Child,
    stdin: ChildStdin,
    pending: Pending,
}

#[derive(Default)]
pub struct Worker(Mutex<Option<Process>>);

impl Worker {
    pub fn ensure(&self, app: &AppHandle) -> Result<()> {
        let mut slot = self.0.lock().unwrap();
        if slot.as_mut().is_some_and(|process| matches!(process.child.try_wait(), Ok(None))) {
            return Ok(());
        }
        let executable = locate_worker(app)?;
        let log_path = std::env::temp_dir().join("xinscreen-worker.log");
        let stderr = std::fs::File::create(&log_path).map(Stdio::from).unwrap_or_else(|_| Stdio::null());
        let mut command = Command::new(&executable);
        command.arg("serve").current_dir(executable.parent().context("Worker directory missing")?)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(stderr);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000);
        }
        let mut child = command.spawn().with_context(|| format!("启动录制引擎失败（{}）", executable.display()))?;
        let stdin = child.stdin.take().context("Worker stdin missing")?;
        let stdout = child.stdout.take().context("Worker stdout missing")?;
        let pending = Pending::default();
        *slot = Some(Process { child, stdin, pending: pending.clone() });
        drop(slot);
        {
            let desktop = app.state::<crate::Desktop>();
            let mut model = desktop.model.lock().unwrap();
            if model.view.notice.as_deref().is_some_and(|n| n.contains("录制引擎已断开")) {
                model.view.notice = None;
            }
        }
        crate::publish(app);
        let app = app.clone();
        thread::spawn(move || {
            let reason = read_worker(&app, &pending, BufReader::new(stdout))
                .err().map(|err| format!("{err:#}")).unwrap_or_else(|| "录制引擎已断开".into());
            // 仅让当前子进程的退出事件更新界面。
            let desktop = app.state::<crate::Desktop>();
            let mut slot = desktop.worker.0.lock().unwrap();
            if slot.as_ref().is_some_and(|p| Arc::ptr_eq(&p.pending, &pending)) {
                if let Some(mut process) = slot.take() {
                    if matches!(process.child.try_wait(), Ok(None)) {
                        let _ = process.child.kill();
                    }
                    let _ = process.child.wait();
                }
                drop(slot);
                crate::worker_disconnected(&app, &reason);
            }
            for (_, reply) in pending.lock().unwrap().drain() {
                let _ = reply.send(Err(anyhow!(reason.clone())));
            }
        });
        Ok(())
    }

    pub fn request(&self, app: &AppHandle, command: WorkerCommand) -> Result<WorkerResult> {
        self.ensure(app)?;
        let request_id = Uuid::new_v4();
        let mut line = serde_json::to_vec(&WorkerEnvelope { request_id, command })?;
        line.push(b'\n');
        let (tx, rx) = mpsc::channel();
        let pending = {
            let mut slot = self.0.lock().unwrap();
            let process = slot.as_mut().context("录制引擎连接已断开")?;
            process.pending.lock().unwrap().insert(request_id, tx);
            if let Err(err) = process.stdin.write_all(&line).and_then(|_| process.stdin.flush()) {
                process.pending.lock().unwrap().remove(&request_id);
                return Err(err).context("向录制引擎发送命令失败");
            }
            process.pending.clone()
        };
        // 长录像的扫描和恢复会遍历媒体包。控制请求仍能独立等待响应。
        match rx.recv_timeout(Duration::from_secs(180)) {
            Ok(result) => result,
            Err(err) => {
                pending.lock().unwrap().remove(&request_id);
                Err(err).context("录制引擎响应超时或连接已关闭")
            }
        }
    }

    pub fn shutdown(&self) {
        if let Some(Process { mut child, stdin, .. }) = self.0.lock().unwrap().take() {
            drop(stdin);
            for _ in 0..20 {
                if matches!(child.try_wait(), Ok(Some(_))) { return; }
                thread::sleep(Duration::from_millis(25));
            }
            // 活动录像退出由宿主先发送 Stop 并等待终态。
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn read_worker(app: &AppHandle, pending: &Pending, input: impl BufRead) -> Result<()> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Message { Event(WorkerEvent), Response(WorkerResponse) }
    for line in input.lines() {
        match serde_json::from_str::<Message>(&line?).context("录制引擎返回了无效的 JSONL")? {
            Message::Event(event) => crate::handle_worker_event(app, event),
            Message::Response(response) => {
                let Some(id) = response.request_id else { continue; };
                if let Some(reply) = pending.lock().unwrap().remove(&id) {
                    let result = match response.outcome {
                        WorkerOutcome::Success { result } => Ok(result),
                        WorkerOutcome::Failure { error } => Err(anyhow!(error)),
                    };
                    let _ = reply.send(result);
                }
            }
        }
    }
    Ok(())
}

fn locate_worker(app: &AppHandle) -> Result<PathBuf> {
    let host = std::env::current_exe()?;
    let executable = if cfg!(windows) { "recorder-worker.exe" } else { "recorder-worker" };
    let sibling = host.parent().map(|p| p.join(executable));
    let resource = app.path().resource_dir().ok().map(|p| p.join(executable));
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let profiles = if cfg!(debug_assertions) { ["debug", "release"] } else { ["release", "debug"] };
    for path in sibling.into_iter().chain(resource).chain(profiles.map(|p| target.join(p).join(executable))) {
        if path.is_file() { return Ok(path.canonicalize()?); }
    }
    bail!("找不到 recorder-worker。请先构建录制引擎，或将它和 FFmpeg DLL 放在 XinScreen 程序旁。")
}