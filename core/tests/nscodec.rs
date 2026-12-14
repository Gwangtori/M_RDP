//! 안드로이드 RDP 앱이 쓰는 NSCodec 화면 압축 검증.
//! 클라이언트(FreeRDP·Microsoft)의 해독 방식을 그대로 옮긴 해독기로 풀어서
//! 원래 화면과 같은지 본다. 특히 압축이 원본보다 커지는 화면(잡음, 사진)도 본다.

use ironrdp_graphics::image_processing::PixelFormat;

#[path = "support/nsc.rs"]
mod nsc;
use nsc::decode;

#[test]
fn opaque_alpha_matches_raw_short_and_long_run_boundaries() {
    for n in [1usize, 4, 5, 6, 7, 8, 9, 258, 259, 260, 261, 4096, 65535] {
        let enc = ironrdp_nscodec::encoder::encode(
            &vec![0; n * 4], n as u16, 1, n * 4, PixelFormat::BgrA32, 1);
        let length = u32::from_le_bytes(enc[12..16].try_into().unwrap()) as usize;
        let alpha = &enc[enc.len() - length..];
        let expected = match n {
            1..=7 => vec![255; n],
            8..=259 => vec![255, 255, (n - 6) as u8, 255, 255, 255, 255],
            _ => [vec![255; 3], ((n - 4) as u32).to_le_bytes().to_vec(), vec![255; 4]].concat(),
        };
        assert_eq!(alpha, expected, "area {n}");
    }
}

fn check(name: &str, w: usize, h: usize, pixel: impl Fn(usize, usize) -> [u8; 3]) {
    let mut bgra = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let [r, g, b] = pixel(x, y);
            bgra.extend_from_slice(&[b, g, r, 0]); // 알파 0 (macOS 캡처처럼)
        }
    }
    let enc = ironrdp_nscodec::encoder::encode(&bgra, w as u16, h as u16, w * 4, PixelFormat::BgrA32, 3);
    let got = decode(&enc, w, h);
    let mut worst = 0;
    for y in 0..h {
        for x in 0..w {
            let want = pixel(x, y);
            let g = got[y * w + x];
            for c in 0..3 {
                worst = worst.max(want[c].abs_diff(g[c]));
            }
        }
    }
    println!("{name}: 원본 {}KB → 압축 {}KB, 최대 색 오차 {worst}", w * h * 4 / 1000, enc.len() / 1000);
    // 색 손실 단계 3: 채도 성분이 1/8 정밀도라 약간의 오차는 정상
    assert!(worst <= 24, "{name}: 해독한 화면이 원본과 다름 (오차 {worst})");
}

#[test]
fn flat_ui_screen() {
    check("단색·창 화면", 1080, 700, |x, y| {
        if y < 30 { [230, 230, 230] } else if x < 200 { [40, 44, 52] } else if (x / 60 + y / 40) % 7 == 0 { [0, 120, 215] } else { [255, 255, 255] }
    });
}

#[test]
fn noisy_photo_screen() {
    // 잡음: 압축이 원본보다 커지는 경우 (예전엔 폰이 깨진 화면을 그렸을 것)
    let mut s: u32 = 12345;
    let mut noise = vec![[0u8; 3]; 640 * 400];
    for p in noise.iter_mut() {
        for c in p.iter_mut() {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
            *c = (s >> 16) as u8;
        }
    }
    check("잡음 화면", 640, 400, |x, y| noise[y * 640 + x]);
}

#[test]
fn pairs_screen() {
    // 같은 값이 두 개씩: RLE가 2바이트를 3바이트로 늘리는 최악의 경우
    check("두 칸씩 반복", 640, 400, |x, y| {
        let v = (((x / 2) * 37 + y * 11) % 256) as u8;
        [v, v.wrapping_mul(3), 255 - v]
    });
}

#[test]
fn high_fidelity_text_and_gray_ramp() {
    let mut pixels = Vec::new();
    for y in 0..256usize {
        for x in 0..256usize {
            let v = x as u8;
            let rgb = if y == 0 { [v; 3] } else { [v, y as u8, v.wrapping_mul(73)] };
            pixels.extend_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
    }
    let bytes = ironrdp_nscodec::encoder::encode(&pixels, 256, 256, 1024, PixelFormat::BgrA32, 1);
    let decoded = decode(&bytes, 256, 256);
    for (i, p) in decoded.iter().enumerate() {
        for c in 0..3 {
            assert!(p[c].abs_diff(pixels[4*i+2-c]) <= if i < 256 { 0 } else { 2 });
        }
    }
}
