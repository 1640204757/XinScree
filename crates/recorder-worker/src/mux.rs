use std::ffi::{CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use recording_protocol::{RecordingFileEntry, SessionManifest, SessionState, VideoCodec};
use std::time::UNIX_EPOCH;

#[repr(C)]
struct XsMuxerOpaque {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct ProbeInfo {
    pub video_streams: i32,
    pub audio_streams: i32,
    pub width: i32,
    pub height: i32,
    pub duration_us: i64,
    pub total_packets: i64,
}

unsafe extern "C" {
    fn xs_mux_open(
        path_utf8: *const i8,
        video_codec: i32,
        width: i32,
        height: i32,
        fps_num: i32,
        fps_den: i32,
        video_extradata: *const u8,
        video_extradata_len: usize,
        audio_count: i32,
        sample_rate: i32,
        audio_bitrate_bps: i32,
        audio_extradata: *const u8,
        audio_extradata_len: usize,
        out_muxer: *mut *mut XsMuxerOpaque,
        err_buf: *mut i8,
        err_cap: usize,
    ) -> i32;

    fn xs_mux_write_video(
        m: *mut XsMuxerOpaque,
        data: *const u8,
        len: usize,
        pts_100ns: i64,
        dts_100ns: i64,
        duration_100ns: i64,
        is_keyframe: i32,
        err_buf: *mut i8,
        err_cap: usize,
    ) -> i32;

    fn xs_mux_write_audio(
        m: *mut XsMuxerOpaque,
        track_idx: i32,
        data: *const u8,
        len: usize,
        pts_100ns: i64,
        duration_100ns: i64,
        err_buf: *mut i8,
        err_cap: usize,
    ) -> i32;

    fn xs_mux_flush(
        m: *mut XsMuxerOpaque,
        out_file_pos: *mut i64,
        err_buf: *mut i8,
        err_cap: usize,
    ) -> i32;

    fn xs_mux_close(m: *mut XsMuxerOpaque, err_buf: *mut i8, err_cap: usize) -> i32;

    fn xs_remux_mkv_to_mp4(
        src_mkv_utf8: *const i8,
        dst_mp4_utf8: *const i8,
        err_buf: *mut i8,
        err_cap: usize,
    ) -> i32;

    fn xs_probe_media(
        path_utf8: *const i8,
        out_info: *mut ProbeInfo,
        err_buf: *mut i8,
        err_cap: usize,
    ) -> i32;
}

fn c_err_to_string(buf: &[i8]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

fn path_to_cstring(path: &Path) -> Result<CString> {
    let s = path
        .to_str()
        .with_context(|| format!("Path is not valid UTF-8: {}", path.display()))?;
    CString::new(s).with_context(|| format!("Path contains interior NUL: {s}"))
}

pub struct MkvMuxer {
    ptr: *mut XsMuxerOpaque,
    closed: bool,
}

unsafe impl Send for MkvMuxer {}

impl MkvMuxer {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        path: &Path,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        video_extradata: &[u8],
        audio_tracks: usize,
        sample_rate: u32,
        audio_bitrate_bps: u32,
        audio_extradata: &[u8],
    ) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let c_path = path_to_cstring(path)?;
        let mut ptr: *mut XsMuxerOpaque = std::ptr::null_mut();
        let mut err = [0i8; 512];
        let codec_id = match codec {
            VideoCodec::H264 => 0,
            VideoCodec::Hevc => 1,
        };
        let rc = unsafe {
            xs_mux_open(
                c_path.as_ptr(),
                codec_id,
                width as i32,
                height as i32,
                fps as i32,
                1,
                if video_extradata.is_empty() {
                    std::ptr::null()
                } else {
                    video_extradata.as_ptr()
                },
                video_extradata.len(),
                audio_tracks as i32,
                sample_rate as i32,
                audio_bitrate_bps as i32,
                if audio_extradata.is_empty() {
                    std::ptr::null()
                } else {
                    audio_extradata.as_ptr()
                },
                audio_extradata.len(),
                &mut ptr,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc != 0 || ptr.is_null() {
            bail!("xs_mux_open failed: {}", c_err_to_string(&err));
        }
        Ok(Self { ptr, closed: false })
    }

    pub fn write_video(
        &mut self,
        data: &[u8],
        pts_100ns: i64,
        dts_100ns: i64,
        duration_100ns: i64,
        is_keyframe: bool,
    ) -> Result<()> {
        let mut err = [0i8; 512];
        let rc = unsafe {
            xs_mux_write_video(
                self.ptr,
                data.as_ptr(),
                data.len(),
                pts_100ns,
                dts_100ns,
                duration_100ns,
                if is_keyframe { 1 } else { 0 },
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc != 0 {
            bail!("xs_mux_write_video failed: {}", c_err_to_string(&err));
        }
        Ok(())
    }

    pub fn write_audio(
        &mut self,
        track_idx: usize,
        data: &[u8],
        pts_100ns: i64,
        duration_100ns: i64,
    ) -> Result<()> {
        let mut err = [0i8; 512];
        let rc = unsafe {
            xs_mux_write_audio(
                self.ptr,
                track_idx as i32,
                data.as_ptr(),
                data.len(),
                pts_100ns,
                duration_100ns,
                err.as_mut_ptr(),
                err.len(),
            )
        };
        if rc != 0 {
            bail!("xs_mux_write_audio failed: {}", c_err_to_string(&err));
        }
        Ok(())
    }

    pub fn flush(&mut self) -> Result<u64> {
        let mut pos = 0i64;
        let mut err = [0i8; 512];
        let rc = unsafe { xs_mux_flush(self.ptr, &mut pos, err.as_mut_ptr(), err.len()) };
        if rc != 0 {
            bail!("xs_mux_flush failed: {}", c_err_to_string(&err));
        }
        Ok(pos.max(0) as u64)
    }

    pub fn close(mut self) -> Result<()> {
        self.close_inner()
    }

    fn close_inner(&mut self) -> Result<()> {
        if self.closed || self.ptr.is_null() {
            return Ok(());
        }
        self.closed = true;
        let mut err = [0i8; 512];
        let rc = unsafe { xs_mux_close(self.ptr, err.as_mut_ptr(), err.len()) };
        self.ptr = std::ptr::null_mut();
        if rc != 0 {
            bail!("xs_mux_close failed: {}", c_err_to_string(&err));
        }
        Ok(())
    }
}

impl Drop for MkvMuxer {
    fn drop(&mut self) {
        let _ = self.close_inner();
    }
}

pub fn probe_media(path: &Path) -> Result<ProbeInfo> {
    let c_path = path_to_cstring(path)?;
    let mut info = ProbeInfo::default();
    let mut err = [0i8; 512];
    let rc = unsafe { xs_probe_media(c_path.as_ptr(), &mut info, err.as_mut_ptr(), err.len()) };
    if rc != 0 {
        bail!("xs_probe_media failed: {}", c_err_to_string(&err));
    }
    Ok(info)
}

pub fn recording_file_entry(
    path: &Path,
    probe: ProbeInfo,
    is_partial: bool,
) -> Result<RecordingFileEntry> {
    let metadata = fs::metadata(path)?;
    let modified_epoch_ms = metadata
        .modified()?
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    Ok(RecordingFileEntry {
        file_name: path
            .file_name()
            .context("Missing recording file name")?
            .to_string_lossy()
            .into_owned(),
        path: path.to_string_lossy().into_owned(),
        size_bytes: metadata.len(),
        duration_ms: (probe.duration_us.max(0) / 1000) as u64,
        width: probe.width.max(0) as u32,
        height: probe.height.max(0) as u32,
        modified_epoch_ms,
        is_partial_recoverable: is_partial,
    })
}

pub fn list_recordings(
    dir: &Path,
    active_partial: Option<&Path>,
) -> Result<Vec<RecordingFileEntry>> {
    let dir = dir.canonicalize()?;
    let active_partial = active_partial.and_then(|p| p.canonicalize().ok());
    let mut recordings = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let is_partial = name.ends_with(".partial.mkv");
        let is_mp4 =
            name.ends_with(".mp4") && !(name.starts_with('.') && name.ends_with(".tmp.mp4"));
        let path = entry.path();
        if !(is_partial || is_mp4) || active_partial.as_ref() == Some(&path) {
            continue;
        }
        match probe_media(&path).and_then(|probe| {
            if probe.video_streams < 1 || probe.total_packets < 1 {
                bail!("Recording has no readable video");
            }
            recording_file_entry(&path, probe, is_partial)
        }) {
            Ok(entry) => recordings.push(entry),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error, "Skipping unreadable recording")
            }
        }
    }
    recordings.sort_by(|a, b| {
        b.modified_epoch_ms
            .cmp(&a.modified_epoch_ms)
            .then_with(|| a.file_name.cmp(&b.file_name))
    });
    Ok(recordings)
}

pub fn remux_mkv_to_mp4(src_mkv: &Path, dst_mp4: &Path) -> Result<()> {
    let c_src = path_to_cstring(src_mkv)?;
    let c_dst = path_to_cstring(dst_mp4)?;
    let mut err = [0i8; 512];
    let rc =
        unsafe { xs_remux_mkv_to_mp4(c_src.as_ptr(), c_dst.as_ptr(), err.as_mut_ptr(), err.len()) };
    if rc != 0 {
        bail!("xs_remux_mkv_to_mp4 failed: {}", c_err_to_string(&err));
    }
    Ok(())
}

pub fn manifest_path_for_partial(partial_mkv: &Path) -> PathBuf {
    let name = partial_mkv
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("recording.partial.mkv");
    let manifest_name = if let Some(stem) = name.strip_suffix(".partial.mkv") {
        format!("{stem}.manifest.json")
    } else {
        format!("{name}.manifest.json")
    };
    partial_mkv.with_file_name(manifest_name)
}

pub fn partial_mkv_path_for_output(output_mp4: &Path) -> PathBuf {
    let stem = output_mp4
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    output_mp4.with_file_name(format!("{stem}.partial.mkv"))
}

pub fn write_manifest_atomic(path: &Path, manifest: &SessionManifest) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_vec_pretty(manifest)?;
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Atomically publish `src_mkv` as `dst_mp4` on the same volume, validating before replacing.
pub fn atomic_remux_publish(src_mkv: &Path, dst_mp4: &Path, remove_mkv: bool) -> Result<ProbeInfo> {
    if let Some(parent) = dst_mp4.parent() {
        fs::create_dir_all(parent)?;
    }
    let stem = dst_mp4
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("recording");
    let tmp_mp4 = dst_mp4.with_file_name(format!(".{stem}.tmp.mp4"));
    if tmp_mp4.exists() {
        let _ = fs::remove_file(&tmp_mp4);
    }

    remux_mkv_to_mp4(src_mkv, &tmp_mp4)?;
    let info = probe_media(&tmp_mp4).context("published MP4 probe failed")?;
    if info.video_streams < 1 || info.total_packets < 1 {
        let _ = fs::remove_file(&tmp_mp4);
        bail!("remuxed MP4 is missing video packets");
    }

    fs::rename(&tmp_mp4, dst_mp4)?;
    if remove_mkv {
        let _ = fs::remove_file(src_mkv);
    }
    Ok(info)
}

#[derive(Debug, Clone)]
pub struct RecoveryOutcome {
    pub manifest_path: PathBuf,
    pub partial_mkv_path: PathBuf,
    pub output_mp4_path: PathBuf,
    pub probe: ProbeInfo,
}

/// Scan a directory for `.partial.mkv` + `.manifest.json` sessions and recover them to `.mp4`.
pub fn recover_directory(dir: &Path) -> Result<Vec<RecoveryOutcome>> {
    let mut recovered = Vec::new();
    let entries = fs::read_dir(dir)
        .with_context(|| format!("Cannot read recovery directory {}", dir.display()))?;

    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".partial.mkv") {
            continue;
        }

        let manifest_path = manifest_path_for_partial(&path);
        let mut manifest: Option<SessionManifest> = if manifest_path.is_file() {
            fs::read(&manifest_path)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
        } else {
            None
        };

        if manifest.as_ref().is_some_and(|m| m.state == SessionState::Completed) {
            continue;
        }
        // Trust actual media decodability first even if manifest lagged behind.
        let mkv_probe = match probe_media(&path) {
            Ok(info) if info.video_streams >= 1 && info.total_packets >= 1 => info,
            Ok(_) | Err(_) => continue,
        };
        let _ = mkv_probe;

        let mut target_mp4 = manifest
            .as_ref()
            .map(|m| PathBuf::from(&m.target_mp4_path))
            .unwrap_or_else(|| {
                let stem = name.strip_suffix(".partial.mkv").unwrap_or("recovered");
                path.with_file_name(format!("{stem}.recovered.mp4"))
            });
        if target_mp4.exists() {
            let stem = target_mp4
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("recovered")
                .to_string();
            let mut candidate = target_mp4.with_file_name(format!("{stem}.recovered.mp4"));
            let mut idx = 2u32;
            while candidate.exists() {
                candidate = target_mp4.with_file_name(format!("{stem}.recovered-{idx}.mp4"));
                idx += 1;
            }
            target_mp4 = candidate;
        }

        let probe = atomic_remux_publish(&path, &target_mp4, true)?;
        if let Some(ref mut m) = manifest {
            m.state = SessionState::Completed;
            let _ = write_manifest_atomic(&manifest_path, m);
            let _ = fs::remove_file(&manifest_path);
        }

        recovered.push(RecoveryOutcome {
            manifest_path,
            partial_mkv_path: path,
            output_mp4_path: target_mp4,
            probe,
        });
    }

    Ok(recovered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use recording_protocol::CoordinateConvention;
    use uuid::Uuid;

    fn synthetic_h264_sps_pps() -> Vec<u8> {
        // Minimal Annex-B SPS + PPS for 16x16 baseline H.264
        vec![
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1E, 0xD9, 0x0F, 0xF0, 0x00, 0x00, 0x03,
            0x00, 0x01, 0x00, 0x00, 0x03, 0x00, 0x3C, 0x8F, 0x14, 0x2A, 0xA0, 0x00, 0x00, 0x00,
            0x01, 0x68, 0xCE, 0x38, 0x80,
        ]
    }

    fn synthetic_h264_idr() -> Vec<u8> {
        let mut data = synthetic_h264_sps_pps();
        data.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, 0xA0]);
        data
    }

    fn synthetic_aac_frame() -> Vec<u8> {
        // Minimal raw AAC-LC frame header bytes for muxer container testing
        vec![0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C]
    }

    #[test]
    fn mux_two_audio_tracks_remux_and_recover_truncated_mkv() {
        let tmp = std::env::temp_dir().join(format!("xinscreen_mux_test_{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();

        let partial = tmp.join("sample.partial.mkv");
        let final_mp4 = tmp.join("sample.mp4");
        let audio_asc = [0x11u8, 0x90u8]; // AAC-LC 48kHz stereo

        let mut muxer = MkvMuxer::open(
            &partial,
            VideoCodec::H264,
            16,
            16,
            60,
            &synthetic_h264_sps_pps(),
            2,
            48_000,
            192_000,
            &audio_asc,
        )
        .unwrap();

        let idr = synthetic_h264_idr();
        let aac = synthetic_aac_frame();
        for i in 0..10i64 {
            let pts = i * 166_667;
            muxer
                .write_video(&idr, pts, pts, 166_667, i % 5 == 0)
                .unwrap();
            muxer.write_audio(0, &aac, pts, 213_333).unwrap();
            muxer.write_audio(1, &aac, pts, 213_333).unwrap();
        }
        let bytes = muxer.flush().unwrap();
        assert!(bytes > 0);
        muxer.close().unwrap();

        let probe = atomic_remux_publish(&partial, &final_mp4, false).unwrap();
        assert_eq!(probe.video_streams, 1);
        assert_eq!(probe.audio_streams, 2);
        assert!(final_mp4.is_file());

        fs::write(tmp.join("broken.mp4"), b"invalid media").unwrap();
        fs::copy(&final_mp4, tmp.join(".sample.tmp.mp4")).unwrap();
        let listings = list_recordings(&tmp, None).unwrap();
        assert_eq!(listings.len(), 2);
        let mp4 = listings
            .iter()
            .find(|file| file.file_name == "sample.mp4")
            .unwrap();
        assert_eq!((mp4.width, mp4.height), (16, 16));
        assert_eq!(mp4.size_bytes, fs::metadata(&final_mp4).unwrap().len());
        assert!(mp4.duration_ms > 0);
        assert!(mp4.modified_epoch_ms > 0);
        assert!(!mp4.is_partial_recoverable);
        assert!(
            listings
                .iter()
                .any(|file| file.file_name == "sample.partial.mkv" && file.is_partial_recoverable)
        );
        let inactive = list_recordings(&tmp, Some(&partial)).unwrap();
        assert_eq!(inactive.len(), 1);
        assert_eq!(inactive[0].file_name, "sample.mp4");

        // Simulate crash: copy partial MKV and append trailing garbage bytes, write manifest, recover.
        let crash_dir = tmp.join("crash");
        fs::create_dir_all(&crash_dir).unwrap();
        let crash_partial = crash_dir.join("crashed.partial.mkv");
        let mut raw = fs::read(&partial).unwrap();
        // Truncate last 8 bytes and add junk to mimic unclosed trailer / half-written tail
        raw.truncate(raw.len().saturating_sub(8));
        raw.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        fs::write(&crash_partial, &raw).unwrap();

        let manifest = SessionManifest {
            protocol_version: 1,
            session_id: Uuid::new_v4(),
            state: SessionState::Recording,
            partial_mkv_path: crash_partial.to_string_lossy().into_owned(),
            target_mp4_path: crash_dir.join("crashed.mp4").to_string_lossy().into_owned(),
            codec: VideoCodec::H264,
            fps: 60,
            width: 16,
            height: 16,
            has_system_audio: true,
            has_mic_audio: true,
            sample_rate: 48_000,
            last_committed_pts_ms: 1000,
            last_committed_bytes: bytes,
            coordinate_convention: CoordinateConvention {
                source_bounds: [0, 0, 16, 16],
                dpi_scale: 1.0,
                canvas_size: [16, 16],
                timebase: "qpc_100ns".to_string(),
            },
            sidecar_path: None,
        };
        write_manifest_atomic(&manifest_path_for_partial(&crash_partial), &manifest).unwrap();

        let outcomes = recover_directory(&crash_dir).unwrap();
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].output_mp4_path.is_file());
        assert_eq!(outcomes[0].probe.video_streams, 1);
        assert_eq!(outcomes[0].probe.audio_streams, 2);

        let _ = fs::remove_dir_all(&tmp);
    }
}
