// MS-RDPEGFX 2.2.1.1.1. Each segment references only its own prefix, so
// no compression state crosses a redraw, reconnect or parallel worker.
use ironrdp_graphics::zgfx::wrap_uncompressed;

const CHUNK: usize = 48 * 1024;

struct Bits {
    bytes: Vec<u8>,
    pending: u64,
    count: u32,
}

impl Bits {
    fn put(&mut self, value: u32, width: u32) {
        self.pending = (self.pending << width) | u64::from(value);
        self.count += width;
        while self.count >= 8 {
            self.count -= 8;
            self.bytes.push((self.pending >> self.count) as u8);
        }
    }

    fn reference(&mut self, distance: u32, length: u32) {
        let (prefix, base, width) = match distance {
            1..=31 => (17, 0, 5),
            32..=159 => (18, 32, 7),
            160..=671 => (19, 160, 9),
            672..=1695 => (20, 672, 10),
            1696..=5791 => (21, 1696, 12),
            5792..=22175 => (44, 5792, 14),
            _ => (45, 22176, 15),
        };
        self.put(prefix, if prefix < 32 { 5 } else { 6 });
        self.put(distance - base, width);
        let n = length.ilog2();
        self.put((1 << n) - 2, n);
        self.put(length - (1 << n), n);
    }
}

fn segment(data: &[u8]) -> Vec<u8> {
    let mut bits = Bits { bytes: Vec::with_capacity(data.len()+2), pending: 0, count: 0 };
    bits.bytes.push(0x24);
    let mut table = [u16::MAX; 8192];
    let mut i = 0;
    while i < data.len() {
        if i + 4 <= data.len() {
            let word = u32::from_le_bytes(data[i..i+4].try_into().unwrap());
            let index = (word.wrapping_mul(0x9e3779b1) >> 19) as usize;
            let old = usize::from(std::mem::replace(&mut table[index], i as u16));
            if old < i && data[old..old+4] == data[i..i+4] {
                let mut n = 4;
                while i+n < data.len() && data[old+n] == data[i+n] { n += 1; }
                bits.reference((i-old) as u32,n as u32);
                i += n;
                continue;
            }
        }
        match data[i] {
            0 => bits.put(24,5),
            1 => bits.put(25,5),
            b => bits.put(u32::from(b),9),
        }
        i += 1;
    }
    let padding = (8-bits.count)%8;
    bits.put(0,padding);
    bits.bytes.push(padding as u8);
    bits.bytes
}

pub(super) fn wrap(data: &[u8]) -> Vec<u8> {
    if data.len() < 1024 { return wrap_uncompressed(data); }
    let mut out = Vec::with_capacity(data.len());
    if data.len() <= CHUNK {
        out.push(0xe0);
        out.extend(segment(data));
    } else {
        out.push(0xe1);
        out.extend((data.len().div_ceil(CHUNK) as u16).to_le_bytes());
        out.extend((data.len() as u32).to_le_bytes());
        for chunk in data.chunks(CHUNK) {
            let compressed = segment(chunk);
            if compressed.len() < chunk.len() {
                out.extend((compressed.len() as u32).to_le_bytes());
                out.extend(compressed);
            } else {
                out.extend(((chunk.len()+1) as u32).to_le_bytes());
                out.push(4);
                out.extend(chunk);
            }
        }
    }
    if out.len() < data.len() { out } else { wrap_uncompressed(data) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mixed_segments_roundtrip() {
        let mut decoder = ironrdp_graphics::zgfx::Decompressor::new();
        let mut seed = 192u32;
        for n in [0, 1, 1023, 1024, CHUNK-1, CHUNK, CHUNK+1, 370000] {
            let mut data: Vec<u8> = (0..n).map(|i| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                if (i/CHUNK)%2==1 { (seed>>24) as u8 } else { (i % 113) as u8 }
            }).collect();
            for _ in 0..2 {
                let packed = wrap(&data);
                assert!(packed.len() <= wrap_uncompressed(&data).len());
                if n >= 1024 { assert!(packed.len() < n*3/4); }
                let mut decoded = Vec::new();
                decoder.decompress(&packed,&mut decoded).unwrap();
                assert_eq!(decoded.len(), n);
                assert!(decoded == data);
                data.fill(0);
            }
        }
    }
}
