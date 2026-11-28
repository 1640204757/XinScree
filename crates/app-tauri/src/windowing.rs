use anyhow::{Context, Result, bail};
use tauri::{AppHandle, Manager, PhysicalPosition, WebviewWindow};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DwmFlush,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowDisplayAffinity, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

pub const MAIN: &str = "main";
pub const PILL: &str = "floating-pill";
pub const SNIP: &str = "screenshot-overlay";

pub fn window(app: &AppHandle, name: &str) -> Result<WebviewWindow> {
    app.get_webview_window(name).with_context(|| format!("窗口 {name} 不存在"))
}

pub fn exclude(window: &WebviewWindow) -> bool {
    let Ok(handle) = window.hwnd() else { return false; };
    let hwnd = HWND(handle.0);
    let mut actual = 0;
    unsafe {
        SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE).is_ok()
            && GetWindowDisplayAffinity(hwnd, &mut actual).is_ok()
            && actual == WDA_EXCLUDEFROMCAPTURE.0
    }
}

pub fn include(window: &WebviewWindow) {
    if let Ok(handle) = window.hwnd() {
        let hwnd = HWND(handle.0);
        unsafe { let _ = SetWindowDisplayAffinity(hwnd, WDA_NONE); }
    }
}

pub fn flush_composition() {
    unsafe { let _ = DwmFlush(); }
}

pub fn position_pill(app: &AppHandle) -> Result<()> {
    let main = window(app, MAIN)?;
    let pill = window(app, PILL)?;
    if let Some(monitor) = main.current_monitor()?.or(main.primary_monitor()?) {
        let area = monitor.work_area();
        let size = pill.outer_size()?;
        pill.set_position(PhysicalPosition::new(
            area.position.x + (area.size.width.saturating_sub(size.width) / 2) as i32,
            area.position.y + (24.0 * monitor.scale_factor()) as i32,
        ))?;
    }
    Ok(())
}

pub fn monitor_device_name(hwnd: isize) -> Result<String> {
    let hwnd = HWND(hwnd as *mut _);
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if unsafe { !GetMonitorInfoW(monitor, &mut info.monitorInfo).as_bool() } {
        bail!("无法定位窗口所在的显示器");
    }
    let end = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
    Ok(String::from_utf16_lossy(&info.szDevice[..end]))
}

pub fn apply_appearance(app: &AppHandle, white: bool, minimal: bool) {
    use tauri::utils::{
        WindowEffect,
        config::{Color, WindowEffectsConfig},
    };
    for (name, pref) in [(MAIN, DWMWCP_ROUND), (PILL, DWMWCP_DONOTROUND)] {
        if let Ok(win) = window(app, name)
            && let Ok(handle) = win.hwnd()
        {
            unsafe {
                let _ = DwmSetWindowAttribute(
                    HWND(handle.0),
                    DWMWA_WINDOW_CORNER_PREFERENCE,
                    (&raw const pref).cast(),
                    std::mem::size_of_val(&pref) as u32,
                );
            }
        }
    }
    if let Ok(main) = window(app, MAIN) {
        let effects = WindowEffectsConfig {
            effects: if white || minimal { Vec::new() } else { vec![WindowEffect::Mica] },
            color: Some(Color(255, 255, 255, 210)),
            ..Default::default()
        };
        let _ = main.set_effects(effects);
    }
}