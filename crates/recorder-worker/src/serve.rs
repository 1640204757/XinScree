use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};
use std::thread::{self, JoinHandle};

use anyhow::{Context, Result};
use crossbeam_channel::{Sender, TrySendError, bounded, unbounded};
use recording_protocol::{
    PROTOCOL_VERSION, RecorderErrorCode, RecorderErrorInfo, RecordingConfig, SessionSnapshot,
    SessionState, WorkerCommand, WorkerEnvelope, WorkerEvent, WorkerOutcome, WorkerResponse,
    WorkerResult,
};
use serde::Serialize;
use uuid::Uuid;

use crate::session::{SessionControl, run_recording};

#[derive(Serialize)]
#[serde(untagged)]
pub enum Outbound {
    Response(WorkerResponse),
    Event(WorkerEvent),
}

struct Recording {
    request_id: Uuid,
    control: Arc<SessionControl>,
    thread: JoinHandle<()>,
}

impl Recording {
    fn is_active(&self) -> bool {
        matches!(
            self.control.snapshot().state,
            SessionState::Starting
                | SessionState::Recording
                | SessionState::Paused
                | SessionState::Stopping
                | SessionState::Finalizing
        )
    }
}

fn parse_request(
    line: &str,
) -> Result<(Option<Uuid>, WorkerCommand), (Option<Uuid>, serde_json::Error)> {
    let mut value: serde_json::Value = serde_json::from_str(line).map_err(|e| (None, e))?;
    let request_id = value
        .get("request_id")
        .and_then(|id| serde_json::from_value(id.clone()).ok());
    if value.get("command").is_some() {
        if let Some(id) = request_id
            && let Some(command) = value
                .get_mut("command")
                .and_then(serde_json::Value::as_object_mut)
            && command.get("cmd").and_then(serde_json::Value::as_str) == Some("start")
        {
            // 客户端可以用同一个 ID 做响应关联与 Start 幂等，也可显式传入独立的幂等 ID。
            command
                .entry("request_id")
                .or_insert_with(|| serde_json::json!(id));
        }
        let envelope: WorkerEnvelope =
            serde_json::from_value(value).map_err(|e| (request_id, e))?;
        Ok((Some(envelope.request_id), envelope.command))
    } else {
        let command = serde_json::from_value(value).map_err(|e| (request_id, e))?;
        Ok((request_id, command))
    }
}

fn error(code: RecorderErrorCode, message: impl Into<String>) -> RecorderErrorInfo {
    RecorderErrorInfo {
        code,
        message: message.into(),
    }
}

fn classify(err: anyhow::Error, fallback: RecorderErrorCode) -> RecorderErrorInfo {
    err.downcast_ref::<RecorderErrorInfo>()
        .cloned()
        .unwrap_or_else(|| error(fallback, format!("{err:#}")))
}

fn respond(
    tx: &Sender<Outbound>,
    request_id: Option<Uuid>,
    result: Result<WorkerResult, RecorderErrorInfo>,
) -> Result<()> {
    let outcome = match result {
        Ok(result) => WorkerOutcome::Success { result },
        Err(error) => WorkerOutcome::Failure { error },
    };
    tx.send(Outbound::Response(WorkerResponse {
        request_id,
        outcome,
    }))
    .context("JSONL output closed")
}

fn write_line(mut output: impl Write, message: &Outbound) -> Result<()> {
    serde_json::to_writer(&mut output, message)?;
    output.write_all(b"\n")?;
    output.flush()?;
    Ok(())
}

pub fn run() -> Result<()> {
    let (out, output) = unbounded();
    let writer = thread::spawn(move || -> Result<()> {
        let stdout = io::stdout();
        let mut output_file = io::BufWriter::new(stdout.lock());
        for message in output {
            write_line(&mut output_file, &message)?;
        }
        Ok(())
    });

    // 查目录和单帧预览可能慢于控制命令，在有限队列里串行处理。
    let (query, queries) = bounded::<(Option<Uuid>, WorkerCommand, Option<PathBuf>)>(8);
    let query_out = out.clone();
    let query_worker = thread::spawn(move || -> Result<()> {
        for (id, command, partial) in queries {
            respond(&query_out, id, run_query(command, partial.as_deref()))?;
        }
        Ok(())
    });

    let mut recording: Option<Recording> = None;
    let input_result = (|| -> Result<()> {
        for line in io::stdin().lock().lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let (id, command) = match parse_request(&line) {
                Ok(request) => request,
                Err((id, e)) => {
                    respond(
                        &out,
                        id,
                        Err(error(RecorderErrorCode::InvalidRequest, e.to_string())),
                    )?;
                    continue;
                }
            };

            match command {
                WorkerCommand::GetCapabilities
                | WorkerCommand::ListSources
                | WorkerCommand::ListRecordings { .. }
                | WorkerCommand::CapturePreview { .. }
                | WorkerCommand::CaptureScreenshot { .. } => {
                    let partial = recording
                        .as_ref()
                        .filter(|r| r.is_active())
                        .and_then(|r| r.control.snapshot().partial_mkv_path)
                        .map(PathBuf::from);
                    if let Err(e) = query.try_send((id, command, partial)) {
                        let message = match e {
                            TrySendError::Full(_) => "Worker query queue is full",
                            TrySendError::Disconnected(_) => "Worker query queue is closed",
                        };
                        respond(
                            &out,
                            id,
                            Err(error(RecorderErrorCode::InvalidState, message)),
                        )?;
                    }
                }
                WorkerCommand::RecoverDir { dir } => {
                    let result = if recording.as_ref().is_some_and(Recording::is_active) {
                        Err(error(
                            RecorderErrorCode::InvalidState,
                            "Stop the current recording before recovering a directory",
                        ))
                    } else {
                        recover(Path::new(&dir))
                            .map_err(|err| classify(err, RecorderErrorCode::RemuxFailed))
                    };
                    respond(&out, id, result)?;
                }
                WorkerCommand::Start { request_id, config } => {
                    let result = start(&mut recording, &out, request_id, config);
                    respond(
                        &out,
                        id,
                        result.map(|snapshot| WorkerResult::Session { snapshot }),
                    )?;
                }
                WorkerCommand::Stop { session_id } => {
                    respond(
                        &out,
                        id,
                        session_command(&recording, session_id, Some(SessionState::Stopping)),
                    )?;
                }
                WorkerCommand::Pause { session_id } => {
                    respond(
                        &out,
                        id,
                        session_command(&recording, session_id, Some(SessionState::Paused)),
                    )?;
                }
                WorkerCommand::Resume { session_id } => {
                    respond(
                        &out,
                        id,
                        session_command(&recording, session_id, Some(SessionState::Recording)),
                    )?;
                }
                WorkerCommand::GetSession { session_id } => {
                    respond(&out, id, session_command(&recording, session_id, None))?;
                }
            }
        }
        Ok(())
    })();

    if let Some(recording) = recording {
        let _ = recording.control.change_state(SessionState::Stopping);
        let _ = recording.thread.join();
    }
    drop(query);
    drop(out);
    let queries_result = query_worker
        .join()
        .map_err(|_| anyhow::anyhow!("Worker query thread panicked"))?;
    let writer_result = writer
        .join()
        .map_err(|_| anyhow::anyhow!("JSONL writer thread panicked"))?;
    writer_result.and(input_result).and(queries_result)
}

fn start(
    slot: &mut Option<Recording>,
    out: &Sender<Outbound>,
    request_id: Uuid,
    config: RecordingConfig,
) -> Result<SessionSnapshot, RecorderErrorInfo> {
    if let Some(recording) = slot {
        if recording.request_id == request_id {
            return Ok(recording.control.snapshot());
        }
        if recording.is_active() {
            return Err(error(
                RecorderErrorCode::InvalidState,
                "A recording is already active",
            ));
        }
    }
    let output = Path::new(&config.output_path);
    if config.protocol_version != PROTOCOL_VERSION
        || !(1..=240).contains(&config.fps)
        || config.gop_seconds == 0
        || config.gop_seconds.checked_mul(config.fps).is_none()
        || output.file_name().is_none()
        || ((config.audio.system_audio || config.audio.mic_audio)
            && config.audio.sample_rate != 48_000)
    {
        return Err(error(
            RecorderErrorCode::InvalidConfig,
            "Invalid protocol version, FPS, GOP, audio sample rate, or output path",
        ));
    }
    if let Some(previous) = slot.take() {
        let _ = previous.thread.join();
    }
    let control = Arc::new(SessionControl::new(
        &config,
        Arc::new(AtomicBool::new(false)),
        Some(out.clone()),
    ));
    let snapshot = control.snapshot();
    control.announce_start();
    let thread = {
        let control = control.clone();
        thread::spawn(move || {
            if let Err(err) = run_recording(config, None, &control) {
                tracing::error!(error = %err, "Recording ended with an error");
            }
        })
    };
    *slot = Some(Recording {
        request_id,
        control,
        thread,
    });
    Ok(snapshot)
}

fn session_command(
    active: &Option<Recording>,
    session_id: Uuid,
    next: Option<SessionState>,
) -> Result<WorkerResult, RecorderErrorInfo> {
    let session = active
        .as_ref()
        .filter(|r| r.control.snapshot().session_id == session_id)
        .ok_or_else(|| {
            error(
                RecorderErrorCode::SessionNotFound,
                format!("Unknown session {session_id}"),
            )
        })?;
    let snapshot = match next {
        Some(SessionState::Recording)
            if session.control.snapshot().state == SessionState::Starting =>
        {
            return Err(error(
                RecorderErrorCode::InvalidState,
                "Recording has not started",
            ));
        }
        Some(next) => session.control.change_state(next)?,
        None => session.control.snapshot(),
    };
    Ok(WorkerResult::Session { snapshot })
}

fn run_query(
    command: WorkerCommand,
    partial: Option<&Path>,
) -> Result<WorkerResult, RecorderErrorInfo> {
    let (result, code) = match command {
        WorkerCommand::GetCapabilities => (
            crate::capabilities().map(|report| WorkerResult::Capabilities { report }),
            RecorderErrorCode::InternalError,
        ),
        WorkerCommand::ListSources => (
            crate::list_sources().map(|sources| WorkerResult::Sources { sources }),
            RecorderErrorCode::InternalError,
        ),
        WorkerCommand::ListRecordings { dir } => (
            crate::mux::list_recordings(Path::new(&dir), partial)
                .map(|entries| WorkerResult::Recordings { entries }),
            RecorderErrorCode::IoError,
        ),
        WorkerCommand::CapturePreview { target, max_width } => (
            crate::capture::capture_preview(&target, max_width).map(|p| WorkerResult::Preview {
                data_url: p.data_url,
                width: p.width,
                height: p.height,
            }),
            RecorderErrorCode::CaptureFailed,
        ),
        WorkerCommand::CaptureScreenshot {
            target,
            output_path,
            format,
        } => (
            crate::capture::capture_screenshot(&target, Path::new(&output_path), format).map(
                |(width, height)| WorkerResult::Screenshot {
                    output_path,
                    width,
                    height,
                },
            ),
            RecorderErrorCode::CaptureFailed,
        ),
        _ => unreachable!("Only query commands are queued"),
    };
    result.map_err(|err| classify(err, code))
}

fn recover(dir: &Path) -> Result<WorkerResult> {
    let entries = crate::mux::recover_directory(dir)?
        .into_iter()
        .map(|item| crate::mux::recording_file_entry(&item.output_mp4_path, item.probe, false))
        .collect::<Result<Vec<_>>>()?;
    Ok(WorkerResult::Recovered { entries })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_enveloped_and_bare_commands() {
        let id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let command = WorkerCommand::Pause { session_id };
        let envelope = serde_json::to_string(&WorkerEnvelope {
            request_id: id,
            command: command.clone(),
        })
        .unwrap();
        assert_eq!(
            parse_request(&envelope).unwrap(),
            (Some(id), command.clone())
        );
        assert_eq!(
            parse_request(&serde_json::to_string(&command).unwrap()).unwrap(),
            (None, command)
        );
        assert_eq!(
            parse_request(&format!(
                r#"{{"request_id":"{id}","command":{{"cmd":"unknown"}}}}"#
            ))
            .unwrap_err()
            .0,
            Some(id)
        );
        assert!(parse_request("{").is_err());
    }

    #[test]
    fn enveloped_start_uses_outer_id_when_inner_id_is_omitted() {
        let outer = Uuid::new_v4();
        let inner = Uuid::new_v4();
        let mut request = serde_json::json!({
            "request_id": outer,
            "command": {
                "cmd": "start",
                "config": {
                    "protocol_version": PROTOCOL_VERSION,
                    "target": {"kind": "monitor", "index": 0},
                    "fps": 60,
                    "codec": "h264",
                    "resolution": {"mode": "native"},
                    "audio": {"system_audio": false, "mic_audio": false},
                    "output_path": "test.mp4"
                }
            }
        });
        let (_, command) = parse_request(&request.to_string()).unwrap();
        assert!(matches!(command, WorkerCommand::Start { request_id, .. } if request_id == outer));
        request["command"]["request_id"] = serde_json::json!(inner);
        let (correlation_id, command) = parse_request(&request.to_string()).unwrap();
        assert_eq!(correlation_id, Some(outer));
        assert!(matches!(command, WorkerCommand::Start { request_id, .. } if request_id == inner));
    }

    #[test]
    fn writes_one_json_value_per_line() {
        let (tx, rx) = bounded(1);
        let id = Uuid::new_v4();
        respond(
            &tx,
            Some(id),
            Err(error(RecorderErrorCode::InvalidRequest, "bad\ninput")),
        )
        .unwrap();
        let mut bytes = Vec::new();
        write_line(&mut bytes, &rx.recv().unwrap()).unwrap();
        assert_eq!(bytes.iter().filter(|&&byte| byte == b'\n').count(), 1);
        let response: WorkerResponse = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response.request_id, Some(id));
        assert!(
            matches!(response.outcome, WorkerOutcome::Failure { error } if error.code == RecorderErrorCode::InvalidRequest)
        );
    }
}
