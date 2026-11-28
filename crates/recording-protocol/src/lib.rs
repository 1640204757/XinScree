use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// Wire and manifest protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Supported capture target types for V0.1 / M0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CaptureTarget {
    /// Full physical monitor by 0-based enumeration index or persistent device name.
    Monitor {
        index: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_name: Option<String>,
    },
    /// Top-level window by HWND integer value (for worker IPC).
    Window { hwnd: isize },
    /// Single-monitor cropped region in physical monitor pixels relative to monitor top-left.
    Region {
        monitor_index: usize,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
}

/// Hardware video codec options.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VideoCodec {
    #[default]
    H264,
    Hevc,
}

/// Output resolution configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ResolutionMode {
    #[default]
    Native,
    Scale {
        width: u32,
        height: u32,
    },
}

/// Even-align a pixel dimension (required for NV12 / H.264 / HEVC).
pub fn even_floor(value: u32) -> u32 {
    let clamped = value.max(2);
    clamped - (clamped % 2)
}

/// Audio capture selection for the two independent output tracks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioConfig {
    /// Track 0: system output loopback capture.
    pub system_audio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_device_id: Option<String>,
    /// Track 1: microphone capture.
    pub mic_audio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mic_device_id: Option<String>,
    /// Normalized sample rate for both tracks before AAC-LC encoding.
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    /// Target AAC bitrate per audio track in bps.
    #[serde(default = "default_audio_bitrate")]
    pub audio_bitrate_bps: u32,
}

fn default_sample_rate() -> u32 {
    48_000
}

fn default_audio_bitrate() -> u32 {
    192_000
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            system_audio: true,
            system_device_id: None,
            mic_audio: false,
            mic_device_id: None,
            sample_rate: default_sample_rate(),
            audio_bitrate_bps: default_audio_bitrate(),
        }
    }
}

/// Full recording request payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingConfig {
    pub protocol_version: u32,
    pub target: CaptureTarget,
    pub fps: u32,
    pub codec: VideoCodec,
    pub resolution: ResolutionMode,
    /// Optional explicit video bitrate in bps; 0 means auto-computed from pixels & fps.
    #[serde(default)]
    pub video_bitrate_bps: u32,
    /// GOP duration in seconds (recommended 1..=2 for bounded crash recovery).
    #[serde(default = "default_gop_seconds")]
    pub gop_seconds: u32,
    pub audio: AudioConfig,
    /// Final MP4 destination path. Partial MKV is written next to it on the same volume.
    pub output_path: String,
    /// Whether to remux `.partial.mkv` to `.mp4` automatically on clean stop.
    #[serde(default = "default_true")]
    pub auto_remux_mp4: bool,
    /// Reserved for M2/M3: whether cursor/click sidecar logging is requested.
    #[serde(default)]
    pub capture_input_sidecar: bool,
}

fn default_gop_seconds() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

/// Authoritative worker session states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Starting,
    Recording,
    Paused,
    Stopping,
    Finalizing,
    Completed,
    Recoverable,
    Failed,
}

impl SessionState {
    /// Returns true if transitioning from `self` to `next` is valid in the state machine.
    pub fn can_transition_to(self, next: Self) -> bool {
        use SessionState::*;
        matches!(
            (self, next),
            (Idle, Starting)
                | (Starting, Recording)
                | (Starting, Stopping)
                | (Starting, Failed)
                | (Recording, Paused)
                | (Paused, Recording)
                | (Paused, Stopping | Recoverable | Failed)
                | (Recording, Stopping)
                | (Recording, Recoverable)
                | (Recording, Failed)
                | (Stopping, Finalizing)
                | (Stopping, Recoverable)
                | (Stopping, Failed)
                | (Finalizing, Completed)
                | (Finalizing, Recoverable)
                | (Finalizing, Failed)
        )
    }
}

/// Live recording statistics emitted at throttled intervals and in final snapshots.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RecordingStats {
    pub elapsed_ms: u64,
    #[serde(default)]
    pub paused_ms: u64,
    pub source_frames: u64,
    pub encoded_frames: u64,
    pub duplicated_frames: u64,
    pub dropped_frames: u64,
    pub system_audio_packets: u64,
    pub mic_audio_packets: u64,
    pub bytes_written: u64,
    pub last_commit_ms: u64,
    pub system_peak_db: f32,
    pub mic_peak_db: f32,
}

/// Structured error codes shared between worker and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecorderErrorCode {
    InvalidConfig,
    TargetNotFound,
    HdrUnsupported,
    HardwareEncoderUnavailable,
    AudioEndpointUnavailable,
    MuxerError,
    RemuxFailed,
    IoError,
    InternalError,
    InvalidRequest,
    InvalidState,
    SessionNotFound,
    CaptureFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Error, Serialize, Deserialize)]
#[error("{code:?}: {message}")]
pub struct RecorderErrorInfo {
    pub code: RecorderErrorCode,
    pub message: String,
}

/// Snapshot returned by `GetSession` and status updates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub session_id: Uuid,
    pub state: SessionState,
    pub adapter_name: Option<String>,
    pub encoder_name: Option<String>,
    pub output_width: u32,
    pub output_height: u32,
    pub fps: u32,
    pub partial_mkv_path: Option<String>,
    pub final_output_path: Option<String>,
    pub stats: RecordingStats,
    pub error: Option<RecorderErrorInfo>,
}

/// Source-to-canvas coordinate transform & sidecar conventions (used by M1/M2/M3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoordinateConvention {
    /// Virtual desktop / monitor pixel bounds in physical pixels (`x, y, width, height`).
    pub source_bounds: [i32; 4],
    /// DPI scale factor of the captured monitor at session start (`1.0` = 96 DPI).
    pub dpi_scale: f32,
    /// Encoded video canvas size in pixels (`width, height`).
    pub canvas_size: [u32; 2],
    /// Monotonic timebase origin unit (`qpc_ns_relative_to_session_start`).
    pub timebase: String,
}

/// Persistent crash-recovery manifest written beside `.partial.mkv`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionManifest {
    pub protocol_version: u32,
    pub session_id: Uuid,
    pub state: SessionState,
    pub partial_mkv_path: String,
    pub target_mp4_path: String,
    pub codec: VideoCodec,
    pub fps: u32,
    pub width: u32,
    pub height: u32,
    pub has_system_audio: bool,
    pub has_mic_audio: bool,
    pub sample_rate: u32,
    pub last_committed_pts_ms: u64,
    pub last_committed_bytes: u64,
    pub coordinate_convention: CoordinateConvention,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidecar_path: Option<String>,
}

/// Commands accepted by `recorder-worker` over IPC / stdin JSONL in M1+.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum WorkerCommand {
    GetCapabilities,
    ListSources,
    Start {
        request_id: Uuid,
        config: RecordingConfig,
    },
    Stop {
        session_id: Uuid,
    },
    GetSession {
        session_id: Uuid,
    },
    Pause {
        session_id: Uuid,
    },
    Resume {
        session_id: Uuid,
    },
    ListRecordings {
        dir: String,
    },
    CapturePreview {
        target: CaptureTarget,
        max_width: u32,
    },
    CaptureScreenshot {
        target: CaptureTarget,
        output_path: String,
        format: ScreenshotFormat,
    },
    RecoverDir {
        dir: String,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenshotFormat {
    #[default]
    Png,
    Jpg,
    Webp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerEnvelope {
    pub request_id: Uuid,
    pub command: WorkerCommand,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerResponse {
    pub request_id: Option<Uuid>,
    #[serde(flatten)]
    pub outcome: WorkerOutcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WorkerOutcome {
    Success { result: WorkerResult },
    Failure { error: RecorderErrorInfo },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerResult {
    Capabilities {
        report: CapabilitiesReport,
    },
    Sources {
        sources: SourceList,
    },
    Session {
        snapshot: SessionSnapshot,
    },
    Recordings {
        entries: Vec<RecordingFileEntry>,
    },
    Preview {
        data_url: String,
        width: u32,
        height: u32,
    },
    Screenshot {
        output_path: String,
        width: u32,
        height: u32,
    },
    Recovered {
        entries: Vec<RecordingFileEntry>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordingFileEntry {
    pub file_name: String,
    pub path: String,
    pub size_bytes: u64,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub modified_epoch_ms: u64,
    pub is_partial_recoverable: bool,
}

/// Sequenced events emitted by `recorder-worker`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerEvent {
    pub session_id: Uuid,
    pub seq: u64,
    pub payload: WorkerEventPayload,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkerEventPayload {
    StateChanged {
        state: SessionState,
        snapshot: SessionSnapshot,
    },
    FirstRecoveryPoint {
        committed_pts_ms: u64,
    },
    Stats {
        stats: RecordingStats,
    },
    Error {
        error: RecorderErrorInfo,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub device_name: String,
    pub friendly_name: String,
    pub adapter_name: String,
    pub adapter_luid_low: u32,
    pub adapter_luid_high: i32,
    pub is_virtual_adapter: bool,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub dpi_scale: f32,
    pub is_primary: bool,
    pub is_hdr: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioEndpointInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub channels: u16,
    pub sample_rate: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderInfo {
    pub codec: VideoCodec,
    pub name: String,
    pub hardware: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilitiesReport {
    pub protocol_version: u32,
    pub os_build: String,
    pub monitors: Vec<MonitorInfo>,
    pub hardware_encoders: Vec<EncoderInfo>,
    pub playback_endpoints: Vec<AudioEndpointInfo>,
    pub capture_endpoints: Vec<AudioEndpointInfo>,
    pub wda_exclude_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceList {
    pub monitors: Vec<MonitorInfo>,
    pub windows: Vec<WindowInfo>,
    pub playback_endpoints: Vec<AudioEndpointInfo>,
    pub capture_endpoints: Vec<AudioEndpointInfo>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn even_floor_aligns_dimensions() {
        assert_eq!(even_floor(0), 2);
        assert_eq!(even_floor(1), 2);
        assert_eq!(even_floor(2880), 2880);
        assert_eq!(even_floor(1801), 1800);
    }

    #[test]
    fn state_transitions_follow_contract() {
        assert!(SessionState::Idle.can_transition_to(SessionState::Starting));
        assert!(SessionState::Starting.can_transition_to(SessionState::Recording));
        assert!(SessionState::Starting.can_transition_to(SessionState::Stopping));
        assert!(SessionState::Recording.can_transition_to(SessionState::Stopping));
        assert!(SessionState::Stopping.can_transition_to(SessionState::Finalizing));
        assert!(SessionState::Recording.can_transition_to(SessionState::Paused));
        for next in [
            SessionState::Recording,
            SessionState::Stopping,
            SessionState::Recoverable,
            SessionState::Failed,
        ] {
            assert!(SessionState::Paused.can_transition_to(next));
        }
        assert!(!SessionState::Paused.can_transition_to(SessionState::Completed));
        assert!(SessionState::Finalizing.can_transition_to(SessionState::Completed));
        assert!(!SessionState::Idle.can_transition_to(SessionState::Recording));
        assert!(!SessionState::Completed.can_transition_to(SessionState::Recording));
    }

    #[test]
    fn legacy_stats_without_paused_ms_deserialize() {
        let mut encoded = serde_json::to_value(RecordingStats::default()).unwrap();
        encoded.as_object_mut().unwrap().remove("paused_ms");
        let decoded: RecordingStats = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.paused_ms, 0);
    }

    #[test]
    fn protocol_json_roundtrip() {
        let cmd = WorkerCommand::Start {
            request_id: Uuid::new_v4(),
            config: RecordingConfig {
                protocol_version: PROTOCOL_VERSION,
                target: CaptureTarget::Monitor {
                    index: 0,
                    device_name: Some(r"\\.\DISPLAY1".to_string()),
                },
                fps: 120,
                codec: VideoCodec::Hevc,
                resolution: ResolutionMode::Native,
                video_bitrate_bps: 0,
                gop_seconds: 1,
                audio: AudioConfig {
                    system_audio: true,
                    system_device_id: None,
                    mic_audio: true,
                    mic_device_id: None,
                    sample_rate: 48_000,
                    audio_bitrate_bps: 192_000,
                },
                output_path: "out.mp4".to_string(),
                auto_remux_mp4: true,
                capture_input_sidecar: false,
            },
        };
        let encoded = serde_json::to_string(&cmd).unwrap();
        let decoded: WorkerCommand = serde_json::from_str(&encoded).unwrap();
        assert_eq!(cmd, decoded);
    }
}
