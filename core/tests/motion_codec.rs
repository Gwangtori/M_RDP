// cargo rustc --release --test motion_codec -- --cfg 'feature="nscodec"'
// Run the printed motion_codec test binary. This builds the vendored private
// encoder directly so tests can exercise wire order without exporting internals.
#![allow(unexpected_cfgs, dead_code)]
#![cfg(feature = "nscodec")]
extern crate ironrdp_server as ironrdp_acceptor;
#[path = "../vendor/ironrdp-server/src/display.rs"]
mod display;
use display::*;
#[path = "../vendor/ironrdp-server/src/macros.rs"]
mod macros;
#[path = "../vendor/ironrdp-server/src/encoder/mod.rs"]
mod encoder;
use encoder::{UpdateEncoder, UpdateEncoderCodecs};
use ironrdp_pdu::rdp::capability_sets::{CmdFlags,EntropyBits};
use ironrdp_pdu::surface_commands::SurfaceCommand;

fn frame(shift: usize) -> DisplayUpdate {
    let mut data = vec![0u8; 1024 * 512 * 4];
    for (i,p) in data.chunks_exact_mut(4).enumerate() {
        let x = i%1024 + shift;
        let y = i/1024;
        let value = (x*13 + y*37 + x*y/5) as u8;
        p.copy_from_slice(&[value, value/2, value, 255]);
    }
    DisplayUpdate::Bitmap(BitmapUpdate {
        width:1024.try_into().unwrap(), height:512.try_into().unwrap(), x:0,y:0,
        format:PixelFormat::BgrA32, stride:4096.try_into().unwrap(), data:data.into()
    })
}

#[tokio::test]
async fn slide_orders_then_exact_repaint() {
    for copy in [false,true] {
        let mut caps = UpdateEncoderCodecs::new();
        caps.set_remotefx(Some((EntropyBits::Rlgr3,5)));
        caps.set_nscodec(Some((1,1)));
        let mut encoder = UpdateEncoder::new(DesktopSize{width:1024,height:512},
            CmdFlags::SET_SURFACE_BITS,caps,262144).unwrap();
        encoder.scrblt = copy;
        for (n,offset) in [0,192,192,192,192].into_iter().enumerate() {
            let mut iter = encoder.update(frame(offset));
            let mut area = 0;
            let mut count = 0;
            while let Some(part) = iter.next().await {
                let payload = part.unwrap().data;
                if n==1 && copy && count==0 {
                    assert_eq!(&payload[..5], &[1,0,9,2,127]);
                } else {
                    let cmd = ironrdp_core::decode::<SurfaceCommand>(&payload).unwrap();
                    let SurfaceCommand::SetSurfaceBits(bits) = cmd else {panic!()};
                    let tile = bits.extended_bitmap_data;
                    area += usize::from(tile.width)*usize::from(tile.height);
                    assert_eq!(tile.codec_id,1, "motion must retain the same NSC quality");
                    assert_eq!(tile.data[16],1);
                }
                count += 1;
            }
            if n==0 {assert_eq!(area,1024*512);}
            if n==1 && copy { assert_eq!(area,192*512); }
            if (n==2 && copy) || n==4 {assert_eq!(count,0);}
            encoder.held = false;
        }
    }
}

#[tokio::test]
async fn moving_edge_cannot_be_interrupted_between_columns() {
    let mut caps = UpdateEncoderCodecs::new();
    caps.set_nscodec(Some((1,1)));
    let mut encoder = UpdateEncoder::new(DesktopSize{width:1024,height:512},
        CmdFlags::SET_SURFACE_BITS,caps,131072).unwrap();
    encoder.scrblt = true;
    let mut first = encoder.update(frame(0));
    while let Some(part) = first.next().await { part.unwrap(); }
    for offset in [192,0] {
        let mut iter = encoder.update(frame(offset));
        assert_eq!(&iter.next().await.unwrap().unwrap().data[..5], &[1,0,9,2,127]);
        let mut width = 0;
        while let Some(part) = iter.next().await {
            let payload = part.unwrap().data;
            let SurfaceCommand::SetSurfaceBits(bits) =
                ironrdp_core::decode::<SurfaceCommand>(&payload).unwrap() else {panic!()};
            let tile = bits.extended_bitmap_data;
            assert_eq!(tile.height,512);
            assert_eq!(bits.destination.top,0);
            assert!(u32::from(tile.width)*512*4 <= 131072-64);
            if offset == 0 { assert_eq!(bits.destination.right,192-width); }
            else { assert_eq!(bits.destination.left,832+width); }
            width += tile.width;
            assert!(!iter.commit_sent_rects());
        }
        assert_eq!(width,192);
    }
}
