// 그냥 `cargo test`로는 0개가 돈다. 이렇게 빌드한 뒤 나온 실행 파일을 돌린다:
// cargo rustc --release --test motion_codec -- --cfg 'feature="nscodec"' --cfg 'feature="egfx"'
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
#[cfg(target_os = "macos")]
#[path = "support/h264.rs"]
mod h264;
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
    DisplayUpdate::Bitmap(BitmapUpdate { tiles: None,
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
fn gfx_rebinds_during_startup_and_recreates_surface_on_restore() {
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
    // 시작 직후 클라이언트의 새로고침은 예약된 다시 연결을 취소하지 않고 처음부터 다시 센다.
    // 예약된 다시 연결을 모두 마친 뒤에는 새로고침해도 더 예약하지 않는다.
    let ms = |n| Some(std::time::Duration::from_millis(n));
    let quick = std::time::Duration::from_millis(20);
    for (redraw, tick, next) in [
        (false,false,ms(300)), (true,true,ms(400)), (true,false,ms(300)),
        (true,true,ms(400)), (true,true,ms(500)), (true,true,None), (true,false,None),
    ] {
        if tick { output.startup_tick(); }
        let (id, mapped) = output.bind(&mut gfx, 1733, 1074, redraw).unwrap();
        assert!(mapped);
        assert_ne!(Some(id), prev);
        assert_eq!(output.take_retry(quick), next);
        assert_eq!(output.take_retry(quick), None);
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
    // 느린 회선에서는 1.2초 뒤 한 번만 다시 보낸다.
    let mut output = encoder::desktop::Output::default();
    output.bind(&mut gfx, 1733, 1074, false).unwrap();
    assert_eq!(output.take_retry(std::time::Duration::from_millis(700)), ms(1200));
    output.startup_tick();
    output.bind(&mut gfx, 1733, 1074, true).unwrap();
    assert_eq!(output.take_retry(quick), None);
}

#[cfg(feature = "egfx")]
#[tokio::test]
async fn desktop_pacing_observes_frame_ids_and_recovers_from_missing_acks() {
    use tokio::time::{timeout, Duration, Instant};
    let (tx, rx) = tokio::sync::watch::channel(None);
    let mut pace = encoder::desktop::Pacing::new(rx);
    let quick = Duration::from_millis(5);
    timeout(quick, pace.after_frame(30, 100_000)).await.unwrap();
    tx.send_replace(Some((u32::MAX, Instant::now())));
    timeout(quick, pace.after_frame(1, 100_000)).await.unwrap();
    assert!(timeout(quick, pace.after_frame(2, 100_000)).await.is_err());
    tokio::join!(pace.after_frame(2, 100_000), async {
        tokio::task::yield_now().await;
        tx.send_replace(Some((0, Instant::now())));
    });
    timeout(Duration::from_secs(1), pace.after_frame(3, 100_000)).await.unwrap();
    timeout(quick, pace.after_frame(4, 100_000)).await.unwrap();
    tx.send_replace(Some((1, Instant::now())));
    assert!(timeout(quick, pace.after_frame(4, 100_000)).await.is_err());
    tx.send_replace(None);
    timeout(quick, pace.after_frame(5, 100_000)).await.unwrap();
}

/// 60Hz 화면을 왕복 `rtt`, 초당 `rate` 바이트인 회선으로 1.5초 보낸다. (초당 장수, 가장 늦은 응답 ms)
#[cfg(feature = "egfx")]
async fn pace_over(rtt: u64, rate: f64, bytes: usize) -> (f64, u64) {
    use tokio::time::{sleep, sleep_until, Duration, Instant};
    let (tx, rx) = tokio::sync::watch::channel(Some((0, Instant::now())));
    let tx = std::sync::Arc::new(tx);
    let mut pace = encoder::desktop::Pacing::new(rx);
    let worst = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let start = Instant::now();
    let mut line_free = start;
    let mut id = 0;
    let mut next = start;
    while start.elapsed() < Duration::from_millis(1500) {
        sleep_until(next).await;
        id += 1;
        let now = Instant::now();
        line_free = line_free.max(now) + Duration::from_secs_f64(bytes as f64 / rate);
        let (at, tx, worst) = (line_free + Duration::from_millis(rtt), tx.clone(), worst.clone());
        tokio::spawn(async move {
            sleep_until(at).await;
            worst.fetch_max(now.elapsed().as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
            tx.send_if_modified(|v| { let up = v.is_none_or(|v| v.0 < id); if up { *v = Some((id, Instant::now())); } up });
        });
        pace.after_frame(id, bytes).await;
        next = (next + Duration::from_micros(16_667)).max(Instant::now());
    }
    let fps = f64::from(id) / start.elapsed().as_secs_f64();
    sleep(Duration::from_millis(rtt)).await;
    (fps, worst.load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(feature = "egfx")]
#[tokio::test]
async fn pacing_fills_round_trip_but_keeps_queue_short() {
    // 왕복이 길어도 작은 프레임은 60장 가까이 보낸다.
    let (fps, _) = pace_over(70, 20e6, 12_000).await;
    assert!(fps > 50.0, "왕복 70ms에서 {fps:.0}장");
    // 외부 접속처럼 왕복이 원래 길어도 마찬가지다.
    let (fps, _) = pace_over(160, 20e6, 12_000).await;
    println!("왕복 160ms: {fps:.0}장");
    assert!(fps > 45.0, "왕복 160ms에서 {fps:.0}장");
    // 왕복이 길고 좁은 회선에서도 기준이 느슨해져 줄이 길어지지는 않는다.
    let (fps, worst) = pace_over(160, 1e6, 50_000).await;
    println!("왕복 160ms, 1MB/s: {fps:.0}장, 지연 {worst}ms");
    assert!(worst < 480, "느린 외부 회선 {fps:.0}장, 지연 {worst}ms");
    // 회선이 좁으면 줄을 세우지 않는다.
    let (fps, worst) = pace_over(20, 1e6, 50_000).await;
    assert!(fps < 32.0 && worst < 260, "좁은 회선 {fps:.0}장, 지연 {worst}ms");
}

/// 실제 화면 파일로 압축률과 시간을 잰다: SCREENS="a.raw b.raw ..." (2560x1600 BGRA)
#[cfg(feature = "egfx")]
#[test]
#[ignore]
fn measure_wire_size() {
    let load = |p: &str| BitmapUpdate { tiles: None,
        width:2560.try_into().unwrap(), height:1600.try_into().unwrap(), x:0, y:0,
        format:PixelFormat::BgrA32, stride:10240.try_into().unwrap(), data:std::fs::read(p).unwrap().into(),
    };
    let screens = std::env::var("SCREENS").unwrap();
    let mut enc = UpdateEncoder::new(DesktopSize{width:2560,height:1600},
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    enc.motion.allow_video(std::env::var("VIDEO").is_ok());
    enc.scrblt = true;
    for (n, path) in screens.split_whitespace().enumerate() {
        let b = load(path);
        if n == 1 && std::env::var("VIDEO").is_ok() { std::thread::sleep(std::time::Duration::from_secs(1)); }
        if std::env::var("SLOW").is_ok() { enc.motion.sent(std::time::Duration::from_millis(60), std::time::Duration::from_millis(50), 800_000); }
        let t = std::time::Instant::now();
        let pdus = encoder::desktop::frame(&mut enc,&b,3).unwrap();
        let encode = t.elapsed();
        let raw: usize = pdus.iter().map(|p| ironrdp_core::encode_vec(p).unwrap().len()).sum();
        let t = std::time::Instant::now();
        let wire: usize = encoder::desktop::wire(pdus,vec![],3,1005,1002).unwrap().iter().map(Vec::len).sum();
        println!("{} 압축 전 {}KB, 보낼 양 {}KB, 인코딩 {:.1}ms, 압축 {:.1}ms", path.rsplit('/').next().unwrap(),
            raw/1000, wire/1000, encode.as_secs_f64()*1e3, t.elapsed().as_secs_f64()*1e3);
    }
}

/// 초당 35장씩 3초 보낼 때 쓰는 CPU (코어 하나 = 100%). SCREENS의 화면을 번갈아 보낸다.
#[cfg(feature = "egfx")]
#[test]
#[ignore]
fn measure_cpu() {
    let cpu = || {
        let out = std::process::Command::new("ps").args(["-o", "cputime=", "-p", &std::process::id().to_string()]).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        text.trim().rsplit(':').zip([1.0, 60.0, 3600.0]).map(|(v, m)| v.parse::<f64>().unwrap() * m).sum::<f64>()
    };
    let frames: Vec<_> = std::env::var("SCREENS").unwrap().split_whitespace().map(|p| BitmapUpdate { tiles: None,
        width:2560.try_into().unwrap(), height:1600.try_into().unwrap(), x:0, y:0,
        format:PixelFormat::BgrA32, stride:10240.try_into().unwrap(), data:std::fs::read(p).unwrap().into(),
    }).collect();
    let mut enc = UpdateEncoder::new(DesktopSize{width:2560,height:1600},
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    enc.scrblt = true;
    encoder::desktop::frame(&mut enc,&frames[0],3).unwrap();
    let (c, start, mut busy) = (cpu(), std::time::Instant::now(), std::time::Duration::ZERO);
    for n in 1..=105u32 {
        let t = std::time::Instant::now();
        let pdus = encoder::desktop::frame(&mut enc,&frames[n as usize % frames.len()],3).unwrap();
        encoder::desktop::wire(pdus,vec![],3,1005,1002).unwrap();
        busy += t.elapsed();
        std::thread::sleep((std::time::Duration::from_millis(1000)*n/35).saturating_sub(start.elapsed()));
    }
    println!("CPU {:.0}%, 장당 {:.1}ms", (cpu()-c)/start.elapsed().as_secs_f64()*100.0, busy.as_secs_f64()*1000.0/105.0);
}

/// 받는 쪽처럼 압축을 풀어 화면을 그린다 (RGB). 보낸 양을 돌려준다.
#[cfg(feature = "egfx")]
struct Viewer { unzip: ironrdp_graphics::zgfx::Decompressor, width: usize, seen: Vec<u8>, video: h264::Decoder, videos: usize }

#[cfg(feature = "egfx")]
impl Viewer {
    fn new(width: usize, height: usize) -> Self {
        Self { unzip: ironrdp_graphics::zgfx::Decompressor::new(), width, seen: vec![0; width*height*3], video: Default::default(), videos: 0 }
    }

    fn show(&mut self, pdus: Vec<ironrdp_egfx::pdu::GfxPdu>) -> usize {
        use ironrdp_egfx::pdu::GfxPdu;
        let mut size = 0;
        for msg in encoder::desktop::pack(pdus).unwrap() {
            let wire = ironrdp_core::encode_vec(msg.as_ref()).unwrap();
            size += wire.len();
            let mut raw = Vec::new();
            self.unzip.decompress(&wire, &mut raw).unwrap();
            match ironrdp_core::decode::<GfxPdu>(&raw).unwrap() {
                GfxPdu::WireToSurface1(w) if w.codec_id == ironrdp_egfx::pdu::Codec1Type::Avc420 => {
                    self.videos += 1;
                    let stream = ironrdp_core::decode::<ironrdp_egfx::pdu::Avc420BitmapStream<'_>>(&w.bitmap_data).unwrap();
                    let (coded, picture) = self.video.decode(stream.data);
                    for r in &stream.rectangles {
                        for y in usize::from(r.top)..usize::from(r.bottom) { for x in usize::from(r.left)..usize::from(r.right) {
                            let p = &picture[(y*coded+x)*4..][..3];
                            self.seen[(y*self.width+x)*3..][..3].copy_from_slice(&[p[2],p[1],p[0]]);
                        } }
                    }
                }
                GfxPdu::WireToSurface1(w) => {
                    let r = w.destination_rectangle;
                    let (x, y, width, height) = (usize::from(r.left), usize::from(r.top), usize::from(r.right-r.left), usize::from(r.bottom-r.top));
                    let mut rgb = Vec::new();
                    ironrdp_graphics::rdp6::BitmapStreamDecoder::default().decode_bitmap_stream_to_rgb24(&w.bitmap_data, &mut rgb, width, height).unwrap();
                    for row in 0..height { self.seen[((y+row)*self.width+x)*3..][..width*3].copy_from_slice(&rgb[row*width*3..][..width*3]); }
                }
                GfxPdu::SurfaceToSurface(m) => {
                    let (r, to) = (m.source_rectangle, &m.destination_points[0]);
                    let old = self.seen.clone();
                    let width = usize::from(r.right-r.left)*3;
                    for y in 0..usize::from(r.bottom-r.top) {
                        let from = ((usize::from(r.top)+y)*self.width+usize::from(r.left))*3;
                        self.seen[((usize::from(to.y)+y)*self.width+usize::from(to.x))*3..][..width].copy_from_slice(&old[from..][..width]);
                    }
                }
                GfxPdu::StartFrame(_) | GfxPdu::EndFrame(_) => {}
                other => panic!("예상 밖의 명령: {other:?}"),
            }
        }
        size
    }

    /// 원본(BGRA)과 가장 많이 다른 채널의 차이
    fn worst(&self, data: &[u8]) -> u8 {
        self.seen.chunks_exact(3).zip(data.chunks_exact(4))
            .map(|(a, b)| a[0].abs_diff(b[2]).max(a[1].abs_diff(b[1])).max(a[2].abs_diff(b[0]))).max().unwrap()
    }
}

/// 크게 움직이는 곳만 H.264로 가고, 다른 곳과 멈춘 곳은 원본과 똑같다. 화면이 새로 연결되면 처음부터 풀 수 있다.
#[cfg(all(feature = "egfx", target_os = "macos"))]
#[test]
fn motion_goes_as_video_and_rest_is_exact() {
    use std::time::Duration;
    // 폭과 높이가 16의 배수가 아닌 화면도 본다.
    for (w, h) in [(1280usize, 800usize), (1366, 768), (1000, 750)] {
        let screen = |frame: usize| {
            let mut data = vec![255u8; w*h*4];
            for y in 0..h { for x in 0..w {
                let p = &mut data[(y*w+x)*4..][..3];
                if y < 640 {
                    let v = y+frame*9;
                    p.copy_from_slice(&[(x*200/w) as u8, (128.0+90.0*((v as f32)/40.0).sin()) as u8, (128.0+90.0*((x+v) as f32/55.0).cos()) as u8]);
                } else { p.copy_from_slice(&[(x*3) as u8, (y*5) as u8, (x*y) as u8]); }
            } }
            BitmapUpdate { tiles: None, width:(w as u16).try_into().unwrap(), height:(h as u16).try_into().unwrap(), x:0, y:0,
                format:PixelFormat::BgrA32, stride:(w*4).try_into().unwrap(), data:data.into() }
        };
        let mut enc = UpdateEncoder::new(DesktopSize{width:w as u16,height:h as u16},
            CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
        enc.motion.allow_video(true);
        let mut view = Viewer::new(w, h);
        let start = std::time::Instant::now();
        let mut at = Duration::ZERO;
        let still = |view: &Viewer, b: &BitmapUpdate| view.seen.chunks_exact(3).zip(b.data.chunks_exact(4)).skip(640*w)
            .all(|(a, b)| a == [b[2], b[1], b[0]]);
        for n in 0..12 {
            // 여덟째 장에서 화면(surface)을 새로 연결한다.
            let surface = if n < 8 { 3 } else { 4 };
            if n == 8 { enc.reset_framebuffer(); }
            // 압축기는 뒤에서 준비된다.
            if n == 1 { std::thread::sleep(Duration::from_secs(1)); }
            at += Duration::from_millis(30);
            enc.motion.clock = Some(start + at);
            let b = screen(n);
            let size = view.show(encoder::desktop::frame(&mut enc,&b,surface).unwrap());
            enc.motion.sent(Duration::from_millis(60), Duration::from_millis(50), 800_000);
            // 다시 연결하면 전체를 영상으로 먼저 보여 준다. 그 뒤 멈춘 곳은 원본이 된다 (끝에서 확인).
            if n < 8 { assert!(still(&view, &b), "움직이지 않은 곳이 바뀜"); }
            let error: f64 = view.seen.chunks_exact(3).zip(b.data.chunks_exact(4)).take(640*w)
                .map(|(a, b)| (0..3).map(|c| (f64::from(a[c])-f64::from(b[2-c])).powi(2)).sum::<f64>()).sum::<f64>() / (640*w*3) as f64;
            println!("{w}x{h} {n}: {}KB 오차 {error:.2}", size/1000);
            // 채널마다 평균 3 안팎. 색 범위나 색 순서가 틀리면 훨씬 커진다.
            assert!(error < 9.0, "{n}: {error}");
        }
        assert_eq!(view.videos, 11, "처음 한 장만 원본, 다시 연결할 때와 크게 바뀔 때는 바로 영상");
        assert_eq!(view.video.key_frames, 2);
        let b = screen(11);
        for _ in 0..40 {
            at += Duration::from_millis(100);
            enc.motion.clock = Some(start + at);
            view.show(encoder::desktop::frame(&mut enc,&b,4).unwrap());
        }
        assert!(enc.motion.rest_delay().is_none());
        assert_eq!(view.worst(&b.data), 0);
    }
}

/// H.264를 못 쓰면 크게 움직이는 동안 뭉쳐서 작게 보내고, 멈춘 곳은 원본과 똑같아진다.
#[cfg(feature = "egfx")]
#[test]
fn motion_without_video_is_coarse_and_rest_is_exact() {
    use std::time::Duration;
    let (w, h) = (1280usize, 800usize);
    // 위쪽 640줄은 frame마다, 맨 아래 한 타일은 clock마다 바뀐다.
    let screen = |frame: usize, clock: usize| {
        let mut data = vec![255u8; w*h*4];
        for y in 0..h { for x in 0..w {
            let p = &mut data[(y*w+x)*4..][..3];
            if y < 640 {
                let n = ((x*7919) ^ ((y+frame*37)*104729)) >> 3;
                p.copy_from_slice(&[(x/5+n%4) as u8, ((y+frame*37)/3+n%5) as u8, (x/9+n%3) as u8]);
            } else if y >= 768 && x < 64 { p.fill((clock*40) as u8); }
        } }
        BitmapUpdate { tiles: None, width:(w as u16).try_into().unwrap(), height:(h as u16).try_into().unwrap(), x:0, y:0,
            format:PixelFormat::BgrA32, stride:(w*4).try_into().unwrap(), data:data.into() }
    };
    let mut enc = UpdateEncoder::new(DesktopSize{width:w as u16,height:h as u16},
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    let mut view = Viewer::new(w, h);
    let mut sizes = Vec::new();
    let start = std::time::Instant::now();
    for n in 0..6 {
        enc.motion.clock = Some(start + Duration::from_millis(60)*n as u32);
        let b = screen(n, 0);
        sizes.push(view.show(encoder::desktop::frame(&mut enc,&b,3).unwrap()));
        if n == 0 { assert_eq!(view.worst(&b.data), 0); }
        enc.motion.sent(Duration::from_millis(60), Duration::from_millis(50), 800_000);
    }
    println!("첫 장 {}KB, 움직이는 동안 {}KB → {}KB", sizes[0]/1000, sizes[1]/1000, sizes[3]/1000);
    assert!(sizes[1] < sizes[0]/2 && sizes[3] < sizes[0]/4, "{sizes:?}");
    // 다른 곳이 계속 조금씩 바뀌어도, 멈춘 곳은 원본으로 돌아온다.
    assert!(enc.motion.rest_delay().is_some());
    let mut clock = 0;
    while enc.motion.rest_delay().is_some() {
        clock += 1;
        // 서버는 16ms마다 조금씩 되돌린다. 한꺼번에 보내지 않으므로 잡음이 많은 이 화면은 0.8초까지 걸린다.
        assert!(clock < 50, "0.8초가 지나도 원본으로 돌아오지 않음");
        enc.motion.clock = Some(start + Duration::from_millis(300 + 16*clock as u64));
        let b = screen(5, clock % 6);
        view.show(encoder::desktop::frame(&mut enc,&b,3).unwrap());
    }
    let b = screen(5, clock % 6);
    assert_eq!(view.worst(&b.data), 0);
    assert!(encoder::desktop::frame(&mut enc,&b,3).unwrap().is_empty());
}

/// SCREENS의 화면을 초당 30장으로 보낼 때 H.264의 크기와 화질 (클수록 좋다. 30dB 아래는 뭉개져 보인다)
#[cfg(all(feature = "egfx", target_os = "macos"))]
#[test]
#[ignore]
fn measure_video_quality() {
    let frames: Vec<Vec<u8>> = std::env::var("SCREENS").unwrap().split_whitespace().map(|p| std::fs::read(p).unwrap()).collect();
    let mut enc = UpdateEncoder::new(DesktopSize{width:2560,height:1600},
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    enc.motion.allow_video(true);
    let mut view = Viewer::new(2560, 1600);
    for (n, data) in frames.iter().enumerate() {
        let b = BitmapUpdate { tiles: None, width:2560.try_into().unwrap(), height:1600.try_into().unwrap(), x:0, y:0,
            format:PixelFormat::BgrA32, stride:10240.try_into().unwrap(), data:data.clone().into() };
        let t = std::time::Instant::now();
        let pdus = encoder::desktop::frame(&mut enc,&b,3).unwrap();
        let took = t.elapsed();
        let size = view.show(pdus);
        let error = view.seen.chunks_exact(3).zip(data.chunks_exact(4))
            .map(|(a, b)| (0..3).map(|c| (i64::from(a[c])-i64::from(b[2-c])).pow(2)).sum::<i64>()).sum::<i64>() as f64 / (data.len()/4*3) as f64;
        println!("{n} {}KB {:.1}ms {:.1}dB", size/1000, took.as_secs_f64()*1e3, 10.0*(65025.0/error.max(1e-3)).log10());
        std::thread::sleep(std::time::Duration::from_millis(if n == 0 { 1000 } else { 33 }).saturating_sub(t.elapsed()));
    }
}

/// SCREENS의 화면을 차례로 보내고, 받는 쪽처럼 풀어서 픽셀이 원본과 같은지 본다.
#[cfg(feature = "egfx")]
#[test]
#[ignore]
fn screens_arrive_exactly() {
    let mut enc = UpdateEncoder::new(DesktopSize{width:2560,height:1600},
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    enc.scrblt = true;
    let mut view = Viewer::new(2560, 1600);
    let start = std::time::Instant::now();
    let mut at = std::time::Duration::ZERO;
    for path in std::env::var("SCREENS").unwrap().split_whitespace() {
        let data = std::fs::read(path).unwrap();
        let b = BitmapUpdate { tiles: None, width:2560.try_into().unwrap(), height:1600.try_into().unwrap(), x:0, y:0,
            format:PixelFormat::BgrA32, stride:10240.try_into().unwrap(), data:data.clone().into() };
        // 크게 바뀌면 뭉쳐서 먼저 보내고 원본으로 되돌린다. 1.5초 안에 끝나야 한다.
        at += std::time::Duration::from_secs(1);
        let shown = at;
        enc.motion.clock = Some(start + at);
        view.show(encoder::desktop::frame(&mut enc,&b,3).unwrap());
        while let Some(delay) = enc.motion.rest_delay() {
            at += delay;
            assert!(at - shown < std::time::Duration::from_millis(1500), "{path}");
            enc.motion.clock = Some(start + at);
            view.show(encoder::desktop::frame(&mut enc,&b,3).unwrap());
        }
        assert_eq!(view.worst(&data), 0, "{path}");
        println!("{} 픽셀 일치", path.rsplit('/').next().unwrap());
    }
}

/// 데스크톱을 넘기면 글자가 소수점 위치로 움직여 옮기기만으로는 맞지 않는다. 그때는 H.264로 가고, 멈추면 원본과 같다.
#[cfg(all(feature = "egfx", target_os = "macos"))]
#[test]
fn switching_desktops_goes_as_video_and_ends_exact() {
    use std::time::Duration;
    let (w, h) = (1280usize, 800usize);
    // 4픽셀 글자 무늬
    let dot = |x: usize, y: usize| if ((x/4)*7919 ^ (y/6)*104729) % 5 < 2 { 20u32 } else { 240 };
    let screen = |shift: f64| {
        let (whole, part) = (shift as usize, (shift.fract()*256.0) as u32);
        let mut data = vec![255u8; w*h*4];
        for y in 0..h { for x in 0..w {
            let v = (dot(x+whole,y)*(256-part) + dot(x+whole+1,y)*part) >> 8;
            data[(y*w+x)*4..][..3].fill(v as u8);
        } }
        BitmapUpdate { tiles: None, width:(w as u16).try_into().unwrap(), height:(h as u16).try_into().unwrap(), x:0, y:0,
            format:PixelFormat::BgrA32, stride:(w*4).try_into().unwrap(), data:data.into() }
    };
    let mut enc = UpdateEncoder::new(DesktopSize{width:w as u16,height:h as u16},
        CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
    enc.motion.allow_video(true);
    enc.scrblt = true;
    let mut view = Viewer::new(w, h);
    let start = std::time::Instant::now();
    let mut at = Duration::ZERO;
    enc.motion.clock = Some(start);
    view.show(encoder::desktop::frame(&mut enc,&screen(0.0),3).unwrap());
    std::thread::sleep(Duration::from_secs(1));
    let mut last = screen(0.0);
    for n in 1..=10 {
        at += Duration::from_millis(20);
        enc.motion.clock = Some(start + at);
        last = screen(n as f64 * 37.4);
        view.show(encoder::desktop::frame(&mut enc,&last,3).unwrap());
        assert_eq!(view.videos, n, "{n}번째 장이 H.264가 아님");
    }
    for _ in 0..40 {
        at += Duration::from_millis(100);
        enc.motion.clock = Some(start + at);
        view.show(encoder::desktop::frame(&mut enc,&last,3).unwrap());
    }
    assert!(enc.motion.rest_delay().is_none());
    assert_eq!(view.worst(&last.data), 0);
}

/// 한도는 1초에 30Mbps이고, 쉬다가 보내는 작은 변화는 기다리지 않는다.
#[cfg(feature = "egfx")]
#[test]
fn budget_caps_every_second_without_delaying_small_changes() {
    use std::time::Duration;
    for size in [2_000usize, 60_000, 65_536] {
        let mut budget = encoder::desktop::Budget::default();
        let mut now = std::time::Instant::now();
        let mut sent = Vec::new();
        assert!(budget.has_room(now, size));
        assert_eq!(budget.spend(now, size), Duration::ZERO);
        sent.push((now, size));
        for _ in 0..6000 {
            now += budget.spend(now, size) + Duration::from_micros(200);
            sent.push((now, size));
        }
        let most = sent.iter().step_by(37).map(|&(from, _)| sent.iter()
            .filter(|s| s.0 >= from && s.0 < from + Duration::from_secs(1)).map(|s| s.1).sum::<usize>()).max().unwrap();
        assert!(most <= 3_750_000, "{size}: {most}");
        assert!(budget.take_peak() <= 3_750_000);
        // 한도까지 쓰다가도 0.2초만 쉬면 다시 바로 나간다.
        now += Duration::from_millis(200);
        assert_eq!(budget.spend(now, 60_000), Duration::ZERO);
    }
}

/// 접속 직후 화면을 다시 연결할 때마다 원본 전체를 보내지 않는다. 그래도 끝에는 원본과 똑같다.
#[cfg(all(feature = "egfx", target_os = "macos"))]
#[test]
fn startup_rebinds_are_light_and_end_exact() {
    use std::time::Duration;
    let (w, h) = (2560usize, 1600usize);
    let mut data = vec![255u8; w*h*4];
    for y in 0..h { for x in 0..w {
        let v = if (x/900+y/500)%2 == 0 { if y % 20 < 12 && ((x/2)*7919 ^ (y/3)*104729) % 5 < 2 { 30 } else { 245 } }
            else { (120.0 + 70.0*(x as f32/31.0).sin() + 50.0*(y as f32/47.0).cos()) as u8 + ((x*7919 ^ y*104729) % 9) as u8 };
        data[(y*w+x)*4..][..3].fill(v);
    } }
    let b = BitmapUpdate { tiles: None, width:(w as u16).try_into().unwrap(), height:(h as u16).try_into().unwrap(), x:0, y:0,
        format:PixelFormat::BgrA32, stride:(w*4).try_into().unwrap(), data:data.into() };
    for video in [true, false] {
        let mut enc = UpdateEncoder::new(DesktopSize{width:w as u16,height:h as u16},
            CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
        enc.motion.allow_video(video);
        let mut view = Viewer::new(w, h);
        let start = std::time::Instant::now();
        enc.motion.clock = Some(start);
        let first = view.show(encoder::desktop::frame(&mut enc,&b,1).unwrap());
        assert_eq!(view.worst(&b.data), 0);
        std::thread::sleep(Duration::from_secs(1));
        let mut at = Duration::from_secs(1);
        for n in 0..4u16 {
            enc.reset_framebuffer();
            at += Duration::from_millis(100);
            enc.motion.clock = Some(start + at);
            let size = view.show(encoder::desktop::frame(&mut enc,&b,2+n).unwrap());
            println!("H.264 {video}: 처음 {}KB, 다시 연결 {}KB", first/1000, size/1000);
            assert!(size*2 < first, "{size} {first}");
        }
        while let Some(delay) = enc.motion.rest_delay() {
            at += delay;
            enc.motion.clock = Some(start + at);
            view.show(encoder::desktop::frame(&mut enc,&b,5).unwrap());
            assert!(at < Duration::from_secs(20));
        }
        assert_eq!(view.worst(&b.data), 0);
    }
}

/// 사진 같은 큰 변화가 한 번 생기면 먼저 H.264로 보이고 곧 원본이 된다. 글자 같은 변화는 처음부터 원본이다.
#[cfg(all(feature = "egfx", target_os = "macos"))]
#[test]
fn a_heavy_change_is_shown_as_video_first() {
    use std::time::Duration;
    let (w, h) = (2560usize, 1600usize);
    let blank = vec![255u8; w*h*4];
    let with = |pixel: &dyn Fn(usize, usize) -> [u8; 3]| {
        let mut data = blank.clone();
        for y in 300..1100 { for x in 400..1600 { data[(y*w+x)*4..][..3].copy_from_slice(&pixel(x, y)); } }
        BitmapUpdate { tiles: None, width:(w as u16).try_into().unwrap(), height:(h as u16).try_into().unwrap(), x:0, y:0,
            format:PixelFormat::BgrA32, stride:(w*4).try_into().unwrap(), data:data.into() }
    };
    let photo = with(&|x, y| {
        let wave = |a: f32, b: f32| (128.0 + 60.0*(x as f32/a).sin() + 60.0*(y as f32/b).cos()) as u8;
        let grain = ((x*7919 ^ y*104729) % 13) as u8;
        [wave(31.0, 47.0)+grain, wave(53.0, 29.0)+grain, wave(71.0, 83.0)+grain]
    });
    let text = with(&|x, y| if y % 20 < 12 && ((x/2)*7919 ^ (y/3)*104729) % 5 < 2 { [30; 3] } else { [255; 3] });
    for (name, target, video) in [("사진", photo, 1), ("글자", text, 0)] {
        let mut enc = UpdateEncoder::new(DesktopSize{width:w as u16,height:h as u16},
            CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
        enc.motion.allow_video(true);
        let mut view = Viewer::new(w, h);
        let start = std::time::Instant::now();
        enc.motion.clock = Some(start);
        view.show(encoder::desktop::frame(&mut enc,&with(&|_, _| [255; 3]),3).unwrap());
        std::thread::sleep(Duration::from_secs(1));
        enc.motion.clock = Some(start + Duration::from_secs(1));
        let size = view.show(encoder::desktop::frame(&mut enc,&target,3).unwrap());
        assert_eq!(view.videos, video, "{name}");
        let (mut at, mut back) = (Duration::from_secs(1), 0);
        while let Some(delay) = enc.motion.rest_delay() {
            at += delay;
            enc.motion.clock = Some(start + at);
            back += view.show(encoder::desktop::frame(&mut enc,&target,3).unwrap());
            assert!(at < Duration::from_secs(20));
        }
        println!("{name}: 첫 장 {}KB, 되돌리기 {}KB", size/1000, back/1000);
        assert_eq!(view.worst(&target.data), 0);
    }
}

/// 데스크톱을 넘기는 움직임(화면 둘이 나란히 옆으로 미끄러짐)을 60Hz로 만들어, 회선에서 밀린 만큼 건너뛰며
/// 실제로 몇 장이 얼마 크기로 나가는지 잰다. SCREENS에 화면 둘, LINK에 회선 빠르기(MB/s).
#[cfg(all(feature = "egfx", target_os = "macos"))]
#[test]
#[ignore]
fn measure_space_switch() {
    use std::time::Duration;
    let (w, h, gap) = (2560usize, 1600usize, 60usize);
    let screens: Vec<Vec<u8>> = std::env::var("SCREENS").unwrap().split_whitespace().take(2).map(|p| std::fs::read(p).unwrap()).collect();
    let link = std::env::var("LINK").map_or(15.0, |v| v.parse::<f64>().unwrap()) * 1e6;
    // 소수점 위치에서는 옆 픽셀과 섞는다 (Retina 화면을 줄일 때처럼).
    let at = |pos: f64| {
        let (whole, part) = (pos.floor() as usize, ((pos.fract() * 256.0) as u32).min(255));
        let mut out = vec![0u8; w*h*4];
        for y in 0..h {
            let pixel = |x: usize| -> [u8; 4] {
                if x < w { screens[0][(y*w+x)*4..][..4].try_into().unwrap() }
                else if x < w+gap { [0,0,0,255] }
                else { screens[1][(y*w+(x-w-gap).min(w-1))*4..][..4].try_into().unwrap() }
            };
            for x in 0..w {
                let (a, b) = (pixel(x+whole), pixel(x+whole+1));
                for c in 0..3 { out[(y*w+x)*4+c] = ((u32::from(a[c])*(256-part) + u32::from(b[c])*part) >> 8) as u8; }
            }
        }
        BitmapUpdate { tiles: None, width:(w as u16).try_into().unwrap(), height:(h as u16).try_into().unwrap(), x:0, y:0,
            format:PixelFormat::BgrA32, stride:(w*4).try_into().unwrap(), data:out.into() }
    };
    let total = 42; // 0.7초
    let frames: Vec<_> = (0..=total).map(|n| {
        let t = n as f64 / total as f64;
        at((w+gap) as f64 * (1.0 - (1.0-t).powi(4)))
    }).collect();
    for video in [false, true] {
        let mut enc = UpdateEncoder::new(DesktopSize{width:w as u16,height:h as u16},
            CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
        enc.motion.allow_video(video);
        enc.scrblt = true;
        let mut view = Viewer::new(w, h);
        view.show(encoder::desktop::frame(&mut enc,&frames[0],3).unwrap());
        std::thread::sleep(Duration::from_secs(1));
        let mut budget = encoder::desktop::Budget::default();
        let base = std::time::Instant::now();
        let (mut clock, mut sent, mut events, mut quality) = (0.0f64, 0, Vec::new(), Vec::new());
        let mut moving = 0.0;
        // 0.7초 움직이고 멈춘다. 멈춘 뒤에는 서버처럼 rest_delay마다 되돌린다.
        while clock < 3.0 {
            let still = clock >= 0.7;
            let b = &frames[((clock*60.0) as usize + 1).min(total)];
            let t = std::time::Instant::now();
            let pdus = encoder::desktop::frame(&mut enc,b,3).unwrap();
            let took = t.elapsed().as_secs_f64();
            let size = if pdus.is_empty() { 0 } else { view.show(pdus) };
            let (mut at, mut write) = (clock+took, 0.0);
            for left in (0..size).step_by(65536) {
                let part = (size-left).min(65536);
                let t = part as f64 / link;
                events.push((at, t, part));
                write += t;
                at += t;
                at += budget.spend(base+Duration::from_secs_f64(at), part).as_secs_f64();
            }
            let held = at-clock-took-write;
            enc.motion.sent(Duration::from_secs_f64(at-clock), Duration::from_secs_f64(write), size);
            if !still {
                sent += 1;
                let e = view.seen.chunks_exact(3).zip(b.data.chunks_exact(4)).step_by(7)
                    .map(|(a, b)| (0..3).map(|c| (i64::from(a[c])-i64::from(b[2-c])).pow(2)).sum::<i64>()).sum::<i64>() as f64 / (b.data.len()/28*3) as f64;
                quality.push(10.0*(65025.0/e.max(1e-3)).log10());
            }
            let mut spent = took+write+held;
            if still {
                let Some(delay) = enc.motion.rest_delay() else {
                    if enc.sliding { enc.sliding = false; enc.scrblt = false; clock += 0.09; continue; }
                    break;
                };
                spent += delay.as_secs_f64();
            }
            let step = spent.max(1.0/60.0);
            clock += step;
            // 압축기와 되돌리기는 실제 시각을 본다.
            std::thread::sleep(Duration::from_secs_f64(step).saturating_sub(t.elapsed()));
            if !still { moving = clock; }
        }
        // 어느 100ms 동안 가장 많이 보냈나
        let window = |from: f64, len: f64| events.iter().map(|&(at, write, size)| {
            let over = (at+write).min(from+len) - at.max(from);
            if write > 0.0 && over > 0.0 { size as f64 * over / write } else { 0.0 }
        }).sum::<f64>();
        let peak = |a: f64, b: f64| (0..300).map(|n| n as f64*0.01).filter(|t| *t >= a && *t < b).map(|t| window(t, 0.1)).fold(0.0, f64::max) / 1e5;
        let second = (0..300).map(|n| window(n as f64*0.01, 1.0)).fold(0.0, f64::max)*8.0/1e6;
        println!("1초 최고 {second:.1}Mbps, H.264 {video}: 초당 {:.0}장, 화질 {:.1}dB(최저 {:.1}), 100ms 피크 움직일 때 {:.1} / 멈춘 뒤 {:.1} MB/s, 모두 {:.1}MB, 멈추고 {:.0}ms 뒤 선명",
            f64::from(sent)/moving, quality.iter().sum::<f64>()/quality.len() as f64, quality.iter().copied().fold(99.0, f64::min),
            peak(0.0, moving), peak(moving, 3.0), events.iter().map(|e| e.2).sum::<usize>() as f64/1e6, (clock-moving)*1e3);
        assert_eq!(view.worst(&frames[total].data), 0);
    }
}

/// GPU가 알려 준 바뀐 타일만 비교해도, 화면을 건너뛰어도 결과가 전체를 비교한 것과 같아야 한다.
#[test]
fn changed_tiles_give_the_same_screen_even_when_frames_are_skipped() {
    let (w, h) = (1000usize, 700usize);
    let across = w.div_ceil(64);
    let start = std::time::Instant::now();
    let make = || {
        let mut enc = UpdateEncoder::new(DesktopSize { width: w as u16, height: h as u16 },
            CmdFlags::SET_SURFACE_BITS, UpdateEncoderCodecs::new(), 262144).unwrap();
        enc.scrblt = true;
        (enc, Viewer::new(w, h))
    };
    let ((mut hinted, mut view), (mut plain, mut plain_view)) = (make(), make());
    let mut data = vec![90u8; w * h * 4];
    let mut ages = vec![1u64; across * h.div_ceil(64)];
    let mut seed = 5u64;
    let mut rnd = |n: usize| { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; seed as usize % n };
    for seq in 1..=300u64 {
        for _ in 0..rnd(4) {
            let (x, y, cw, ch) = (rnd(w), rnd(h), 1 + rnd(120), 1 + rnd(120));
            for yy in y..(y + ch).min(h) { for xx in x..(x + cw).min(w) {
                data[(yy * w + xx) * 4 + rnd(3)] ^= 1 + rnd(255) as u8;
                ages[yy / 64 * across + xx / 64] = seq;
            } }
        }
        // 셋 중 하나는 보내지 못하고 건너뛴다.
        if rnd(3) == 0 { continue; }
        let mut b = BitmapUpdate { tiles: Some(crate::display::Tiles { seq, changed: ages[..].into() }),
            width: (w as u16).try_into().unwrap(), height: (h as u16).try_into().unwrap(), x: 0, y: 0,
            format: PixelFormat::BgrA32, stride: (w * 4).try_into().unwrap(), data: data.clone().into() };
        let at = Some(start + std::time::Duration::from_millis(seq * 400));
        hinted.motion.clock = at;
        plain.motion.clock = at;
        view.show(encoder::desktop::frame(&mut hinted, &b, 3).unwrap());
        b.tiles = None;
        plain_view.show(encoder::desktop::frame(&mut plain, &b, 3).unwrap());
        assert_eq!(view.worst(&data), plain_view.worst(&data), "{seq}");
    }
}

/// 작은 곳만 바뀔 때 한 장에 드는 시간 (전체 비교 / 바뀐 타일만 비교)
#[test]
#[ignore]
fn measure_small_change() {
    let (w, h) = (2560usize, 1600usize);
    for hint in [false, true] {
        let mut enc = UpdateEncoder::new(DesktopSize { width: w as u16, height: h as u16 },
            CmdFlags::SET_SURFACE_BITS, UpdateEncoderCodecs::new(), 262144).unwrap();
        let mut ages = vec![1u64; w.div_ceil(64) * h.div_ceil(64)];
        let mut times = Vec::new();
        let mut data = vec![90u8; w * h * 4];
        for seq in 1..=400u64 {
            for y in 800..830 { for x in 1300..1330 { data[(y * w + x) * 4] = (seq * 7) as u8 ^ x as u8; } }
            for i in [12 * 40 + 20] { ages[i] = seq; }
            let b = BitmapUpdate { tiles: hint.then(|| crate::display::Tiles { seq, changed: ages[..].into() }),
                width: (w as u16).try_into().unwrap(), height: (h as u16).try_into().unwrap(), x: 0, y: 0,
                format: PixelFormat::BgrA32, stride: (w * 4).try_into().unwrap(), data: data.clone().into() };
            let t = std::time::Instant::now();
            encoder::desktop::frame(&mut enc, &b, 3).unwrap();
            times.push(t.elapsed().as_micros());
        }
        times.drain(..20);
        println!("타일 정보 {hint}: 평균 {}us", times.iter().sum::<u128>() / times.len() as u128);
    }
}

/// 느린 회선에서는 압축기가 비트율을 맞추려고 장을 건너뛴다. 그것을 고장으로 보고 원본을 보내면
/// 몇십 배 큰 장이 나가 더 느려지고, 세 번 이어지면 그 접속에서 H.264를 못 쓰게 됐다.
#[cfg(all(feature = "egfx", target_os = "macos"))]
#[test]
fn a_slow_link_keeps_using_video() {
    use std::time::Duration;
    let (w, h) = (2560usize, 1600usize);
    // 글자가 스크롤되고, 넷째 장마다 화면이 크게 달라진다.
    let frames: Vec<_> = (0..12usize).map(|n| {
        let mut data = vec![255u8; w*h*4];
        for y in 0..h { for x in 0..w {
            let v = y + n*24;
            let on = n % 4 == 0 && ((x/2)*7919 ^ (v/2)*104_729) % 7 < 3 || v % 24 < 12 && ((x/3)*7919 ^ (v/3)*104_729) % 7 < 3;
            if on { data[(y*w+x)*4..][..3].copy_from_slice(&[(x%255) as u8, 30, (v % 200) as u8]); }
        } }
        BitmapUpdate { tiles: None, width:(w as u16).try_into().unwrap(), height:(h as u16).try_into().unwrap(), x:0, y:0,
            format:PixelFormat::BgrA32, stride:(w*4).try_into().unwrap(), data:data.into() }
    }).collect();
    for gap in [16u64, 33, 100] {
        let mut enc = UpdateEncoder::new(DesktopSize{width:w as u16,height:h as u16},
            CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
        enc.motion.allow_video(true);
        let mut view = Viewer::new(w, h);
        view.show(encoder::desktop::frame(&mut enc,&frames[0],3).unwrap());
        std::thread::sleep(Duration::from_millis(600));
        let (mut sizes, mut slowest) = (Vec::new(), Duration::ZERO);
        for n in 1..30 {
            let t = std::time::Instant::now();
            let pdus = encoder::desktop::frame(&mut enc,&frames[n%12],3).unwrap();
            slowest = slowest.max(t.elapsed());
            sizes.push(view.show(pdus)/1000);
            // 열째 장부터 회선이 초당 0.27MB로 막힌다.
            if n > 10 { enc.motion.sent(Duration::from_millis(160), Duration::from_millis(150), 40_000); }
            else { enc.motion.sent(Duration::from_millis(20), Duration::from_millis(1), 200_000); }
            std::thread::sleep(Duration::from_millis(gap).saturating_sub(t.elapsed()));
        }
        println!("{gap}ms: H.264 {}장, 가장 오래 걸린 압축 {}ms, 크기(KB) {sizes:?}", view.videos, slowest.as_millis());
        assert_eq!(view.videos, 29, "{gap}ms: 압축기가 건너뛴 장도 영상으로 보낸다");
    }
}

/// 초당 0.5MB, 왕복 12ms인 회선 앞에 256KB 대기열이 있을 때, 큰 장이 이어져도 줄이 길어지지 않아야 한다.
#[cfg(feature = "egfx")]
#[tokio::test(start_paused = true)]
async fn a_narrow_link_does_not_queue_old_frames() {
    use tokio::time::{sleep_until, Duration, Instant};
    for (link, rtt, most) in [(0.5e6, 12u64, 400u128), (1.5e6, 12, 250), (0.5e6, 120, 560)] {
        let (tx, rx) = tokio::sync::watch::channel(Some((0, Instant::now())));
        let tx = std::sync::Arc::new(tx);
        let mut pace = encoder::desktop::Pacing::new(rx);
        let mut motion = encoder::desktop::Motion::default();
        let start = Instant::now();
        let (mut free, mut lag, mut sent) = (start, Vec::new(), 0usize);
        for id in 1..=400u32 {
            let t = Instant::now();
            // 비트율에 맞춘 장들 사이에 가끔 큰 장이 섞인다.
            let bytes = if id % 12 == 0 { 90_000 } else { 25_000 };
            let done = free.max(t) + Duration::from_secs_f64(bytes as f64 / link);
            free = done;
            // 대기열에 들어갈 자리가 날 때까지는 쓰기가 막힌다.
            sleep_until(done - Duration::from_secs_f64(262_144.0 / link).min(done - t)).await;
            let write = t.elapsed();
            let arrive = done + Duration::from_millis(rtt);
            let tx = tx.clone();
            tokio::spawn(async move {
                sleep_until(arrive).await;
                tx.send_if_modified(|v| { let up = v.is_none_or(|v| v.0 < id); if up { *v = Some((id, Instant::now())); } up });
            });
            pace.rate = motion.rate();
            pace.after_frame(id, bytes).await;
            if let Some(rate) = pace.take_measured() { motion.measured(rate); }
            motion.sent(t.elapsed(), write, bytes);
            if id > 40 { lag.push((arrive - t).as_millis()); sent += bytes; }
            sleep_until(t + Duration::from_millis(16)).await;
        }
        lag.sort_unstable();
        let used = sent as f64 / start.elapsed().as_secs_f64() / link;
        println!("{:.1}MB/s 왕복 {rtt}ms: 늦음 가운데 {}ms, 95% {}ms, 잰 빠르기 {:.2}MB/s, 회선 사용 {:.0}%",
            link/1e6, lag[lag.len()/2], lag[lag.len()*95/100], motion.rate()/1e6, used*100.0);
        assert!(lag[lag.len()*95/100] < most, "늦음 {}ms", lag[lag.len()*95/100]);
        assert!((0.7..1.5).contains(&(motion.rate() / link)), "잰 빠르기 {}", motion.rate());
        assert!(used > 0.7, "회선 사용 {used:.2}");
    }
}

/// 응답이 가끔 크게 늦는 회선에서 초당 몇 장이 나가고 화면이 얼마나 늦는지. (초당 장수, 늦음 가운데 ms, 95% ms)
#[cfg(feature = "egfx")]
async fn pace_with_hiccups(delay: u64, rate: f64, bytes: usize, every: u32, stall: u64) -> (f64, u128, u128) {
    use tokio::time::{sleep, sleep_until, Duration, Instant};
    let (tx, rx) = tokio::sync::watch::channel(Some((0, Instant::now())));
    let tx = std::sync::Arc::new(tx);
    let mut pace = encoder::desktop::Pacing::new(rx);
    let start = Instant::now();
    let (mut line, mut next, mut lag) = (start, start, Vec::new());
    for id in 1..=600u32 {
        sleep_until(next).await;
        let taken = Instant::now();
        sleep(Duration::from_millis(13)).await; // 압축
        line = line.max(Instant::now()) + Duration::from_secs_f64(bytes as f64 / rate);
        if id % every == 0 { line += Duration::from_millis(stall); } // 잃어버린 것을 다시 보내는 동안
        let (at, tx) = (line + Duration::from_millis(delay), tx.clone());
        lag.push((at - taken).as_millis());
        tokio::spawn(async move {
            sleep_until(at).await;
            tx.send_if_modified(|v| { let up = v.is_none_or(|v| v.0 < id); if up { *v = Some((id, Instant::now())); } up });
        });
        pace.after_frame(id, bytes).await;
        next = (next + Duration::from_micros(16_667)).max(Instant::now());
    }
    let fps = 600.0 / start.elapsed().as_secs_f64();
    lag.sort_unstable();
    (fps, lag[300], lag[570])
}

#[cfg(feature = "egfx")]
#[tokio::test(start_paused = true)]
async fn late_answers_do_not_stop_the_motion() {
    // 열 장마다 한 번 0.06초씩 늦는다.
    for (delay, rate, least) in [(25, 10e6, 56.0), (45, 10e6, 50.0), (25, 3.3e6, 54.0)] {
        let (fps, mid, late) = pace_with_hiccups(delay, rate, 37_000, 10, 60).await;
        println!("응답 {delay}ms, {:.1}MB/s: {fps:.0}장, 늦음 {mid}ms, 95% {late}ms", rate/1e6);
        assert!(fps > least, "{fps:.0}장");
        assert!(late < 130, "늦음 {late}ms");
    }
}

/// 움직임 기록은 멈춘 시간을 빼고, 캡처된 장 수와 보낸 장 수를 따로 센다.
#[cfg(feature = "egfx")]
#[test]
fn cadence_separates_waiting_from_work() {
    use std::time::Duration;
    let ms = Duration::from_millis;
    let spent = encoder::desktop::Spent { encode: ms(13), write: ms(2), held: ms(0), ack: ms(5) };
    let mut c = encoder::desktop::Cadence::default();
    assert_eq!(c.take(), None);
    c.add(false, None, spent, Some(1));
    // 한 장 보낼 때마다 두 장씩 캡처된다.
    for n in 1..=10 { c.add(true, Some(ms(25)), spent, Some(1 + n * 2)); }
    // 0.2초 멈췄다.
    c.add(true, Some(ms(200)), spent, Some(22));
    let line = c.take().unwrap();
    println!("{line}");
    assert!(line.starts_with("보냄 초당 40.0장 / 캡처됨 초당 80.0장, 한 장에 압축 13.0ms, 쓰기 2.0ms, 한도 대기 0.0ms, 응답 대기 5.0ms, 새 화면 대기 5.0ms"), "{line}");
    assert!(line.ends_with("36ms까지 10 / 70ms까지 0 / 그 이상 0, 멈춤 1번"), "{line}");
    // 일이 오래 걸려 늦은 장은 멈춘 것이 아니다. 화면을 다시 이어서 번호가 줄어도 괜찮다.
    c.add(true, Some(ms(300)), encoder::desktop::Spent { write: ms(280), ..spent }, Some(3));
    assert!(c.take().unwrap().ends_with("그 이상 1, 멈춤 0번"));
}

/// 오래 이어지는 스크롤에서 초당 몇 장이 나가고 한 장이 얼마나 큰지 잰다. 시간은 실제로 흐른다.
/// `PAGE`는 폭 2560, 높이 4000인 BGRA 그림 파일이다.
#[cfg(all(feature = "egfx", target_os = "macos"))]
#[test]
#[ignore]
fn measure_long_scroll() {
    use std::time::{Duration, Instant};
    let (w, h) = (2560usize, 1600usize);
    let page = std::fs::read(std::env::var("PAGE").unwrap()).unwrap();
    // 회선이 한 장마다 더 잡아먹는 시간 (응답 대기, 다시 보내기)
    let link = std::env::var("LINK_MS").map_or(0, |v| v.parse::<u64>().unwrap());
    for speed in [12usize, 40, 90, 91] {
        // 끝까지 가면 거꾸로 되돌아온다.
        let end = 4000 - h;
        let frames: Vec<_> = (0..end/speed).map(|n| BitmapUpdate { tiles: None,
            width:(w as u16).try_into().unwrap(), height:(h as u16).try_into().unwrap(), x:0, y:0,
            format:PixelFormat::BgrA32, stride:(w*4).try_into().unwrap(), data:page[n*speed*w*4..][..w*h*4].to_vec().into() }).collect();
        // 마지막은 장마다 모두 달라지는 동영상 같은 화면이다.
        let frames: Vec<_> = if speed != 91 { frames } else { frames.iter().enumerate().map(|(n, f)| {
            let mut data = f.data.to_vec();
            let mut noise = n as u32 * 7919 + 1;
            for (i, p) in data.chunks_exact_mut(4).enumerate() {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                let v = 128.0 + 50.0*(x/61.0 + n as f32*0.3).sin() + 50.0*(y/47.0 - n as f32*0.2).cos() + (noise >> 28) as f32;
                for c in &mut p[..3] { *c = ((f32::from(*c) + v) / 2.0) as u8; }
            }
            BitmapUpdate { data: data.into(), ..f.clone() }
        }).collect() };
        let last_frame = frames.len() - 1;
        let mut enc = UpdateEncoder::new(DesktopSize{width:w as u16,height:h as u16},
            CmdFlags::SET_SURFACE_BITS,UpdateEncoderCodecs::new(),262144).unwrap();
        enc.motion.allow_video(true);
        let mut view = Viewer::new(w, h);
        view.show(encoder::desktop::frame(&mut enc,&frames[0],3).unwrap());
        std::thread::sleep(Duration::from_secs(1));
        enc.motion.videos = 0;
        let mut budget = encoder::desktop::Budget::default();
        let mut kept = Vec::new();
        let start = Instant::now();
        let (mut sizes, mut encode, mut held, mut gaps, mut last) = (Vec::new(), Duration::ZERO, Duration::ZERO, Vec::new(), start);
        while start.elapsed() < Duration::from_secs(5) {
            let t = Instant::now();
            let tick = (start.elapsed().as_secs_f64()*60.0) as usize;
            let n = if tick/last_frame % 2 == 0 { tick%last_frame } else { last_frame - tick%last_frame };
            let pdus = encoder::desktop::frame(&mut enc,&frames[n],3).unwrap();
            kept.push((n, pdus.clone()));
            let batches = encoder::desktop::wire(pdus,vec![],3,1005,1002).unwrap();
            encode += t.elapsed();
            let mut size = 0;
            for b in &batches {
                size += b.len();
                let wait = budget.spend(Instant::now(), b.len());
                held += wait;
                std::thread::sleep(wait);
            }
            // 네 장에 한 번은 응답이 늦는다.
            std::thread::sleep(Duration::from_millis(if sizes.len() % 4 == 0 { link * 3 } else { link }));
            enc.motion.sent(t.elapsed(), Duration::from_millis(1), size);
            sizes.push(size); gaps.push(last.elapsed().as_millis());
            last = Instant::now();
            // 다음 화면이 나올 때까지
            std::thread::sleep(Duration::from_secs_f64((tick+1) as f64/60.0).saturating_sub(start.elapsed()));
        }
        // 화질은 다 보낸 뒤에 잰다.
        let quality: Vec<_> = kept.into_iter().enumerate().filter_map(|(i, (n, pdus))| {
            view.show(pdus);
            (i % 10 == 9).then(|| {
                let e = view.seen.chunks_exact(3).zip(frames[n].data.chunks_exact(4)).step_by(7)
                    .map(|(a, b)| (0..3).map(|c| (i64::from(a[c])-i64::from(b[2-c])).pow(2)).sum::<i64>()).sum::<i64>() as f64 / (w*h/7*3) as f64;
                10.0*(65025.0/e.max(1e-3)).log10()
            })
        }).collect();
        println!("처음 장들(KB) {:?}", sizes.iter().take(24).map(|s| s/1000).collect::<Vec<_>>());
        gaps.sort_unstable();
        let mut sorted = sizes.clone();
        sorted.sort_unstable();
        let count = sizes.len() as f64;
        println!("한 장에 {speed}줄: 초당 {:.1}장 (H.264 {}/{}), 가운데 {}KB 95% {}KB, {:.1}Mbps, 간격 95% {}ms 최대 {}ms, 압축 {:.1}ms, 한도 대기 {:.1}ms, 화질 {:.1}dB(최저 {:.1})",
            count/5.0, enc.motion.videos, sizes.len(), sorted[sorted.len()/2]/1000, sorted[sorted.len()*95/100]/1000, sizes.iter().sum::<usize>() as f64*8.0/5e6,
            gaps[gaps.len()*95/100], gaps[gaps.len()-1], encode.as_secs_f64()*1e3/count, held.as_secs_f64()*1e3/count,
            quality.iter().sum::<f64>()/quality.len() as f64, quality.iter().copied().fold(99.0, f64::min));
    }
}
