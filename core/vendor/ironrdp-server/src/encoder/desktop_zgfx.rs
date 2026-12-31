//! MS-RDPEGFX 3.1.9.1 (RDP8 Bulk). 한 프레임의 PDU들을 차례로 이어진 하나의 기록으로 보고,
//! 앞에 나온 모든 바이트를 참조한다. Planar는 빨강·초록·파랑을 따로 담아서 글자 화면에서는
//! 셋이 거의 같다. 48KB 안만 보면 이 반복을 놓친다.
//!
//! 참조는 이 프레임 밖으로 나가지 않는다. 그래서 다시 그리기나 재접속 뒤에도 상태가 어긋나지 않는다.
//! 순서는 바꾸면 안 된다: 받는 쪽 기록에는 `wrap`에 준 순서대로 쌓인다.
use ironrdp_graphics::zgfx::wrap_uncompressed;

const CHUNK: usize = 48 * 1024;
/// 받는 쪽 기록은 2,500,000바이트다.
const MAX_DISTANCE: usize = 2_400_000;
const NONE: u32 = u32::MAX;
const HASH_BITS: u32 = 15;

/// 바이트마다 (부호, 비트 수)
static LITERALS: [(u16, u8); 256] = {
    let mut t = [(0u16, 9u8); 256];
    let mut i = 0;
    while i < 256 { t[i].0 = i as u16; i += 1; }
    let short: [(usize, u16, u8); 25] = [
        (0x00, 0b11000, 5), (0x01, 0b11001, 5),
        (0x02, 0b110100, 6), (0x03, 0b110101, 6), (0xff, 0b110110, 6),
        (0x04, 0b1101110, 7), (0x05, 0b1101111, 7), (0x06, 0b1110000, 7), (0x07, 0b1110001, 7),
        (0x08, 0b1110010, 7), (0x09, 0b1110011, 7), (0x0a, 0b1110100, 7), (0x0b, 0b1110101, 7),
        (0x3a, 0b1110110, 7), (0x3b, 0b1110111, 7), (0x3c, 0b1111000, 7), (0x3d, 0b1111001, 7),
        (0x3e, 0b1111010, 7), (0x3f, 0b1111011, 7), (0x40, 0b1111100, 7), (0x80, 0b1111101, 7),
        (0x0c, 0b11111100, 8), (0x38, 0b11111101, 8), (0x39, 0b11111110, 8), (0x66, 0b11111111, 8),
    ];
    let mut i = 0;
    while i < short.len() { t[short[i].0] = (short[i].1, short[i].2); i += 1; }
    t
};

/// 거리별 (부호, 부호 비트 수, 시작 거리, 값 비트 수)
fn distance_token(distance: usize) -> (u32, u32, usize, u32) {
    match distance {
        0..=31 => (0b10001, 5, 0, 5),
        32..=159 => (0b10010, 5, 32, 7),
        160..=671 => (0b10011, 5, 160, 9),
        672..=1695 => (0b10100, 5, 672, 10),
        1696..=5791 => (0b10101, 5, 1696, 12),
        5792..=22175 => (0b101100, 6, 5792, 14),
        22176..=54943 => (0b101101, 6, 22176, 15),
        54944..=317087 => (0b1011100, 7, 54944, 18),
        317088..=1365663 => (0b1011101, 7, 317088, 20),
        1365664..=2414239 => (0b10111100, 8, 1365664, 20),
        _ => (0b10111101, 8, 2414240, 21),
    }
}

/// 참조를 쓰는 데 드는 비트 수
fn reference_cost(distance: usize, length: usize) -> u32 {
    let (_, prefix, _, width) = distance_token(distance);
    prefix + width + 2 * length.ilog2()
}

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

    fn literal(&mut self, b: u8) {
        let (code, width) = LITERALS[usize::from(b)];
        self.put(code.into(), width.into());
    }

    fn reference(&mut self, distance: usize, length: usize) {
        let (prefix, prefix_bits, base, width) = distance_token(distance);
        self.put(prefix, prefix_bits);
        self.put((distance - base) as u32, width);
        // 길이 4 이상: 1이 (n-1)개, 0, 그리고 n비트
        let n = length.ilog2();
        self.put((1 << n) - 2, n);
        self.put((length - (1 << n)) as u32, n);
    }
}

fn hash(d: &[u8], i: usize) -> usize {
    let word = u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]);
    (word.wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS)) as usize
}

fn common(d: &[u8], a: usize, b: usize, end: usize) -> usize {
    let mut n = 0;
    while b + n + 8 <= end {
        let x = u64::from_le_bytes(d[a + n..a + n + 8].try_into().expect("8 bytes"));
        let y = u64::from_le_bytes(d[b + n..b + n + 8].try_into().expect("8 bytes"));
        if x != y { return n + ((x ^ y).trailing_zeros() / 8) as usize; }
        n += 8;
    }
    while b + n < end && d[a + n] == d[b + n] { n += 1; }
    n
}

/// 한 프레임의 PDU들. `segment`는 읽기만 하므로 여러 스레드에서 나눠 부를 수 있다.
pub(super) struct Frame {
    data: Vec<u8>,
    ends: Vec<usize>,
    /// 해시가 같은 바로 앞 자리
    prev: Vec<u32>,
}

impl Frame {
    pub(super) fn new(pdus: &[Vec<u8>]) -> Self {
        let total = pdus.iter().map(Vec::len).sum();
        let mut data = Vec::with_capacity(total);
        let mut ends = Vec::with_capacity(pdus.len());
        for p in pdus {
            data.extend_from_slice(p);
            ends.push(data.len());
        }
        let mut head = vec![NONE; 1 << HASH_BITS];
        let prev = (0..total.saturating_sub(3)).map(|i| std::mem::replace(&mut head[hash(&data, i)], i as u32)).collect();
        Self { data, ends, prev }
    }

    pub(super) fn len(&self) -> usize { self.data.len() }

    /// 압축 조각들: (시작, 끝)
    pub(super) fn chunks(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut start = 0;
        for &end in &self.ends {
            while start < end {
                let stop = end.min(start + CHUNK);
                out.push((start, stop));
                start = stop;
            }
        }
        out
    }

    /// `i`에서 시작하는 참조 (거리, 길이). 그대로 보내는 것보다 짧을 때만.
    ///
    /// 가장 가까운 후보 하나만 본다. 후보를 12개까지 보면 5% 더 줄지만 CPU는 세 배가 든다.
    fn find(&self, i: usize, end: usize) -> Option<(usize, usize)> {
        if i + 4 > end { return None; }
        let at = self.prev[i];
        if at == NONE { return None; }
        let distance = i - at as usize;
        if distance > MAX_DISTANCE { return None; }
        let n = common(&self.data, at as usize, i, end);
        if n < 4 { return None; }
        // 8바이트면 문자는 40비트 이상, 참조는 많아야 35비트다.
        let shorter = n >= 8 || {
            let literals: u32 = self.data[i..i + n].iter().map(|b| u32::from(LITERALS[usize::from(*b)].1)).sum();
            reference_cost(distance, n) < literals
        };
        shorter.then_some((distance, n))
    }

    pub(super) fn segment(&self, start: usize, end: usize) -> Vec<u8> {
        let mut bits = Bits { bytes: Vec::with_capacity((end - start) / 2 + 16), pending: 0, count: 0 };
        bits.bytes.push(0x24);
        let mut i = start;
        while i < end {
            if let Some((distance, n)) = self.find(i, end) {
                bits.reference(distance, n);
                i += n;
            } else {
                bits.literal(self.data[i]);
                i += 1;
            }
        }
        let padding = (8 - bits.count) % 8;
        bits.put(0, padding);
        bits.bytes.push(padding as u8);
        // 압축이 손해면 원본 그대로 (이것도 받는 쪽 기록에는 똑같이 쌓인다)
        if bits.bytes.len() > end - start {
            bits.bytes.clear();
            bits.bytes.push(4);
            bits.bytes.extend_from_slice(&self.data[start..end]);
        }
        bits.bytes
    }

    /// `chunks()` 순서대로 만든 조각들을 PDU마다 하나의 메시지로 묶는다.
    pub(super) fn assemble(&self, segments: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        let mut segments = segments.into_iter();
        let mut start = 0;
        self.ends.iter().map(|&end| {
            let size = end - start;
            let raw = &self.data[start..end];
            start = end;
            let count = size.div_ceil(CHUNK);
            if count == 0 { return wrap_uncompressed(raw); }
            let parts: Vec<_> = segments.by_ref().take(count).collect();
            let mut out = Vec::with_capacity(parts.iter().map(|p| p.len() + 4).sum::<usize>() + 7);
            if count == 1 {
                out.push(0xe0);
                out.extend_from_slice(&parts[0]);
            } else {
                out.push(0xe1);
                out.extend((count as u16).to_le_bytes());
                out.extend((size as u32).to_le_bytes());
                for p in parts {
                    out.extend((p.len() as u32).to_le_bytes());
                    out.extend(p);
                }
            }
            out
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(pdus: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let f = Frame::new(pdus);
        let parts = f.chunks().into_iter().map(|(a, b)| f.segment(a, b)).collect();
        f.assemble(parts)
    }

    #[test]
    fn frames_roundtrip_through_one_decoder() {
        // 받는 쪽은 접속 내내 기록 하나를 쓴다. 2.5MB를 여러 번 넘겨 돌려 본다.
        let mut decoder = ironrdp_graphics::zgfx::Decompressor::new();
        let mut seed = 192u32;
        let mut next = move || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed };
        let noise: Vec<u8> = (0..300_000).map(|_| (next() >> 24) as u8).collect();
        let runs: Vec<u8> = (0..400_000).map(|i| ((i / 37) % 11 * (i % 5)) as u8).collect();
        for round in 0..6usize {
            let r = round * 1000;
            let pdus: Vec<Vec<u8>> = vec![
                vec![9; 14], noise[r..r + 120_000].to_vec(), runs[r..].to_vec(), vec![],
                noise[r..r + 120_000].to_vec(), // 520KB 앞을 참조
                runs[..CHUNK].to_vec(), runs[..CHUNK + 1].to_vec(), noise[..3].to_vec(),
                noise.clone(), runs.repeat(4), noise.clone(), // 1.6MB 앞을 참조
                (0..=255).collect(),
            ];
            let packed = pack(&pdus);
            assert_eq!(packed.len(), pdus.len());
            assert!(packed[4].len() < 1000, "앞 PDU를 참조하지 못함: {}", packed[4].len());
            assert!(packed[10].len() < noise.len() / 2, "먼 PDU를 참조하지 못함: {}", packed[10].len());
            for (n, (p, want)) in packed.iter().zip(&pdus).enumerate() {
                assert!(p.len() <= want.len() + 7 + 5 * want.len().div_ceil(CHUNK).max(1), "{n}: 원본보다 커짐");
                let mut got = Vec::new();
                decoder.decompress(p, &mut got).unwrap();
                assert!(&got == want, "round {round} pdu {n}");
            }
        }
    }
}
