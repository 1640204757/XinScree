mod audio;
mod capture;
mod clock;
mod encode;
mod mux;
mod serve;
mod session;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};
use recording_protocol::{
    AudioConfig, CapabilitiesReport, CaptureTarget, PROTOCOL_VERSION, RecordingConfig,
    ResolutionMode, SourceList, VideoCodec,
};
use tracing_subscriber::EnvFilter;
use windows::Win32::System::Console::SetConsoleCtrlHandler;
use windows::core::BOOL;

static GLOBAL_STOP: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> BOOL {
    if let Some(flag) = GLOBAL_STOP.get() {
        flag.store(true, Ordering::Release);
        return BOOL(1);
    }
    BOOL(0)
}

#[derive(Parser)]
#[command(
    name = "recorder-worker",
    about = "XinScreen headless Windows recorder engine"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum CodecArg {
    H264,
    Hevc,
}

impl From<CodecArg> for VideoCodec {
    fn from(value: CodecArg) -> Self {
        match value {
            CodecArg::H264 => VideoCodec::H264,
            CodecArg::Hevc => VideoCodec::Hevc,
        }
    }
}

#[derive(Subcommand)]
enum Commands {
    /// Run the persistent line-delimited JSON worker service.
    Serve,
    /// Inspect GPUs, monitors, hardware encoders, and audio devices.
    Capabilities,
    /// List capture sources (monitors, windows, audio endpoints).
    ListSources,
    /// Record screen + audio headlessly.
    Record {
        #[arg(long, default_value_t = 0)]
        monitor: usize,
        #[arg(long, default_value_t = 60)]
        fps: u32,
        #[arg(long, value_enum, default_value_t = CodecArg::H264)]
        codec: CodecArg,
        #[arg(long)]
        scale: Option<String>,
        #[arg(long)]
        duration: Option<u64>,
        #[arg(long, default_value_t = false)]
        system_audio: bool,
        #[arg(long, default_value_t = false)]
        mic: bool,
        #[arg(long, default_value = "recording.mp4")]
        output: PathBuf,
        #[arg(long, default_value_t = 1)]
        gop_seconds: u32,
        #[arg(long, default_value_t = 0)]
        bitrate_bps: u32,
        #[arg(long, default_value_t = false)]
        keep_mkv: bool,
    },
    /// Scan a directory for interrupted `.partial.mkv` sessions and recover them to MP4.
    Recover { dir: PathBuf },
    /// Losslessly remux an MKV file to MP4.
    Remux { src_mkv: PathBuf, dst_mp4: PathBuf },
}

fn parse_scale(raw: Option<String>) -> Result<ResolutionMode> {
    let Some(s) = raw else {
        return Ok(ResolutionMode::Native);
    };
    let (w, h) = s
        .split_once('x')
        .or_else(|| s.split_once('X'))
        .ok_or_else(|| anyhow::anyhow!("Invalid --scale '{s}', expected WxH e.g. 1920x1080"))?;
    Ok(ResolutionMode::Scale {
        width: w.trim().parse()?,
        height: h.trim().parse()?,
    })
}

fn capabilities() -> Result<CapabilitiesReport> {
    Ok(CapabilitiesReport {
        protocol_version: PROTOCOL_VERSION,
        os_build: std::env::consts::OS.to_string(),
        monitors: capture::enumerate_monitors()?,
        hardware_encoders: encode::enumerate_hardware_video_encoders()?,
        playback_endpoints: audio::enumerate_audio_endpoints(false)?,
        capture_endpoints: audio::enumerate_audio_endpoints(true)?,
        wda_exclude_supported: true,
    })
}

fn list_sources() -> Result<SourceList> {
    Ok(SourceList {
        monitors: capture::enumerate_monitors()?,
        windows: capture::enumerate_windows(),
        playback_endpoints: audio::enumerate_audio_endpoints(false)?,
        capture_endpoints: audio::enumerate_audio_endpoints(true)?,
    })
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    capture::init_per_monitor_dpi();
    let cli = Cli::parse();

    match cli.command {
        Commands::Serve => serve::run()?,
        Commands::Capabilities => println!("{}", serde_json::to_string_pretty(&capabilities()?)?),
        Commands::ListSources => println!("{}", serde_json::to_string_pretty(&list_sources()?)?),
        Commands::Record {
            monitor,
            fps,
            codec,
            scale,
            duration,
            system_audio,
            mic,
            output,
            gop_seconds,
            bitrate_bps,
            keep_mkv,
        } => {
            let stop_flag = Arc::new(AtomicBool::new(false));
            let _ = GLOBAL_STOP.set(stop_flag.clone());
            unsafe {
                let _ = SetConsoleCtrlHandler(Some(console_ctrl_handler), true);
            }

            let config = RecordingConfig {
                protocol_version: PROTOCOL_VERSION,
                target: CaptureTarget::Monitor {
                    index: monitor,
                    device_name: None,
                },
                fps,
                codec: codec.into(),
                resolution: parse_scale(scale)?,
                video_bitrate_bps: bitrate_bps,
                gop_seconds,
                audio: AudioConfig {
                    system_audio,
                    system_device_id: None,
                    mic_audio: mic,
                    mic_device_id: None,
                    sample_rate: 48_000,
                    audio_bitrate_bps: 192_000,
                },
                output_path: output.to_string_lossy().into_owned(),
                auto_remux_mp4: !keep_mkv,
                capture_input_sidecar: false,
            };

            let snapshot = session::run_headless_recording(config, duration, stop_flag)?;
            println!("{}", serde_json::to_string_pretty(&snapshot)?);
        }
        Commands::Recover { dir } => {
            let outcomes = mux::recover_directory(&dir)?;
            let summary: Vec<_> = outcomes
                .into_iter()
                .map(|o| {
                    serde_json::json!({
                        "manifest_path": o.manifest_path,
                        "partial_mkv_path": o.partial_mkv_path,
                        "output_mp4": o.output_mp4_path,
                        "video_streams": o.probe.video_streams,
                        "audio_streams": o.probe.audio_streams,
                        "width": o.probe.width,
                        "height": o.probe.height,
                        "total_packets": o.probe.total_packets,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string_pretty(&summary)?);
        }
        Commands::Remux { src_mkv, dst_mp4 } => {
            let info = mux::atomic_remux_publish(&src_mkv, &dst_mp4, false)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "output_mp4": dst_mp4,
                    "video_streams": info.video_streams,
                    "audio_streams": info.audio_streams,
                    "total_packets": info.total_packets,
                }))?
            );
        }
    }

    Ok(())
}
