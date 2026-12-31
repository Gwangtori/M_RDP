// Replay both directions of a desktop slide over padded BGRA buffers.
use ironrdp_server::{BitmapUpdate, Framebuffer, PixelFormat};
use ironrdp_graphics::diff::{find_different_rects_sub, Rect};
use std::time::Instant;

#[path = "../vendor/ironrdp-server/src/encoder/slide.rs"]
mod slide;

const W: usize = 2560;
const H: usize = 1440;
const PAD: usize = 172;
const STRIDE: usize = W * 4 + 64;

fn screen(offset: usize, noise: u8) -> BitmapUpdate {
    let mut data = vec![0; STRIDE * H];
    for y in 0..H {
        for x in PAD..W-PAD {
            let i = y * STRIDE + x * 4;
            let u = x + offset;
            let hash = ((u/17 * 19 + y/15 * 29) ^ (u/113 * 53 + y/60 * 37)) as u8;
            let value = if y % 34 < 8 && u % 14 < 3 { 15 } else { hash.saturating_add(noise) };
            data[i..i+4].copy_from_slice(&[value, hash, value, 255]);
        }
    }
    BitmapUpdate { tiles: None, x:0, y:0, width:(W as u16).try_into().unwrap(), height:(H as u16).try_into().unwrap(),
        format: PixelFormat::BgrA32, data:data.into(), stride:STRIDE.try_into().unwrap() }
}

fn diff(old: &Framebuffer, new: &BitmapUpdate) -> Vec<Rect> {
    find_different_rects_sub::<4>(&old.data,STRIDE,W,H,&new.data,STRIDE,W,H,0,0)
}

fn send(old: &mut Framebuffer, new: &BitmapUpdate, rects: Vec<Rect>) -> usize {
    let mut bytes = 0;
    for rect in rects {
        let mut y = rect.y;
        while y < rect.y+rect.height {
            let height = (rect.y+rect.height-y).min(65520 / rect.width);
            let mut x = rect.x;
            while x < rect.x + rect.width {
                let width = (rect.x + rect.width - x).min(2048);
                let tile = new.sub(x as u16, y as u16, (width as u16).try_into().unwrap(),
                                    (height as u16).try_into().unwrap()).unwrap();
                bytes += 22 + ironrdp_nscodec::encoder::encode(&tile.data,width as u16,height as u16,STRIDE,tile.format,1).len();
                old.update(&tile);
                x += width;
            }
            y += height;
        }
    }
    bytes
}

#[test]
fn qhd_slide_replay() {
    let mut shadow: Framebuffer = screen(0,0).try_into().unwrap();
    let mut baseline: Framebuffer = screen(0,0).try_into().unwrap();
    let mut normal = 0;
    let mut actual = 0;
    let mut elapsed = 0;
    let mut prev = 0;
    for (i, offset) in [70,245,547,1013,1480,1811,2030,2172,2216,2000,1647,1200,720,400,123,0].into_iter().enumerate() {
        let new = screen(offset, (i%3) as u8);
        let full = diff(&baseline,&new);
        normal += send(&mut baseline,&new,full);
        let now = Instant::now();
        let shift = slide::detect(&shadow,&new,false).expect("missed desktop translation");
        let order = shift.order();
        assert_eq!(&order[..5], &[1,0,9,2,127]);
        assert_eq!(order[13],0xcc);
        let coord = |n| usize::from(u16::from_le_bytes([order[n],order[n+1]]));
        assert_eq!((coord(7),coord(11),coord(16)),(0,H,0));
        assert_eq!(coord(14)+prev,coord(5)+offset);
        assert_eq!(coord(14).max(coord(5))+coord(9),W-PAD);
        shift.apply(&mut shadow);
        let rects = slide::residuals(&shadow,&new,shift);
        elapsed += now.elapsed().as_micros();
        let columns = shift.columns(&rects[0], 262144-64);
        assert!(columns.iter().all(|r| r.y == 0 && r.height == H && r.width*H <= 65520));
        assert_eq!(columns.iter().map(|r| r.width).sum::<usize>(),offset.abs_diff(prev));
        assert!(shift.columns(&rects[0],H*4-1).is_empty());
        actual += order.len()+2 + send(&mut shadow,&new,columns);
        actual += send(&mut shadow,&new,rects.into_iter().skip(1).collect());
        if offset == 2216 || offset == 0 {
            assert!(slide::detect(&shadow,&new,false).is_none());
            let repair = diff(&shadow,&new);
            actual += send(&mut shadow,&new,repair);
            assert_eq!(shadow.data.as_ref(),new.data.as_ref());
        }
        prev = offset;
    }
    println!("QHD 16 motion frames + settle: normal {normal} bytes, slide {actual} bytes, analysis {} us/frame",elapsed/16);
    assert!(actual*2 < normal);
}

#[test]
fn no_slide_for_stationary_or_local_changes() {
    let mut shadow: Framebuffer = screen(0,0).try_into().unwrap();
    let new = screen(0,1);
    assert!(slide::detect(&shadow,&new,false).is_none());
    shadow.data[STRIDE*60..STRIDE*120].fill(255);
    assert!(slide::detect(&shadow,&new,false).is_none());
    shadow.data.fill(90);
    assert!(slide::detect(&shadow,&new,false).is_none());
}

#[test]
fn one_pixel_easing_does_not_start_a_slide() {
    let shadow: Framebuffer = screen(0,0).try_into().unwrap();
    let eased = screen(1,0);
    if let Some(s) = slide::detect(&shadow,&eased,true) {
        assert_eq!(s.src, s.dst+1);
    } else { panic!("missing final one-pixel movement"); }
    assert!(slide::detect(&shadow,&eased,false).is_none());
}
