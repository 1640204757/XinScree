#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod settings;
mod windowing;
mod worker;

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use recording_protocol::{
    AudioConfig, CaptureTarget, PROTOCOL_VERSION, RecordingConfig, ResolutionMode,
    ScreenshotFormat, SessionSnapshot, SessionState, VideoCodec, WorkerCommand, WorkerEvent,
    WorkerEventPayload, WorkerResult,
};
use serde::{Deserialize, Serialize};
use settings::Settings;
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, RunEvent, WebviewWindow,
    WindowEvent,
    menu::{MenuBuilder, MenuItemBuilder},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_opener::OpenerExt;
use uuid::Uuid;
use windowing::{MAIN, PILL, SNIP, window};

#[derive(Clone, Deserialize)]
struct Draft {
    target: CaptureTarget,
    fps: u32,
    codec: VideoCodec,
    resolution: ResolutionMode,
    system_audio: bool,
    mic_audio: bool,
}

#[derive(Clone, Default, Serialize)]
struct DesktopView {
    settings: Settings,
    snapshot: Option<SessionSnapshot>,
    starting: bool,
    shortcuts: [bool; 4],
    notice: Option<String>,
    recovery_point_ms: Option<u64>,
}

impl DesktopView {
    fn active(&self) -> bool {
        self.starting || self.snapshot.as_ref().is_some_and(|s| matches!(s.state,
            SessionState::Starting | SessionState::Recording | SessionState::Paused |
            SessionState::Stopping | SessionState::Finalizing))
    }
}

#[derive(Default)]
struct Model {
    view: DesktopView,
    draft: Option<Draft>,
    event_seq: u64,
    pill_excluded: bool,
    restore_main: bool,
    close_after_stop: bool,
    snip_monitor: usize,
    snip_restore_main: bool,
    snip_restore_pill: bool,
    snip_frame: Option<SnipPayload>,
}

#[derive(Default)]
struct Desktop {
    worker: worker::Worker,
    model: Mutex<Model>,
    controls: Mutex<()>,
    snip_lock: Mutex<()>,
}

impl Desktop {
    fn state(&self) -> DesktopView { self.model.lock().unwrap().view.clone() }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Query {
    Capabilities,
    Sources,
    Preview { target: CaptureTarget, max_width: u32 },
    Screenshot { target: CaptureTarget },
    Recordings,
    Recover,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action { ToggleRecording, TogglePause, TogglePill }

fn err_string(err: anyhow::Error) -> String { format!("{err:#}") }

fn publish(app: &AppHandle) {
    let _ = app.emit("desktop-state", app.state::<Desktop>().state());
}

fn notice(app: &AppHandle, message: String) {
    app.state::<Desktop>().model.lock().unwrap().view.notice = Some(message);
    publish(app);
}

fn restore_windows(app: &AppHandle, restore_main: bool) {
    if let Ok(pill) = window(app, PILL) { let _ = pill.hide(); }
    if let Ok(main) = window(app, MAIN) {
        windowing::include(&main);
        if restore_main { let _ = main.show(); }
    }
}

fn handle_worker_event(app: &AppHandle, event: WorkerEvent) {
    let desktop = app.state::<Desktop>();
    let mut terminal = None;
    {
        let mut model = desktop.model.lock().unwrap();
        let current_id = model.view.snapshot.as_ref().map(|s| s.session_id);
        let is_start = matches!(event.payload, WorkerEventPayload::StateChanged { state: SessionState::Starting, .. });
        if current_id != Some(event.session_id) && !is_start { return; }
        if is_start {
            model.event_seq = 0;
            model.view.recovery_point_ms = None;
        }
        if event.seq <= model.event_seq { return; }
        model.event_seq = event.seq;
        match &event.payload {
            WorkerEventPayload::StateChanged { state, snapshot } => {
                model.view.starting = false;
                model.view.snapshot = Some(snapshot.clone());
                if matches!(state, SessionState::Completed | SessionState::Recoverable | SessionState::Failed) {
                    terminal = Some((model.restore_main, model.close_after_stop && *state == SessionState::Completed));
                    model.close_after_stop = false;
                    model.restore_main = false;
                }
            }
            WorkerEventPayload::Stats { stats } => {
                if let Some(snapshot) = &mut model.view.snapshot { snapshot.stats = stats.clone(); }
            }
            WorkerEventPayload::FirstRecoveryPoint { committed_pts_ms } => {
                model.view.recovery_point_ms = Some(*committed_pts_ms);
            }
            WorkerEventPayload::Error { error } => model.view.notice = Some(error.message.clone()),
        }
    }
    let _ = app.emit("worker-event", event);
    publish(app);
    if let Some((restore_main, should_exit)) = terminal {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if should_exit { handle.exit(0); }
            else { restore_windows(&handle, restore_main); }
        });
    }
}

fn worker_disconnected(app: &AppHandle, reason: &str) {
    let desktop = app.state::<Desktop>();
    let restore = {
        let mut model = desktop.model.lock().unwrap();
        let active = model.view.active();
        model.view.starting = false;
        if active { model.view.snapshot = None; }
        model.view.notice = Some(format!("{reason}。若有中断录像，请在文件页恢复。"));
        model.close_after_stop = false;
        std::mem::take(&mut model.restore_main)
    };
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || restore_windows(&handle, restore));
    publish(app);
}

fn check_window(source: &WebviewWindow, allowed: &[&str]) -> Result<(), String> {
    if allowed.contains(&source.label()) { Ok(()) } else { Err("当前窗口不能执行此操作".into()) }
}

#[tauri::command]
fn desktop_state(app: AppHandle) -> DesktopView { app.state::<Desktop>().state() }

#[tauri::command]
fn set_draft(app: AppHandle, source: WebviewWindow, draft: Option<Draft>) -> Result<(), String> {
    check_window(&source, &[MAIN])?;
    app.state::<Desktop>().model.lock().unwrap().draft = draft;
    Ok(())
}

#[tauri::command]
fn window_display(source: WebviewWindow, hwnd: isize) -> Result<String, String> {
    check_window(&source, &[MAIN])?;
    windowing::monitor_device_name(hwnd).map_err(err_string)
}

#[tauri::command]
fn save_settings(app: AppHandle, source: WebviewWindow, mut next: Settings) -> Result<(), String> {
    check_window(&source, &[MAIN])?;
    let desktop = app.state::<Desktop>();
    let mut model = desktop.model.lock().unwrap();
    if model.view.active() && model.view.settings.output_dir != next.output_dir {
        return Err("停止录制后才能改保存目录".into());
    }
    for (i, slot) in next.shortcuts.iter_mut().enumerate() {
        if slot.trim().is_empty() {
            *slot = settings::default_shortcuts()[i].clone();
        }
    }
    let shortcuts_changed = model.view.settings.shortcuts != next.shortcuts;
    settings::save(&app, &next).map_err(err_string)?;
    model.view.settings = next.clone();
    if shortcuts_changed {
        let (flags, failed) = apply_shortcuts(&app, &next.shortcuts);
        model.view.shortcuts = flags;
        model.view.notice = if failed.is_empty() {
            None
        } else {
            Some(format!("快捷键注册失败 · {}", failed.join(" / ")))
        };
    }
    drop(model);
    if let Ok(pill) = window(&app, PILL) {
        if next.allow_capture_pill { windowing::include(&pill); }
        else { let _ = windowing::exclude(&pill); }
    }
    windowing::apply_appearance(&app, next.white_background, next.reduce_motion);
    publish(&app);
    Ok(())
}

#[tauri::command]
async fn worker_query(app: AppHandle, source: WebviewWindow, query: Query) -> Result<WorkerResult, String> {
    check_window(&source, &[MAIN])?;
    tauri::async_runtime::spawn_blocking(move || {
        let desktop = app.state::<Desktop>();
        let state = desktop.state();
        let output = Path::new(&state.settings.output_dir);
        let command = match query {
            Query::Capabilities => WorkerCommand::GetCapabilities,
            Query::Sources => WorkerCommand::ListSources,
            Query::Preview { target, max_width } => {
                if state.active() { bail!("录制期间预览已关闭"); }
                WorkerCommand::CapturePreview { target, max_width }
            }
            Query::Screenshot { target } => {
                if state.active() { bail!("请先停止录制再截图"); }
                std::fs::create_dir_all(output).map_err(|e| anyhow!("创建保存目录失败：{e}"))?;
                let ext = match state.settings.screenshot_format {
                    ScreenshotFormat::Png => "png",
                    ScreenshotFormat::Jpg => "jpg",
                    ScreenshotFormat::Webp => "webp",
                };
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let shot_path = output.join(format!("XinScreen-Shot-{stamp}.{ext}"));
                WorkerCommand::CaptureScreenshot {
                    target,
                    output_path: shot_path.to_string_lossy().into_owned(),
                    format: state.settings.screenshot_format,
                }
            }
            Query::Recordings if !output.exists() => return Ok(WorkerResult::Recordings { entries: Vec::new() }),
            Query::Recordings => WorkerCommand::ListRecordings { dir: state.settings.output_dir },
            Query::Recover if state.active() => bail!("请先结束录制再恢复文件"),
            Query::Recover if !output.exists() => return Ok(WorkerResult::Recovered { entries: Vec::new() }),
            Query::Recover => WorkerCommand::RecoverDir { dir: state.settings.output_dir },
        };
        desktop.worker.request(&app, command)
    }).await.map_err(|e| e.to_string())?.map_err(err_string)
}

#[tauri::command]
fn open_recording(app: AppHandle, source: WebviewWindow, path: String, reveal: bool) -> Result<(), String> {
    check_window(&source, &[MAIN])?;
    (|| -> Result<()> {
        let desktop = app.state::<Desktop>();
        let root = PathBuf::from(desktop.state().settings.output_dir).canonicalize()?;
        let file = PathBuf::from(path).canonicalize()?;
        if file.parent() != Some(root.as_path()) || !file.is_file()
            || !file.extension().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case("mp4")) {
            bail!("只可打开当前录像目录中的 MP4 文件");
        }
        if reveal { app.opener().reveal_item_in_dir(file)?; }
        else { app.opener().open_path(file.to_string_lossy(), None::<&str>)?; }
        Ok(())
    })().map_err(err_string)
}

#[tauri::command]
fn open_output_dir(app: AppHandle, source: WebviewWindow) -> Result<(), String> {
    check_window(&source, &[MAIN])?;
    (|| -> Result<()> {
        let dir = app.state::<Desktop>().state().settings.output_dir;
        std::fs::create_dir_all(&dir)?;
        app.opener().open_path(dir, None::<&str>)?;
        Ok(())
    })().map_err(err_string)
}

#[tauri::command]
fn show_main(app: AppHandle) -> Result<(), String> {
    (|| -> Result<()> {
        let main = window(&app, MAIN)?;
        main.show()?;
        main.unminimize()?;
        main.set_focus()?;
        Ok(())
    })().map_err(err_string)
}

fn apply_recording_windows(app: &AppHandle, view: &DesktopView) -> Result<(bool, bool)> {
    let main = window(app, MAIN)?;
    let pill = window(app, PILL)?;
    let pill_excluded = if view.settings.allow_capture_pill {
        windowing::include(&pill);
        true
    } else {
        windowing::exclude(&pill)
    };
    if !view.shortcuts[0] && !pill_excluded {
        bail!("没有可用的停止入口。请启用悬浮条或释放 Ctrl+Shift+R");
    }
    let was_visible = main.is_visible()?;
    let show_pill = pill_excluded && !view.settings.hide_pill;
    if show_pill { windowing::position_pill(app)?; }
    else { pill.hide()?; }
    let collapse = view.settings.collapse_main && (view.shortcuts[0] || show_pill);
    if collapse { main.hide()?; }
    windowing::flush_composition();
    Ok((was_visible && collapse, pill_excluded))
}

fn start(app: &AppHandle, draft: Draft, view: DesktopView) -> Result<()> {
    let desktop = app.state::<Desktop>();
    let root = PathBuf::from(&view.settings.output_dir);
    std::fs::create_dir_all(&root)?;
    let output = root.join(format!("XinScreen-{}.mp4", Uuid::new_v4().simple()));
    let config = RecordingConfig {
        protocol_version: PROTOCOL_VERSION, target: draft.target, fps: draft.fps, codec: draft.codec,
        resolution: draft.resolution, video_bitrate_bps: 0, gop_seconds: 1,
        audio: AudioConfig { system_audio: draft.system_audio, mic_audio: draft.mic_audio, ..Default::default() },
        output_path: output.to_string_lossy().into_owned(), auto_remux_mp4: true, capture_input_sidecar: false,
    };
    let (restore_main, excluded) = apply_recording_windows(app, &view)?;
    {
        let mut model = desktop.model.lock().unwrap();
        model.view.starting = true;
        model.view.notice = None;
        model.view.recovery_point_ms = None;
        model.pill_excluded = excluded;
        model.restore_main = restore_main;
    }
    publish(app);
    let result = desktop.worker.request(app, WorkerCommand::Start { request_id: Uuid::new_v4(), config });
    if let Err(error) = result {
        let mut model = desktop.model.lock().unwrap();
        model.view.starting = false;
        model.restore_main = false;
        drop(model);
        restore_windows(app, restore_main);
        publish(app);
        return Err(error);
    }
    if excluded && !view.settings.hide_pill {
        // 若启动失败事件已经到达，不要重新弹出停止后的胶囊。
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if handle.state::<Desktop>().state().active() && let Ok(pill) = window(&handle, PILL) {
                let _ = pill.show();
            }
        });
    }
    Ok(())
}

fn control(app: &AppHandle, action: Action, draft: Option<Draft>) -> Result<()> {
    let desktop = app.state::<Desktop>();
    let _serial = desktop.controls.lock().unwrap();
    let (view, selected, excluded) = {
        let mut model = desktop.model.lock().unwrap();
        if draft.is_some() { model.draft = draft; }
        (model.view.clone(), model.draft.clone(), model.pill_excluded)
    };
    let snapshot = view.snapshot.as_ref();
    let command = match action {
        Action::ToggleRecording if !view.active() => return start(app, selected.context("请先选择可录制的来源和参数")?, view),
        Action::ToggleRecording => {
            let session = snapshot.filter(|s| matches!(s.state, SessionState::Starting | SessionState::Recording | SessionState::Paused));
            let Some(session) = session else { return Ok(()); };
            WorkerCommand::Stop { session_id: session.session_id }
        }
        Action::TogglePause => match snapshot {
            Some(s) if s.state == SessionState::Recording => WorkerCommand::Pause { session_id: s.session_id },
            Some(s) if s.state == SessionState::Paused => WorkerCommand::Resume { session_id: s.session_id },
            _ => return Ok(()),
        },
        Action::TogglePill => {
            if !view.active() { return Ok(()); }
            if !excluded { bail!("当前系统无法将悬浮条排除在录制之外"); }
            let pill = window(app, PILL)?;
            if pill.is_visible()? {
                if !view.shortcuts[0] { show_main(app.clone()).map_err(|e| anyhow!(e))?; }
                pill.hide()?;
            } else { pill.show()?; }
            return Ok(());
        }
    };
    desktop.worker.request(app, command)?;
    Ok(())
}

#[tauri::command]
async fn recording_action(app: AppHandle, source: WebviewWindow, action: Action, draft: Option<Draft>) -> Result<(), String> {
    check_window(&source, &[MAIN, PILL])?;
    if source.label() == PILL && draft.is_some() { return Err("悬浮条不能修改录制参数".into()); }
    tauri::async_runtime::spawn_blocking(move || control(&app, action, draft))
        .await.map_err(|e| e.to_string())?.map_err(err_string)
}

#[derive(Clone, Serialize)]
struct SnipPayload {
    data_url: String,
    width: u32,
    height: u32,
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

#[derive(Deserialize)]
struct SnipRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

fn begin_screenshot(app: &AppHandle, monitor_index: Option<usize>) -> Result<()> {
    let desktop = app.state::<Desktop>();
    let _snip_guard = desktop.snip_lock.lock().unwrap();
    let WorkerResult::Sources { sources } = desktop.worker.request(app, WorkerCommand::ListSources)? else {
        bail!("无法获取显示器列表");
    };
    let mon = monitor_index
        .and_then(|idx| sources.monitors.iter().find(|m| m.index == idx))
        .or_else(|| sources.monitors.iter().find(|m| m.is_primary))
        .or_else(|| sources.monitors.first())
        .cloned()
        .context("未找到可用显示器")?;

    let pill = window(app, PILL).ok();
    let allow_pill = desktop.state().settings.allow_capture_pill;
    let pill_visible = !allow_pill && pill.as_ref().is_some_and(|p| p.is_visible().unwrap_or(false));
    if pill_visible {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if let Ok(p) = window(&handle, PILL) { let _ = p.hide(); }
            windowing::flush_composition();
        });
        std::thread::sleep(std::time::Duration::from_millis(70));
    }

    let temp_png = std::env::temp_dir().join("xinscreen-snip-bg.png");
    let shot = desktop.worker.request(
        app,
        WorkerCommand::CaptureScreenshot {
            target: CaptureTarget::Monitor {
                index: mon.index,
                device_name: Some(mon.device_name),
            },
            output_path: temp_png.to_string_lossy().into_owned(),
            format: ScreenshotFormat::Png,
        },
    );
    let WorkerResult::Screenshot { width, height, .. } = (match shot {
        Ok(res) => res,
        Err(err) => {
            if pill_visible {
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if let Ok(p) = window(&handle, PILL) { let _ = p.show(); }
                });
            }
            return Err(err);
        }
    }) else {
        if pill_visible {
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || {
                if let Ok(p) = window(&handle, PILL) { let _ = p.show(); }
            });
        }
        bail!("抓取截图底图失败");
    };
    let png_bytes = std::fs::read(&temp_png).context("读取截图底图失败")?;
    let _ = std::fs::remove_file(&temp_png);
    let payload = SnipPayload {
        data_url: format!("data:image/png;base64,{}", encode_base64(&png_bytes)),
        width,
        height,
    };

    {
        let mut model = desktop.model.lock().unwrap();
        model.snip_monitor = mon.index;
        model.snip_restore_main = false;
        model.snip_restore_pill = pill_visible;
        model.snip_frame = Some(payload);
    }

    let handle = app.clone();
    app.run_on_main_thread(move || {
        if let Ok(snip) = window(&handle, SNIP) {
            let _ = snip.set_position(PhysicalPosition::new(mon.x, mon.y));
            let _ = snip.set_size(PhysicalSize::new(mon.width, mon.height));
            let _ = handle.emit_to(SNIP, "snip-ready", ());
            let _ = snip.show();
            let _ = snip.set_focus();
        }
    })?;
    Ok(())
}

#[tauri::command]
fn snip_frame(app: AppHandle, source: WebviewWindow) -> Result<Option<SnipPayload>, String> {
    check_window(&source, &[SNIP])?;
    Ok(app.state::<Desktop>().model.lock().unwrap().snip_frame.clone())
}

#[tauri::command]
async fn start_screenshot(app: AppHandle, source: WebviewWindow, monitor_index: Option<usize>) -> Result<(), String> {
    check_window(&source, &[MAIN, PILL])?;
    let app_err = app.clone();
    let res = tauri::async_runtime::spawn_blocking(move || begin_screenshot(&app, monitor_index))
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(err_string));
    if let Err(ref e) = res {
        notice(&app_err, e.clone());
    }
    res
}

struct SnipRestoreGuard {
    app: AppHandle,
    restore_main: bool,
    restore_pill: bool,
}

impl Drop for SnipRestoreGuard {
    fn drop(&mut self) {
        let handle = self.app.clone();
        let restore_main = self.restore_main;
        let restore_pill = self.restore_pill;
        let _ = self.app.run_on_main_thread(move || {
            if restore_main && let Ok(main) = window(&handle, MAIN) {
                let _ = main.show();
                let _ = main.set_focus();
            }
            if restore_pill && let Ok(pill) = window(&handle, PILL) {
                let _ = pill.show();
            }
        });
    }
}

#[tauri::command]
async fn finish_screenshot(app: AppHandle, source: WebviewWindow, rect: Option<SnipRect>) -> Result<(), String> {
    check_window(&source, &[SNIP])?;
    tauri::async_runtime::spawn_blocking(move || -> Result<()> {
        let _ = app.emit_to(SNIP, "snip-clear", ());
        if let Ok(snip) = window(&app, SNIP) {
            let _ = snip.hide();
        }
        windowing::flush_composition();
        let desktop = app.state::<Desktop>();
        let (mon_idx, restore_main, restore_pill, settings) = {
            let mut model = desktop.model.lock().unwrap();
            model.snip_frame = None;
            (model.snip_monitor, model.snip_restore_main, model.snip_restore_pill, model.view.settings.clone())
        };
        let _restore = SnipRestoreGuard {
            app: app.clone(),
            restore_main,
            restore_pill,
        };
        let saved = if let Some(r) = rect.filter(|r| r.width >= 2 && r.height >= 2) {
            let output = PathBuf::from(&settings.output_dir);
            std::fs::create_dir_all(&output).map_err(|e| anyhow!("创建保存目录失败：{e}"))?;
            let ext = match settings.screenshot_format {
                ScreenshotFormat::Png => "png",
                ScreenshotFormat::Jpg => "jpg",
                ScreenshotFormat::Webp => "webp",
            };
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let shot_path = output.join(format!("XinScreen-Shot-{stamp}.{ext}"));
            let res = desktop.worker.request(
                &app,
                WorkerCommand::CaptureScreenshot {
                    target: CaptureTarget::Region {
                        monitor_index: mon_idx,
                        x: r.x,
                        y: r.y,
                        width: r.width,
                        height: r.height,
                    },
                    output_path: shot_path.to_string_lossy().into_owned(),
                    format: settings.screenshot_format,
                },
            )?;
            Some(res)
        } else {
            None
        };
        if let Some(WorkerResult::Screenshot { output_path, width, height }) = saved {
            let _ = app.emit_to(MAIN, "screenshot-saved", serde_json::json!({
                "output_path": output_path,
                "width": width,
                "height": height,
            }));
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(err_string)
}

fn decode_base64(input: &str) -> Result<Vec<u8>> {
    let clean = input.split_once(",").map(|(_, b)| b).unwrap_or(input);
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for &b in clean.as_bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => bail!("无效的截图编码数据"),
        };
        buf = (buf << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Ok(out)
}

#[tauri::command]
async fn save_screenshot_data(
    app: AppHandle,
    source: WebviewWindow,
    data_url: String,
    width: u32,
    height: u32,
) -> Result<(), String> {
    check_window(&source, &[SNIP])?;
    tauri::async_runtime::spawn_blocking(move || -> Result<()> {
        let _ = app.emit_to(SNIP, "snip-clear", ());
        if let Ok(snip) = window(&app, SNIP) {
            let _ = snip.hide();
        }
        windowing::flush_composition();
        let desktop = app.state::<Desktop>();
        let (restore_main, restore_pill, settings) = {
            let mut model = desktop.model.lock().unwrap();
            model.snip_frame = None;
            (model.snip_restore_main, model.snip_restore_pill, model.view.settings.clone())
        };
        let _restore = SnipRestoreGuard {
            app: app.clone(),
            restore_main,
            restore_pill,
        };
        let bytes = decode_base64(&data_url)?;
        let output = PathBuf::from(&settings.output_dir);
        std::fs::create_dir_all(&output).map_err(|e| anyhow!("创建保存目录失败：{e}"))?;
        let ext = match settings.screenshot_format {
            ScreenshotFormat::Png => "png",
            ScreenshotFormat::Jpg => "jpg",
            ScreenshotFormat::Webp => "webp",
        };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let shot_path = output.join(format!("XinScreen-Shot-{stamp}.{ext}"));
        std::fs::write(&shot_path, bytes)?;
        let out_str = shot_path.to_string_lossy().into_owned();
        let _ = app.emit_to(MAIN, "screenshot-saved", serde_json::json!({
            "output_path": out_str,
            "width": width,
            "height": height,
        }));
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(err_string)
}

fn apply_shortcuts(app: &AppHandle, specs: &[String; 4]) -> ([bool; 4], Vec<String>) {
    let _ = app.global_shortcut().unregister_all();
    let mut flags = [false; 4];
    let mut failed = Vec::new();
    for (idx, raw) in specs.iter().enumerate() {
        let parsed = Shortcut::from_str(raw.trim());
        let ok = parsed.is_ok_and(|sc| app.global_shortcut().register(sc).is_ok());
        flags[idx] = ok;
        if !ok {
            failed.push(raw.clone());
        }
    }
    (flags, failed)
}

fn shortcut_action(app: &AppHandle, shortcut: &Shortcut) -> Option<usize> {
    let specs = app.state::<Desktop>().state().settings.shortcuts;
    specs.iter().position(|raw| Shortcut::from_str(raw.trim()).is_ok_and(|sc| &sc == shortcut))
}

fn main() {
    let app = tauri::Builder::default()
        .manage(Desktop::default())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().with_handler(|app, shortcut, event| {
            if event.state() != ShortcutState::Pressed { return; }
            let Some(idx) = shortcut_action(app, shortcut) else { return; };
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let res = match idx {
                    0 => control(&app, Action::ToggleRecording, None),
                    1 => control(&app, Action::TogglePause, None),
                    2 => control(&app, Action::TogglePill, None),
                    3 => begin_screenshot(&app, None),
                    _ => Ok(()),
                };
                if let Err(error) = res { notice(&app, err_string(error)); }
            });
        }).build())
        .invoke_handler(tauri::generate_handler![
            desktop_state, set_draft, window_display, save_settings, worker_query, open_recording,
            open_output_dir, show_main, recording_action, start_screenshot, finish_screenshot,
            save_screenshot_data, snip_frame
        ])
        .setup(|app| {
            let handle = app.handle();
            let settings = settings::load(handle)?;
            windowing::apply_appearance(handle, settings.white_background, settings.reduce_motion);
            if let Ok(pill) = window(handle, PILL) {
                if settings.allow_capture_pill { windowing::include(&pill); }
                else { let _ = windowing::exclude(&pill); }
            }
            let desktop = app.state::<Desktop>();
            {
                let mut model = desktop.model.lock().unwrap();
                let (flags, unavailable) = apply_shortcuts(handle, &settings.shortcuts);
                model.view.settings = settings;
                model.view.shortcuts = flags;
                if !unavailable.is_empty() { model.view.notice = Some(format!("快捷键注册失败 · {}", unavailable.join(" / "))); }
            }
            publish(handle);
            let show_item = MenuItemBuilder::with_id("show", "打开主界面").build(handle)?;
            let rec_item = MenuItemBuilder::with_id("record", "开始 / 停止录制").build(handle)?;
            let snip_item = MenuItemBuilder::with_id("snip", "框选截图").build(handle)?;
            let quit_item = MenuItemBuilder::with_id("quit", "退出 XinScreen").build(handle)?;
            let menu = MenuBuilder::new(handle)
                .items(&[&show_item, &rec_item, &snip_item, &quit_item])
                .build()?;
            let mut tray = TrayIconBuilder::with_id("main-tray")
                .tooltip("XinScreen")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "show" => { let _ = show_main(app.clone()); }
                    "record" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            if let Err(e) = control(&app, Action::ToggleRecording, None) { notice(&app, err_string(e)); }
                        });
                    }
                    "snip" => {
                        let app = app.clone();
                        tauri::async_runtime::spawn_blocking(move || {
                            if let Err(e) = begin_screenshot(&app, None) { notice(&app, err_string(e)); }
                        });
                    }
                    "quit" => {
                        let desktop = app.state::<Desktop>();
                        let mut model = desktop.model.lock().unwrap();
                        if model.view.active() {
                            model.close_after_stop = true;
                            drop(model);
                            let app = app.clone();
                            tauri::async_runtime::spawn_blocking(move || {
                                if let Err(e) = control(&app, Action::ToggleRecording, None) { notice(&app, err_string(e)); }
                            });
                        } else {
                            app.exit(0);
                        }
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let _ = show_main(tray.app_handle().clone());
                    }
                });
            if let Some(icon) = handle.default_window_icon().cloned() {
                tray = tray.icon(icon);
            }
            tray.build(handle)?;
            let handle = handle.clone();
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(error) = handle.state::<Desktop>().worker.ensure(&handle) {
                    notice(&handle, err_string(error));
                }
            });
            Ok(())
        })
        .on_window_event(|w, event| {
            if w.label() == MAIN && let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("XinScreen desktop init");
    app.run(|app, event| {
        if matches!(event, RunEvent::Exit) { app.state::<Desktop>().worker.shutdown(); }
    });
}