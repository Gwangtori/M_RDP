//! 바뀐 영역 찾기. 결과는 ironrdp의 `find_different_rects`와 같다. 타일마다 256바이트씩 비교하지 않고
//! 줄 전체를 한 번에 비교해, 바뀐 줄만 타일로 나눠 본다. 대부분의 줄은 그대로라 3배쯤 빠르다.
use super::super::Rect;

pub(super) const TILE: usize = 64;

pub(super) fn tiles(width: usize, height: usize) -> usize { width.div_ceil(TILE) * height.div_ceil(TILE) }

/// `old`와 `new`가 다른 타일들을 직사각형으로 묶는다. `maybe`가 아니라고 한 타일은 같다고 보고 읽지 않는다.
pub(super) fn rects(old: &[u8], old_stride: usize, new: &[u8], new_stride: usize,
                    width: usize, height: usize, maybe: impl Fn(usize) -> bool) -> Vec<Rect> {
    let (across, down) = (width.div_ceil(TILE), height.div_ceil(TILE));
    let mut changed = vec![false; across * down];
    for (ty, flags) in changed.chunks_exact_mut(across).enumerate() {
        // 볼 타일이 있는 가로 범위
        let look: Vec<bool> = (0..across).map(|tx| maybe(ty * across + tx)).collect();
        let Some(first) = look.iter().position(|v| *v) else { continue };
        let last = look.iter().rposition(|v| *v).unwrap_or(first) + 1;
        let (from, to) = (first * TILE * 4, (last * TILE).min(width) * 4);
        let (flags, look) = (&mut flags[first..last], &look[first..last]);
        let mut same = look.iter().filter(|v| **v).count();
        for y in ty * TILE..((ty + 1) * TILE).min(height) {
            if same == 0 { break; }
            let a = &old[y * old_stride..][from..to];
            let b = &new[y * new_stride..][from..to];
            if a == b { continue; }
            for (((flag, look), a), b) in flags.iter_mut().zip(look).zip(a.chunks(TILE * 4)).zip(b.chunks(TILE * 4)) {
                if *look && !*flag && a != b {
                    *flag = true;
                    same -= 1;
                }
            }
        }
    }
    group(changed, across, width, height)
}

/// 표시된 타일들을 직사각형으로 묶는다.
pub(super) fn group(mut changed: Vec<bool>, across: usize, width: usize, height: usize) -> Vec<Rect> {
    let down = changed.len() / across;
    let mut out = Vec::new();
    for ty in 0..down {
        let mut tx = 0;
        while tx < across {
            if !changed[ty * across + tx] { tx += 1; continue; }
            let wide = changed[ty * across + tx..(ty + 1) * across].iter().take_while(|v| **v).count();
            let mut tall = 1;
            while ty + tall < down && changed[(ty + tall) * across + tx..][..wide].iter().all(|v| *v) {
                changed[(ty + tall) * across + tx..][..wide].fill(false);
                tall += 1;
            }
            let (x, y) = (tx * TILE, ty * TILE);
            out.push(Rect::new(x, y, (wide * TILE).min(width - x), (tall * TILE).min(height - y)));
            tx += wide;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::rects;

    #[test]
    fn output_is_identical_to_ironrdp() {
        let mut seed = 7u64;
        let mut rnd = |n: usize| {
            seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
            seed as usize % n
        };
        for case in 0..400 {
            let (w, h) = (1 + rnd(400), 1 + rnd(300));
            let (sa, sb) = (w * 4 + rnd(3) * 4, w * 4 + rnd(3) * 4);
            let mut a = vec![0u8; sa * h];
            let mut b = vec![0u8; sb * h];
            for y in 0..h { for x in 0..w * 4 { let v = rnd(256) as u8; a[y * sa + x] = v; b[y * sb + x] = v; } }
            for _ in 0..rnd(30) {
                let (x, y, cw, ch) = (rnd(w), rnd(h), 1 + rnd(90), 1 + rnd(90));
                for yy in y..(y + ch).min(h) { for xx in x..(x + cw).min(w) { b[yy * sb + xx * 4 + rnd(4)] ^= 1 << rnd(8); } }
            }
            let want = ironrdp_graphics::diff::find_different_rects_sub::<4>(&a, sa, w, h, &b, sb, w, h, 0, 0);
            assert_eq!(rects(&a, sa, &b, sb, w, h, |_| true), want, "{case}: {w}x{h}");
            // 실제로 바뀐 타일이 모두 들어 있으면, 더 적게 봐도 결과가 같다.
            let across = w.div_ceil(super::TILE);
            let extra = rnd(7) + 1;
            let hint: Vec<bool> = (0..super::tiles(w, h)).map(|i| i % extra == 0 || want.iter().any(|r| {
                let (x, y) = (i % across * super::TILE, i / across * super::TILE);
                x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
            })).collect();
            assert_eq!(rects(&a, sa, &b, sb, w, h, |i| hint[i]), want, "{case}: {w}x{h} 힌트");
        }
    }
}
