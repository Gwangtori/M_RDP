//! 크게 움직이는 화면을 Mac의 영상 전용 칩으로 H.264 (4:2:0, MS-RDPEGFX의 AVC420) 압축한다.
//! 실패하면 `None`을 돌려주고, 부르는 쪽은 지금까지의 방식으로 보낸다.
use super::Rect;
use core_foundation::base::{CFType, CFTypeRef, TCFType as _};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use std::ffi::c_void;
use std::ptr;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

const H264: u32 = u32::from_be_bytes(*b"avc1");
/// 4:2:0, 밝기 0~255를 모두 쓴다 (MS-RDPEGFX 3.3.8.3.1).
const NV12_FULL: u32 = u32::from_be_bytes(*b"420f");
/// 압축기가 이만큼 답하지 않으면 고장으로 본다 (평소 8ms).
const TIMEOUT: Duration = Duration::from_millis(400);
/// 비트율을 맞추려고 압축기가 장을 건너뛰었다는 표시 (kVTEncodeInfo_FrameDropped). 고장이 아니다.
const FRAME_DROPPED: u32 = 1 << 1;
/// 건너뛴 장을 다시 압축하는 횟수. 두 번째부터는 그 장만 비트율을 2, 4, 8배로 올린다.
const RETRIES: u32 = 12;
/// Windows H.264 해독기가 받는 가장 큰 크기
const MAX_SIZE: (usize, usize) = (4096, 2304);

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime { value: i64, timescale: i32, flags: u32, epoch: i64 }

type Callback = extern "C" fn(*mut c_void, *mut c_void, i32, u32, *mut c_void);

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTVideoEncoderSpecification_EnableLowLatencyRateControl: CFStringRef;
    static kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder: CFStringRef;
    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFStringRef;
    static kVTProfileLevel_H264_High_AutoLevel: CFStringRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    static kVTCompressionPropertyKey_ColorPrimaries: CFStringRef;
    static kVTCompressionPropertyKey_TransferFunction: CFStringRef;
    static kVTCompressionPropertyKey_YCbCrMatrix: CFStringRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFStringRef;
    fn VTCompressionSessionCreate(alloc: *const c_void, width: i32, height: i32, codec: u32, spec: CFDictionaryRef,
        source: CFDictionaryRef, data_alloc: *const c_void, callback: Callback, refcon: *mut c_void, out: *mut *mut c_void) -> i32;
    fn VTSessionSetProperty(session: *mut c_void, key: CFStringRef, value: CFTypeRef) -> i32;
    fn VTCompressionSessionGetPixelBufferPool(session: *mut c_void) -> *mut c_void;
    fn VTCompressionSessionEncodeFrame(session: *mut c_void, image: *mut c_void, pts: CMTime, duration: CMTime,
        options: CFDictionaryRef, frame: *mut c_void, flags: *mut u32) -> i32;
    fn VTCompressionSessionInvalidate(session: *mut c_void);
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
    static kCVImageBufferColorPrimaries_ITU_R_709_2: CFStringRef;
    static kCVImageBufferTransferFunction_ITU_R_709_2: CFStringRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFStringRef;
    fn CVPixelBufferPoolCreatePixelBuffer(alloc: *const c_void, pool: *mut c_void, out: *mut *mut c_void) -> i32;
    fn CVPixelBufferLockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: *mut c_void, plane: usize) -> *mut u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: *mut c_void, plane: usize) -> usize;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetDataBuffer(sample: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetFormatDescription(sample: *mut c_void) -> *mut c_void;
    fn CMBlockBufferGetDataLength(block: *mut c_void) -> usize;
    fn CMBlockBufferCopyDataBytes(block: *mut c_void, offset: usize, len: usize, out: *mut c_void) -> i32;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format: *mut c_void, index: usize, data: *mut *const u8,
        size: *mut usize, count: *mut usize, nal_header: *mut i32) -> i32;
}

unsafe extern "C" { fn CFRelease(object: *const c_void); }

pub(super) struct Video {
    session: *mut c_void,
    /// 보내는 화면 크기와, 16의 배수로 늘린 영상 크기
    size: (usize, usize),
    coded: (usize, usize),
    /// 마지막으로 보낸 화면(surface). 바뀌면 클라이언트의 해독기도 새것이라 처음부터 보낸다.
    surface: Option<u16>,
    start: std::time::Instant,
    /// 압축기에 알린 시각과, 그때의 실제 시각 (마이크로초)
    last: i64,
    seen: i64,
    bitrate: i64,
}

// SAFETY: VideoToolbox 세션은 어느 스레드에서 써도 되고, 한 번에 한 스레드만 쓴다 (&mut self).
unsafe impl Send for Video {}

impl Drop for Video {
    fn drop(&mut self) {
        // SAFETY: 만들 때 받은 세션이고 여기서 한 번만 놓는다. Invalidate 뒤에는 콜백이 오지 않는다.
        unsafe {
            VTCompressionSessionInvalidate(self.session);
            CFRelease(self.session);
        }
    }
}

impl Video {
    pub(super) fn new(width: usize, height: usize, bitrate: i64) -> Option<Self> {
        let coded = (width.next_multiple_of(16), height.next_multiple_of(16));
        if width < 64 || height < 64 || coded.0 > MAX_SIZE.0 || coded.1 > MAX_SIZE.1 { return None; }
        let mut session = ptr::null_mut();
        // SAFETY: 상수 키들은 프레임워크가 늘 들고 있다. 사전은 부르는 동안 살아 있다.
        unsafe {
            let key = |k: CFStringRef| CFString::wrap_under_get_rule(k);
            let yes = CFBoolean::true_value().as_CFType();
            let spec = CFDictionary::from_CFType_pairs(&[
                (key(kVTVideoEncoderSpecification_EnableLowLatencyRateControl), yes.clone()),
                (key(kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder), yes.clone()),
            ]);
            let empty: CFDictionary<CFString, CFType> = CFDictionary::from_CFType_pairs(&[]);
            let source = CFDictionary::from_CFType_pairs(&[
                (key(kCVPixelBufferPixelFormatTypeKey), CFNumber::from(i64::from(NV12_FULL)).as_CFType()),
                (key(kCVPixelBufferIOSurfacePropertiesKey), empty.as_CFType()),
            ]);
            let status = VTCompressionSessionCreate(ptr::null(), coded.0 as i32, coded.1 as i32, H264,
                spec.as_concrete_TypeRef(), source.as_concrete_TypeRef(), ptr::null(), encoded, ptr::null_mut(), &mut session);
            if status != 0 || session.is_null() {
                tracing::warn!(status, "H.264 압축기를 만들지 못함");
                return None;
            }
            let video = Self { session, size: (width, height), coded, surface: None, start: std::time::Instant::now(), last: 0, seen: 0, bitrate: 0 };
            let text = |k: CFStringRef| CFString::wrap_under_get_rule(k).as_CFType();
            for (k, v) in [
                (kVTCompressionPropertyKey_RealTime, yes),
                (kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::false_value().as_CFType()),
                (kVTCompressionPropertyKey_ProfileLevel, text(kVTProfileLevel_H264_High_AutoLevel)),
                (kVTCompressionPropertyKey_ExpectedFrameRate, CFNumber::from(60i64).as_CFType()),
                (kVTCompressionPropertyKey_MaxKeyFrameInterval, CFNumber::from(1_000_000i64).as_CFType()),
                (kVTCompressionPropertyKey_ColorPrimaries, text(kCVImageBufferColorPrimaries_ITU_R_709_2)),
                (kVTCompressionPropertyKey_TransferFunction, text(kCVImageBufferTransferFunction_ITU_R_709_2)),
                (kVTCompressionPropertyKey_YCbCrMatrix, text(kCVImageBufferYCbCrMatrix_ITU_R_709_2)),
            ] {
                let status = VTSessionSetProperty(session, k, v.as_CFTypeRef());
                if status != 0 { tracing::warn!(status, key = %CFString::wrap_under_get_rule(k), "H.264 설정 실패"); }
            }
            let mut video = video;
            video.set_bitrate(bitrate);
            Some(video)
        }
    }

    /// 압축기를 만들고 첫 장을 버리는 셈 치고 압축해 둔다. 처음에만 0.2초 넘게 걸린다.
    pub(super) fn warmed(width: usize, height: usize, bitrate: i64) -> Option<Self> {
        let mut video = Self::new(width, height, bitrate)?;
        video.encode(&vec![0; width * height * 4], width * 4, 0)?;
        video.restart();
        Some(video)
    }

    pub(super) fn fits(&self, width: usize, height: usize) -> bool { self.size == (width, height) }

    /// 화면 전체를 다시 보냈다. 다음 장은 앞의 장을 참조하지 않게 한다.
    pub(super) fn restart(&mut self) { self.surface = None; }

    pub(super) fn set_bitrate(&mut self, bitrate: i64) {
        // 조금 달라질 때마다 바꾸면 화질이 출렁인다.
        if self.bitrate > 0 && (bitrate - self.bitrate).abs() * 4 < self.bitrate { return; }
        self.bitrate = bitrate;
        self.apply_bitrate(bitrate);
    }

    fn apply_bitrate(&self, bitrate: i64) {
        // SAFETY: 살아 있는 세션이다.
        unsafe {
            VTSessionSetProperty(self.session, kVTCompressionPropertyKey_AverageBitRate, CFNumber::from(bitrate).as_CFTypeRef());
        }
    }

    /// 화면 한 장을 압축해 H.264 바이트 열(Annex B)로 돌려준다.
    ///
    /// 회선이 느려 비트율이 낮으면 압축기가 장을 건너뛴다. 얼마나 자주 보낼지는 부르는 쪽이 회선을 보고 이미
    /// 정했으므로 같은 장을 다시 압축한다. 시각을 앞당겨도 풀리지만 그만큼 큰 장이 나온다. 원본으로 보내면 몇십 배 커서 더 밀린다.
    pub(super) fn encode(&mut self, data: &[u8], stride: usize, surface: u16) -> Option<Vec<u8>> {
        let key_frame = self.surface != Some(surface);
        // SAFETY: 버퍼는 풀에서 받아 이 함수에서 놓는다. 압축기는 필요하면 따로 붙잡는다.
        unsafe {
            let mut image = ptr::null_mut();
            let pool = VTCompressionSessionGetPixelBufferPool(self.session);
            if pool.is_null() || CVPixelBufferPoolCreatePixelBuffer(ptr::null(), pool, &mut image) != 0 { return None; }
            if CVPixelBufferLockBaseAddress(image, 0) != 0 { CFRelease(image); return None; }
            let plane = |n: usize, rows: usize| {
                let pitch = CVPixelBufferGetBytesPerRowOfPlane(image, n);
                (std::slice::from_raw_parts_mut(CVPixelBufferGetBaseAddressOfPlane(image, n), pitch * rows), pitch)
            };
            to_nv12(data, stride, self.size, self.coded, plane(0, self.coded.1), plane(1, self.coded.1 / 2));
            CVPixelBufferUnlockBaseAddress(image, 0);

            let options = key_frame.then(|| CFDictionary::from_CFType_pairs(&[
                (CFString::wrap_under_get_rule(kVTEncodeFrameOptionKey_ForceKeyFrame), CFBoolean::true_value().as_CFType()),
            ]));
            let (mut out, mut raised) = (None, false);
            for retry in 0..=RETRIES {
                let (done, result) = sync_channel::<Encoded>(1);
                let done = Box::into_raw(Box::new(done));
                let real = self.start.elapsed().as_micros() as i64;
                self.last += step(real - self.seen);
                self.seen = real;
                let status = VTCompressionSessionEncodeFrame(self.session, image,
                    CMTime { value: self.last, timescale: 1_000_000, flags: 1, epoch: 0 },
                    CMTime { value: 0, timescale: 0, flags: 0, epoch: 0 },
                    options.as_ref().map_or(ptr::null(), |o| o.as_concrete_TypeRef()), done.cast(), ptr::null_mut());
                // 오류일 때 콜백이 오는지는 정해져 있지 않다. 두 번 놓느니 몇 바이트를 흘린다.
                if status != 0 { tracing::warn!(status, "H.264 압축 실패"); break; }
                match result.recv_timeout(TIMEOUT) {
                    Ok(Encoded::Data(data)) => { out = Some(data); break; }
                    Ok(Encoded::Dropped) => {
                        if retry > 0 {
                            raised = true;
                            self.apply_bitrate(self.bitrate << retry.min(3));
                        }
                    }
                    Ok(Encoded::Failed(status)) => { tracing::warn!(status, "H.264 압축 결과를 쓸 수 없음"); break; }
                    Err(_) => { tracing::warn!("H.264 압축기가 답하지 않음"); break; }
                }
            }
            CFRelease(image);
            if raised { self.apply_bitrate(self.bitrate); }
            self.surface = out.is_some().then_some(surface);
            out
        }
    }
}

/// 앞 장에서 `real` 마이크로초가 지났을 때 압축기에 알릴 시간. 시각은 늘 앞으로만 간다.
///
/// 압축기는 지난 시간만큼 큰 장을 만든다. 실제 시간을 그대로 알리면, 한 번 늦어진 뒤로 장이 커지고 그래서 또 늦어져
/// 초당 30장대에 머문다. 이어지는 동안에는 늘 초당 60장인 것처럼 알려 장 크기를 묶어 둔다. 한참 쉬었으면 회선도 비었다.
fn step(real: i64) -> i64 {
    const FRAME: i64 = 16_667;
    const PAUSE: i64 = 250_000;
    if real < PAUSE { real.clamp(1, FRAME) } else { real }
}

enum Encoded { Data(Vec<u8>), Dropped, Failed(i32) }

extern "C" fn encoded(_: *mut c_void, frame: *mut c_void, status: i32, flags: u32, sample: *mut c_void) {
    if frame.is_null() { return; }
    // SAFETY: encode가 넘긴 상자이고, 콜백은 프레임마다 한 번만 온다.
    let done = unsafe { Box::from_raw(frame.cast::<SyncSender<Encoded>>()) };
    // SAFETY: sample은 콜백 동안 살아 있다. 건너뛴 장이면 null이다.
    let data = if status == 0 && !sample.is_null() { unsafe { annex_b(sample) } } else { None };
    let out = match data {
        Some(data) => Encoded::Data(data),
        None if status == 0 && flags & FRAME_DROPPED != 0 => Encoded::Dropped,
        None => Encoded::Failed(status),
    };
    let _ = done.send(out);
}

/// 길이가 앞에 붙은 조각들을 시작 표시(00 00 00 01)로 바꾸고, 처음부터 푸는 장이면 설정(SPS, PPS)을 앞에 붙인다.
unsafe fn annex_b(sample: *mut c_void) -> Option<Vec<u8>> {
    const START: [u8; 4] = [0, 0, 0, 1];
    // SAFETY: 부르는 쪽이 살아 있는 CMSampleBuffer를 준다. 받은 포인터들은 그 안에 있다.
    unsafe {
        let block = CMSampleBufferGetDataBuffer(sample);
        let format = CMSampleBufferGetFormatDescription(sample);
        if block.is_null() || format.is_null() { return None; }
        let mut data = vec![0u8; CMBlockBufferGetDataLength(block)];
        if CMBlockBufferCopyDataBytes(block, 0, data.len(), data.as_mut_ptr().cast()) != 0 { return None; }
        let mut sets = Vec::new();
        let (mut index, mut count, mut header) = (0, 1, 0);
        while index < count {
            let (mut p, mut n) = (ptr::null(), 0);
            if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(format, index, &mut p, &mut n, &mut count, &mut header) != 0
                || header != 4 { return None; }
            sets.extend_from_slice(&START);
            sets.extend_from_slice(std::slice::from_raw_parts(p, n));
            index += 1;
        }
        let (mut at, mut key_frame) = (0, false);
        while at + 4 < data.len() {
            let n = u32::from_be_bytes(data[at..at + 4].try_into().expect("4 bytes")) as usize;
            key_frame |= data[at + 4] & 0x1f == 5;
            data[at..at + 4].copy_from_slice(&START);
            at += 4 + n;
        }
        if at != data.len() { return None; }
        if key_frame { sets.append(&mut data); Some(sets) } else { Some(data) }
    }
}

/// BGRA를 BT.709 (0~255) 4:2:0으로 바꾼다. 16의 배수를 맞추려고 늘린 곳은 가장자리 색으로 채운다.
fn to_nv12(data: &[u8], stride: usize, (width, height): (usize, usize), coded: (usize, usize),
           (luma, luma_pitch): (&mut [u8], usize), (chroma, chroma_pitch): (&mut [u8], usize)) {
    let pair = |(n, (two, uv)): (usize, (&mut [u8], &mut [u8]))| {
        let line = |k: usize| &data[(n * 2 + k).min(height - 1) * stride..][..width * 4];
        let (top, bottom) = (line(0), line(1));
        for (out, src) in two.chunks_exact_mut(luma_pitch).zip([top, bottom]) {
            for (y, p) in out.iter_mut().zip(src.chunks_exact(4)) {
                *y = ((u32::from(p[2]) * 54 + u32::from(p[1]) * 183 + u32::from(p[0]) * 19 + 128) >> 8) as u8;
            }
            let last = out[width - 1];
            out[width..coded.0].fill(last);
        }
        for ((c, a), b) in uv.chunks_exact_mut(2).zip(top.chunks_exact(8)).zip(bottom.chunks_exact(8)) {
            let sum = |i: usize| i32::from(a[i]) + i32::from(a[i + 4]) + i32::from(b[i]) + i32::from(b[i + 4]);
            let (blue, green, red) = (sum(0), sum(1), sum(2));
            c[0] = (((-29 * red - 99 * green + 128 * blue + 512) >> 10) + 128).clamp(0, 255) as u8;
            c[1] = (((128 * red - 116 * green - 12 * blue + 512) >> 10) + 128).clamp(0, 255) as u8;
        }
        // 짝이 없는 마지막 열과 늘린 곳
        let done = width / 2 * 2;
        let edge = [uv[done - 2], uv[done - 1]];
        for c in uv[done..coded.0].chunks_exact_mut(2) { c.copy_from_slice(&edge); }
    };
    #[cfg(feature = "rayon")]
    super::workers().install(|| {
        use rayon::prelude::*;
        luma.par_chunks_mut(luma_pitch * 2).zip(chroma.par_chunks_mut(chroma_pitch)).enumerate().with_min_len(32).for_each(pair);
    });
    #[cfg(not(feature = "rayon"))]
    luma.chunks_mut(luma_pitch * 2).zip(chroma.chunks_mut(chroma_pitch)).enumerate().for_each(pair);
}

/// RFX_AVC420_BITMAP_STREAM (MS-RDPEGFX 2.2.4.4): 영상 중 화면에 옮길 영역들과 H.264 바이트 열
pub(super) fn bitmap_stream(regions: &[Rect], h264: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + regions.len() * 10 + h264.len());
    out.extend_from_slice(&(regions.len() as u32).to_le_bytes());
    for r in regions {
        // 오른쪽과 아래는 포함하지 않는 좌표다 (RDPGFX_RECT16).
        for v in [r.x, r.y, r.x + r.width, r.y + r.height] { out.extend_from_slice(&(v as u16).to_le_bytes()); }
    }
    // 압축 정도(qp)와 화질은 알려 주는 값일 뿐이다.
    for _ in regions { out.extend_from_slice(&[22, 100]); }
    out.extend_from_slice(h264);
    out
}
