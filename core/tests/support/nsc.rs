//! 클라이언트(FreeRDP·Microsoft)의 NSCodec 해독 방식을 그대로 옮긴 테스트용 해독기.
#![allow(dead_code)]

/// FreeRDP nsc_rle_decompress_data / nsc_rle_decode 와 같은 규칙.
pub fn decode_plane(data: &[u8], original: usize) -> Vec<u8> {
    if data.is_empty() {
        return vec![0xFF; original];
    }
    if data.len() >= original {
        return data[..original].to_vec(); // 원본으로 취급
    }
    let mut out = Vec::with_capacity(original);
    let mut i = 0;
    let mut left = original;
    while left > 4 {
        let v = data[i];
        i += 1;
        if left == 5 {
            out.push(v);
            left -= 1;
        } else if v == data[i] {
            i += 1;
            let len = if data[i] < 0xFF {
                let l = usize::from(data[i]) + 2;
                i += 1;
                l
            } else {
                i += 1;
                let l = u32::from_le_bytes(data[i..i + 4].try_into().unwrap()) as usize;
                i += 4;
                l
            };
            out.extend(std::iter::repeat(v).take(len));
            left -= len;
        } else {
            out.push(v);
            left -= 1;
        }
    }
    out.extend_from_slice(&data[i..i + 4]);
    out
}

/// 반환: 위에서 아래 순서의 RGB 픽셀
pub fn decode(frame: &[u8], w: usize, h: usize) -> Vec<[u8; 3]> {
    let len = |k: usize| u32::from_le_bytes(frame[k * 4..k * 4 + 4].try_into().unwrap()) as usize;
    let cll = frame[16];
    assert_eq!(frame[17], 0, "chroma subsampling 안 씀");
    let n = w * h;
    let mut off = 20;
    let mut planes = vec![];
    for k in 0..4 {
        planes.push(decode_plane(&frame[off..off + len(k)], n));
        off += len(k);
    }
    assert_eq!(off, frame.len(), "남는 바이트 없음");
    let shift = cll - 1;
    let mut rows = vec![[0u8; 3]; n];
    for i in 0..n {
        let y = i32::from(planes[0][i]);
        let co = i32::from(((planes[1][i] as i16) << shift) as i8);
        let cg = i32::from(((planes[2][i] as i16) << shift) as i8);
        let px = [(y + co - cg), (y + cg), (y - co - cg)].map(|c| c.clamp(0, 255) as u8);
        // 아래에서 위 순서로 들어 있음
        let (r, c) = (i / w, i % w);
        rows[(h - 1 - r) * w + c] = px;
    }
    rows
}
