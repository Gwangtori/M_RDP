//! 시험용: 받는 쪽처럼 H.264(Annex B)를 BGRA로 푼다.
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use core_foundation::{base::TCFType, dictionary::{CFDictionary, CFDictionaryRef}, number::CFNumber, string::{CFString, CFStringRef}};

#[repr(C)]
struct Record { callback: extern "C" fn(*mut c_void, *mut c_void, i32, u32, *mut c_void, Time, Time), refcon: *mut c_void }
#[repr(C)]
#[derive(Clone, Copy)]
struct Time { value: i64, scale: i32, flags: u32, epoch: i64 }

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    fn VTDecompressionSessionCreate(a: *const c_void, format: *mut c_void, spec: *const c_void, attrs: CFDictionaryRef, record: *const Record, out: *mut *mut c_void) -> i32;
    fn VTDecompressionSessionDecodeFrame(s: *mut c_void, sample: *mut c_void, flags: u32, frame: *mut c_void, info: *mut u32) -> i32;
}
#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(a: *const c_void, n: usize, sets: *const *const u8, sizes: *const usize, header: i32, out: *mut *mut c_void) -> i32;
    fn CMBlockBufferCreateWithMemoryBlock(a: *const c_void, mem: *mut c_void, len: usize, ba: *const c_void, src: *const c_void, off: usize, dlen: usize, flags: u32, out: *mut *mut c_void) -> i32;
    fn CMBlockBufferReplaceDataBytes(src: *const c_void, block: *mut c_void, off: usize, len: usize) -> i32;
    fn CMSampleBufferCreateReady(a: *const c_void, block: *mut c_void, format: *mut c_void, n: isize, nt: isize, t: *const c_void, ns: isize, sizes: *const usize, out: *mut *mut c_void) -> i32;
}
#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    fn CVPixelBufferLockBaseAddress(b: *mut c_void, f: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(b: *mut c_void, f: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(b: *mut c_void) -> *const u8;
    fn CVPixelBufferGetBytesPerRow(b: *mut c_void) -> usize;
    fn CVPixelBufferGetWidth(b: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(b: *mut c_void) -> usize;
}

/// (너비, 빈틈없는 BGRA)
type Picture = Option<(usize, Vec<u8>)>;

extern "C" fn decoded(_: *mut c_void, out: *mut c_void, status: i32, _: u32, image: *mut c_void, _: Time, _: Time) {
    if status != 0 || image.is_null() { return; }
    unsafe {
        CVPixelBufferLockBaseAddress(image, 1);
        let (w, h, pitch) = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image), CVPixelBufferGetBytesPerRow(image));
        let base = CVPixelBufferGetBaseAddress(image);
        let mut data = Vec::with_capacity(w*h*4);
        for y in 0..h { data.extend_from_slice(std::slice::from_raw_parts(base.add(y*pitch), w*4)); }
        CVPixelBufferUnlockBaseAddress(image, 1);
        *out.cast::<Picture>() = Some((w, data));
    }
}

#[derive(Default)]
pub struct Decoder { session: Option<*mut c_void>, format: Option<*mut c_void>, pub key_frames: usize }

impl Decoder {
    pub fn decode(&mut self, annex_b: &[u8]) -> (usize, Vec<u8>) {
        let mut nals: Vec<&[u8]> = Vec::new();
        let starts: Vec<usize> = annex_b.windows(4).enumerate().filter(|(_, w)| *w == [0,0,0,1]).map(|(i, _)| i).collect();
        assert_eq!(starts.first(), Some(&0));
        for (n, s) in starts.iter().enumerate() { nals.push(&annex_b[s+4..starts.get(n+1).copied().unwrap_or(annex_b.len())]); }
        let sets: Vec<&[u8]> = nals.iter().copied().filter(|n| matches!(n[0] & 31, 7 | 8)).collect();
        unsafe {
            if !sets.is_empty() {
                self.key_frames += 1;
                let (p, n): (Vec<_>, Vec<_>) = sets.iter().map(|s| (s.as_ptr(), s.len())).unzip();
                let mut format = null_mut();
                assert_eq!(CMVideoFormatDescriptionCreateFromH264ParameterSets(null(), p.len(), p.as_ptr(), n.as_ptr(), 4, &mut format), 0);
                let attrs = CFDictionary::from_CFType_pairs(&[(CFString::wrap_under_get_rule(kCVPixelBufferPixelFormatTypeKey),
                    CFNumber::from(i64::from(u32::from_be_bytes(*b"BGRA"))))]);
                let mut session = null_mut();
                assert_eq!(VTDecompressionSessionCreate(null(), format, null(), attrs.as_concrete_TypeRef(), &Record { callback: decoded, refcon: null_mut() }, &mut session), 0);
                self.format = Some(format);
                self.session = Some(session);
            }
            let mut avcc = Vec::new();
            for n in nals.iter().filter(|n| !matches!(n[0] & 31, 7 | 8)) { avcc.extend((n.len() as u32).to_be_bytes()); avcc.extend_from_slice(n); }
            let (mut block, mut sample) = (null_mut(), null_mut());
            assert_eq!(CMBlockBufferCreateWithMemoryBlock(null(), null_mut(), avcc.len(), null(), null(), 0, avcc.len(), 1, &mut block), 0);
            assert_eq!(CMBlockBufferReplaceDataBytes(avcc.as_ptr().cast(), block, 0, avcc.len()), 0);
            assert_eq!(CMSampleBufferCreateReady(null(), block, self.format.unwrap(), 1, 0, null(), 1, &avcc.len(), &mut sample), 0);
            let mut out: Picture = None;
            assert_eq!(VTDecompressionSessionDecodeFrame(self.session.expect("처음 장에 설정이 없음"), sample, 0, (&mut out as *mut Picture).cast(), null_mut()), 0);
            out.expect("풀리지 않음")
        }
    }
}
