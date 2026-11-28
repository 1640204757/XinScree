use anyhow::{Context, Result, anyhow, bail};
use recording_protocol::{EncoderInfo, VideoCodec};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    AACMFTEncoder, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, CODECAPI_AVLowLatencyMode,
    ICodecAPI, IMFActivate, IMFMediaBuffer, IMFMediaEventGenerator, IMFTransform,
    IMFDXGIDeviceManager, METransformHaveOutput, METransformNeedInput,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION,
    MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_USER_DATA, MF_SA_D3D11_AWARE,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFAudioFormat_AAC, MFAudioFormat_PCM,
    MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Audio, MFMediaType_Video, MFShutdown, MFStartup, MFTEnumEx,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFSTARTUP_NOSOCKET, eAVEncCommonRateControlMode_CBR,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

pub struct MfSessionGuard;

impl MfSessionGuard {
    pub fn startup() -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)?;
        }
        Ok(Self)
    }
}

impl Drop for MfSessionGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}

fn codec_subtype(codec: VideoCodec) -> GUID {
    match codec {
        VideoCodec::H264 => MFVideoFormat_H264,
        VideoCodec::Hevc => MFVideoFormat_HEVC,
    }
}

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn read_activate_name(act: &IMFActivate) -> String {
    unsafe {
        if let Ok(len) = act.GetStringLength(&MFT_FRIENDLY_NAME_Attribute) {
            let mut buf = vec![0u16; (len as usize) + 1];
            if act
                .GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None)
                .is_ok()
            {
                let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                return String::from_utf16_lossy(&buf[..end]);
            }
        }
        "Hardware Video Encoder".to_string()
    }
}

pub fn enumerate_hardware_video_encoders() -> Result<Vec<EncoderInfo>> {
    let _mf = MfSessionGuard::startup()?;
    let mut out = Vec::new();
    for codec in [VideoCodec::H264, VideoCodec::Hevc] {
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: codec_subtype(codec),
        };
        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                Some(&out_info),
                &mut activates_ptr,
                &mut count,
            )?;
        }
        if !activates_ptr.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(activates_ptr, count as usize) };
            for act_opt in slice {
                if let Some(act) = act_opt {
                    out.push(EncoderInfo {
                        codec,
                        name: read_activate_name(act),
                        hardware: true,
                    });
                }
            }
            unsafe {
                for slot in std::slice::from_raw_parts_mut(activates_ptr, count as usize) {
                    std::ptr::drop_in_place(slot);
                }
                CoTaskMemFree(Some(activates_ptr as *const _));
            }
        }
    }
    Ok(out)
}

pub fn extract_annexb_parameter_sets(codec: VideoCodec, bitstream: &[u8]) -> Vec<u8> {
    let mut start_codes = Vec::new();
    let mut i = 0usize;
    while i + 3 <= bitstream.len() {
        if i + 4 <= bitstream.len()
            && bitstream[i] == 0
            && bitstream[i + 1] == 0
            && bitstream[i + 2] == 0
            && bitstream[i + 3] == 1
        {
            start_codes.push((i, i + 4));
            i += 4;
        } else if bitstream[i] == 0 && bitstream[i + 1] == 0 && bitstream[i + 2] == 1 {
            start_codes.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }

    let mut out = Vec::new();
    for (idx, &(_, nal_start)) in start_codes.iter().enumerate() {
        let nal_end = if idx + 1 < start_codes.len() {
            start_codes[idx + 1].0
        } else {
            bitstream.len()
        };
        if nal_start >= nal_end {
            continue;
        }
        let nal = &bitstream[nal_start..nal_end];
        let is_param = match codec {
            VideoCodec::H264 => {
                let ntype = nal[0] & 0x1F;
                ntype == 7 || ntype == 8
            }
            VideoCodec::Hevc => {
                let ntype = (nal[0] >> 1) & 0x3F;
                matches!(ntype, 32 | 33 | 34)
            }
        };
        if is_param {
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0x01]);
            out.extend_from_slice(nal);
        }
    }
    out
}

pub struct EncodedVideoPacket {
    pub data: Vec<u8>,
    pub pts_100ns: i64,
    pub dts_100ns: i64,
    pub duration_100ns: i64,
    pub is_keyframe: bool,
}

pub struct MfVideoEncoder {
    transform: IMFTransform,
    event_gen: IMFMediaEventGenerator,
    _device_manager: IMFDXGIDeviceManager,
    pub encoder_name: String,
    pub extradata: Vec<u8>,
    pub provider_allocates_samples: bool,
    pub frame_duration_100ns: i64,
}

unsafe impl Send for MfVideoEncoder {}

impl MfVideoEncoder {
    pub fn new(
        d3d11_device: &ID3D11Device,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        gop_seconds: u32,
    ) -> Result<Self> {
        let out_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: codec_subtype(codec),
        };
        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                None,
                Some(&out_info),
                &mut activates_ptr,
                &mut count,
            )?;
        }

        if activates_ptr.is_null() || count == 0 {
            bail!("No hardware {:?} Media Foundation encoder found", codec);
        }

        let mut selected: Option<(IMFTransform, String)> = None;
        unsafe {
            let slice = std::slice::from_raw_parts(activates_ptr, count as usize);
            for act_opt in slice {
                let Some(act) = act_opt else {
                    continue;
                };
                let name = read_activate_name(act);
                if let Ok(transform) = act.ActivateObject::<IMFTransform>() {
                    selected = Some((transform, name));
                    break;
                }
            }
            for slot in std::slice::from_raw_parts_mut(activates_ptr, count as usize) {
                std::ptr::drop_in_place(slot);
            }
            CoTaskMemFree(Some(activates_ptr as *const _));
        }

        let (transform, encoder_name) =
            selected.ok_or_else(|| anyhow!("Failed to activate any hardware video encoder MFT"))?;

        // Unlock Async MFT if supported
        unsafe {
            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                let d3d_aware = attrs.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0);
                if d3d_aware == 0 {
                    bail!("Hardware MFT '{encoder_name}' is not D3D11-aware");
                }
            }
        }

        // Bind D3D11 device manager so GPU NV12 textures enter MFT with zero CPU copy.
        let mut reset_token = 0u32;
        let mut device_manager: Option<IMFDXGIDeviceManager> = None;
        unsafe {
            MFCreateDXGIDeviceManager(&mut reset_token, &mut device_manager)?;
        }
        let device_manager =
            device_manager.ok_or_else(|| anyhow!("MFCreateDXGIDeviceManager returned null"))?;
        unsafe {
            device_manager.ResetDevice(d3d11_device, reset_token)?;
            let raw_mgr = device_manager.as_raw();
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, raw_mgr as usize)?;
        }

        // Configure ICodecAPI properties before media types where supported.
        let gop_frames = (fps.max(1) * gop_seconds.max(1)).max(1);
        let auto_bitrate = if bitrate_bps > 0 {
            bitrate_bps
        } else {
            let pixels_per_sec = (width as u64) * (height as u64) * (fps as u64);
            let target = ((pixels_per_sec as f64) * 0.08) as u32;
            target.clamp(8_000_000, 60_000_000)
        };
        if let Ok(codec_api) = transform.cast::<ICodecAPI>() {
            unsafe {
                let _ = codec_api.SetValue(
                    &CODECAPI_AVEncCommonRateControlMode,
                    &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
                );
                let _ = codec_api.SetValue(
                    &CODECAPI_AVEncCommonMeanBitRate,
                    &VARIANT::from(auto_bitrate),
                );
                let _ = codec_api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(gop_frames));
                let _ =
                    codec_api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
                let _ = codec_api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            }
        }

        // Set output media type first (required by hardware video encoders).
        let out_type = unsafe { MFCreateMediaType()? };
        unsafe {
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &codec_subtype(codec))?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, auto_bitrate)?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
            transform
                .SetOutputType(0, &out_type, 0)
                .with_context(|| format!("SetOutputType failed on {encoder_name}"))?;
        }

        // Set input media type (NV12).
        let in_type = unsafe { MFCreateMediaType()? };
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
            in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))?;
            transform
                .SetInputType(0, &in_type, 0)
                .with_context(|| format!("SetInputType(NV12) failed on {encoder_name}"))?;
        }

        // Read sequence header extradata if provided by MFT.
        let mut extradata = Vec::new();
        if let Ok(actual_out) = unsafe { transform.GetOutputCurrentType(0) } {
            if let Ok(len) = unsafe { actual_out.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) } {
                if len > 0 {
                    let mut buf = vec![0u8; len as usize];
                    if unsafe { actual_out.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None) }.is_ok()
                    {
                        extradata = buf;
                    }
                }
            }
        }

        let out_stream_info = unsafe { transform.GetOutputStreamInfo(0)? };
        let provider_allocates_samples =
            (out_stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;

        let event_gen: IMFMediaEventGenerator = transform.cast()?;
        unsafe {
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }

        Ok(Self {
            transform,
            event_gen,
            _device_manager: device_manager,
            encoder_name,
            extradata,
            provider_allocates_samples,
            frame_duration_100ns: (10_000_000i64 / fps.max(1) as i64).max(1),
        })
    }

    pub fn encode_texture(
        &mut self,
        nv12_texture: &ID3D11Texture2D,
        pts_100ns: i64,
        duration_100ns: i64,
    ) -> Result<Vec<EncodedVideoPacket>> {
        let mut packets = Vec::new();
        let mut submitted = false;

        while !submitted {
            let ev = unsafe {
                self.event_gen
                    .GetEvent(Default::default())
                    .context("video MFT GetEvent")?
            };
            let ev_type = unsafe { ev.GetType().context("video MFT ev.GetType")? };
            if ev_type == METransformNeedInput.0 as u32 {
                let sample = unsafe { MFCreateSample().context("MFCreateSample")? };
                let buf: IMFMediaBuffer = unsafe {
                    MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_texture, 0, false)
                        .context("MFCreateDXGISurfaceBuffer")?
                };
                unsafe {
                    sample.AddBuffer(&buf).context("sample.AddBuffer")?;
                    sample.SetSampleTime(pts_100ns).context("sample.SetSampleTime")?;
                    sample
                        .SetSampleDuration(duration_100ns)
                        .context("sample.SetSampleDuration")?;
                    self.transform
                        .ProcessInput(0, &sample, 0)
                        .context("video MFT ProcessInput")?;
                }
                submitted = true;
            } else if ev_type == METransformHaveOutput.0 as u32 {
                if let Some(pkt) = self.pull_output().context("video MFT pull_output")? {
                    packets.push(pkt);
                }
            }
        }

        Ok(packets)
    }

    pub fn drain(&mut self) -> Result<Vec<EncodedVideoPacket>> {
        let mut packets = Vec::new();
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }

        loop {
            let Ok(ev) = (unsafe { self.event_gen.GetEvent(Default::default()) }) else {
                break;
            };
            let Ok(ev_type) = (unsafe { ev.GetType() }) else {
                break;
            };
            if ev_type == METransformHaveOutput.0 as u32 {
                if let Some(pkt) = self.pull_output()? {
                    packets.push(pkt);
                }
            } else if ev_type == windows::Win32::Media::MediaFoundation::METransformDrainComplete.0 as u32 {
                break;
            }
        }
        Ok(packets)
    }

    fn pull_output(&mut self) -> Result<Option<EncodedVideoPacket>> {
        for _attempt in 0..3 {
            let sample_opt = if self.provider_allocates_samples {
                None
            } else {
                let s = unsafe { MFCreateSample()? };
                let buf = unsafe { MFCreateMemoryBuffer(4 * 1024 * 1024)? };
                unsafe { s.AddBuffer(&buf)? };
                Some(s)
            };

            let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(sample_opt),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let rc = unsafe { self.transform.ProcessOutput(0, &mut out_buf, &mut status) };
            let [first] = out_buf;
            let sample_taken = std::mem::ManuallyDrop::into_inner(first.pSample);
            let _events_taken = std::mem::ManuallyDrop::into_inner(first.pEvents);

            if let Err(err) = rc {
                if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    return Ok(None);
                }
                if err.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    unsafe {
                        let new_type = self
                            .transform
                            .GetOutputAvailableType(0, 0)
                            .context("video GetOutputAvailableType(0,0)")?;
                        self.transform
                            .SetOutputType(0, &new_type, 0)
                            .context("video SetOutputType after STREAM_CHANGE")?;
                        if let Ok(len) = new_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                            if len > 0 {
                                let mut buf = vec![0u8; len as usize];
                                if new_type.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None).is_ok() {
                                    self.extradata = buf;
                                }
                            }
                        }
                    }
                    // On an Async MFT, never call ProcessOutput again until the next METransformHaveOutput event.
                    return Ok(None);
                }
                return Err(err).context("video ProcessOutput");
            }

            let Some(sample) = sample_taken else {
                return Ok(None);
            };

            let pts = unsafe { sample.GetSampleTime().unwrap_or(0) };
            let dur = unsafe { sample.GetSampleDuration().unwrap_or(self.frame_duration_100ns) };
            let clean_point = unsafe {
                sample
                    .GetUINT32(&windows::Win32::Media::MediaFoundation::MFSampleExtension_CleanPoint)
                    .unwrap_or(0)
            } != 0;

            let buf = unsafe { sample.ConvertToContiguousBuffer()? };
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len = 0u32;
            unsafe {
                buf.Lock(&mut ptr, None, Some(&mut cur_len))?;
            }
            let data = if !ptr.is_null() && cur_len > 0 {
                unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }.to_vec()
            } else {
                Vec::new()
            };
            unsafe {
                let _ = buf.Unlock();
            }

            if data.is_empty() {
                return Ok(None);
            }

            return Ok(Some(EncodedVideoPacket {
                data,
                pts_100ns: pts,
                dts_100ns: pts,
                duration_100ns: dur,
                is_keyframe: clean_point,
            }));
        }
        Ok(None)
    }
}

pub struct EncodedAudioPacket {
    pub data: Vec<u8>,
    pub pts_100ns: i64,
    pub duration_100ns: i64,
}

pub struct MfAudioEncoder {
    transform: IMFTransform,
    pub extradata: Vec<u8>,
    pending_pcm: Vec<i16>,
    next_pts_100ns: i64,
    started_pts: bool,
}

unsafe impl Send for MfAudioEncoder {}

impl MfAudioEncoder {
    pub fn new(sample_rate: u32, bitrate_bps: u32) -> Result<Self> {
        let transform: IMFTransform =
            unsafe { CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)? };

        let in_type = unsafe { MFCreateMediaType()? };
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
            in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            in_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, sample_rate * 4)?;
            transform.SetInputType(0, &in_type, 0)?;
        }

        let out_type = unsafe { MFCreateMediaType()? };
        unsafe {
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
            out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            out_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate_bps / 8)?;
            out_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            out_type.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
            transform.SetOutputType(0, &out_type, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }

        let mut asc = vec![0x11u8, 0x90u8]; // fallback AAC-LC 48kHz stereo
        if let Ok(actual_out) = unsafe { transform.GetOutputCurrentType(0) } {
            if let Ok(len) = unsafe { actual_out.GetBlobSize(&MF_MT_USER_DATA) } {
                if len >= 14 {
                    let mut blob = vec![0u8; len as usize];
                    if unsafe { actual_out.GetBlob(&MF_MT_USER_DATA, &mut blob, None) }.is_ok() {
                        asc = blob[12..].to_vec();
                    }
                }
            }
        }

        Ok(Self {
            transform,
            extradata: asc,
            pending_pcm: Vec::with_capacity(4096),
            next_pts_100ns: 0,
            started_pts: false,
        })
    }

    pub fn encode_pcm(&mut self, pcm_i16_stereo: &[i16], chunk_pts_100ns: i64) -> Result<Vec<EncodedAudioPacket>> {
        if !self.started_pts {
            self.next_pts_100ns = chunk_pts_100ns;
            self.started_pts = true;
        }
        self.pending_pcm.extend_from_slice(pcm_i16_stereo);

        let mut out_packets = Vec::new();
        // Feed 1024 stereo frames (2048 i16 samples = 4096 bytes) per AAC frame.
        const SAMPLES_PER_FRAME: usize = 1024 * 2;
        const FRAME_DUR_100NS: i64 = 213_333;

        while self.pending_pcm.len() >= SAMPLES_PER_FRAME {
            let chunk: Vec<i16> = self.pending_pcm.drain(..SAMPLES_PER_FRAME).collect();
            let byte_len = (chunk.len() * 2) as u32;
            let buf = unsafe { MFCreateMemoryBuffer(byte_len)? };
            let mut ptr: *mut u8 = std::ptr::null_mut();
            unsafe {
                buf.Lock(&mut ptr, None, None)?;
                std::ptr::copy_nonoverlapping(chunk.as_ptr() as *const u8, ptr, byte_len as usize);
                buf.Unlock()?;
                buf.SetCurrentLength(byte_len)?;
            }
            let sample = unsafe { MFCreateSample()? };
            unsafe {
                sample.AddBuffer(&buf)?;
                sample.SetSampleTime(self.next_pts_100ns)?;
                sample.SetSampleDuration(FRAME_DUR_100NS)?;
                self.transform.ProcessInput(0, &sample, 0)?;
            }
            self.next_pts_100ns += FRAME_DUR_100NS;
            self.drain_available_outputs(&mut out_packets)?;
        }
        Ok(out_packets)
    }

    pub fn drain(&mut self) -> Result<Vec<EncodedAudioPacket>> {
        let mut out_packets = Vec::new();
        if !self.pending_pcm.is_empty() {
            while self.pending_pcm.len() < 1024 * 2 {
                self.pending_pcm.push(0);
            }
            let pts = self.next_pts_100ns;
            let remaining = std::mem::take(&mut self.pending_pcm);
            out_packets.extend(self.encode_pcm(&remaining, pts)?);
        }
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
        }
        self.drain_available_outputs(&mut out_packets)?;
        Ok(out_packets)
    }

    fn drain_available_outputs(&self, out_packets: &mut Vec<EncodedAudioPacket>) -> Result<()> {
        loop {
            let sample = unsafe { MFCreateSample()? };
            let buf = unsafe { MFCreateMemoryBuffer(8192)? };
            unsafe { sample.AddBuffer(&buf)? };

            let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(Some(sample)),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            let rc = unsafe { self.transform.ProcessOutput(0, &mut out_buf, &mut status) };
            let [first] = out_buf;
            let sample_taken = std::mem::ManuallyDrop::into_inner(first.pSample);
            let _events_taken = std::mem::ManuallyDrop::into_inner(first.pEvents);

            if let Err(err) = rc {
                if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    break;
                }
                if err.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    unsafe {
                        let new_type = self
                            .transform
                            .GetOutputAvailableType(0, 0)
                            .context("audio GetOutputAvailableType(0,0)")?;
                        self.transform
                            .SetOutputType(0, &new_type, 0)
                            .context("audio SetOutputType after STREAM_CHANGE")?;
                    }
                    continue;
                }
                return Err(err).context("audio ProcessOutput");
            }

            let Some(sample_out) = sample_taken else {
                break;
            };
            let pts = unsafe { sample_out.GetSampleTime().unwrap_or(0) };
            let dur = unsafe { sample_out.GetSampleDuration().unwrap_or(213_333) };
            let cbuf = unsafe { sample_out.ConvertToContiguousBuffer()? };
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut cur_len = 0u32;
            unsafe {
                cbuf.Lock(&mut ptr, None, Some(&mut cur_len))?;
            }
            if !ptr.is_null() && cur_len > 0 {
                let data = unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }.to_vec();
                out_packets.push(EncodedAudioPacket {
                    data,
                    pts_100ns: pts,
                    duration_100ns: dur,
                });
            }
            unsafe {
                let _ = cbuf.Unlock();
            }
        }
        Ok(())
    }
}
