//! RDP6 Planar 압축 ([MS-RDPEGDI] 3.1.9). 결과는 `ironrdp_graphics::rdp6::BitmapStreamEncoder`와
//! 바이트까지 같다. 그쪽은 바이트마다 반복자를 거쳐서 느리므로, 줄 단위로 차이를 구하고 훑는다.
use super::Rect;

const NO_ALPHA: u8 = 0x20;
const RLE: u8 = 0x10;

pub(super) fn encode(data: &[u8], stride: usize, r: Rect) -> Vec<u8> {
    let raw_size = r.width * r.height * 3 + 2;
    let row = |y: usize| &data[(r.y + y) * stride + r.x * 4..][..r.width * 4];
    let mut out = Vec::with_capacity(raw_size / 4 + 64);
    out.push(NO_ALPHA | RLE);
    let mut line = vec![0u8; r.width];
    'rle: {
        // 압축이 원본보다 커지면 원본으로 보낸다.
        for plane in [2, 1, 0] {
            for y in 0..r.height {
                if y == 0 {
                    for (d, p) in line.iter_mut().zip(row(0).chunks_exact(4)) { *d = p[plane]; }
                } else {
                    for ((d, p), q) in line.iter_mut().zip(row(y).chunks_exact(4)).zip(row(y - 1).chunks_exact(4)) {
                        let v = p[plane].wrapping_sub(q[plane]);
                        *d = (v << 1) ^ (0u8.wrapping_sub(v >> 7));
                    }
                }
                scanline(&line, &mut out);
                if out.len() > raw_size { break 'rle; }
            }
        }
        return out;
    }
    out.clear();
    out.reserve(raw_size);
    out.push(NO_ALPHA);
    for plane in [2, 1, 0] {
        for y in 0..r.height { out.extend(row(y).chunks_exact(4).map(|p| p[plane])); }
    }
    out.push(0);
    out
}

/// `line[i]`와 같은 값이 이어지는 길이 (자신 포함)
fn run_length(line: &[u8], i: usize) -> usize {
    let (v, rest) = (line[i], &line[i..]);
    let wide = u128::from_ne_bytes([v; 16]);
    let mut n = 0;
    for c in rest.chunks_exact(16) {
        if u128::from_ne_bytes(c.try_into().expect("16 bytes")) != wide { break; }
        n += 16;
    }
    n + rest[n..].iter().take_while(|b| **b == v).count()
}

fn scanline(line: &[u8], out: &mut Vec<u8>) {
    let (mut start, mut i) = (0, 0);
    while i < line.len() {
        // 대부분은 이어지지 않는 바이트다. 바로 다음 것부터 본다.
        if line.get(i + 1) != Some(&line[i]) { i += 1; continue; }
        let n = run_length(line, i);
        if n > 3 {
            segment(&line[start..=i], n - 1, out);
            start = i + n;
        }
        i += n;
    }
    if start < line.len() { segment(&line[start..], 0, out); }
}

fn segment(mut raw: &[u8], run: usize, out: &mut Vec<u8>) {
    while raw.len() > 15 {
        out.push(0xf0);
        out.extend_from_slice(&raw[..15]);
        raw = &raw[15..];
    }
    out.push(((raw.len() as u8) << 4) | run.min(15) as u8);
    out.extend_from_slice(raw);
    let mut run = run.saturating_sub(15);
    while run >= 16 {
        let now = run.min(47);
        let sixteens = (now / 16).min(2);
        out.push((((now - sixteens * 16) << 4) | sixteens) as u8);
        run -= now;
    }
    let last = raw[raw.len() - 1];
    match run {
        0 => {}
        1..=3 => segment(&[last; 3][..run], 0, out),
        _ => segment(&[last], run - 1, out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_graphics::rdp6::BitmapStreamEncoder;

    fn reference(data: &[u8], stride: usize, r: Rect) -> Vec<u8> {
        let n = r.width * r.height;
        let mut out = vec![0; n * 4 + 128];
        let plane = |c: usize| (r.y..r.y + r.height).flat_map(move |y| {
            data[y * stride + r.x * 4..][..r.width * 4].chunks_exact(4).map(move |p| p[c])
        });
        let mut codec = BitmapStreamEncoder::new(r.width, r.height);
        let mut run = |rle| codec.encode_channels_stream((plane(2), plane(1), plane(0)), &mut out, rle);
        let len = match run(true) {
            Ok(n3) if n3 <= 3 * n + 2 => n3,
            _ => run(false).unwrap(),
        };
        out.truncate(len);
        out
    }

    #[test]
    fn output_is_identical_to_ironrdp() {
        let mut seed = 7u32;
        let mut next = move || { seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5; seed };
        let mut raw = 0;
        for case in 0..3000 {
            let (w, h) = (1 + next() as usize % 200, 1 + next() as usize % 12);
            let stride = (w + 9) * 4;
            // 이어지는 길이와 값의 가짓수를 바꿔 모든 갈래를 지나게 한다.
            let (longest, values) = ([1, 2, 5, 20, 70, 300][case % 6], [2u32, 3, 256][case / 6 % 3]);
            let mut data = vec![0u8; stride * (h + 3)];
            let (mut left, mut px) = (0, [0u8; 4]);
            for p in data.chunks_exact_mut(4) {
                if left == 0 {
                    left = 1 + next() as usize % longest;
                    for c in &mut px { *c = ((next() >> 8) % values) as u8; }
                }
                left -= 1;
                p.copy_from_slice(&px);
            }
            let r = Rect::new(4, 2, w, h);
            let ours = encode(&data, stride, r);
            assert!(ours == reference(&data, stride, Rect::new(4, 2, w, h)), "case {case}: {w}x{h}");
            raw += usize::from(ours[0] == NO_ALPHA);
        }
        assert!(raw > 100, "원본으로 보내는 갈래를 지나지 않음");
    }
}
