use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::UNIX_EPOCH;

use windows::core::{BSTR, PCWSTR};
use windows::Win32::Media::MediaFoundation::{
    CLSID_VideoProcessorMFT, IMFAttributes, IMFMediaType, IMFSample, IMFSinkWriter,
    IMFSourceReader, IMFTransform, MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFCreateSinkWriterFromURL, MFCreateSourceReaderFromURL, MFMediaType_Video,
    MFStartup, MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFSTARTUP_NOSOCKET, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE,
    MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_PIXEL_ASPECT_RATIO,
    MF_MT_SUBTYPE, MF_PD_DURATION, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE, MF_VERSION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

use crate::config::{config_dir, validate_local_video_path};

const MAX_W: u32 = 1920;
const MAX_H: u32 = 1080;
const TARGET_BITRATE: u32 = 8_000_000; // 8 Mbps H.264 1080p
const MF_E_TRANSFORM_NEED_MORE_INPUT: i32 = 0xC00D_6D72_u32 as i32;

static MF_INIT: Once = Once::new();

fn ensure_mf() {
    MF_INIT.call_once(|| unsafe {
        let _ = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET);
    });
}

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn unpack_u32_pair(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, (v & 0xFFFF_FFFF) as u32)
}

pub fn target_dimensions(w: u32, h: u32, max_w: u32, max_h: u32) -> Option<(u32, u32)> {
    if w == 0 || h == 0 {
        return None;
    }
    if w <= max_w && h <= max_h {
        return None;
    }
    let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    let mut nw = ((w as f64 * scale).round() as u32).max(2);
    let mut nh = ((h as f64 * scale).round() as u32).max(2);
    if nw % 2 != 0 {
        nw = nw.saturating_sub(1).max(2);
    }
    if nh % 2 != 0 {
        nh = nh.saturating_sub(1).max(2);
    }
    Some((nw, nh))
}

pub fn optimized_output_path(input: &Path) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    input.to_string_lossy().to_ascii_lowercase().hash(&mut hasher);
    if let Ok(meta) = std::fs::metadata(input) {
        meta.len().hash(&mut hasher);
        if let Ok(mtime) = meta.modified() {
            if let Ok(dur) = mtime.duration_since(UNIX_EPOCH) {
                dur.as_secs().hash(&mut hasher);
            }
        }
    }
    let hash = hasher.finish();
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper");
    let clean_stem: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    config_dir()
        .join("optimized")
        .join(format!("{clean_stem}_{hash:08x}_1080p.mp4"))
}

pub fn probe_video_resolution(path: &Path) -> Option<(u32, u32)> {
    let safe = validate_local_video_path(path).ok()?;
    ensure_mf();
    unsafe {
        let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Option<(u32, u32)> {
            let url = BSTR::from(safe.to_string_lossy().as_ref());
            let reader: IMFSourceReader =
                MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), None).ok()?;
            let mt: IMFMediaType = reader
                .GetNativeMediaType(MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32, 0)
                .ok()?;
            let packed = mt.GetUINT64(&MF_MT_FRAME_SIZE).ok()?;
            Some(unpack_u32_pair(packed))
        })();
        if com_hr.is_ok() {
            CoUninitialize();
        }
        res
    }
}

/// Downscale any >1080p local video to a crisp 1080p H.264 MP4 using native
/// Windows Media Foundation (`IMFSourceReader` -> `VideoProcessorMFT` -> `IMFSinkWriter`).
/// Zero external binaries (no ffmpeg). Returns cached output path if already built.
pub fn transcode_to_1080p(
    input: &Path,
    mut on_progress: impl FnMut(f32),
) -> Result<PathBuf, String> {
    let safe_in = validate_local_video_path(input)?;
    let out_path = optimized_output_path(&safe_in);
    if out_path.is_file() {
        on_progress(1.0);
        return Ok(out_path);
    }

    let (src_w, src_h) =
        probe_video_resolution(&safe_in).ok_or("could not read source video resolution")?;
    let Some((dst_w, dst_h)) = target_dimensions(src_w, src_h, MAX_W, MAX_H) else {
        on_progress(1.0);
        return Ok(safe_in);
    };

    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create optimized dir: {e}"))?;
    }
    let tmp_path = out_path.with_extension("tmp.mp4");
    let _ = std::fs::remove_file(&tmp_path);

    ensure_mf();
    let res = unsafe {
        let com_hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        let inner = run_transcode(&safe_in, &tmp_path, dst_w, dst_h, &mut on_progress);
        if com_hr.is_ok() {
            CoUninitialize();
        }
        inner
    };

    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    std::fs::rename(&tmp_path, &out_path)
        .map_err(|e| format!("failed to finalize optimized file: {e}"))?;
    on_progress(1.0);
    Ok(out_path)
}

unsafe fn drain_scaler(
    scaler: &IMFTransform,
    writer: &IMFSinkWriter,
    sink_stream: u32,
    provides_samples: bool,
    alloc_size: u32,
    fallback_ts: i64,
    fallback_dur: i64,
) -> Result<(), String> {
    loop {
        let allocated_sample: Option<IMFSample> = if provides_samples {
            None
        } else {
            let s = MFCreateSample().map_err(|e| format!("MFCreateSample: {e}"))?;
            let buf = MFCreateMemoryBuffer(alloc_size)
                .map_err(|e| format!("MFCreateMemoryBuffer: {e}"))?;
            s.AddBuffer(&buf).map_err(|e| format!("AddBuffer: {e}"))?;
            Some(s)
        };

        let mut out_data = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(allocated_sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;

        match scaler.ProcessOutput(0, &mut out_data, &mut status) {
            Ok(()) => {
                // Take ownership of the sample (either MFT-provided or our allocated one).
                let out_sample = ManuallyDrop::take(&mut out_data[0].pSample);
                let _events = ManuallyDrop::take(&mut out_data[0].pEvents);
                if let Some(s) = out_sample {
                    if s.GetSampleTime().is_err() && fallback_ts >= 0 {
                        let _ = s.SetSampleTime(fallback_ts);
                    }
                    if s.GetSampleDuration().is_err() && fallback_dur > 0 {
                        let _ = s.SetSampleDuration(fallback_dur);
                    }
                    writer
                        .WriteSample(sink_stream, &s)
                        .map_err(|e| format!("WriteSample failed: {e}"))?;
                }
            }
            Err(e) => {
                // Drop owned COM refs cleanly on NEED_MORE_INPUT or error.
                let _ = ManuallyDrop::take(&mut out_data[0].pSample);
                let _ = ManuallyDrop::take(&mut out_data[0].pEvents);
                if e.code().0 == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    return Ok(());
                }
                return Err(format!("VideoProcessorMFT::ProcessOutput failed: {e}"));
            }
        }
    }
}

unsafe fn run_transcode(
    input: &Path,
    tmp_out: &Path,
    dst_w: u32,
    dst_h: u32,
    on_progress: &mut impl FnMut(f32),
) -> Result<(), String> {
    let mut reader_attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut reader_attrs, 1)
        .map_err(|e| format!("MFCreateAttributes failed: {e}"))?;
    let reader_attrs = reader_attrs.ok_or("MFCreateAttributes returned null")?;
    let _ = reader_attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);

    let in_url = BSTR::from(input.to_string_lossy().as_ref());
    let reader: IMFSourceReader =
        MFCreateSourceReaderFromURL(PCWSTR(in_url.as_ptr()), &reader_attrs)
            .map_err(|e| format!("MFCreateSourceReaderFromURL failed: {e}"))?;

    let stream_idx = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let native_mt = reader
        .GetNativeMediaType(stream_idx, 0)
        .map_err(|e| format!("GetNativeMediaType failed: {e}"))?;

    let (fps_num, fps_den) = native_mt
        .GetUINT64(&MF_MT_FRAME_RATE)
        .map(unpack_u32_pair)
        .unwrap_or((30, 1));
    let (fps_num, fps_den) = if fps_num == 0 || fps_den == 0 {
        (30, 1)
    } else if fps_num / fps_den > 60 {
        (60, 1)
    } else {
        (fps_num, fps_den)
    };

    let duration_100ns = reader
        .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        .ok()
        .map(|pv| {
            let bytes = std::slice::from_raw_parts(&pv as *const _ as *const u8, 16);
            let vt = u16::from_le_bytes([bytes[0], bytes[1]]);
            if vt == 20 || vt == 21 {
                u64::from_le_bytes([
                    bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14],
                    bytes[15],
                ])
            } else {
                0
            }
        })
        .unwrap_or(0);

    // 1. SourceReader outputs NATIVE-resolution NV12 (no resize requested from SourceReader!).
    let reader_req_mt =
        MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(reader) failed: {e}"))?;
    reader_req_mt
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| format!("reader major: {e}"))?;
    reader_req_mt
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
        .map_err(|e| format!("reader subtype: {e}"))?;
    reader
        .SetCurrentMediaType(stream_idx, None, &reader_req_mt)
        .map_err(|e| format!("SetCurrentMediaType(native NV12) failed: {e}"))?;
    let reader_cur_mt = reader
        .GetCurrentMediaType(stream_idx)
        .map_err(|e| format!("GetCurrentMediaType failed: {e}"))?;

    // 2. VideoProcessorMFT scales native NV12 -> target 1080p NV12.
    let scaler: IMFTransform =
        CoCreateInstance(&CLSID_VideoProcessorMFT, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance(VideoProcessorMFT) failed: {e}"))?;
    scaler
        .SetInputType(0, &reader_cur_mt, 0)
        .map_err(|e| format!("VideoProcessorMFT::SetInputType failed: {e}"))?;

    let scaled_mt =
        MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(scaled) failed: {e}"))?;
    scaled_mt
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| format!("scaled major: {e}"))?;
    scaled_mt
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
        .map_err(|e| format!("scaled subtype: {e}"))?;
    scaled_mt
        .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(dst_w, dst_h))
        .map_err(|e| format!("scaled frame size: {e}"))?;
    scaled_mt
        .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps_num, fps_den))
        .map_err(|e| format!("scaled frame rate: {e}"))?;
    scaled_mt
        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
        .map_err(|e| format!("scaled interlace: {e}"))?;
    scaled_mt
        .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
        .map_err(|e| format!("scaled par: {e}"))?;

    scaler
        .SetOutputType(0, &scaled_mt, 0)
        .map_err(|e| format!("VideoProcessorMFT::SetOutputType({dst_w}x{dst_h}) failed: {e}"))?;

    let out_info = scaler
        .GetOutputStreamInfo(0)
        .map_err(|e| format!("GetOutputStreamInfo failed: {e}"))?;
    let provides_samples =
        (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
    let nv12_size = dst_w.saturating_mul(dst_h).saturating_mul(3) / 2;
    let alloc_size = out_info.cbSize.max(nv12_size);

    let _ = scaler.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0);
    let _ = scaler.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);

    // 3. SinkWriter encodes 1080p NV12 -> 1080p H.264 MP4.
    let mut writer_attrs: Option<IMFAttributes> = None;
    MFCreateAttributes(&mut writer_attrs, 1)
        .map_err(|e| format!("MFCreateAttributes(writer) failed: {e}"))?;
    let writer_attrs = writer_attrs.ok_or("MFCreateAttributes(writer) returned null")?;
    let _ = writer_attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);

    let out_url = BSTR::from(tmp_out.to_string_lossy().as_ref());
    let writer: IMFSinkWriter =
        MFCreateSinkWriterFromURL(PCWSTR(out_url.as_ptr()), None, &writer_attrs)
            .map_err(|e| format!("MFCreateSinkWriterFromURL failed: {e}"))?;

    let enc_out_mt =
        MFCreateMediaType().map_err(|e| format!("MFCreateMediaType(enc) failed: {e}"))?;
    enc_out_mt
        .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
        .map_err(|e| format!("enc major: {e}"))?;
    enc_out_mt
        .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
        .map_err(|e| format!("enc subtype: {e}"))?;
    enc_out_mt
        .SetUINT32(&MF_MT_AVG_BITRATE, TARGET_BITRATE)
        .map_err(|e| format!("enc bitrate: {e}"))?;
    enc_out_mt
        .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
        .map_err(|e| format!("enc interlace: {e}"))?;
    enc_out_mt
        .SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(dst_w, dst_h))
        .map_err(|e| format!("enc frame size: {e}"))?;
    enc_out_mt
        .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps_num, fps_den))
        .map_err(|e| format!("enc frame rate: {e}"))?;
    enc_out_mt
        .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
        .map_err(|e| format!("enc par: {e}"))?;

    let sink_stream = writer
        .AddStream(&enc_out_mt)
        .map_err(|e| format!("IMFSinkWriter::AddStream failed: {e}"))?;
    writer
        .SetInputMediaType(sink_stream, &scaled_mt, None)
        .map_err(|e| format!("IMFSinkWriter::SetInputMediaType failed: {e}"))?;
    writer
        .BeginWriting()
        .map_err(|e| format!("IMFSinkWriter::BeginWriting failed: {e}"))?;

    let mut last_pct = -1i32;
    loop {
        let mut flags = 0u32;
        let mut timestamp = 0i64;
        let mut sample = None;
        reader
            .ReadSample(
                stream_idx,
                0,
                None,
                Some(&mut flags),
                Some(&mut timestamp),
                Some(&mut sample),
            )
            .map_err(|e| format!("ReadSample failed: {e}"))?;

        if (flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32) != 0 {
            break;
        }
        if let Some(s) = sample {
            let dur = s.GetSampleDuration().unwrap_or(0);
            scaler
                .ProcessInput(0, &s, 0)
                .map_err(|e| format!("VideoProcessorMFT::ProcessInput failed: {e}"))?;
            drain_scaler(
                &scaler,
                &writer,
                sink_stream,
                provides_samples,
                alloc_size,
                timestamp,
                dur,
            )?;

            if duration_100ns > 0 && timestamp >= 0 {
                let frac = (timestamp as f64 / duration_100ns as f64).clamp(0.0, 0.99) as f32;
                let pct = (frac * 100.0) as i32;
                if pct != last_pct {
                    last_pct = pct;
                    on_progress(frac);
                }
            }
        }
    }

    let _ = scaler.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
    let _ = drain_scaler(
        &scaler,
        &writer,
        sink_stream,
        provides_samples,
        alloc_size,
        -1,
        0,
    );

    writer
        .Finalize()
        .map_err(|e| format!("IMFSinkWriter::Finalize failed: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscales_4k_preserving_aspect_and_even_dims() {
        assert_eq!(target_dimensions(3840, 2160, 1920, 1080), Some((1920, 1080)));
        assert_eq!(target_dimensions(1920, 1080, 1920, 1080), None);
        assert_eq!(target_dimensions(1280, 720, 1920, 1080), None);
        let (w, h) = target_dimensions(2561, 1441, 1920, 1080).unwrap();
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
        assert!(w <= 1920 && h <= 1080);
    }

    #[test]
    #[ignore]
    fn transcodes_local_4k_video_to_1080p() {
        let src = Path::new(r"C:\Users\Poseidon\Downloads\dark-samurai-where-winds-meet-moewalls-com.mp4");
        if !src.is_file() {
            return;
        }
        let out = transcode_to_1080p(src, |_| {}).expect("transcode should succeed");
        let res = probe_video_resolution(&out).expect("output should be probeable");
        assert_eq!(res, (1920, 1080));
        let in_mb = std::fs::metadata(src).unwrap().len() as f64 / 1_048_576.0;
        let out_mb = std::fs::metadata(&out).unwrap().len() as f64 / 1_048_576.0;
        println!("Transcoded {in_mb:.2} MB -> {out_mb:.2} MB ({res:?}) at {}", out.display());
    }
}
