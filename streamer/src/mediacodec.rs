//! Android NDK hardware H.264 encoder.
// Modified from ndk-vnrit 0.1.29 (Apache-2.0).

use crate::Args;
use anyhow::{Context, Result};
use std::ffi::c_void;
use vnrit_libyuv::{I420Image, ImageSize, Nv12ImageMut};

type AMediaCodec = c_void;
type AMediaFormat = c_void;

const MC_CONFIGURE_FLAG_ENCODE: u32 = 1;
const MC_COLOR_NV12: i32 = 21;
const MC_AVC_BASELINE: i32 = 1;
const MC_AVC_LEVEL_31: i32 = 0x200;
const MC_TRY_AGAIN: i64 = -1;
const MC_FORMAT_CHANGED: i64 = -2;
const MC_BUFFERS_CHANGED: i64 = -3;
const MC_FLAG_CODEC_CONFIG: u32 = 2;
const MC_FLAG_END_OF_STREAM: u32 = 4;
const MC_FLAG_PARTIAL_FRAME: u32 = 8;

#[repr(C)]
struct McBufferInfo {
    offset: i32,
    size: i32,
    pts: i64,
    flags: u32,
}

struct McApi {
    create: unsafe extern "C" fn(*const u8) -> *mut AMediaCodec,
    get_name: unsafe extern "C" fn(*mut AMediaCodec, *mut *mut libc::c_char) -> i32,
    release_name: unsafe extern "C" fn(*mut AMediaCodec, *mut libc::c_char),
    delete: unsafe extern "C" fn(*mut AMediaCodec) -> i32,
    configure: unsafe extern "C" fn(
        *mut AMediaCodec,
        *const AMediaFormat,
        *mut c_void,
        *mut c_void,
        u32,
    ) -> i32,
    start: unsafe extern "C" fn(*mut AMediaCodec) -> i32,
    stop: unsafe extern "C" fn(*mut AMediaCodec) -> i32,
    flush: unsafe extern "C" fn(*mut AMediaCodec) -> i32,
    deq_in: unsafe extern "C" fn(*mut AMediaCodec, i64) -> i64,
    get_in: unsafe extern "C" fn(*mut AMediaCodec, usize, *mut usize) -> *mut u8,
    queue_in: unsafe extern "C" fn(*mut AMediaCodec, usize, i64, usize, u64, u32) -> i32,
    deq_out: unsafe extern "C" fn(*mut AMediaCodec, *mut McBufferInfo, i64) -> i64,
    get_out: unsafe extern "C" fn(*mut AMediaCodec, usize, *mut usize) -> *mut u8,
    rel_out: unsafe extern "C" fn(*mut AMediaCodec, usize, bool) -> i32,
    get_ofmt: unsafe extern "C" fn(*mut AMediaCodec) -> *mut AMediaFormat,
    set_params: unsafe extern "C" fn(*mut AMediaCodec, *const AMediaFormat) -> i32,
    fmt_new: unsafe extern "C" fn() -> *mut AMediaFormat,
    fmt_del: unsafe extern "C" fn(*mut AMediaFormat),
    fmt_str: unsafe extern "C" fn(*mut AMediaFormat, *const u8, *const u8),
    fmt_i32: unsafe extern "C" fn(*mut AMediaFormat, *const u8, i32),
    fmt_buf: unsafe extern "C" fn(*mut AMediaFormat, *const u8, *mut *mut u8, *mut usize) -> bool,
}

fn load_mc_api() -> anyhow::Result<(*mut c_void, McApi)> {
    let paths = [
        "/system/lib64/libmediandk.so\0",
        "/apex/com.android.media.swcodec/lib64/libmediandk.so\0",
        "/apex/com.android.media/lib64/libmediandk.so\0",
        "/vendor/lib64/libmediandk.so\0",
        "/system/lib/libmediandk.so\0",
        "libmediandk.so\0",
    ];
    let lib = paths.iter().find_map(|p| {
        let h = unsafe { libc::dlopen(p.as_ptr() as *const _, libc::RTLD_LAZY) };
        if h.is_null() { None } else { Some(h) }
    });
    let lib = lib.ok_or_else(|| {
        anyhow::anyhow!("libmediandk.so not found (tried /system/lib64/, /apex/, /vendor/, /system/lib/, default linker)")
    })?;
    macro_rules! sym {
        ($n:literal) => {{
            let p = unsafe { libc::dlsym(lib, concat!($n, "\0").as_ptr() as *const _) };
            if p.is_null() {
                unsafe {
                    libc::dlclose(lib);
                }
                anyhow::bail!("dlsym {} failed", $n);
            }
            unsafe { std::mem::transmute_copy::<*mut c_void, _>(&p) }
        }};
    }
    let api = McApi {
        create: sym!("AMediaCodec_createEncoderByType"),
        get_name: sym!("AMediaCodec_getName"),
        release_name: sym!("AMediaCodec_releaseName"),
        delete: sym!("AMediaCodec_delete"),
        configure: sym!("AMediaCodec_configure"),
        start: sym!("AMediaCodec_start"),
        stop: sym!("AMediaCodec_stop"),
        flush: sym!("AMediaCodec_flush"),
        deq_in: sym!("AMediaCodec_dequeueInputBuffer"),
        get_in: sym!("AMediaCodec_getInputBuffer"),
        queue_in: sym!("AMediaCodec_queueInputBuffer"),
        deq_out: sym!("AMediaCodec_dequeueOutputBuffer"),
        get_out: sym!("AMediaCodec_getOutputBuffer"),
        rel_out: sym!("AMediaCodec_releaseOutputBuffer"),
        get_ofmt: sym!("AMediaCodec_getOutputFormat"),
        set_params: sym!("AMediaCodec_setParameters"),
        fmt_new: sym!("AMediaFormat_new"),
        fmt_del: sym!("AMediaFormat_delete"),
        fmt_str: sym!("AMediaFormat_setString"),
        fmt_i32: sym!("AMediaFormat_setInt32"),
        fmt_buf: sym!("AMediaFormat_getBuffer"),
    };
    Ok((lib, api))
}

/// Debug-only H.264 Annex B validator.
/// Scans for start codes, checks NAL unit types, flags anomalies via log::warn.
#[cfg(debug_assertions)]
fn debug_validate_h264(data: &[u8]) {
    if data.is_empty() {
        log::warn!("[nal] empty frame");
        return;
    }
    let mut pos = 0;
    let mut nal_count = 0;
    let mut has_sps = false;
    let mut has_pps = false;
    let mut has_idr = false;
    while pos + 3 < data.len() {
        // scan for start code
        let sc_len;
        if data[pos] == 0 && data[pos + 1] == 0 && data[pos + 2] == 0 && data[pos + 3] == 1 {
            sc_len = 4;
        } else if data[pos] == 0 && data[pos + 1] == 0 && data[pos + 2] == 1 {
            sc_len = 3;
        } else {
            pos += 1;
            continue;
        }
        let nal_start = pos + sc_len;
        if nal_start >= data.len() {
            break;
        }
        nal_count += 1;
        let nal_type = data[nal_start] & 0x1F;
        match nal_type {
            7 => has_sps = true,
            8 => has_pps = true,
            5 => has_idr = true,
            1 | 6 | 9 | 12 => {} // non-IDR, SEI, AUD, filler
            other => log::warn!("[nal] unexpected type {} at offset {}", other, pos),
        }
        // skip past this NAL to next start code
        let mut end = nal_start;
        while end + 3 < data.len() {
            if (data[end] == 0 && data[end + 1] == 0 && data[end + 2] == 1)
                || (data[end] == 0
                    && data[end + 1] == 0
                    && data[end + 2] == 0
                    && data[end + 3] == 1)
            {
                break;
            }
            end += 1;
        }
        pos = end;
    }
    if nal_count == 0 {
        log::warn!("[nal] no NAL units found");
    }
    if has_idr && (!has_sps || !has_pps) {
        log::warn!("[nal] IDR without SPS/PPS");
    }
}

pub(crate) struct MediaCodecEncoder {
    _lib: *mut c_void,
    api: McApi,
    codec: *mut AMediaCodec,
    width: u32,
    height: u32,
    bitrate_bps: u32,
    last_adjust: std::time::Instant,
    nv12: Vec<u8>,
    csd: Vec<u8>,
    csd_sent: bool,
    pub(crate) output_pts: u64,
    /// Wall-clock base for PTS. Reset on encoder re-creation (new WebRTC session).
    epoch: std::time::Instant,
}

// The encoder is created inside spawn_blocking and stays on that thread.
// codec: *mut is never moved across threads; no Send impl needed.

impl MediaCodecEncoder {
    pub(crate) fn new(args: &Args, width: u32, height: u32) -> Result<Self> {
        let (lib, mc) = load_mc_api()?;
        let bitrate_bps = (args.bitrate as u32) * 1000;
        let framerate = args.framerate as u32;

        let codec = unsafe { (mc.create)("video/avc\0".as_ptr()) };
        if codec.is_null() {
            unsafe {
                libc::dlclose(lib);
            }
            anyhow::bail!("AMediaCodec_createEncoderByType failed");
        }

        let mut name = std::ptr::null_mut();
        unsafe {
            if (mc.get_name)(codec, &mut name) == 0 && !name.is_null() {
                log::info!(
                    "[mcenc] component {}",
                    std::ffi::CStr::from_ptr(name).to_string_lossy()
                );
                (mc.release_name)(codec, name);
            }
        }
        let fmt = unsafe { (mc.fmt_new)() };
        if fmt.is_null() {
            unsafe {
                (mc.delete)(codec);
                libc::dlclose(lib);
            }
            anyhow::bail!("AMediaFormat_new failed");
        }
        let ret = unsafe {
            (mc.fmt_str)(fmt, "mime\0".as_ptr(), "video/avc\0".as_ptr());
            (mc.fmt_i32)(fmt, "width\0".as_ptr(), width as i32);
            (mc.fmt_i32)(fmt, "height\0".as_ptr(), height as i32);
            (mc.fmt_i32)(fmt, "bitrate\0".as_ptr(), bitrate_bps as i32);
            (mc.fmt_i32)(fmt, "frame-rate\0".as_ptr(), framerate as i32);
            (mc.fmt_i32)(fmt, "profile\0".as_ptr(), MC_AVC_BASELINE);
            (mc.fmt_i32)(
                fmt,
                "level\0".as_ptr(),
                if framerate > 35 {
                    0x400
                } else {
                    MC_AVC_LEVEL_31
                },
            );
            (mc.fmt_i32)(fmt, "max-bframes\0".as_ptr(), 0);
            (mc.fmt_i32)(fmt, "i-frame-interval\0".as_ptr(), 1);
            (mc.fmt_i32)(fmt, "color-format\0".as_ptr(), MC_COLOR_NV12);
            (mc.fmt_i32)(fmt, "stride\0".as_ptr(), width as i32);
            (mc.fmt_i32)(fmt, "slice-height\0".as_ptr(), height as i32);
            (mc.fmt_i32)(fmt, "latency\0".as_ptr(), 1);
            (mc.configure)(
                codec,
                fmt,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                MC_CONFIGURE_FLAG_ENCODE,
            )
        };
        unsafe { (mc.fmt_del)(fmt) };
        if ret != 0 {
            unsafe {
                (mc.delete)(codec);
                libc::dlclose(lib);
            }
            anyhow::bail!("AMediaCodec_configure failed: {}", ret);
        }
        if unsafe { (mc.start)(codec) } != 0 {
            unsafe {
                (mc.delete)(codec);
                libc::dlclose(lib);
            }
            anyhow::bail!("AMediaCodec_start failed");
        }

        let y_size = (width * height) as usize;
        let uv_size = ((width / 2) * (height / 2)) as usize;
        log::info!(
            "[mcenc] {}x{}, {}kbps, {}fps",
            width,
            height,
            args.bitrate,
            framerate
        );

        Ok(MediaCodecEncoder {
            codec,
            _lib: lib,
            api: mc,
            width,
            height,
            bitrate_bps,
            last_adjust: std::time::Instant::now(),
            nv12: vec![0u8; y_size + uv_size * 2],
            csd: Vec::with_capacity(256),
            csd_sent: false,
            output_pts: 0,
            epoch: std::time::Instant::now(),
        })
    }

    pub(crate) fn set_bitrate(&mut self, new_bps: u32) -> bool {
        const MIN_GAP: std::time::Duration = std::time::Duration::from_secs(5);
        if self.last_adjust.elapsed() < MIN_GAP {
            return false;
        }
        if (new_bps as i32 - self.bitrate_bps as i32).abs() < 50000 {
            return false;
        }
        let clamped = new_bps.clamp(100_000, 10_000_000);
        let fmt = unsafe { (self.api.fmt_new)() };
        if fmt.is_null() {
            return false;
        }
        let status = unsafe {
            (self.api.fmt_i32)(fmt, "video-bitrate\0".as_ptr(), clamped as i32);
            let status = (self.api.set_params)(self.codec, fmt);
            (self.api.fmt_del)(fmt);
            status
        };
        self.last_adjust = std::time::Instant::now();
        if status != 0 {
            log::warn!("AMediaCodec_setParameters failed: {status}");
            return false;
        }
        let old_bps = self.bitrate_bps;
        self.bitrate_bps = clamped;
        if clamped < old_bps && (old_bps - clamped) > old_bps * 30 / 100 {
            self.force_keyframe();
            log::info!("[mcenc] {}→{}kbps (IDR)", old_bps / 1000, clamped / 1000);
        } else {
            log::info!("[mcenc] {}→{}kbps", old_bps / 1000, clamped / 1000);
        }
        true
    }

    fn flush(&mut self) -> Result<()> {
        let ret = unsafe { (self.api.flush)(self.codec) };
        if ret != 0 {
            anyhow::bail!("AMediaCodec_flush failed: {}", ret);
        }
        Ok(())
    }

    pub(crate) fn force_keyframe(&mut self) {
        let fmt = unsafe { (self.api.fmt_new)() };
        if fmt.is_null() {
            return;
        }
        unsafe {
            (self.api.fmt_i32)(fmt, "request-sync\0".as_ptr(), 0);
            (self.api.set_params)(self.codec, fmt);
            (self.api.fmt_del)(fmt);
        }
        // Reset flag so CSD (SPS/PPS) is prepended to the next output frame.
        // The encoder hardware may or may not include SPS/PPS in the IDR output;
        // prepending our copy is harmless and ensures decoders always have them.
        self.csd_sent = false;
    }

    pub(crate) fn encode(&mut self, i420: &[u8], out: &mut Vec<u8>) -> Result<()> {
        let w = self.width as usize;
        let h = self.height as usize;
        let y_size = w * h;
        let uv_size = (w / 2) * (h / 2);

        // I420 → NV12 via SIMD libyuv
        let src = I420Image {
            y: &i420[..y_size],
            y_stride: w,
            u: &i420[y_size..y_size + uv_size],
            u_stride: w / 2,
            v: &i420[y_size + uv_size..],
            v_stride: w / 2,
        };
        let (nv_y, nv_uv) = self.nv12.split_at_mut(y_size);
        let mut dst = Nv12ImageMut {
            y: nv_y,
            y_stride: w,
            uv: nv_uv,
            uv_stride: w,
        };
        vnrit_libyuv::i420_to_nv12(&src, &mut dst, ImageSize::new(w, h)).context("I420ToNV12")?;

        // PTS from wall-clock; handles frame drops and timing variations naturally.
        let pts = self.epoch.elapsed().as_micros() as u64;

        let idx = unsafe { (self.api.deq_in)(self.codec, 10_000) };
        if idx < 0 {
            return if idx == MC_TRY_AGAIN {
                Ok(())
            } else {
                anyhow::bail!("dequeueInputBuffer: {}", idx)
            };
        }
        let mut cap = 0usize;
        let buf = unsafe { (self.api.get_in)(self.codec, idx as usize, &mut cap) };
        if buf.is_null() {
            anyhow::bail!("getInputBuffer null");
        }
        if cap < self.nv12.len() {
            anyhow::bail!("input buffer too small: {} < {}", cap, self.nv12.len());
        }
        unsafe { std::ptr::copy_nonoverlapping(self.nv12.as_ptr(), buf, self.nv12.len()) };
        if unsafe { (self.api.queue_in)(self.codec, idx as usize, 0, self.nv12.len(), pts, 0) } != 0
        {
            anyhow::bail!("queueInputBuffer");
        }

        // Keep codec config and partial buffers with their frame. Return once
        // the frame is complete so each RTP sample contains one access unit.
        out.clear();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
        loop {
            if std::time::Instant::now() >= deadline {
                anyhow::bail!("media codec timed out before completing an access unit");
            }
            let mut info = McBufferInfo {
                offset: 0,
                size: 0,
                pts: 0,
                flags: 0,
            };
            let idx = unsafe { (self.api.deq_out)(self.codec, &mut info, 20_000) };
            if idx == MC_TRY_AGAIN {
                if !out.is_empty() {
                    continue;
                }
                break;
            }
            if idx == MC_FORMAT_CHANGED {
                let fmt = unsafe { (self.api.get_ofmt)(self.codec) };
                if !fmt.is_null() {
                    self.csd.clear();
                    unsafe {
                        let mut d: *mut u8 = std::ptr::null_mut();
                        let mut sz = 0usize;
                        if (self.api.fmt_buf)(fmt, "csd-0\0".as_ptr(), &mut d, &mut sz)
                            && !d.is_null()
                            && sz > 0
                        {
                            self.csd
                                .extend_from_slice(std::slice::from_raw_parts(d, sz));
                        }
                        let mut d: *mut u8 = std::ptr::null_mut();
                        let mut sz = 0usize;
                        if (self.api.fmt_buf)(fmt, "csd-1\0".as_ptr(), &mut d, &mut sz)
                            && !d.is_null()
                            && sz > 0
                        {
                            self.csd
                                .extend_from_slice(std::slice::from_raw_parts(d, sz));
                        }
                    }
                    if !self.csd.is_empty() {
                        log::info!(
                            "[mcenc] CSD {}B header {:02x?}",
                            self.csd.len(),
                            &self.csd[..self.csd.len().min(9)]
                        );
                    }
                    unsafe { (self.api.fmt_del)(fmt) };
                }
                continue;
            }
            if idx == MC_BUFFERS_CHANGED {
                continue;
            }
            if idx < 0 {
                break;
            }
            let mut capacity = 0usize;
            let buf = unsafe { (self.api.get_out)(self.codec, idx as usize, &mut capacity) };
            if info.size < 0 || (buf.is_null() && info.size > 0) {
                unsafe { (self.api.rel_out)(self.codec, idx as usize, false) };
                anyhow::bail!("invalid MediaCodec output buffer");
            }
            if info.size > 0 {
                // NdkMediaCodec.h: through API 35, capacity and offset are
                // unreliable. The buffer starts at the returned pointer and
                // the dequeued BufferInfo supplies its valid byte count.
                let data = unsafe { std::slice::from_raw_parts(buf, info.size as usize) };
                if info.flags & MC_FLAG_CODEC_CONFIG != 0 {
                    if self.csd.is_empty() {
                        self.csd.extend_from_slice(data);
                    }
                    self.csd_sent = false;
                } else {
                    if (!self.csd_sent || info.flags & 1 != 0) && !self.csd.is_empty() {
                        out.extend_from_slice(&self.csd);
                        self.csd_sent = true;
                    }
                    out.extend_from_slice(data);
                }
            }
            unsafe { (self.api.rel_out)(self.codec, idx as usize, false) };
            let complete =
                info.size > 0 && info.flags & (MC_FLAG_CODEC_CONFIG | MC_FLAG_PARTIAL_FRAME) == 0;
            if complete || info.flags & MC_FLAG_END_OF_STREAM != 0 {
                self.output_pts = info.pts.max(0) as u64;
                break;
            }
        }
        #[cfg(debug_assertions)]
        debug_validate_h264(out);
        Ok(())
    }
}

impl Drop for MediaCodecEncoder {
    fn drop(&mut self) {
        unsafe {
            // AMediaCodec state machine: Running → Flushed → Stopped → Released
            let _ = self.flush();
            let _ = (self.api.stop)(self.codec);
            let _ = (self.api.delete)(self.codec);
            libc::dlclose(self._lib);
        }
    }
}
