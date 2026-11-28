use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use crossbeam_channel::Sender;
use recording_protocol::{
    CaptureTarget, MonitorInfo, RecorderErrorCode, RecorderErrorInfo, ResolutionMode, WindowInfo,
    even_floor,
};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HWND, LPARAM, LUID, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION,
    D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM,
    DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice,
    IDXGIFactory1, IDXGIOutput6,
};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, DISPLAY_DEVICEW, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplayMonitors,
    EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowRect, GetWindowTextLengthW, GetWindowTextW, IsIconic, IsWindow,
    IsWindowVisible,
};
use windows::core::{BOOL, HSTRING, IInspectable, Interface, PCWSTR};

use crate::clock::SessionClock;

pub struct CapturedGpuFrame {
    pub nv12_texture: ID3D11Texture2D,
    pub pts_100ns: i64,
    pub duration_100ns: i64,
}

unsafe impl Send for CapturedGpuFrame {}

#[derive(Debug, Default, Clone, Copy)]
pub struct CaptureCounters {
    pub source_frames: u64,
    pub duplicated_frames: u64,
    pub dropped_frames: u64,
}

#[derive(Debug, Clone)]
pub struct ResolvedCapturePlan {
    pub monitor: MonitorInfo,
    pub item_hwnd: Option<isize>,
    pub item_hmonitor: Option<isize>,
    pub crop_rect: Option<[u32; 4]>,
    pub output_width: u32,
    pub output_height: u32,
}

pub fn init_per_monitor_dpi() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn utf16_slice_to_string(slice: &[u16]) -> String {
    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..len])
}

fn is_virtual_adapter_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("virtual")
        || lower.contains("todesk")
        || lower.contains("gameviewer")
        || lower.contains("microsoft basic render")
        || lower.contains("parsec")
}

struct EnumMonitorRow {
    hmonitor: HMONITOR,
    device_name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    is_primary: bool,
    dpi_scale: f32,
}

unsafe extern "system" fn monitor_enum_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let rows = unsafe { &mut *(lparam.0 as *mut Vec<EnumMonitorRow>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(hmonitor, &mut info as *mut _ as *mut _) }.as_bool() {
        let r = info.monitorInfo.rcMonitor;
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let _ = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        rows.push(EnumMonitorRow {
            hmonitor,
            device_name: utf16_slice_to_string(&info.szDevice),
            x: r.left,
            y: r.top,
            width: (r.right - r.left).max(0) as u32,
            height: (r.bottom - r.top).max(0) as u32,
            is_primary: (info.monitorInfo.dwFlags & 1) != 0,
            dpi_scale: (dpi_x as f32) / 96.0,
        });
    }
    BOOL(1)
}

pub fn enumerate_monitors() -> Result<Vec<MonitorInfo>> {
    init_per_monitor_dpi();
    let mut rows = Vec::<EnumMonitorRow>::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(monitor_enum_proc),
            LPARAM(&mut rows as *mut _ as isize),
        );
    }

    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };

    #[derive(Clone)]
    struct DxgiOutputMatch {
        device_name: String,
        adapter_name: String,
        luid: LUID,
        is_virtual: bool,
        is_hdr: bool,
    }

    let mut dxgi_matches = Vec::<DxgiOutputMatch>::new();
    let mut adapter_idx = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(adapter_idx) } {
        adapter_idx += 1;
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let adapter_name = utf16_slice_to_string(&desc.Description);
        let is_virtual = is_virtual_adapter_name(&adapter_name);

        let mut output_idx = 0u32;
        while let Ok(output) = unsafe { adapter.EnumOutputs(output_idx) } {
            output_idx += 1;
            if let Ok(output6) = output.cast::<IDXGIOutput6>() {
                if let Ok(odesc) = unsafe { output6.GetDesc1() } {
                    dxgi_matches.push(DxgiOutputMatch {
                        device_name: utf16_slice_to_string(&odesc.DeviceName),
                        adapter_name: adapter_name.clone(),
                        luid: desc.AdapterLuid,
                        is_virtual,
                        is_hdr: odesc.ColorSpace == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
                    });
                }
            } else if let Ok(odesc) = unsafe { output.GetDesc() } {
                dxgi_matches.push(DxgiOutputMatch {
                    device_name: utf16_slice_to_string(&odesc.DeviceName),
                    adapter_name: adapter_name.clone(),
                    luid: desc.AdapterLuid,
                    is_virtual,
                    is_hdr: false,
                });
            }
        }
    }

    // Fallback primary physical adapter if an attached monitor isn't matched directly.
    let fallback_physical = dxgi_matches
        .iter()
        .find(|m| !m.is_virtual)
        .cloned()
        .or_else(|| dxgi_matches.first().cloned());

    let mut result = Vec::with_capacity(rows.len());
    for (index, row) in rows.into_iter().enumerate() {
        let mut devmode = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let wide_name = HSTRING::from(&row.device_name);
        let refresh_hz = unsafe {
            if EnumDisplaySettingsW(
                PCWSTR(wide_name.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut devmode,
            )
            .as_bool()
                && devmode.dmDisplayFrequency > 1
            {
                devmode.dmDisplayFrequency
            } else {
                60
            }
        };

        let mut dd = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let friendly_name = unsafe {
            if EnumDisplayDevicesW(PCWSTR(wide_name.as_ptr()), 0, &mut dd, 0).as_bool() {
                let s = utf16_slice_to_string(&dd.DeviceString);
                if s.is_empty() {
                    row.device_name.clone()
                } else {
                    s
                }
            } else {
                row.device_name.clone()
            }
        };

        let matched = dxgi_matches
            .iter()
            .find(|m| m.device_name.eq_ignore_ascii_case(&row.device_name) && !m.is_virtual)
            .or_else(|| {
                dxgi_matches
                    .iter()
                    .find(|m| m.device_name.eq_ignore_ascii_case(&row.device_name))
            })
            .or(fallback_physical.as_ref());

        let (adapter_name, luid_low, luid_high, is_virtual, is_hdr) = if let Some(m) = matched {
            (
                m.adapter_name.clone(),
                m.luid.LowPart,
                m.luid.HighPart,
                m.is_virtual,
                m.is_hdr,
            )
        } else {
            ("Unknown Adapter".to_string(), 0, 0, false, false)
        };

        result.push(MonitorInfo {
            index,
            device_name: row.device_name,
            friendly_name,
            adapter_name,
            adapter_luid_low: luid_low,
            adapter_luid_high: luid_high,
            is_virtual_adapter: is_virtual,
            x: row.x,
            y: row.y,
            width: row.width,
            height: row.height,
            refresh_hz,
            dpi_scale: row.dpi_scale,
            is_primary: row.is_primary,
            is_hdr,
        });
    }

    Ok(result)
}

unsafe extern "system" fn window_enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let windows = unsafe { &mut *(lparam.0 as *mut Vec<WindowInfo>) };
    if unsafe { !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() } {
        return BOOL(1);
    }
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return BOOL(1);
    }
    let mut buf = vec![0u16; (len as usize) + 1];
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied <= 0 {
        return BOOL(1);
    }
    let title = String::from_utf16_lossy(&buf[..copied as usize]);
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        let w = (rect.right - rect.left).max(0) as u32;
        let h = (rect.bottom - rect.top).max(0) as u32;
        if w >= 64 && h >= 64 {
            windows.push(WindowInfo {
                hwnd: hwnd.0 as isize,
                title,
                width: w,
                height: h,
            });
        }
    }
    BOOL(1)
}

pub fn enumerate_windows() -> Vec<WindowInfo> {
    init_per_monitor_dpi();
    let mut list = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(window_enum_proc), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

fn find_hmonitor_for_device(device_name: &str) -> Result<HMONITOR> {
    let mut rows = Vec::<EnumMonitorRow>::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(monitor_enum_proc),
            LPARAM(&mut rows as *mut _ as isize),
        );
    }
    rows.into_iter()
        .find(|r| r.device_name.eq_ignore_ascii_case(device_name))
        .map(|r| r.hmonitor)
        .ok_or_else(|| anyhow!("HMONITOR not found for {device_name}"))
}

pub fn resolve_capture_plan(
    target: &CaptureTarget,
    resolution: ResolutionMode,
) -> Result<ResolvedCapturePlan, RecorderErrorInfo> {
    let monitors = enumerate_monitors().map_err(|e| RecorderErrorInfo {
        code: RecorderErrorCode::InternalError,
        message: format!("Failed to enumerate monitors: {e}"),
    })?;

    match target {
        CaptureTarget::Monitor { index, device_name } => {
            let monitor = if let Some(name) = device_name {
                monitors
                    .iter()
                    .find(|m| m.device_name.eq_ignore_ascii_case(name))
                    .cloned()
            } else {
                monitors.get(*index).cloned()
            }
            .ok_or_else(|| RecorderErrorInfo {
                code: RecorderErrorCode::TargetNotFound,
                message: format!("Monitor target {index} not found"),
            })?;

            if monitor.is_hdr {
                return Err(RecorderErrorInfo {
                    code: RecorderErrorCode::HdrUnsupported,
                    message: format!(
                        "Monitor {} ({}) has HDR enabled. Disable HDR in Windows Display Settings for M0.",
                        monitor.index, monitor.friendly_name
                    ),
                });
            }

            let hmon =
                find_hmonitor_for_device(&monitor.device_name).map_err(|e| RecorderErrorInfo {
                    code: RecorderErrorCode::TargetNotFound,
                    message: e.to_string(),
                })?;

            let (out_w, out_h) = compute_output_dims(monitor.width, monitor.height, resolution);
            Ok(ResolvedCapturePlan {
                monitor,
                item_hwnd: None,
                item_hmonitor: Some(hmon.0 as isize),
                crop_rect: None,
                output_width: out_w,
                output_height: out_h,
            })
        }
        CaptureTarget::Region {
            monitor_index,
            x,
            y,
            width,
            height,
        } => {
            let monitor =
                monitors
                    .get(*monitor_index)
                    .cloned()
                    .ok_or_else(|| RecorderErrorInfo {
                        code: RecorderErrorCode::TargetNotFound,
                        message: format!("Monitor {monitor_index} not found for region capture"),
                    })?;
            if monitor.is_hdr {
                return Err(RecorderErrorInfo {
                    code: RecorderErrorCode::HdrUnsupported,
                    message: "HDR display is not supported in M0.".to_string(),
                });
            }
            if *x + *width > monitor.width
                || *y + *height > monitor.height
                || *width < 16
                || *height < 16
            {
                return Err(RecorderErrorInfo {
                    code: RecorderErrorCode::InvalidConfig,
                    message: "Region must fit inside a single monitor and be at least 16x16."
                        .to_string(),
                });
            }
            let hmon =
                find_hmonitor_for_device(&monitor.device_name).map_err(|e| RecorderErrorInfo {
                    code: RecorderErrorCode::TargetNotFound,
                    message: e.to_string(),
                })?;
            let crop_w = even_floor(*width);
            let crop_h = even_floor(*height);
            let (out_w, out_h) = compute_output_dims(crop_w, crop_h, resolution);
            Ok(ResolvedCapturePlan {
                monitor,
                item_hwnd: None,
                item_hmonitor: Some(hmon.0 as isize),
                crop_rect: Some([*x, *y, crop_w, crop_h]),
                output_width: out_w,
                output_height: out_h,
            })
        }
        CaptureTarget::Window { hwnd } => {
            let raw_hwnd = HWND(*hwnd as *mut _);
            if unsafe { !IsWindow(Some(raw_hwnd)).as_bool() } {
                return Err(RecorderErrorInfo {
                    code: RecorderErrorCode::TargetNotFound,
                    message: format!("Window HWND {hwnd} is no longer valid"),
                });
            }
            let mut rect = RECT::default();
            unsafe { GetWindowRect(raw_hwnd, &mut rect) }.map_err(|e| RecorderErrorInfo {
                code: RecorderErrorCode::TargetNotFound,
                message: format!("GetWindowRect failed: {e}"),
            })?;
            let w = even_floor((rect.right - rect.left).max(2) as u32);
            let h = even_floor((rect.bottom - rect.top).max(2) as u32);
            let monitor = monitors
                .iter()
                .find(|m| !m.is_virtual_adapter)
                .or_else(|| monitors.first())
                .cloned()
                .ok_or_else(|| RecorderErrorInfo {
                    code: RecorderErrorCode::TargetNotFound,
                    message: "No display monitor available".to_string(),
                })?;
            let (out_w, out_h) = compute_output_dims(w, h, resolution);
            Ok(ResolvedCapturePlan {
                monitor,
                item_hwnd: Some(*hwnd),
                item_hmonitor: None,
                crop_rect: None,
                output_width: out_w,
                output_height: out_h,
            })
        }
    }
}

fn compute_output_dims(src_w: u32, src_h: u32, resolution: ResolutionMode) -> (u32, u32) {
    match resolution {
        ResolutionMode::Native => (even_floor(src_w), even_floor(src_h)),
        ResolutionMode::Scale { width, height } => (even_floor(width), even_floor(height)),
    }
}

pub fn create_d3d11_device_for_luid(
    luid_low: u32,
    luid_high: i32,
) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
    let mut selected_adapter: Option<IDXGIAdapter1> = None;
    let mut idx = 0u32;
    while let Ok(adapter) = unsafe { factory.EnumAdapters1(idx) } {
        idx += 1;
        if let Ok(desc) = unsafe { adapter.GetDesc1() } {
            if desc.AdapterLuid.LowPart == luid_low && desc.AdapterLuid.HighPart == luid_high {
                selected_adapter = Some(adapter);
                break;
            }
        }
    }

    let adapter_base: Option<IDXGIAdapter> = selected_adapter.and_then(|a| a.cast().ok());
    if adapter_base.is_none() {
        bail!("Physical DXGI adapter matching monitor LUID not found");
    }

    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    let feature_levels = [D3D_FEATURE_LEVEL_11_0];
    unsafe {
        D3D11CreateDevice(
            adapter_base.as_ref(),
            D3D_DRIVER_TYPE_UNKNOWN,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }

    let device = device.ok_or_else(|| anyhow!("D3D11CreateDevice returned null device"))?;
    let context = context.ok_or_else(|| anyhow!("D3D11CreateDevice returned null context"))?;

    // Crucial: WGC, VideoProcessor, and Async MF MFT share this D3D11 device across threads.
    let multithread: ID3D11Multithread = device.cast()?;
    unsafe {
        let _ = multithread.SetMultithreadProtected(true);
    }

    Ok((device, context))
}

struct GpuVideoProcessor {
    device: ID3D11Device,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input_w: u32,
    input_h: u32,
    output_w: u32,
    output_h: u32,
    crop_rect: Option<[u32; 4]>,
    pool: Vec<ID3D11Texture2D>,
    pool_idx: usize,
}

impl GpuVideoProcessor {
    fn new(
        device: ID3D11Device,
        input_w: u32,
        input_h: u32,
        output_w: u32,
        output_h: u32,
        fps: u32,
        crop_rect: Option<[u32; 4]>,
        output_format: DXGI_FORMAT,
    ) -> Result<Self> {
        let video_device: ID3D11VideoDevice = device.cast().context("cast ID3D11VideoDevice")?;
        let immediate_ctx = unsafe {
            device
                .GetImmediateContext()
                .context("GetImmediateContext")?
        };
        let video_context: ID3D11VideoContext =
            immediate_ctx.cast().context("cast ID3D11VideoContext")?;

        let rate = DXGI_RATIONAL {
            Numerator: fps.max(1),
            Denominator: 1,
        };
        let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input_w,
            InputHeight: input_h,
            OutputFrameRate: rate,
            OutputWidth: output_w,
            OutputHeight: output_h,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let enumerator = unsafe {
            video_device
                .CreateVideoProcessorEnumerator(&content_desc)
                .with_context(|| format!("CreateVideoProcessorEnumerator({input_w}x{input_h}->{output_w}x{output_h}@{fps})"))?
        };
        let processor = unsafe {
            video_device
                .CreateVideoProcessor(&enumerator, 0)
                .context("CreateVideoProcessor")?
        };

        unsafe {
            // Input sRGB full-range: Nominal_Range = 2 (0-255) at bits 4..5
            let in_cs_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 2 << 4 };
            video_context.VideoProcessorSetStreamColorSpace(&processor, 0, &in_cs_full);

            // Output NV12 BT.709 limited range (16-235): YCbCr_Matrix = 1 (bit 2), Nominal_Range = 1 (bit 4)
            let out_cs = D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                _bitfield: if output_format == DXGI_FORMAT_NV12 {
                    (1 << 2) | (1 << 4)
                } else {
                    2 << 4
                },
            };
            video_context.VideoProcessorSetOutputColorSpace(&processor, &out_cs);
        }

        // Pre-allocate ring of owned NV12 GPU textures so encoder can hold surfaces asynchronously.
        let pool_size = if output_format == DXGI_FORMAT_NV12 {
            8
        } else {
            1
        };
        let mut pool = Vec::with_capacity(pool_size);
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: output_w,
            Height: output_h,
            MipLevels: 1,
            ArraySize: 1,
            Format: output_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        for _ in 0..pool_size {
            let mut tex: Option<ID3D11Texture2D> = None;
            unsafe {
                device
                    .CreateTexture2D(&tex_desc, None, Some(&mut tex))
                    .with_context(|| format!("CreateTexture2D(NV12 {output_w}x{output_h})"))?;
            }
            pool.push(tex.ok_or_else(|| anyhow!("CreateTexture2D(NV12) returned null"))?);
        }

        Ok(Self {
            device,
            video_device,
            video_context,
            enumerator,
            processor,
            input_w,
            input_h,
            output_w,
            output_h,
            crop_rect,
            pool,
            pool_idx: 0,
        })
    }

    fn convert(&mut self, bgra_tex: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            bgra_tex.GetDesc(&mut src_desc);
        }

        let output_texture = self.pool[self.pool_idx].clone();
        self.pool_idx = (self.pool_idx + 1) % self.pool.len();

        let in_view_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
        unsafe {
            self.video_device
                .CreateVideoProcessorInputView(
                    bgra_tex,
                    &self.enumerator,
                    &in_view_desc,
                    Some(&mut in_view),
                )
                .with_context(|| {
                    format!(
                        "CreateVideoProcessorInputView({}x{}, bind={:#x})",
                        src_desc.Width, src_desc.Height, src_desc.BindFlags
                    )
                })?;
        }
        let in_view = in_view.ok_or_else(|| anyhow!("CreateVideoProcessorInputView failed"))?;

        let out_view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut out_view: Option<ID3D11VideoProcessorOutputView> = None;
        unsafe {
            self.video_device
                .CreateVideoProcessorOutputView(
                    &output_texture,
                    &self.enumerator,
                    &out_view_desc,
                    Some(&mut out_view),
                )
                .context("CreateVideoProcessorOutputView")?;
        }
        let out_view = out_view.ok_or_else(|| anyhow!("CreateVideoProcessorOutputView failed"))?;

        let src_rect = if let Some([cx, cy, cw, ch]) = self.crop_rect {
            RECT {
                left: cx as i32,
                top: cy as i32,
                right: (cx + cw).min(src_desc.Width) as i32,
                bottom: (cy + ch).min(src_desc.Height) as i32,
            }
        } else {
            RECT {
                left: 0,
                top: 0,
                right: src_desc.Width.min(self.input_w) as i32,
                bottom: src_desc.Height.min(self.input_h) as i32,
            }
        };
        let dst_rect = RECT {
            left: 0,
            top: 0,
            right: self.output_w as i32,
            bottom: self.output_h as i32,
        };

        let streams = [D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: BOOL(1),
            pInputSurface: std::mem::ManuallyDrop::new(Some(in_view.clone())),
            ..Default::default()
        }];

        unsafe {
            self.video_context.VideoProcessorSetStreamSourceRect(
                &self.processor,
                0,
                true,
                Some(&src_rect),
            );
            self.video_context.VideoProcessorSetStreamDestRect(
                &self.processor,
                0,
                true,
                Some(&dst_rect),
            );
            self.video_context.VideoProcessorSetOutputTargetRect(
                &self.processor,
                true,
                Some(&dst_rect),
            );
            self.video_context
                .VideoProcessorBlt(&self.processor, &out_view, 0, &streams)
                .context("VideoProcessorBlt")?;
        }
        // Explicitly drop the ManuallyDrop input surface wrapper now that Blt completed.
        let [s] = streams;
        let _ = std::mem::ManuallyDrop::into_inner(s.pInputSurface);

        // Return a fresh copy or ring buffer texture; caller passes to encoder immediately.
        let _ = &self.device;
        Ok(output_texture)
    }
}

fn create_capture_item(plan: &ResolvedCapturePlan) -> Result<GraphicsCaptureItem> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    if let Some(hmon) = plan.item_hmonitor {
        Ok(unsafe { interop.CreateForMonitor(HMONITOR(hmon as *mut _))? })
    } else if let Some(hwnd) = plan.item_hwnd {
        Ok(unsafe { interop.CreateForWindow(HWND(hwnd as *mut _))? })
    } else {
        bail!("Capture plan has neither HMONITOR nor HWND");
    }
}

fn create_winrt_device(device: &ID3D11Device) -> Result<IDirect3DDevice> {
    let dxgi_device: IDXGIDevice = device.cast().context("cast IDXGIDevice")?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device) }?;
    Ok(inspectable.cast()?)
}

pub fn run_wgc_capture_loop(
    plan: ResolvedCapturePlan,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    fps: u32,
    clock: SessionClock,
    stop_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
    frame_tx: Sender<CapturedGpuFrame>,
    counters: Arc<Mutex<CaptureCounters>>,
) -> Result<()> {
    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }
    let direct3d_device = create_winrt_device(&device)?;

    let item = create_capture_item(&plan).context("create_capture_item")?;
    let initial_size = item.Size().context("item.Size()")?;
    let mut pool_size = initial_size;

    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &direct3d_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        2,
        pool_size,
    )
    .context("Direct3D11CaptureFramePool::CreateFreeThreaded")?;

    let latest_tex: Arc<Mutex<Option<(ID3D11Texture2D, SizeInt32)>>> = Arc::new(Mutex::new(None));
    let latest_tex_cb = latest_tex.clone();
    let counters_cb = counters.clone();

    let owned_copy_tex: Arc<Mutex<Option<(ID3D11Texture2D, u32, u32)>>> =
        Arc::new(Mutex::new(None));
    let owned_copy_cb = owned_copy_tex.clone();
    let device_cb = device.clone();
    let ctx_cb = context.clone();

    let token = frame_pool.FrameArrived(&TypedEventHandler::<
        Direct3D11CaptureFramePool,
        IInspectable,
    >::new(move |sender, _| {
        let Some(pool) = sender.as_ref() else {
            return Ok(());
        };
        while let Ok(frame) = pool.TryGetNextFrame() {
            let Ok(surface) = frame.Surface() else {
                continue;
            };
            let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>() else {
                continue;
            };
            let Ok(src_tex) = (unsafe { access.GetInterface::<ID3D11Texture2D>() }) else {
                continue;
            };
            let content_size = frame.ContentSize().unwrap_or(pool_size);

            let mut src_desc = D3D11_TEXTURE2D_DESC::default();
            unsafe { src_tex.GetDesc(&mut src_desc) };

            let mut guard = owned_copy_cb.lock().unwrap();
            let needs_alloc = match &*guard {
                Some((_, w, h)) => *w != src_desc.Width || *h != src_desc.Height,
                None => true,
            };
            if needs_alloc {
                let copy_desc = D3D11_TEXTURE2D_DESC {
                    Width: src_desc.Width,
                    Height: src_desc.Height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut dst: Option<ID3D11Texture2D> = None;
                if unsafe { device_cb.CreateTexture2D(&copy_desc, None, Some(&mut dst)) }.is_ok() {
                    if let Some(d) = dst {
                        *guard = Some((d, src_desc.Width, src_desc.Height));
                    }
                }
            }

            if let Some((ref dst_tex, _, _)) = *guard {
                let copy_box = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: (content_size.Width.max(1) as u32).min(src_desc.Width),
                    bottom: (content_size.Height.max(1) as u32).min(src_desc.Height),
                    back: 1,
                };
                unsafe {
                    ctx_cb.CopySubresourceRegion(dst_tex, 0, 0, 0, 0, &src_tex, 0, Some(&copy_box));
                }
                *latest_tex_cb.lock().unwrap() = Some((dst_tex.clone(), content_size));
                counters_cb.lock().unwrap().source_frames += 1;
            }
        }
        Ok(())
    }))?;

    let session = frame_pool
        .CreateCaptureSession(&item)
        .context("CreateCaptureSession")?;
    let _ = session.SetIsCursorCaptureEnabled(true);
    session.StartCapture().context("StartCapture")?;

    let mut processor = GpuVideoProcessor::new(
        device.clone(),
        initial_size.Width.max(2) as u32,
        initial_size.Height.max(2) as u32,
        plan.output_width,
        plan.output_height,
        fps,
        plan.crop_rect,
        DXGI_FORMAT_NV12,
    )
    .context("init GpuBgraToNv12Processor")?;

    let frame_duration_100ns = (10_000_000i64 / fps.max(1) as i64).max(1);
    let mut tick_idx: i64 = 0;
    let mut last_valid_bgra: Option<ID3D11Texture2D> = None;
    let mut last_seen_source_count = 0u64;

    while !stop_flag.load(Ordering::Acquire) {
        if pause_flag.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(4));
            continue;
        }
        let target_pts = tick_idx * frame_duration_100ns;
        let now = clock.active_100ns();
        if now < target_pts {
            let wait_us = ((target_pts - now) / 10) as u64;
            if wait_us > 1500 {
                std::thread::sleep(Duration::from_micros(wait_us - 1000));
            }
            while clock.active_100ns() < target_pts
                && !stop_flag.load(Ordering::Acquire)
                && !pause_flag.load(Ordering::Acquire)
            {
                std::thread::yield_now();
            }
        }
        if stop_flag.load(Ordering::Acquire) {
            break;
        }

        if pause_flag.load(Ordering::Acquire) {
            continue;
        }
        let current_source_count = counters.lock().unwrap().source_frames;
        let fresh = latest_tex.lock().unwrap().take();
        if let Some((tex, new_size)) = fresh {
            if new_size.Width != pool_size.Width || new_size.Height != pool_size.Height {
                pool_size = new_size;
                let _ = frame_pool.Recreate(
                    &direct3d_device,
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    2,
                    pool_size,
                );
                processor = GpuVideoProcessor::new(
                    device.clone(),
                    pool_size.Width.max(2) as u32,
                    pool_size.Height.max(2) as u32,
                    plan.output_width,
                    plan.output_height,
                    fps,
                    plan.crop_rect,
                    DXGI_FORMAT_NV12,
                )?;
            }
            last_valid_bgra = Some(tex);
        } else if last_valid_bgra.is_some() && current_source_count == last_seen_source_count {
            counters.lock().unwrap().duplicated_frames += 1;
        }
        last_seen_source_count = current_source_count;

        if let Some(ref bgra) = last_valid_bgra {
            let nv12 = processor.convert(bgra)?;
            let frame = CapturedGpuFrame {
                nv12_texture: nv12,
                pts_100ns: target_pts,
                duration_100ns: frame_duration_100ns,
            };
            if let Some(result) = clock.while_active(|| frame_tx.try_send(frame)) {
                match result {
                    Ok(()) => {}
                    Err(crossbeam_channel::TrySendError::Full(_)) => {
                        counters.lock().unwrap().dropped_frames += 1;
                    }
                    Err(crossbeam_channel::TrySendError::Disconnected(_)) => break,
                }
                tick_idx += 1;
            }
        } else {
            // Waiting for first WGC frame before starting CFR timeline ticks.
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    let _ = frame_pool.RemoveFrameArrived(token);
    let _ = session.Close();
    let _ = frame_pool.Close();
    Ok(())
}

pub struct Preview {
    pub data_url: String,
    pub width: u32,
    pub height: u32,
}

pub fn capture_preview(target: &CaptureTarget, max_width: u32) -> Result<Preview> {
    if max_width == 0 {
        return Err(RecorderErrorInfo {
            code: RecorderErrorCode::InvalidConfig,
            message: "Preview max_width must be positive".into(),
        }
        .into());
    }
    let (pixels, width, height) = grab_bgra_frame(target, Some(max_width))?;
    let bmp = make_bmp(width, height, &pixels);
    Ok(Preview {
        data_url: bmp_data_url(&bmp),
        width,
        height,
    })
}

pub fn capture_screenshot(
    target: &CaptureTarget,
    output_path: &std::path::Path,
    format: recording_protocol::ScreenshotFormat,
) -> Result<(u32, u32)> {
    let (mut pixels, width, height) = grab_bgra_frame(target, None)?;
    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let img = image::RgbaImage::from_raw(width, height, pixels)
        .context("Construct screenshot image buffer")?;
    let fmt = match format {
        recording_protocol::ScreenshotFormat::Png => image::ImageFormat::Png,
        recording_protocol::ScreenshotFormat::Jpg => image::ImageFormat::Jpeg,
        recording_protocol::ScreenshotFormat::Webp => image::ImageFormat::WebP,
    };
    if format == recording_protocol::ScreenshotFormat::Jpg {
        image::DynamicImage::ImageRgba8(img)
            .to_rgb8()
            .save_with_format(output_path, fmt)?;
    } else {
        img.save_with_format(output_path, fmt)?;
    }
    Ok((width, height))
}

fn grab_bgra_frame(target: &CaptureTarget, max_width: Option<u32>) -> Result<(Vec<u8>, u32, u32)> {
    let plan = resolve_capture_plan(target, ResolutionMode::Native)?;
    unsafe {
        RoInitialize(RO_INIT_MULTITHREADED)?;
    }
    struct WinRtGuard;
    impl Drop for WinRtGuard {
        fn drop(&mut self) {
            unsafe {
                windows::Win32::System::WinRT::RoUninitialize();
            }
        }
    }
    let _winrt = WinRtGuard;
    let (device, context) = create_d3d11_device_for_luid(
        plan.monitor.adapter_luid_low,
        plan.monitor.adapter_luid_high,
    )?;
    let winrt_device = create_winrt_device(&device)?;
    let item = create_capture_item(&plan).context("Create WGC preview capture item")?;
    let mut size = item.Size().context("Read WGC preview item size")?;
    if size.Width <= 0 || size.Height <= 0 {
        // 新建窗口的 DWM 尺寸可能还未就绪，先用已解析的窗口矩形建帧池。
        size = SizeInt32 {
            Width: plan.output_width as i32,
            Height: plan.output_height as i32,
        };
    }
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    )
    .context("Create WGC preview frame pool")?;
    let session = pool
        .CreateCaptureSession(&item)
        .context("Create WGC preview session")?;
    let (signal, ready) = crossbeam_channel::bounded(1);
    let token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
        let _ = signal.try_send(());
        Ok(())
    }))?;
    let result = (|| -> Result<(Vec<u8>, u32, u32)> {
        let _ = session.SetIsCursorCaptureEnabled(false);
        session
            .StartCapture()
            .context("Start WGC preview session")?;
        ready
            .recv_timeout(Duration::from_secs(2))
            .context("Timed out waiting for a WGC preview frame")?;
        let frame = pool.TryGetNextFrame().context("Get WGC preview frame")?;
        let result = read_bgra_frame(&device, &context, &frame, plan.crop_rect, max_width);
        let _ = frame.Close();
        result
    })();
    let _ = pool.RemoveFrameArrived(token);
    let _ = session.Close();
    let _ = pool.Close();
    result
}

fn read_bgra_frame(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
    crop: Option<[u32; 4]>,
    max_width: Option<u32>,
) -> Result<(Vec<u8>, u32, u32)> {
    let access = frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?;
    let source = unsafe { access.GetInterface::<ID3D11Texture2D>()? };
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        source.GetDesc(&mut desc);
    }
    let size = frame.ContentSize()?;
    let input_w = desc.Width.min(size.Width.max(0) as u32);
    let input_h = desc.Height.min(size.Height.max(0) as u32);
    let [x, y, w, h] = crop.unwrap_or([0, 0, input_w, input_h]);
    let w = w.min(input_w.saturating_sub(x));
    let h = h.min(input_h.saturating_sub(y));
    if w == 0 || h == 0 {
        bail!("Capture frame has no pixels inside the requested region");
    }
    let scale = max_width
        .map(|limit| (f64::from(limit) / f64::from(w)).min(1.0))
        .unwrap_or(1.0);
    let width = (f64::from(w) * scale).round().max(1.0) as u32;
    let height = (f64::from(h) * scale).round().max(1.0) as u32;
    if max_width.is_some() && width * height > 16_777_216 {
        return Err(RecorderErrorInfo {
            code: RecorderErrorCode::InvalidConfig,
            message: "Preview is too large; request a smaller max_width".into(),
        }
        .into());
    }

    let region = D3D11_BOX {
        left: x,
        top: y,
        front: 0,
        right: x + w,
        bottom: y + h,
        back: 1,
    };
    let mut staging_desc = desc;
    staging_desc.Width = width;
    staging_desc.Height = height;
    staging_desc.MipLevels = 1;
    staging_desc.ArraySize = 1;
    staging_desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    staging_desc.SampleDesc.Count = 1;
    staging_desc.SampleDesc.Quality = 0;
    staging_desc.Usage = D3D11_USAGE_STAGING;
    staging_desc.BindFlags = 0;
    staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    staging_desc.MiscFlags = 0;
    let mut staging = None;
    unsafe {
        device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
    }
    let staging = staging.context("Missing D3D11 staging texture")?;

    if width == w && height == h {
        unsafe {
            context.CopySubresourceRegion(&staging, 0, 0, 0, 0, &source, 0, Some(&region));
        }
    } else {
        desc.Width = w;
        desc.Height = h;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32;
        desc.CPUAccessFlags = 0;
        desc.MiscFlags = 0;
        let mut owned = None;
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut owned))?;
        }
        let owned = owned.context("Missing D3D11 preview input texture")?;
        unsafe {
            context.CopySubresourceRegion(&owned, 0, 0, 0, 0, &source, 0, Some(&region));
        }
        let mut processor = GpuVideoProcessor::new(
            device.clone(),
            w,
            h,
            width,
            height,
            30,
            None,
            DXGI_FORMAT_B8G8R8A8_UNORM,
        )?;
        let scaled = processor.convert(&owned)?;
        unsafe {
            context.CopyResource(&staging, &scaled);
        }
    }

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    let mut pixels = vec![0; (width * height * 4) as usize];
    unsafe {
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        for (row, out) in pixels.chunks_exact_mut((width * 4) as usize).enumerate() {
            let ptr = mapped
                .pData
                .cast::<u8>()
                .add(row * mapped.RowPitch as usize);
            out.copy_from_slice(std::slice::from_raw_parts(ptr, out.len()));
        }
        context.Unmap(&staging, 0);
    }
    Ok((pixels, width, height))
}

fn make_bmp(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut bmp = Vec::with_capacity(54 + pixels.len());
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(54 + pixels.len() as u32).to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&width.to_le_bytes());
    bmp.extend_from_slice(&(-(height as i32)).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.resize(54, 0);
    bmp.extend_from_slice(pixels);
    bmp
}

fn bmp_data_url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut url = String::with_capacity(22 + bytes.len().div_ceil(3) * 4);
    url.push_str("data:image/bmp;base64,");
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = *chunk.get(1).unwrap_or(&0);
        let c = *chunk.get(2).unwrap_or(&0);
        url.push(ALPHABET[(a >> 2) as usize] as char);
        url.push(ALPHABET[((a & 3) << 4 | b >> 4) as usize] as char);
        url.push(if chunk.len() > 1 {
            ALPHABET[((b & 15) << 2 | c >> 6) as usize] as char
        } else {
            '='
        });
        url.push(if chunk.len() > 2 {
            ALPHABET[(c & 63) as usize] as char
        } else {
            '='
        });
    }
    url
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn bmp_encodes_top_down_pixels_with_correct_padding() {
        let pixels = [1, 2, 3, 255, 4, 5, 6, 255];
        let bmp = make_bmp(1, 2, &pixels);
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(
            u32::from_le_bytes(bmp[2..6].try_into().unwrap()) as usize,
            bmp.len()
        );
        assert_eq!(i32::from_le_bytes(bmp[22..26].try_into().unwrap()), -2);
        assert_eq!(&bmp[54..], &pixels);
        assert_eq!(bmp_data_url(b"M"), "data:image/bmp;base64,TQ==");
        assert_eq!(bmp_data_url(b"Ma"), "data:image/bmp;base64,TWE=");
        assert_eq!(bmp_data_url(b"Man"), "data:image/bmp;base64,TWFu");
    }
}
