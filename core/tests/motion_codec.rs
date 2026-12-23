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

#[tokio::test]
async fn negotiated_frames_wrap_both_directions_and_repaint() {
    use ironrdp_pdu::surface_commands::FrameAction;
    for copy in [true, false] {
        let mut caps = UpdateEncoderCodecs::new();
        caps.set_nscodec(Some((1, 1)));
        let mut encoder = UpdateEncoder::new(DesktopSize {width:1024,height:512},
            CmdFlags::SET_SURFACE_BITS | CmdFlags::FRAME_MARKER, caps, 131072).unwrap();
        encoder.scrblt = copy;
        let mut first = encoder.update(frame(0));
        let mut actions = vec![];
        while let Some(part) = first.next().await {
            match ironrdp_core::decode::<SurfaceCommand>(&part.unwrap().data).unwrap() {
                SurfaceCommand::FrameMarker(m) => {
                    assert_eq!(m.frame_id, Some(1));
                    actions.push(m.frame_action);
                }
                SurfaceCommand::SetSurfaceBits(_) => assert_eq!(actions, [FrameAction::Begin]),
                _ => panic!(),
            }
        }
        assert_eq!(actions, [FrameAction::Begin, FrameAction::End]);
        for (n, offset) in [192,0,224,0].into_iter().enumerate() {
            let id = n as u32 + 2;
            let mut iter = encoder.update(frame(offset));
            let mut chunks = 0;
            let mut finished = false;
            let mut area = 0;
            while let Some(part) = iter.next().await {
                let bytes = part.unwrap().data;
                assert!(!finished);
                assert!(!iter.commit_sent_rects(), "slow network must not split a marked frame");
                if copy && chunks == 1 {
                    assert_eq!(&bytes[..5], &[1,0,9,2,127]);
                } else {
                    match ironrdp_core::decode::<SurfaceCommand>(&bytes).unwrap() {
                        SurfaceCommand::FrameMarker(m) => {
                            assert_eq!(m.frame_id, Some(id));
                            if chunks == 0 { assert_eq!(m.frame_action,FrameAction::Begin); }
                            else {
                                assert_eq!(m.frame_action,FrameAction::End);
                                finished = true;
                            }
                        }
                        SurfaceCommand::SetSurfaceBits(bits) => {
                            assert!(chunks > 0);
                            let tile = bits.extended_bitmap_data;
                            assert_eq!(tile.data[16],1);
                            area += usize::from(tile.width)*usize::from(tile.height);
                        }
                        _ => panic!("unexpected surface command"),
                    }
                }
                chunks += 1;
            }
            assert!(finished && chunks > 3);
            assert_eq!(area, if copy { if n<2 {192*512} else {224*512} } else {1024*512});
        }
        for _ in 0..2 {
            let mut still = encoder.update(frame(0));
            assert!(still.next().await.is_none(), "no empty markers on idle");
        }
        assert_eq!(encoder.frame_id,5);
        let DisplayUpdate::Bitmap(b) = frame(1) else { panic!() };
        let side = std::num::NonZeroU16::new(8).unwrap();
        let mut tiny = encoder.update(DisplayUpdate::Bitmap(b.sub(0,0,side,side).unwrap()));
        for expected in [Some(FrameAction::Begin), None, Some(FrameAction::End)] {
            let bytes = tiny.next().await.unwrap().unwrap().data;
            match ironrdp_core::decode::<SurfaceCommand>(&bytes).unwrap() {
                SurfaceCommand::FrameMarker(m) => {
                    assert_eq!(m.frame_id, Some(6));
                    assert_eq!(Some(m.frame_action), expected);
                }
                SurfaceCommand::SetSurfaceBits(_) => assert!(expected.is_none()),
                _ => panic!(),
            }
        }
        assert!(tiny.next().await.is_none());
    }
}

#[tokio::test]
async fn full_height_edge_is_one_reassembled_update_after_copy() {
    use ironrdp_core::{Decode, ReadCursor};
    let mut caps = UpdateEncoderCodecs::new();
    caps.set_nscodec(Some((1,1)));
    let mut encoder = UpdateEncoder::new(DesktopSize{width:1024,height:512},
        CmdFlags::SET_SURFACE_BITS | CmdFlags::FRAME_MARKER,caps,8388608).unwrap();
    encoder.scrblt = true;
    let mut first = encoder.update(frame(0));
    while let Some(part) = first.next().await { part.unwrap(); }
    for (offset,expected) in [(192,192),(0,192),(224,224),(0,224)] {
        let mut iter = encoder.update(frame(offset));
        let begin = iter.next().await.unwrap().unwrap();
        assert!(matches!(ironrdp_core::decode::<SurfaceCommand>(&begin.data).unwrap(), SurfaceCommand::FrameMarker(_)));
        assert_eq!(&iter.next().await.unwrap().unwrap().data[..5], &[1,0,9,2,127]);
        let edge = iter.next().await.unwrap().unwrap();
        let mut src = ReadCursor::new(&edge.data);
        let mut width = 0;
        let mut tiles = 0;
        while !src.is_empty() {
            let SurfaceCommand::SetSurfaceBits(bits) = SurfaceCommand::decode(&mut src).unwrap() else { panic!() };
            assert_eq!(bits.extended_bitmap_data.height,512);
            assert_eq!(bits.extended_bitmap_data.data[16],1);
            width += usize::from(bits.extended_bitmap_data.width);
            tiles += 1;
        }
        assert!(tiles >= 2);
        assert_eq!(width, expected);
        assert!(!iter.commit_sent_rects());
        let end = iter.next().await.unwrap().unwrap();
        assert!(matches!(ironrdp_core::decode::<SurfaceCommand>(&end.data).unwrap(), SurfaceCommand::FrameMarker(_)));
        assert!(iter.next().await.is_none());
    }
}

#[tokio::test]
async fn moving_edge_and_interior_corrections_arrive_together() {
    use ironrdp_core::{Decode, ReadCursor};
    let mut caps = UpdateEncoderCodecs::new();
    caps.set_nscodec(Some((1, 1)));
    let mut encoder = UpdateEncoder::new(DesktopSize { width:1024, height:512 },
        CmdFlags::SET_SURFACE_BITS | CmdFlags::FRAME_MARKER, caps, 8388608).unwrap();
    encoder.scrblt = true;
    let mut first = encoder.update(frame(0));
    while let Some(part) = first.next().await { part.unwrap(); }
    let DisplayUpdate::Bitmap(mut moved) = frame(192) else { unreachable!() };
    let mut data = moved.data.to_vec();
    for y in 128..192 { data[y*4096+256*4..y*4096+320*4].fill(255); }
    moved.data = data.into();
    let mut iter = encoder.update(DisplayUpdate::Bitmap(moved));
    iter.next().await.unwrap().unwrap();
    assert_eq!(&iter.next().await.unwrap().unwrap().data[..5], &[1,0,9,2,127]);
    let update = iter.next().await.unwrap().unwrap();
    let mut src = ReadCursor::new(&update.data);
    let mut area = 0;
    while !src.is_empty() {
        let SurfaceCommand::SetSurfaceBits(bits) = SurfaceCommand::decode(&mut src).unwrap() else { panic!() };
        let tile = bits.extended_bitmap_data;
        assert_eq!(tile.data[16], 1);
        area += usize::from(tile.width) * usize::from(tile.height);
    }
    assert_eq!(area, 192*512 + 64*64);
    let end = iter.next().await.unwrap().unwrap();
    assert!(matches!(ironrdp_core::decode::<SurfaceCommand>(&end.data).unwrap(), SurfaceCommand::FrameMarker(_)));
    assert!(iter.next().await.is_none());
}

#[tokio::test]
async fn first_unmatched_frame_after_slide_is_sent_immediately_in_bounded_packets() {
    use ironrdp_core::{Decode, ReadCursor};
    use ironrdp_pdu::surface_commands::FrameAction;
    for limit in [524288, 8388608] {
        let mut caps = UpdateEncoderCodecs::new();
        caps.set_nscodec(Some((1,1)));
        let mut encoder = UpdateEncoder::new(DesktopSize {width:1024,height:512},
            CmdFlags::SET_SURFACE_BITS | CmdFlags::FRAME_MARKER, caps, limit).unwrap();
        encoder.scrblt = true;
        for offset in [0,192] {
            let mut it = encoder.update(frame(offset));
            while let Some(part) = it.next().await { part.unwrap(); }
        }
        assert!(encoder.sliding);
        let replacement = || {
            let DisplayUpdate::Bitmap(mut b) = frame(0) else { panic!() };
            let mut pixels = b.data.to_vec();
            let mut seed = 42u32;
            for px in pixels.chunks_exact_mut(4) {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                px[..3].copy_from_slice(&seed.to_le_bytes()[1..]);
            }
            b.data = pixels.into();
            DisplayUpdate::Bitmap(b)
        };
        let mut it = encoder.update(replacement());
        let (mut area, mut packets) = (0, 0);
        let mut markers = vec![];
        while let Some(part) = it.next().await {
            let data = part.unwrap().data;
            assert!(data.len() <= limit as usize);
            let mut src = ReadCursor::new(&data);
            let mut surface = false;
            while !src.is_empty() {
                match SurfaceCommand::decode(&mut src).unwrap() {
                    SurfaceCommand::FrameMarker(m) => markers.push(m.frame_action),
                    SurfaceCommand::SetSurfaceBits(bits) => {
                        assert_eq!(markers, [FrameAction::Begin]);
                        let tile = bits.extended_bitmap_data;
                        assert_eq!(tile.data[16], 1);
                        area += usize::from(tile.width) * usize::from(tile.height);
                        surface = true;
                    }
                    _ => panic!(),
                }
            }
            packets += usize::from(surface);
        }
        assert_eq!(markers, [FrameAction::Begin, FrameAction::End]);
        assert_eq!(area, 1024*512);
        if limit == 8388608 { assert_eq!(packets, 1); } else { assert!(packets > 1); }
        assert!(encoder.update(replacement()).next().await.is_none());
    }
}

// Also pass --cfg 'feature="egfx"' for the lossless desktop path.
#[cfg(feature = "egfx")]
#[test]
fn gfx_atomic_desktop_roundtrip() {
    use ironrdp_egfx::pdu::GfxPdu;
    use ironrdp_graphics::rdp6::BitmapStreamDecoder;
    let mut enc = UpdateEncoder::new(DesktopSize { width:1024,height:512 },
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    enc.scrblt = true;
    let mut screen = vec![0u8;1024*512*3];
    for shift in [0,192,114,0,0] {
        let DisplayUpdate::Bitmap(b) = frame(shift) else { unreachable!() };
        let packets = encoder::desktop::frame(&mut enc,&b,7).unwrap();
        if packets.is_empty() {
            assert_eq!(shift,0);
            assert_eq!(enc.frame_id,4);
            continue;
        }
        assert!(matches!(packets.first(),Some(GfxPdu::StartFrame(p)) if p.frame_id == enc.frame_id));
        assert!(matches!(packets.last(),Some(GfxPdu::EndFrame(p)) if p.frame_id == enc.frame_id));
        if enc.frame_id > 1 { assert!(matches!(packets[1],GfxPdu::SurfaceToSurface(_))); }
        for packet in &packets[1..packets.len()-1] {
            let bytes = ironrdp_core::encode_vec(packet).unwrap();
            match ironrdp_core::decode::<GfxPdu>(&bytes).unwrap() {
                GfxPdu::SurfaceToSurface(p) => {
                    let r = p.source_rectangle;
                    for row in screen.chunks_exact_mut(3072) {
                        row.copy_within(usize::from(r.left)*3..usize::from(r.right)*3,
                            usize::from(p.destination_points[0].x)*3);
                    }
                }
                GfxPdu::WireToSurface1(p) => {
                    let r = p.destination_rectangle;
                    let w = usize::from(r.right-r.left);
                    let h = usize::from(r.bottom-r.top);
                    let mut pixels = Vec::new();
                    BitmapStreamDecoder::default().decode_bitmap_stream_to_rgb24(&p.bitmap_data,&mut pixels,w,h).unwrap();
                    for (i,line) in pixels.chunks_exact(w*3).enumerate() {
                        let off = (usize::from(r.top)+i)*3072 + usize::from(r.left)*3;
                        screen[off..off+line.len()].copy_from_slice(line);
                    }
                }
                _ => panic!("unexpected frame boundary"),
            }
        }
        for (a,p) in screen.chunks_exact(3).zip(b.data.chunks_exact(4)) { assert_eq!(a,[p[2],p[1],p[0]]); }
        assert!(!encoder::desktop::wire(packets,vec![],3,1005,1002).unwrap().is_empty());
    }
    assert_eq!(enc.frame_id,4);
}

#[cfg(feature = "egfx")]
#[test]
fn gfx_reconciles_fine_detail_after_motion() {
    use ironrdp_egfx::pdu::GfxPdu;
    let mut enc = UpdateEncoder::new(DesktopSize{width:1024,height:512},
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    enc.scrblt = true;
    let DisplayUpdate::Bitmap(a) = frame(0) else { unreachable!() };
    encoder::desktop::frame(&mut enc,&a,3).unwrap();
    let DisplayUpdate::Bitmap(mut b) = frame(110) else { unreachable!() };
    let mut pixels = b.data.to_vec();
    for px in pixels.chunks_exact_mut(4) { px[1] += 1; }
    b.data = pixels.into();
    let moving = encoder::desktop::frame(&mut enc,&b,3).unwrap();
    assert!(matches!(moving[1],GfxPdu::SurfaceToSurface(_)));
    let area: usize = moving.iter().filter_map(|p| {
        if let GfxPdu::WireToSurface1(w) = p {
            let r = &w.destination_rectangle;
            Some(usize::from(r.right-r.left)*usize::from(r.bottom-r.top))
        } else { None }
    }).sum();
    assert_eq!(area,110*512);
    enc.scrblt = false;
    let settle = encoder::desktop::frame(&mut enc,&b,3).unwrap();
    assert!(matches!(settle[1],GfxPdu::WireToSurface1(_)));
    assert!(encoder::desktop::frame(&mut enc,&b,3).unwrap().is_empty());
}

#[cfg(feature = "egfx")]
#[test]
fn gfx_rebinds_once_and_recreates_surface_on_restore() {
    use ironrdp_dvc::DvcProcessor;
    use ironrdp_egfx::{pdu::*, server::{GraphicsPipelineHandler, GraphicsPipelineServer}};
    struct Handler;
    impl GraphicsPipelineHandler for Handler {
        fn capabilities_advertise(&mut self, _: &CapabilitiesAdvertisePdu) {}
        fn on_ready(&mut self, _: &CapabilitySet) {}
    }
    let mut gfx = GraphicsPipelineServer::new(Box::new(Handler));
    gfx.start(3).unwrap();
    let caps = GfxPdu::CapabilitiesAdvertise(CapabilitiesAdvertisePdu::from_typed(&[
        CapabilitySet::V8_1 { flags: CapabilitiesV81Flags::SMALL_CACHE },
    ]));
    gfx.process(3, &ironrdp_core::encode_vec(&caps).unwrap()).unwrap();
    let mut output = encoder::desktop::Output::default();
    let mut prev = None;
    // 시작 직후 클라이언트의 새로고침(두 번째)은 예약된 다시 연결을 취소하지 않는다.
    // 예약된 다시 연결(세 번째)을 마친 뒤에는 더 예약하지 않는다.
    for (n, redraw) in [false,true,true,true].into_iter().enumerate() {
        if n == 2 { output.finish_startup(); }
        let (id, mapped) = output.bind(&mut gfx, 1733, 1074, redraw).unwrap();
        assert!(mapped);
        assert_ne!(Some(id), prev);
        assert_eq!(output.take_retry(), n < 2);
        assert!(!output.take_retry());
        assert_eq!(gfx.surface_ids().collect::<Vec<_>>(), [id]);
        let messages = gfx.drain_output();
        assert_eq!(messages.len(), if redraw { 4 } else { 3 });
        let reset = ironrdp_core::encode_vec(&*messages[usize::from(redraw)]).unwrap();
        assert_eq!(&reset[..2], &[0xe0,4]);
        assert_eq!(reset.len(),342);
        let GfxPdu::ResetGraphics(p) = ironrdp_core::decode(&reset[2..]).unwrap() else { panic!() };
        assert_eq!(p.monitors.len(),1);
        assert_eq!((p.monitors[0].right,p.monitors[0].bottom),(1732,1073));
        assert_eq!(output.bind(&mut gfx,1733,1074,false).unwrap(),(id,false));
        assert!(gfx.drain_output().is_empty());
        prev = Some(id);
    }
}

#[cfg(feature = "egfx")]
#[tokio::test]
async fn desktop_pacing_observes_frame_ids_and_recovers_from_missing_acks() {
    use tokio::time::{timeout, Duration};
    let (tx, rx) = tokio::sync::watch::channel(None);
    let mut pace = encoder::desktop::Pacing::new(rx);
    let quick = Duration::from_millis(5);
    timeout(quick, pace.after_frame(30)).await.unwrap();
    tx.send_replace(Some(u32::MAX));
    timeout(quick, pace.after_frame(1)).await.unwrap();
    assert!(timeout(quick, pace.after_frame(2)).await.is_err());
    tokio::join!(pace.after_frame(2), async {
        tokio::task::yield_now().await;
        tx.send_replace(Some(0));
    });
    timeout(Duration::from_secs(1), pace.after_frame(3)).await.unwrap();
    timeout(quick, pace.after_frame(4)).await.unwrap();
    tx.send_replace(Some(1));
    assert!(timeout(quick, pace.after_frame(4)).await.is_err());
    tx.send_replace(None);
    timeout(quick, pace.after_frame(5)).await.unwrap();
}

#[cfg(feature = "egfx")]
#[test]
fn gfx_tracks_resampled_text_in_both_directions() {
    use ironrdp_egfx::pdu::GfxPdu;
    // High contrast glyph strokes, with a different subpixel phase per capture.
    let text = |shift: usize, phase: u16| {
        let DisplayUpdate::Bitmap(mut b) = frame(0) else { unreachable!() };
        let mut pixels = b.data.to_vec();
        for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
            let y = i / 1024;
            let x = i % 1024 + shift;
            let ink = |col: usize| -> u16 {
                let hash = ((col / 3) + (y / 11) * 1237) as u32;
                if y % 11 < 4 || hash.wrapping_mul(2654435761).rotate_left(11) % 5 > 1 { 245 } else { 35 }
            };
            p[..3].fill(((ink(x)*(8-phase) + ink(x+1)*phase)/8) as u8);
        }
        b.data = pixels.into();
        b
    };
    for (a,b) in [(0,115),(115,0)] {
        let mut enc = UpdateEncoder::new(DesktopSize{width:1024,height:512},
            CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
        enc.scrblt = true;
        encoder::desktop::frame(&mut enc,&text(a,0),3).unwrap();
        let target = text(b,2);
        let moving = encoder::desktop::frame(&mut enc,&target,3).unwrap();
        let GfxPdu::SurfaceToSurface(copy) = &moving[1] else { panic!("lost slide") };
        assert_eq!(i32::from(copy.source_rectangle.left)-i32::from(copy.destination_points[0].x),b as i32-a as i32);
        // Every stroke changes phase in this dense fixture. Bound actual
        // encoded bytes instead of rewarding the omission of changed pixels.
        let bytes = encoder::desktop::wire(moving,vec![],3,1005,1002).unwrap()
            .iter().map(Vec::len).sum::<usize>();
        assert!(bytes < 1024*512*3/2, "sent {bytes} bytes");
        enc.scrblt = false;
        assert!(encoder::desktop::frame(&mut enc,&target,3).unwrap().is_empty(),
            "stroke corrections must not wait until the desktop stops");
    }
}

#[cfg(feature = "egfx")]
#[test]
fn gfx_does_not_slide_a_stationary_desktop_for_local_edits() {
    use ironrdp_egfx::pdu::GfxPdu;
    let mut enc = UpdateEncoder::new(DesktopSize{width:1024,height:512},
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    enc.scrblt = true;
    let DisplayUpdate::Bitmap(mut b) = frame(0) else { unreachable!() };
    encoder::desktop::frame(&mut enc,&b,3).unwrap();
    let mut pixels = b.data.to_vec();
    for row in pixels.chunks_exact_mut(4096).skip(160).take(192) {
        row.copy_within(240..2800,500);
    }
    b.data = pixels.into();
    let packets = encoder::desktop::frame(&mut enc,&b,3).unwrap();
    assert!(!packets.iter().any(|p| matches!(p,GfxPdu::SurfaceToSurface(_))));
}

#[cfg(feature = "egfx")]
#[test]
fn gfx_repairs_thin_lines_in_the_moving_frame() {
    use ironrdp_egfx::pdu::GfxPdu;
    use ironrdp_graphics::rdp6::BitmapStreamDecoder;
    let mut enc = UpdateEncoder::new(DesktopSize{width:1024,height:512},
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    enc.scrblt = true;
    for (shift, line) in [(0,None),(110,Some(211)),(37,Some(455)),(0,None)] {
        let DisplayUpdate::Bitmap(mut b) = frame(shift) else { unreachable!() };
        let mut data = b.data.to_vec();
        if let Some(x) = line {
            for row in data.chunks_exact_mut(4096) {
                row[x*4..x*4+3].copy_from_slice(&[0,255,255]);
            }
        }
        b.data = data.into();
        let packets = encoder::desktop::frame(&mut enc,&b,3).unwrap();
        if let Some(x) = line {
            let mut covered = 0;
            let mut painted = 0usize;
            for packet in packets {
                let GfxPdu::WireToSurface1(p) = packet else { continue };
                let r = p.destination_rectangle;
                painted += usize::from(r.right-r.left)*usize::from(r.bottom-r.top);
                if !(usize::from(r.left)..usize::from(r.right)).contains(&x) { continue; }
                let w = usize::from(r.right-r.left);
                let h = usize::from(r.bottom-r.top);
                let mut decoded = Vec::new();
                BitmapStreamDecoder::default().decode_bitmap_stream_to_rgb24(&p.bitmap_data,&mut decoded,w,h).unwrap();
                for row in decoded.chunks_exact(w*3) {
                    let i = (x-usize::from(r.left))*3;
                    assert_eq!(&row[i..i+3], &[255,255,0]);
                    covered += 1;
                }
            }
            assert_eq!(covered,512);
            if shift == 110 { assert_eq!(painted,111*512); }
        }
        enc.scrblt = false;
        assert!(encoder::desktop::frame(&mut enc,&b,3).unwrap().is_empty(), "stale pixels during motion");
        enc.scrblt = true;
    }
}
