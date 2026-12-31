// MS-RDPEGFX: a desktop copy and every exposed region must be in the same frame.
use super::{slide, BitmapUpdate, Framebuffer, Rect, UpdateEncoder};
use anyhow::{ensure, Context, Result};
use std::time::Duration;
use ironrdp_core::{Encode, EncodeResult, WriteCursor};
use ironrdp_dvc::{DvcEncode, DvcMessage};
use ironrdp_egfx::pdu::*;
#[path = "desktop_zgfx.rs"]
mod desktop_zgfx;
#[path = "desktop_planar.rs"]
mod desktop_planar;
#[path = "desktop_diff.rs"]
mod desktop_diff;
#[path = "desktop_motion.rs"]
mod desktop_motion;
pub(crate) use desktop_motion::Motion;
#[cfg(target_os = "macos")]
#[path = "desktop_video.rs"]
mod desktop_video;

/// 압축용 스레드. 코어 수만큼 두면 작은 변화에도 모두 깨어나 할 일을 찾느라 CPU를 쓴다.
#[cfg(feature = "rayon")]
fn workers() -> &'static rayon::ThreadPool {
    static POOL: std::sync::OnceLock<rayon::ThreadPool> = std::sync::OnceLock::new();
    POOL.get_or_init(|| rayon::ThreadPoolBuilder::new().num_threads(4)
        .thread_name(|n| format!("mrdp-encode-{n}")).build().expect("encoder threads"))
}
/// 이보다 작은 변화는 스레드를 깨우지 않고 바로 압축한다 (1ms 안쪽).
#[cfg(feature = "rayon")]
const PARALLEL_PIXELS: usize = 256 * 1024;
#[cfg(feature = "rayon")]
const PARALLEL_BYTES: usize = 96 * 1024;
use ironrdp_pdu::geometry::ExclusiveRectangle;
use ironrdp_svc::{server_encode_svc_messages, ChannelFlags};

struct Segment(Vec<u8>);
impl DvcEncode for Segment {}
impl Encode for Segment {
    fn name(&self) -> &'static str { "DesktopGfx" }
    fn size(&self) -> usize { self.0.len() }
    fn encode(&self, dst: &mut WriteCursor<'_>) -> EncodeResult<()> {
        ironrdp_core::ensure_size!(in: dst, size: self.size());
        dst.write_slice(&self.0);
        Ok(())
    }
}

/// 한 프레임의 PDU들을 순서대로 압축한다. 뒤의 PDU가 앞의 PDU를 참조하므로 순서를 지켜 보내야 한다.
pub(crate) fn pack(pdus: Vec<GfxPdu>) -> Result<Vec<DvcMessage>> {
    let bytes = pdus.iter().map(ironrdp_core::encode_vec).collect::<std::result::Result<Vec<_>, _>>()?;
    let frame = desktop_zgfx::Frame::new(&bytes);
    let chunks = frame.chunks();
    #[cfg(feature = "rayon")]
    let segments = if frame.len() < PARALLEL_BYTES {
        chunks.into_iter().map(|(a, b)| frame.segment(a, b)).collect()
    } else {
        use rayon::prelude::*;
        workers().install(|| chunks.into_par_iter().map(|(a, b)| frame.segment(a, b)).collect())
    };
    #[cfg(not(feature = "rayon"))]
    let segments = chunks.into_iter().map(|(a, b)| frame.segment(a, b)).collect();
    Ok(frame.assemble(segments).into_iter().map(|b| Box::new(Segment(b)) as DvcMessage).collect())
}

/// `block`이 있으면 그만큼 뭉쳐 줄인 색으로, 없으면 원본 그대로 압축한다.
fn region(b: &BitmapUpdate, (r, block): (Rect, Option<usize>), surface_id: u16) -> Result<GfxPdu> {
    let Rect { x, y, width, height } = r;
    let bitmap_data = if let Some(block) = block {
        let pixels = desktop_motion::reduced(&b.data, b.stride.get(), &r, block);
        desktop_planar::encode(&pixels, width*4, Rect::new(0,0,width,height))
    } else {
        desktop_planar::encode(&b.data, b.stride.get(), r)
    };
    Ok(GfxPdu::WireToSurface1(WireToSurface1Pdu {
        surface_id, codec_id: Codec1Type::Planar, pixel_format: PixelFormat::XRgb,
        destination_rectangle: ExclusiveRectangle {
            left:x.try_into()?, top:y.try_into()?, right:(x+width).try_into()?, bottom:(y+height).try_into()?,
        }, bitmap_data,
    }))
}

/// 원본으로 이보다 크면 (Planar로 압축한 뒤, 바이트) H.264로 먼저 보여 준다.
const HEAVY: usize = 1_000_000;
/// H.264를 못 쓰면 이보다 클 때 뭉쳐서 먼저 보여 준다.
const HEAVY_WITHOUT_VIDEO: usize = 600_000;

fn payload(pdus: &[GfxPdu]) -> usize {
    pdus.iter().map(|p| if let GfxPdu::WireToSurface1(w) = p { w.bitmap_data.len() } else { 0 }).sum()
}

/// 영역들을 Planar로 압축한다. 순서는 그대로다.
fn regions(b: &BitmapUpdate, rects: &[Rect], block: Option<usize>, surface_id: u16) -> Result<Vec<GfxPdu>> {
    let mut tiles = Vec::new();
    for r in rects {
        // Keep individual DVC messages bounded, including noisy pixels.
        let rows = (128*1024/r.width).max(1);
        for y in (0..r.height).step_by(rows) {
            tiles.push((Rect::new(r.x,r.y+y,r.width,rows.min(r.height-y)),block));
        }
    }
    // Indexed parallel collection preserves copy-before-paint ordering.
    #[cfg(feature = "rayon")]
    if tiles.iter().map(|(r,_)| r.width*r.height).sum::<usize>() >= PARALLEL_PIXELS {
        use rayon::prelude::*;
        return workers().install(|| tiles.into_par_iter().map(|r| region(b,r,surface_id)).collect());
    }
    tiles.into_iter().map(|r| region(b,r,surface_id)).collect()
}

// The copy is already in the shadow. Preserve the entire exposed strip,
// but avoid retransmitting unchanged texture around moving text and rules.
fn compact_repairs(fb: &Framebuffer, b: &BitmapUpdate, mut changes: Vec<Rect>) -> Vec<Rect> {
    for r in changes.iter_mut().skip(1) {
        let mut left = r.width;
        let mut right = 0;
        let mut top = r.height;
        let mut bottom = 0;
        for row in 0..r.height {
            let off = (row+r.y)*fb.stride + r.x*4;
            let src = (row+r.y)*b.stride.get() + r.x*4;
            let old = &fb.data[off..off+r.width*4];
            let new = &b.data[src..src+r.width*4];
            if old == new { continue; }
            top = top.min(row);
            bottom = row+1;
            if left > 0 {
                if let Some(i) = old[..left*4].iter().zip(new).position(|(a,b)| a != b) {
                    left = i/4;
                }
            }
            if right < r.width {
                if let Some(i) = old[right*4..].iter().zip(&new[right*4..]).rposition(|(a,b)| a != b) {
                    right += i/4+1;
                }
            }
            if top == 0 && left == 0 && right == r.width {
                // Dense updates are cheaper to paint as-is.
                bottom = r.height;
                break;
            }
        }
        if right > left { *r = Rect::new(r.x+left,r.y+top,right-left,bottom-top); }
    }
    // Merge aligned strips, but keep the exposed edge first.
    let mut out: Vec<Rect> = Vec::with_capacity(changes.len());
    for r in changes {
        if out.len() > 1 {
            if let Some(last) = out.last_mut() {
                if last.x == r.x && last.width == r.width && last.y+last.height == r.y {
                    last.height += r.height;
                    continue;
                }
            }
        }
        out.push(r);
    }
    out
}

pub(crate) fn frame(enc: &mut UpdateEncoder, b: &BitmapUpdate, surface_id: u16) -> Result<Vec<GfxPdu>> {
    ensure!(enc.is_full_frame(b) && b.x==0 && b.y==0 && b.format==ironrdp_graphics::image_processing::PixelFormat::BgrA32, "invalid desktop snapshot");
    let stride = b.stride.get();
    let row = usize::from(b.width.get())*4;
    ensure!(stride >= row && b.data.len() >= (usize::from(b.height.get())-1)*stride+row,"short desktop snapshot");
    let now = enc.motion.now();
    let (width,height) = (row/4,usize::from(b.height.get()));
    enc.motion.prepare(width,height);
    let old = &mut enc.framebuffer;
    // 끝까지 마쳐야 다시 넣는다. 도중에 실패하면 다음에는 전체를 비교한다.
    let since = old.as_mut().and_then(|fb| fb.seq.take());
    // 이미 H.264로 보내는 중이면 옮긴 자리를 찾지 않는다. 그대로 이어서 보내는 편이 작고 빠르다.
    let mut movement = old.as_ref().filter(|_| enc.scrblt && !enc.motion.streaming(width,height,now))
        .and_then(|fb| slide::detect(fb,b,enc.sliding));
    // A fractional displacement changes the rasterization across the desktop.
    // Copy the previous client pixels, then encode the exposed edge and
    // corrections. The next static capture (or idle timer) reconciles exactly.
    let mut changes = if let (Some(fb),Some(m)) = (old.as_mut(),movement) {
        m.apply(fb);
        compact_repairs(fb,b,slide::residuals(fb,b,m))
    } else {
        match old.as_ref() {
            Some(fb) if fb.width == b.width && fb.height == b.height =>
                // GPU가 알려 준, 지난번에 보낸 뒤로 바뀐 타일만 본다. 혹시 틀려도 남지 않게 가끔은 전체를 본다.
                match (&b.tiles,since) {
                    (Some(t),Some(since)) if t.seq % 128 != 0 && t.changed.len() == desktop_diff::tiles(width,height) =>
                        desktop_diff::rects(&fb.data,fb.stride,&b.data,stride,width,height,|i| t.changed[i] > since),
                    _ => desktop_diff::rects(&fb.data,fb.stride,&b.data,stride,width,height,|_| true),
                },
            _ => UpdateEncoder::changes(old.as_ref(),b),
        }
    };
    // 데스크톱을 넘길 때는 글자가 소수점 위치로 움직여, 옮기고도 고칠 곳이 장마다 1MB를 넘는다 (초당 10장).
    // 그럴 때는 옮기지 않고 화면 전체를 H.264로 보낸다. 고칠 곳이 적으면 옮기는 쪽이 작고 선명하다.
    if movement.is_some() && enc.motion.prefers_video(&changes,width,height) {
        movement = None;
        changes = vec![Rect::new(0,0,width,height)];
    }
    enc.sliding = movement.is_some();
    // 크게 움직일 때는 색을 조금 줄여 보내고, 멈춘 곳은 원본으로 되돌린다.
    let mut reduce = false;
    let mut rested = Vec::new();
    if old.is_none() {
        enc.motion.clear();
    } else if movement.is_some() {
        enc.motion.moved(now);
        reduce = enc.motion.coarse_slide(&changes,width,height,now);
        if reduce { enc.motion.mark(&changes,width,height,now); }
    } else {
        reduce = enc.motion.update(&changes,width,height,now);
        rested = enc.motion.rested(width,height,now);
    }
    let seq = b.tiles.as_ref().map(|t| t.seq);
    if changes.is_empty() && rested.is_empty() && movement.is_none() {
        if let Some(fb) = old.as_mut() { fb.seq = seq; }
        return Ok(Vec::new());
    }
    enc.frame_id = enc.frame_id.wrapping_add(1);
    let frame_id = enc.frame_id;
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let timestamp = Timestamp { milliseconds:t.subsec_millis() as u16, seconds:(t.as_secs()%60) as u8,
        minutes:(t.as_secs()/60%60) as u8, hours:(t.as_secs()/3600%24) as u16 };
    let mut out = vec![GfxPdu::StartFrame(StartFramePdu {timestamp,frame_id})];
    if let Some(m) = movement {
        out.push(GfxPdu::SurfaceToSurface(SurfaceToSurfacePdu {
            source_surface_id:surface_id, destination_surface_id:surface_id,
            source_rectangle:ExclusiveRectangle { left:m.src.try_into()?,top:0,right:(m.src+m.width).try_into()?,bottom:m.height.try_into()? },
            destination_points:vec![Point{x:m.dst.try_into()?,y:0}],
        }));
    }
    // 바뀐 곳은 H.264로, 되돌릴 곳은 그 뒤에 원본으로 보낸다. H.264를 못 쓰면 색만 줄인다.
    let mut video = if reduce { enc.motion.video(&b.data,stride,width,height,surface_id,&changes) } else { None };
    // 화면을 다시 연결할 때마다 (접속 직후 네 번) 원본 전체를 보내면 한 번에 0.5초씩 회선을 막는다.
    // 원본은 처음 한 번만 보내고, 그 뒤로는 가볍게 보여 준 다음 멈춘 곳부터 원본으로 되돌린다.
    let again = old.is_none() && std::mem::replace(&mut enc.motion.shown,true);
    if again {
        video = enc.motion.video(&b.data,stride,width,height,surface_id,&changes);
        enc.motion.mark(&changes,width,height,now);
    }
    let coarse = (reduce || again).then(|| if again { enc.motion.block().max(2) } else { enc.motion.block() });
    let mut exact = if video.is_some() { Vec::new() } else { regions(b,&changes,coarse,surface_id)? };
    if reduce && video.is_none() { enc.motion.coarse_sent(payload(&exact)); }
    // 사진이나 새 창처럼 한 번에 크게 바뀌면 원본은 한도에 걸려 한참 뒤에야 다 보인다.
    // 먼저 H.264로 보여 주고, 그대로 있으면 원본으로 되돌린다.
    let heavy = enc.motion.affordable(if enc.motion.video_ready(width,height) { HEAVY } else { HEAVY_WITHOUT_VIDEO });
    if !reduce && old.is_some() && payload(&exact) > heavy {
        video = enc.motion.video(&b.data,stride,width,height,surface_id,&changes);
        if video.is_some() {
            exact.clear();
        } else {
            enc.motion.start_coarse(now);
            exact = regions(b,&changes,Some(enc.motion.block()),surface_id)?;
            enc.motion.coarse_sent(payload(&exact));
        }
        enc.motion.mark(&changes,width,height,now);
    }
    if let Some(bitmap_data) = video {
        out.push(GfxPdu::WireToSurface1(WireToSurface1Pdu {
            surface_id, codec_id: Codec1Type::Avc420, pixel_format: PixelFormat::XRgb,
            destination_rectangle: ExclusiveRectangle { left:0,top:0,right:b.width.get(),bottom:b.height.get() },
            bitmap_data,
        }));
    }
    out.extend(exact);
    if !rested.is_empty() {
        let back = regions(b,&rested,None,surface_id)?;
        enc.motion.refined(&rested,payload(&back));
        out.extend(back);
    }
    out.push(GfxPdu::EndFrame(EndFramePdu {frame_id}));
    if let Some(fb) = old.as_mut() {
        fb.update_diffs(b,&changes);
    } else {
        let fb: Framebuffer = b.clone().try_into().map_err(anyhow::Error::msg)?;
        *old = Some(fb);
    }
    if let Some(fb) = old.as_mut() { fb.seq = seq; }
    Ok(out)
}

pub(crate) fn wire(pdus: Vec<GfxPdu>, mut setup: Vec<DvcMessage>, channel:u32, svc:u16, user:u16) -> Result<Vec<Vec<u8>>> {
    let mut batches = Vec::new();
    setup.extend(pack(pdus)?);
    for msg in setup {
        let messages = ironrdp_dvc::encode_dvc_messages(channel,vec![msg],ChannelFlags::SHOW_PROTOCOL)?;
        let bytes = server_encode_svc_messages(messages,svc,user).context("desktop SVC")?;
        if let Some(last) = batches.last_mut().filter(|v: &&mut Vec<u8>| v.len()+bytes.len() <= 65536) {
            last.extend_from_slice(&bytes);
        } else { batches.push(bytes); }
    }
    Ok(batches)
}

// Acknowledge counts describe decoding only. A Windows client can consume
// frames before its presentation window is ready. Rebind a few times after startup
// and on an explicit output resume, never on ordinary incremental frames.
/// 화면을 연결하고 나서 다시 연결할 때까지 차례로 기다리는 시간 (0.3초, 0.7초, 1.2초 시점).
/// 클라이언트 창이 언제 준비되는지 알 수 없어, 일찍 준비된 창이 검게 남아 있지 않게 나눠 보낸다.
const STARTUP_REBINDS: [Duration; 3] =
    [Duration::from_millis(300), Duration::from_millis(400), Duration::from_millis(500)];
/// 전체 화면 한 장을 쓰는 데 이보다 오래 걸리면 느린 회선이다. 줄이 쌓이지 않게 마지막 한 번만 보낸다.
const SLOW_WRITE: Duration = Duration::from_millis(400);

#[derive(Default)]
pub(crate) struct Output {
    surface: Option<u16>,
    retry_pending: bool,
    /// 접속 직후의 다시 연결을 마쳤다. 그 전에 클라이언트가 새로고침을 요청해도
    /// 예약된 다시 연결을 취소하지 않고 뒤로 미룬다 (취소하면 검은 화면이 남는다).
    started: bool,
    /// 예약대로 다시 연결한 횟수
    rebinds: usize,
    /// 이번 연결이 예약된 것인지. 아니면 (클라이언트의 새로고침) 예약을 처음부터 다시 센다.
    scheduled: bool,
}

impl Output {
    /// 예약한 시간이 되었다. 마지막 차례면 접속 직후의 다시 연결이 끝난다.
    pub(crate) fn startup_tick(&mut self) {
        if !self.active() || self.started { return; }
        self.rebinds += 1;
        self.scheduled = true;
        self.started = self.rebinds >= STARTUP_REBINDS.len();
    }

    pub(crate) fn active(&self) -> bool { self.surface.is_some() }

    pub(crate) fn bind(&mut self, gfx: &mut ironrdp_egfx::server::GraphicsPipelineServer,
                       width: u16, height: u16, redraw: bool) -> Result<(u16, bool)> {
        use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
        ensure!(width > 0 && height > 0, "empty desktop");
        if let Some(id) = self.surface {
            if !redraw { return Ok((id, false)); }
        }
        let initial = self.surface.is_none();
        let monitor = Monitor {
            left: 0, top: 0, right: i32::from(width)-1, bottom: i32::from(height)-1,
            flags: MonitorFlags::PRIMARY,
        };
        gfx.resize_with_monitors(width, height, vec![monitor]);
        let id = gfx.create_surface(width, height).context("desktop surface")?;
        ensure!(gfx.map_surface_to_output(id, 0, 0), "desktop mapping");
        self.surface = Some(id);
        if !std::mem::take(&mut self.scheduled) { self.rebinds = 0; }
        self.retry_pending = !self.started;
        tracing::info!(width, height, id, initial, "RDPGFX mapped lossless desktop");
        Ok((id, true))
    }

    /// 다음에 다시 연결할 때까지 기다릴 시간. `write`는 방금 화면을 쓰는 데 걸린 시간이다.
    pub(crate) fn take_retry(&mut self, write: Duration) -> Option<Duration> {
        if !std::mem::take(&mut self.retry_pending) { return None; }
        let left = &STARTUP_REBINDS[self.rebinds..];
        if write < SLOW_WRITE { return left.first().copied(); }
        self.rebinds = STARTUP_REBINDS.len() - 1;
        Some(left.iter().sum())
    }
}

/// 화면에 쓰는 회선의 한도. 영상, 되돌리기, 작은 변화를 모두 합친 것이다.
/// 1초에 `RATE + BURST`에 한 묶음(64KB)을 더한 28Mbps까지다. 머리글이 붙고 받는 쪽에 몰려 도착해도 30Mbps 안이다.
const RATE: f64 = 3_050_000.0;
/// 쉬고 있었다면 이만큼은 기다리지 않고 보낸다. 타자 같은 작은 변화가 늦지 않게 한다.
/// 데스크톱을 넘기는 0.7초 동안 장 수가 줄지 않을 만큼이다 (150KB면 초당 51장, 400KB면 59장).
const BURST: f64 = 400_000.0;

/// 한도를 넘지 않게 보내는 사이를 띄우고, 1초 동안 가장 많이 보낸 양을 잰다.
#[derive(Default)]
pub(crate) struct Budget {
    /// 지금까지 보낸 것이 한도 안에서 다 나가는 시각
    free: Option<std::time::Instant>,
    recent: std::collections::VecDeque<(std::time::Instant, usize)>,
    within: usize,
    peak: usize,
}

impl Budget {
    /// `now`에 `bytes`를 보냈다. 다음 것을 보내기 전에 기다릴 시간을 돌려준다.
    pub(crate) fn spend(&mut self, now: std::time::Instant, bytes: usize) -> Duration {
        self.recent.push_back((now, bytes));
        self.within += bytes;
        while let Some(&(_, old)) = self.recent.front().filter(|f| now.duration_since(f.0) >= Duration::from_secs(1)) {
            self.within -= old;
            self.recent.pop_front();
        }
        self.peak = self.peak.max(self.within);
        let free = self.free.map_or(now, |t| t.max(now)) + Duration::from_secs_f64(bytes as f64 / RATE);
        self.free = Some(free);
        free.duration_since(now).saturating_sub(Duration::from_secs_f64(BURST / RATE))
    }

    /// 기다리지 않고 보낼 수 있는지
    pub(crate) fn has_room(&self, now: std::time::Instant, bytes: usize) -> bool {
        let queued = self.free.map_or(Duration::ZERO, |t| t.saturating_duration_since(now));
        queued.as_secs_f64() * RATE + bytes as f64 <= BURST
    }

    /// 지난번에 물은 뒤로 1초 동안 가장 많이 보낸 양 (바이트)
    pub(crate) fn take_peak(&mut self) -> usize { std::mem::take(&mut self.peak) }
}

/// 크게 움직이는 동안 한 장에 든 시간. 나머지는 새 화면을 기다린 시간이다.
#[derive(Clone, Copy, Default)]
pub(crate) struct Spent { pub(crate) encode: Duration, pub(crate) write: Duration, pub(crate) held: Duration, pub(crate) ack: Duration }

/// 크게 움직이는 동안 장 사이의 시간이 어디로 갔는지 모은다 (기록용).
#[derive(Default)]
pub(crate) struct Cadence {
    frames: u32,
    /// 그동안 Mac이 새로 그려 캡처된 장 수
    drawn: u64,
    gaps: Duration,
    spent: Spent,
    /// 간격이 20ms, 36ms, 70ms까지인 장과 그보다 긴 장
    spread: [u32; 4],
    /// 움직임이 잠깐 멈춰 셈에서 뺀 횟수
    pauses: u32,
    seq: Option<u64>,
}

impl Cadence {
    /// 새 화면을 이보다 오래 기다렸으면 움직임이 멈춘 것이다.
    const PAUSE: Duration = Duration::from_millis(50);

    /// 앞 장부터 `gap`이 지나 한 장을 보냈다. `seq`는 캡처된 화면의 번호다.
    pub(crate) fn add(&mut self, moving: bool, gap: Option<Duration>, spent: Spent, seq: Option<u64>) {
        let before = std::mem::replace(&mut self.seq, seq);
        let (true, Some(gap)) = (moving, gap) else { return; };
        if gap.saturating_sub(spent.encode + spent.write + spent.held + spent.ack) > Self::PAUSE {
            self.pauses += 1;
            return;
        }
        self.frames += 1;
        // 번호가 줄면 캡처를 새로 시작한 것이다.
        self.drawn += seq.zip(before).map_or(1, |(now, before)| now.saturating_sub(before));
        self.gaps += gap;
        self.spent.encode += spent.encode;
        self.spent.write += spent.write;
        self.spent.held += spent.held;
        self.spent.ack += spent.ack;
        self.spread[[20, 36, 70].iter().position(|ms| gap <= Duration::from_millis(*ms)).unwrap_or(3)] += 1;
    }

    /// 모은 것을 한 줄로 적고 비운다.
    pub(crate) fn take(&mut self) -> Option<String> {
        let c = std::mem::replace(self, Self { seq: self.seq, ..Self::default() });
        if c.frames == 0 { return None; }
        let secs = c.gaps.as_secs_f64().max(0.001);
        let each = |d: Duration| d.as_secs_f64() * 1000.0 / f64::from(c.frames);
        let busy = c.spent.encode + c.spent.write + c.spent.held + c.spent.ack;
        Some(format!("보냄 초당 {:.1}장 / 캡처됨 초당 {:.1}장, 한 장에 압축 {:.1}ms, 쓰기 {:.1}ms, 한도 대기 {:.1}ms, 응답 대기 {:.1}ms, 새 화면 대기 {:.1}ms, 간격 20ms까지 {} / 36ms까지 {} / 70ms까지 {} / 그 이상 {}, 멈춤 {}번",
            f64::from(c.frames) / secs, c.drawn as f64 / secs, each(c.spent.encode), each(c.spent.write), each(c.spent.held),
            each(c.spent.ack), each(c.gaps.saturating_sub(busy)), c.spread[0], c.spread[1], c.spread[2], c.spread[3], c.pauses))
    }
}

// Desktop frames are built outside the AVC encoder's frame tracker.
// Use the actual acknowledged ID: decoded totals can have a persistent offset.
//
// 응답을 안 받은 프레임이 둘까지는 그냥 보낸다. 그보다 많으면 밀린 양을 보고 정한다.
// 작은 프레임은 왕복 시간만큼 여러 장을 띄워 두어도 줄이 생기지 않는다. 장수만 세면
// 왕복 60ms인 Wi-Fi에서 초당 30장대로 묶인다. 큰 프레임이나 늦어지는 응답은 기다린다.
pub(crate) struct Pacing {
    ack: tokio::sync::watch::Receiver<Ack>,
    stalled: Option<u32>,
    inflight: std::collections::VecDeque<(u32, usize, tokio::time::Instant)>,
    /// 가장 빨랐던 응답. 회선이 원래 걸리는 시간이라, 이보다 늦어진 만큼이 줄 선 시간이다.
    fastest: Duration,
    /// 지난번에 본 응답
    seen: Option<(u32, tokio::time::Instant)>,
    /// 지난 장에서 줄이 길어 기다렸다.
    waited: bool,
    /// 회선의 빠르기 (초당 바이트, 0은 모름). 부르는 쪽이 장마다 알려 준다.
    pub(crate) rate: f64,
    /// 줄이 있을 때 응답이 온 간격으로 잰 회선의 빠르기
    measured: Option<f64>,
}

/// 받는 쪽이 마지막으로 확인한 프레임과 그 시각
pub(crate) type Ack = Option<(u32, tokio::time::Instant)>;

/// 회선이 이보다 느리면 (초당 바이트) 응답을 안 받은 양도 회선에 맞춘다. 보내기 대기열(256KB)이 0.1초 만에 빠지는
/// 회선이면 그럴 필요가 없다. 초당 0.5MB면 대기열만으로 화면이 0.5초 늦는다.
const NARROW: f64 = 2_500_000.0;
/// 느린 회선에서 줄이 이만큼까지만 길어지게 한다. 너무 작은 양에서는 멈추지 않는다.
const NARROW_QUEUE: Duration = Duration::from_millis(120);
const NARROW_BYTES: f64 = 24_000.0;
const MAX_OUTSTANDING: u32 = 12;
/// H.264 다섯 장쯤이다. 잃어버린 것을 다시 보내느라 응답이 한 번 늦어도 그동안 계속 보낸다.
/// 128KB면 자주 멈추고, 256KB면 회선이 느릴 때 화면이 0.05초 더 늦는다.
const MAX_INFLIGHT_BYTES: usize = 192 * 1024;
/// 가장 빠른 응답보다 이만큼 늦으면 줄이 생긴 것으로 본다.
const MAX_QUEUE_DELAY: Duration = Duration::from_millis(90);
/// 왕복이 아무리 길어도 이보다 오래된 프레임을 두고 더 보내지 않는다.
const MAX_INFLIGHT_AGE: Duration = Duration::from_millis(350);

impl Pacing {
    pub(crate) fn new(ack: tokio::sync::watch::Receiver<Ack>) -> Self {
        Self { ack, stalled: None, inflight: Default::default(), fastest: MAX_INFLIGHT_AGE, seen: None, waited: false, rate: 0.0, measured: None }
    }

    /// 지난번에 물은 뒤로 새로 잰 회선의 빠르기
    pub(crate) fn take_measured(&mut self) -> Option<f64> { self.measured.take() }

    /// 응답을 보고 확인된 프레임을 지운다. 줄이 있는 동안 응답이 온 간격은 회선이 그만큼을 나르는 데 걸린 시간이다.
    fn acknowledge(&mut self, sent: u32, id: u32, at: tokio::time::Instant) {
        let outstanding = sent.wrapping_sub(id);
        let (mut bytes, mut busy) = (0, self.waited);
        // 확인된 프레임(과 응답이 끊긴 오래된 기록)을 지운다.
        while self.inflight.front().is_some_and(|f| sent.wrapping_sub(f.0) >= outstanding.min(64)) {
            // 묶어서 지울 때는 마지막 것만 방금 온 응답이다.
            if let Some((n, size, queued)) = self.inflight.pop_front() {
                if n == id { self.fastest = self.fastest.min(at.saturating_duration_since(queued)); }
                bytes += size;
                busy &= self.seen.is_some_and(|s| queued <= s.1);
            }
        }
        let Some((_, before)) = self.seen.replace((id, at)).filter(|s| s.0 != id) else { return; };
        if busy && bytes >= 16 * 1024 {
            let now = bytes as f64 / at.saturating_duration_since(before).as_secs_f64().max(1e-3);
            self.measured = Some(self.measured.map_or(now, |m| (m + now) / 2.0));
        }
    }

    /// 느린 회선에 이미 줄이 충분히 있는지
    fn narrow(&self, queued: usize) -> bool {
        self.rate > 0.0 && self.rate < NARROW
            && queued as f64 > (self.rate * (self.fastest + NARROW_QUEUE).as_secs_f64()).max(NARROW_BYTES)
    }

    /// 줄이 없을 때 응답이 와야 하는 시간
    fn patience(&self) -> Duration {
        MAX_INFLIGHT_AGE.min(self.fastest.max(Duration::from_millis(30)) + MAX_QUEUE_DELAY)
    }

    pub(crate) async fn after_frame(&mut self, sent: u32, bytes: usize) {
        let now = tokio::time::Instant::now();
        self.inflight.push_back((sent, bytes, now));
        let mut waited = false;
        loop {
            let ack = *self.ack.borrow_and_update();
            let Some((id, at)) = ack else {
                self.inflight.clear();
                self.seen = None;
                return;
            };
            self.waited |= waited;
            self.acknowledge(sent, id, at);
            self.waited = waited;
            let outstanding = sent.wrapping_sub(id);
            let queued: usize = self.inflight.iter().map(|f| f.1).sum();
            let narrow = self.narrow(queued);
            let least = if narrow { 1 } else { 3 };
            if !(least..(1 << 31)).contains(&outstanding) || self.stalled == Some(id) {
                return;
            }
            if !narrow && outstanding < MAX_OUTSTANDING && queued <= MAX_INFLIGHT_BYTES
                && self.inflight.front().is_none_or(|f| f.2.elapsed() < self.patience()) {
                return;
            }
            self.stalled = None;
            // 왕복보다 짧게 기다리면 느린 회선에서 늘 포기하게 되어 줄이 끝없이 길어진다.
            let drain = if narrow { Duration::from_secs_f64(queued as f64 / self.rate).min(Duration::from_secs(1)) } else { Duration::ZERO };
            let deadline = now + self.patience().max(Duration::from_millis(48)) + drain;
            waited = true;
            if !matches!(tokio::time::timeout_at(deadline, self.ack.changed()).await, Ok(Ok(()))) {
                // Missing acknowledgements must not throttle every future frame.
                self.stalled = Some(id);
                return;
            }
        }
    }
}
