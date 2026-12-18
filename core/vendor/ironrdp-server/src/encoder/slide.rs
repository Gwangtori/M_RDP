// Horizontal desktop transitions. The shadow is the pixels the client was
// told to draw, never the untransmitted fine detail of a moving frame.
use super::{BitmapUpdate, Framebuffer, Rect};

#[derive(Debug, Clone, Copy)]
pub(super) struct Slide {
    pub src: usize,
    pub dst: usize,
    pub width: usize,
    pub height: usize,
}

impl Slide {
    // MS-RDPEGDI ScrBlt, all seven fields, absolute coordinates, SRCCOPY.
    pub(super) fn order(self) -> Vec<u8> {
        let mut bytes = vec![1, 0, 0x09, 0x02, 0x7f];
        for v in [self.dst, 0, self.width, self.height] {
            bytes.extend_from_slice(&u16::try_from(v).unwrap().to_le_bytes());
        }
        bytes.push(0xcc);
        bytes.extend_from_slice(&u16::try_from(self.src).unwrap().to_le_bytes());
        bytes.extend_from_slice(&[0, 0]);
        bytes
    }

    // Never split the top and bottom of a moving edge unless even
    // one column exceeds the negotiated reassembly limit.
    pub(super) fn columns(self, edge: &Rect, limit: usize) -> Vec<Rect> {
        let step = (limit / (4 * edge.height)).min(2048);
        if step == 0 { return Vec::new(); }
        let mut rects = Vec::new();
        for offset in (0..edge.width).step_by(step) {
            let width = step.min(edge.width - offset);
            let x = if self.dst > self.src {
                edge.x + edge.width - offset - width
            } else {
                edge.x + offset
            };
            rects.push(Rect::new(x, edge.y, width, edge.height));
        }
        rects
    }

    pub(super) fn apply(self, fb: &mut Framebuffer) {
        for y in 0..self.height {
            let row = y * fb.stride;
            fb.data.copy_within(row+self.src*4..row+(self.src+self.width)*4, row+self.dst*4);
        }
    }
}

fn error(a: &[u8], b: &[u8]) -> usize {
    usize::from(a[0].abs_diff(b[0]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[2])))
}

pub(super) fn detect(fb: &Framebuffer, frame: &BitmapUpdate, continuing: bool) -> Option<Slide> {
    let (w,h) = (usize::from(frame.width.get()),usize::from(frame.height.get()));
    let stride = frame.stride.get();
    if w < 512 || h < 300 || w > 4096 || h > 4096 || frame.x != 0 || frame.y != 0
        || fb.width != frame.width || fb.height != frame.height || fb.format != frame.format
        || frame.format.bytes_per_pixel() != 4 || stride < w*4 || fb.stride < w*4
        || frame.data.len() < (h-1)*stride+w*4 || fb.data.len() < (h-1)*fb.stride+w*4 {
        return None;
    }
    // Only search when changes span the desktop. Sample at staggered x
    // positions so a repetitive grid or an isolated cursor is insufficient.
    let mut points = Vec::with_capacity(240);
    let mut rows = 0u16;
    for j in 0..12 {
        let y = (2*j+1)*h/24;
        for i in 0..20 {
            let x = (i*w + (j*137+i*47+w/2)%w)/20;
            let new = &frame.data[y*stride+x*4..][..3];
            let old = &fb.data[y*fb.stride+x*4..][..3];
            if error(new,old) >= 24 {
                points.push((x,y,new));
                rows |= 1 << j;
            }
        }
    }
    if points.len() < 10 || rows.count_ones() < 5 { return None; }
    let mut best = 0;
    let mut shift = 0;
    // A single translation must explain a majority of the changed samples
    // in the overlap. Require improvement over no movement on both sides.
    // The last easing steps can move a single pixel. Only allow these
    // after a real slide, never trigger scrolling from a minor text edit.
    let sparse = points.len() < 30 || rows.count_ones() < 6;

    let range = if sparse { 2 } else { w*2/3 };
    let min_hits = if sparse { points.len()*4/5 } else { 20 };
    // Even perfect matches on all remaining samples cannot beat a
    // near-perfect small displacement. Prune impossible candidates only.
    let required = points.len() as i32;
    for d in 1..=range {
        for right in [true,false] {
            let mut score = 0;
            let mut hits = 0;
            let mut bands = 0u8;
            let cutoff = best.max(required - 1);
            for (index, &(x,y,new)) in points.iter().enumerate() {
                if index % 16 == 0 && score + 4 * (points.len() - index) as i32 <= cutoff {
                    score = 0;
                    break;
                }
                let sx = if right { x.wrapping_sub(d) } else { x+d };
                if sx >= w { continue; }
                let e = error(&fb.data[y*fb.stride+sx*4..],new);
                if e < 18 {
                    score += if e < 4 { 4 } else { 2 };
                    hits += 1;
                    bands |= 1 << (y*4/h);
                } else {
                    score -= 3;
                }
            }
            if score > best && hits >= min_hits && hits*3 >= points.len() && bands.count_ones() >= 3 {
                best = score;
                shift = if right { d as isize } else { -(d as isize) };
            }
        }
    }
    // Retina resampling shifts strokes by a fraction of a pixel. A single
    // pixel can match the wrong stroke. Compare short horizontal averages
    // when the point vote is weak, without filtering the transmitted image.
    if best < 3 * required && points.len() >= 16 {
        if let Some(offset) = patch_shift(fb, frame, w, h) {
            shift = offset;
            best = required;
        } else if sparse && !continuing {
            return None;
        }
    } else if sparse && !continuing {
        return None;
    }
    if best < points.len() as i32 { return None; }
    // Preserve centered padding (the Retina scaler leaves its pixels zero).
    let blank = |x: usize| (0..h).step_by(31).all(|y| {
        fb.data[y*fb.stride+x*4..][..4] == [0;4] && frame.data[y*stride+x*4..][..4] == [0;4]
    });
    let left = (0..w/3).take_while(|&x| blank(x)).count();
    let end = w - (w*2/3..w).rev().take_while(|&x| blank(x)).count();
    let d = shift.unsigned_abs();
    if (d < 3 && !continuing) || d*3 > (end-left)*2 { return None; }
    let src = if shift > 0 { left } else { left+d };
    let dst = if shift > 0 { left+d } else { left };
    Some(Slide { src, dst, width:end-left-d, height:h })
}

// Compare only sites with a meaningful change at this scale. A stationary
// background or a single animated window must not dominate the vote.
fn patch_shift(fb: &Framebuffer, frame: &BitmapUpdate, w: usize, h: usize) -> Option<isize> {
    let average = |row: &[u8], x: usize| {
        let mut sum = [0u16; 3];
        for pixel in row[(x-2)*4..(x+3)*4].chunks_exact(4) {
            for c in 0..3 { sum[c] += u16::from(pixel[c]); }
        }
        sum.map(|v| (v / 5) as u8)
    };
    let mut samples = Vec::with_capacity(384);
    for j in 0..12 {
        let y = (2*j+1)*h/24;
        let old = &fb.data[y*fb.stride..][..w*4];
        let new = &frame.data[y*frame.stride.get()..][..w*4];
        for i in 0..32 {
            let x = 2 + (i*(w-4) + (j*137+i*47+w/2)%(w-4))/32;
            let target = average(new,x);
            if error(&target,&average(old,x)) >= 24 {
                samples.push((x,j,old,target));
            }
        }
    }
    if samples.len() < 16 { return None; }
    let mut best = samples.len() as i32 * 2;
    let mut offset = None;
    for d in 1..=w*2/3 {
        for delta in [d as isize, -(d as isize)] {
            let mut score = 0;
            let mut rows = 0u16;
            for (index,&(x,j,old,target)) in samples.iter().enumerate() {
                if score + 5 * (samples.len()-index) as i32 <= best { break; }
                let sx = x.wrapping_add_signed(delta);
                if !(2..w-2).contains(&sx) { continue; }
                let e = error(&target,&average(old,sx));
                if e <= 16 {
                    rows |= 1 << j;
                    score += if e < 4 { 5 } else { 4 };
                } else {
                    score -= 4;
                }
            }
            if score > best && rows.count_ones() >= 5 && rows & 0x00f != 0 && rows & 0xf00 != 0 {
                best = score;
                offset = Some(-delta);
            }
        }
    }
    offset
}

// During fractional movement the same text rasterizes slightly differently.
// Send the revealed edge plus changed blocks. The next stationary frame
// always runs the original exact diff, including when capture goes idle.
pub(super) fn residuals(fb: &Framebuffer, frame: &BitmapUpdate, slide: Slide) -> Vec<Rect> {
    let mut rects = Vec::new();
    let reveal = slide.src.abs_diff(slide.dst);
    let x = if slide.dst > slide.src { slide.src } else { slide.dst+slide.width };
    rects.push(Rect::new(x,0,reveal,slide.height));
    // Check every pixel. Averages and sparse probes both miss a single
    // stroke, leaving a moving copy of it until the desktop stops. Ignore
    // only two levels of resampling jitter; settle still compares exactly.
    // Include padding outside the translated area if the active width changed.
    let stride = frame.stride.get();
    let screen = usize::from(frame.width.get());
    for (start, end) in [(0, x), (x + reveal, screen)] {
        for y in (0..slide.height).step_by(32) {
            let height = (slide.height-y).min(32);
            let mut begin = None;
            for col in (start..end).step_by(32) {
                let width = (end-col).min(32);
                let changed = (y..y+height).any(|j| {
                    let a = j*fb.stride + col*4;
                    let b = j*stride + col*4;
                    let old = &fb.data[a..a+width*4];
                    let new = &frame.data[b..b+width*4];
                    old != new && old.chunks_exact(4).zip(new.chunks_exact(4))
                        .any(|(before,after)| error(before,after) > 2)
                });
                if changed {
                    begin.get_or_insert(col);
                } else if let Some(left) = begin.take() {
                    rects.push(Rect::new(left,y,col-left,height));
                }
            }
            if let Some(left) = begin { rects.push(Rect::new(left,y,end-left,height)); }
        }
    }
    rects
}
