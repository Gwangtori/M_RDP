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
    if sparse && !continuing { return None; }
    let range = if sparse { 2 } else { w*2/3 };
    let min_hits = if sparse { points.len()*4/5 } else { 20 };
    for d in 1..=range {
        for right in [true,false] {
            let mut score = 0;
            let mut hits = 0;
            let mut bands = 0u8;
            for &(x,y,new) in &points {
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

// During fractional movement the same text rasterizes slightly differently.
// Send the revealed edge plus changed blocks. The next stationary frame
// always runs the original exact diff, including when capture goes idle.
pub(super) fn residuals(fb: &Framebuffer, frame: &BitmapUpdate, slide: Slide) -> Vec<Rect> {
    let mut rects = Vec::new();
    let reveal = slide.src.abs_diff(slide.dst);
    let x = if slide.dst > slide.src { slide.src } else { slide.dst+slide.width };
    rects.push(Rect::new(x,0,reveal,slide.height));
    let end = slide.dst + slide.width;
    for y in (0..slide.height).step_by(64) {
        let height = (slide.height-y).min(64);
        let mut begin = None;
        for x in (slide.dst..end).step_by(64) {
            let width = (end-x).min(64);
            let mut total = 0;
            let mut n = 0;
            for j in (y..y+height).step_by(5) {
                for i in (x..x+width).step_by(5) {
                    total += error(&fb.data[j*fb.stride+i*4..],&frame.data[j*frame.stride.get()+i*4..]);
                    n += 1;
                }
            }
            if total > n*14 {
                begin.get_or_insert(x);
            } else if let Some(start) = begin.take() {
                rects.push(Rect::new(start,y,x-start,height));
            }
        }
        if let Some(start) = begin { rects.push(Rect::new(start,y,end-start,height)); }
    }
    rects
}
