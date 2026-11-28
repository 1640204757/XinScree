use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use crossbeam_channel::Sender;
use recording_protocol::AudioEndpointInfo;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    DEVICE_STATE_ACTIVE, EDataFlow, IAudioCaptureClient, IAudioClient, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture,
    eConsole, eRender,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::core::{HSTRING, PCWSTR};

use crate::clock::SessionClock;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_D1: u32 = 0x0000_0003;
const KSDATAFORMAT_SUBTYPE_PCM_D1: u32 = 0x0000_0001;

pub struct AudioPcmChunk {
    pub track_idx: usize,
    pub pcm_i16_stereo: Vec<i16>,
    pub pts_100ns: i64,
    pub peak_db: f32,
}

fn read_device_friendly_name(dev: &IMMDevice) -> String {
    unsafe {
        if let Ok(store) = dev.OpenPropertyStore(STGM_READ) {
            let store: IPropertyStore = store;
            if let Ok(prop) = store.GetValue(&PKEY_Device_FriendlyName) {
                if let Ok(pwstr) = PropVariantToStringAlloc(&prop) {
                    let s = pwstr.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(pwstr.as_ptr() as *const _));
                    if !s.is_empty() {
                        return s;
                    }
                }
            }
        }
        "Unknown Audio Device".to_string()
    }
}

struct AudioComGuard;

impl AudioComGuard {
    fn initialize() -> Result<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self)
    }
}

impl Drop for AudioComGuard {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

pub fn enumerate_audio_endpoints(is_capture: bool) -> Result<Vec<AudioEndpointInfo>> {
    let _com = AudioComGuard::initialize()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let flow: EDataFlow = if is_capture { eCapture } else { eRender };
    let default_id = unsafe {
        enumerator
            .GetDefaultAudioEndpoint(flow, eConsole)
            .ok()
            .and_then(|d| d.GetId().ok())
            .and_then(|id| {
                let s = id.to_string().ok();
                CoTaskMemFree(Some(id.as_ptr() as *const _));
                s
            })
    };

    let collection = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)? };
    let count = unsafe { collection.GetCount()? };
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let Ok(dev) = (unsafe { collection.Item(i) }) else {
            continue;
        };
        let id = unsafe {
            let raw = dev.GetId()?;
            let s = raw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(raw.as_ptr() as *const _));
            s
        };
        let name = read_device_friendly_name(&dev);
        let (channels, sample_rate) = unsafe {
            if let Ok(client) = dev.Activate::<IAudioClient>(CLSCTX_ALL, None) {
                if let Ok(fmt_ptr) = client.GetMixFormat() {
                    let ch = (*fmt_ptr).nChannels;
                    let sr = (*fmt_ptr).nSamplesPerSec;
                    CoTaskMemFree(Some(fmt_ptr as *const _));
                    (ch, sr)
                } else {
                    (2, 48_000)
                }
            } else {
                (2, 48_000)
            }
        };
        out.push(AudioEndpointInfo {
            is_default: default_id.as_deref() == Some(id.as_str()),
            id,
            name,
            channels,
            sample_rate,
        });
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum InputSampleFormat {
    Float32,
    Int16,
    Int32,
}

unsafe fn parse_wave_format(fmt: *const WAVEFORMATEX) -> Result<(InputSampleFormat, u16, u32)> {
    let tag = unsafe { (*fmt).wFormatTag };
    let channels = unsafe { (*fmt).nChannels };
    let sample_rate = unsafe { (*fmt).nSamplesPerSec };
    let bits = unsafe { (*fmt).wBitsPerSample };

    let sample_fmt = match tag {
        WAVE_FORMAT_IEEE_FLOAT => InputSampleFormat::Float32,
        WAVE_FORMAT_PCM => {
            if bits == 32 {
                InputSampleFormat::Int32
            } else {
                InputSampleFormat::Int16
            }
        }
        WAVE_FORMAT_EXTENSIBLE => {
            let ext = fmt as *const WAVEFORMATEXTENSIBLE;
            let sub = unsafe { (*ext).SubFormat };
            if sub.data1 == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_D1 {
                InputSampleFormat::Float32
            } else if sub.data1 == KSDATAFORMAT_SUBTYPE_PCM_D1 && bits == 32 {
                InputSampleFormat::Int32
            } else {
                InputSampleFormat::Int16
            }
        }
        other => return Err(anyhow!("Unsupported WASAPI format tag: {other}")),
    };
    Ok((sample_fmt, channels.max(1), sample_rate.max(8_000)))
}

fn decode_to_stereo_f32(
    data: &[u8],
    frames: usize,
    fmt: InputSampleFormat,
    channels: usize,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    for f in 0..frames {
        let mut l = 0.0f32;
        let mut r = 0.0f32;
        match fmt {
            InputSampleFormat::Float32 => {
                let stride = channels * 4;
                let base = f * stride;
                if base + stride <= data.len() {
                    let s0 = f32::from_le_bytes(data[base..base + 4].try_into().unwrap());
                    let s1 = if channels >= 2 {
                        f32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap())
                    } else {
                        s0
                    };
                    l = s0;
                    r = s1;
                }
            }
            InputSampleFormat::Int16 => {
                let stride = channels * 2;
                let base = f * stride;
                if base + stride <= data.len() {
                    let s0 = i16::from_le_bytes(data[base..base + 2].try_into().unwrap()) as f32
                        / 32768.0;
                    let s1 = if channels >= 2 {
                        i16::from_le_bytes(data[base + 2..base + 4].try_into().unwrap()) as f32
                            / 32768.0
                    } else {
                        s0
                    };
                    l = s0;
                    r = s1;
                }
            }
            InputSampleFormat::Int32 => {
                let stride = channels * 4;
                let base = f * stride;
                if base + stride <= data.len() {
                    let s0 = i32::from_le_bytes(data[base..base + 4].try_into().unwrap()) as f32
                        / 2147483648.0;
                    let s1 = if channels >= 2 {
                        i32::from_le_bytes(data[base + 4..base + 8].try_into().unwrap()) as f32
                            / 2147483648.0
                    } else {
                        s0
                    };
                    l = s0;
                    r = s1;
                }
            }
        }
        out.push(l);
        out.push(r);
    }
    out
}

fn resample_stereo_f32_to_i16(
    src: &[f32],
    src_rate: f64,
    dst_rate: f64,
    out_frames_needed: usize,
) -> (Vec<i16>, f32) {
    let src_frames = src.len() / 2;
    if src_frames == 0 || out_frames_needed == 0 {
        return (vec![0i16; out_frames_needed * 2], -96.0);
    }
    let ratio = src_rate / dst_rate;
    let mut out = Vec::with_capacity(out_frames_needed * 2);
    let mut peak = 0.0f32;
    for i in 0..out_frames_needed {
        let pos = (i as f64) * ratio;
        let idx0 = (pos.floor() as usize).min(src_frames - 1);
        let idx1 = (idx0 + 1).min(src_frames - 1);
        let frac = (pos - (idx0 as f64)) as f32;
        let l = src[idx0 * 2] * (1.0 - frac) + src[idx1 * 2] * frac;
        let r = src[idx0 * 2 + 1] * (1.0 - frac) + src[idx1 * 2 + 1] * frac;
        peak = peak.max(l.abs()).max(r.abs());
        out.push((l.clamp(-1.0, 1.0) * 32767.0) as i16);
        out.push((r.clamp(-1.0, 1.0) * 32767.0) as i16);
    }
    let db = if peak > 1e-6 {
        20.0 * peak.log10()
    } else {
        -96.0
    };
    (out, db)
}

fn submit_pcm(
    tx: &Sender<AudioPcmChunk>,
    clock: &SessionClock,
    segment_start: i64,
    mut chunk: AudioPcmChunk,
) -> bool {
    loop {
        match clock.while_active_in(segment_start, || tx.try_send(chunk)) {
            Some(Ok(())) => return true,
            Some(Err(crossbeam_channel::TrySendError::Full(pending))) => {
                chunk = pending;
                std::thread::sleep(Duration::from_millis(2));
            }
            _ => return false,
        }
    }
}

pub fn run_wasapi_capture(
    track_idx: usize,
    is_loopback: bool,
    device_id: Option<String>,
    clock: SessionClock,
    stop_flag: Arc<AtomicBool>,
    pause_flag: Arc<AtomicBool>,
    tx: Sender<AudioPcmChunk>,
) -> Result<()> {
    let _com = AudioComGuard::initialize()?;
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let flow = if is_loopback { eRender } else { eCapture };
    let device = if let Some(ref id) = device_id {
        let wide = HSTRING::from(id);
        unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr()))? }
    } else {
        unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole)? }
    };

    let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
    let fmt_ptr = unsafe { client.GetMixFormat()? };
    struct MixFormatGuard(*mut WAVEFORMATEX);
    impl Drop for MixFormatGuard {
        fn drop(&mut self) {
            unsafe { CoTaskMemFree(Some(self.0.cast())); }
        }
    }
    let _fmt_guard = MixFormatGuard(fmt_ptr);
    let (sample_fmt, channels, src_rate) = unsafe { parse_wave_format(fmt_ptr)? };

    let flags = if is_loopback {
        AUDCLNT_STREAMFLAGS_LOOPBACK
    } else {
        0
    };
    // 50ms shared buffer
    unsafe {
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 500_000, 0, fmt_ptr, None)?;
    }
    drop(_fmt_guard);

    let capture_client: IAudioCaptureClient = unsafe { client.GetService()? };
    unsafe {
        client.Start()?;
    }

    let mut emitted_frames_48k: u64 = 0;
    let mut drift_ratio = 1.0f64;
    let mut last_segment = 0;

    while !stop_flag.load(Ordering::Acquire) {
        let mut packet_len = unsafe { capture_client.GetNextPacketSize().unwrap_or(0) };
        if packet_len == 0 {
            let Some((segment_start, _)) = clock.active_segment() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            // 播放端点没有数据时，只补活动时间轴上的静音。
            let elapsed_100ns = clock.active_100ns();
            let expected_frames =
                ((elapsed_100ns as i128) * 48_000i128 / 10_000_000i128).max(0) as u64;
            if expected_frames > emitted_frames_48k + 960 {
                let gap = (expected_frames - emitted_frames_48k).min(2400) as usize;
                let pts = (emitted_frames_48k as i128 * 10_000_000i128 / 48_000i128) as i64;
                if submit_pcm(
                    &tx,
                    &clock,
                    segment_start,
                    AudioPcmChunk {
                        track_idx,
                        pcm_i16_stereo: vec![0i16; gap * 2],
                        pts_100ns: pts,
                        peak_db: -96.0,
                    },
                ) {
                    emitted_frames_48k += gap as u64;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }

        while packet_len > 0 && !stop_flag.load(Ordering::Acquire) {
            let mut data_ptr: *mut u8 = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut buf_flags = 0u32;
            let mut dev_pos = 0u64;
            let mut qpc_pos = 0u64;
            unsafe {
                capture_client.GetBuffer(
                    &mut data_ptr,
                    &mut num_frames,
                    &mut buf_flags,
                    Some(&mut dev_pos),
                    Some(&mut qpc_pos),
                )?;
            }

            // 暂停期间仍取走 WASAPI 缓冲，恢复时裁掉跨暂停边界的旧采样。
            let segment = if pause_flag.load(Ordering::Acquire) {
                None
            } else {
                clock.active_segment()
            };
            let Some((segment_start, paused_total)) = segment else {
                unsafe {
                    capture_client.ReleaseBuffer(num_frames)?;
                }
                packet_len = unsafe { capture_client.GetNextPacketSize().unwrap_or(0) };
                continue;
            };
            if last_segment != segment_start {
                drift_ratio = 1.0;
                last_segment = segment_start;
            }
            let timestamp_valid = qpc_pos > 0
                && (buf_flags
                    & windows::Win32::Media::Audio::AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32)
                    == 0;
            let raw_pts = if timestamp_valid {
                clock.abs_100ns_to_relative(qpc_pos)
            } else {
                clock
                    .now_100ns()
                    .saturating_sub(i64::from(num_frames) * 10_000_000 / i64::from(src_rate))
            };
            let skipped = ((segment_start - raw_pts).max(0) as u128 * u128::from(src_rate))
                .div_ceil(10_000_000)
                .min(u128::from(num_frames)) as usize;
            let frames = num_frames as usize - skipped;
            if frames == 0 {
                unsafe {
                    capture_client.ReleaseBuffer(num_frames)?;
                }
                packet_len = unsafe { capture_client.GetNextPacketSize().unwrap_or(0) };
                continue;
            }
            let rel_qpc_100ns =
                (raw_pts + skipped as i64 * 10_000_000 / i64::from(src_rate) - paused_total).max(0);

            let mut pad = 0;
            // Estimate clock drift vs target 48 kHz session timeline and adjust gently.
            let expected_48k_at_qpc =
                ((rel_qpc_100ns as i128) * 48_000i128 / 10_000_000i128).max(0) as i64;
            let drift_samples = expected_48k_at_qpc - (emitted_frames_48k as i64);
            if drift_samples.abs() > 2400 {
                // Large discontinuity (device glitch / initial delay): pad silence or reset smoothly.
                if drift_samples > 0 {
                    pad = (drift_samples as usize).min(48_000);
                }
            } else {
                let target_adj = 1.0 - (drift_samples as f64) * 0.00002;
                drift_ratio = (drift_ratio * 0.9 + target_adj * 0.1).clamp(0.995, 1.005);
            }

            let dst_frames = (((frames as f64) * (48_000.0 / (src_rate as f64)) / drift_ratio)
                .round() as usize)
                .max(1);

            let (pcm_i16_stereo, peak_db) =
                if (buf_flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                    (vec![0i16; dst_frames * 2], -96.0)
                } else {
                    let bytes = unsafe {
                        let bps = match sample_fmt {
                            InputSampleFormat::Float32 | InputSampleFormat::Int32 => 4,
                            InputSampleFormat::Int16 => 2,
                        };
                        let stride = channels as usize * bps;
                        std::slice::from_raw_parts(data_ptr.add(skipped * stride), frames * stride)
                    };
                    let f32_stereo =
                        decode_to_stereo_f32(bytes, frames, sample_fmt, channels as usize);
                    resample_stereo_f32_to_i16(
                        &f32_stereo,
                        src_rate as f64 * drift_ratio,
                        48_000.0,
                        dst_frames,
                    )
                };

            unsafe {
                capture_client.ReleaseBuffer(num_frames)?;
            }

            let pts = (emitted_frames_48k as i128 * 10_000_000i128 / 48_000i128) as i64;
            let pcm_i16_stereo = if pad == 0 {
                pcm_i16_stereo
            } else {
                let mut padded = vec![0i16; pad * 2];
                padded.extend(pcm_i16_stereo);
                padded
            };
            if submit_pcm(
                &tx,
                &clock,
                segment_start,
                AudioPcmChunk {
                    track_idx,
                    pcm_i16_stereo,
                    pts_100ns: pts,
                    peak_db,
                },
            ) {
                emitted_frames_48k += (pad + dst_frames) as u64;
            }

            packet_len = unsafe { capture_client.GetNextPacketSize().unwrap_or(0) };
        }
    }

    unsafe {
        let _ = client.Stop();
    }
    Ok(())
}
