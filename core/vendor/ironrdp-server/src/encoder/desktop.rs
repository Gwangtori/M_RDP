// MS-RDPEGFX: a desktop copy and every exposed region must be in the same frame.
use super::{slide, BitmapUpdate, Framebuffer, Rect, UpdateEncoder};
use anyhow::{ensure, Context, Result};
use ironrdp_core::{Encode, EncodeResult, WriteCursor};
use ironrdp_dvc::{DvcEncode, DvcMessage};
use ironrdp_egfx::pdu::*;
use ironrdp_graphics::rdp6::BitmapStreamEncoder;
#[path = "desktop_zgfx.rs"]
mod desktop_zgfx;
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

fn pack(pdu: GfxPdu) -> Result<DvcMessage> {
    // Keep the verified 0.2.85 wire format during keyboard testing.
    let bytes = ironrdp_core::encode_vec(&pdu)?;
    let wrapped = if option_env!("MRDP_EXPERIMENTAL_ZGFX") == Some("1") {
        desktop_zgfx::wrap(&bytes)
    } else {
        ironrdp_graphics::zgfx::wrap_uncompressed(&bytes)
    };
    Ok(Box::new(Segment(wrapped)))
}

fn region(b: &BitmapUpdate, r: Rect, surface_id: u16) -> Result<GfxPdu> {
    let n = r.width * r.height;
    let mut bitmap_data = vec![0; n*4 + 128];
    let mut codec = BitmapStreamEncoder::new(r.width, r.height);
    let plane = |c: usize| (r.y..r.y+r.height).flat_map(move |y| {
        let off = y*b.stride.get()+r.x*4;
        b.data[off..off+r.width*4].chunks_exact(4).map(move |p| p[c])
    });
    let mut encode = |rle| codec.encode_channels_stream((plane(2),plane(1),plane(0)), &mut bitmap_data,rle);
    let len = match encode(true) {
        Ok(size) if size <= 3*n+2 => size,
        _ => encode(false)?,
    };
    bitmap_data.truncate(len);
    Ok(GfxPdu::WireToSurface1(WireToSurface1Pdu {
        surface_id, codec_id: Codec1Type::Planar, pixel_format: PixelFormat::XRgb,
        destination_rectangle: ExclusiveRectangle {
            left:r.x.try_into()?, top:r.y.try_into()?, right:(r.x+r.width).try_into()?, bottom:(r.y+r.height).try_into()?,
        }, bitmap_data,
    }))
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
    let old = &mut enc.framebuffer;
    let movement = old.as_ref().filter(|_| enc.scrblt).and_then(|fb| slide::detect(fb,b,enc.sliding));
    enc.sliding = movement.is_some();
    // A fractional displacement changes the rasterization across the desktop.
    // Copy the previous client pixels, then encode the exposed edge and
    // corrections. The next static capture (or idle timer) reconciles exactly.
    let changes = if let (Some(fb),Some(m)) = (old.as_mut(),movement) {
        m.apply(fb);
        compact_repairs(fb,b,slide::residuals(fb,b,m))
    } else {
        UpdateEncoder::changes(old.as_ref(),b)
    };
    if changes.is_empty() && movement.is_none() { return Ok(Vec::new()); }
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
    let mut tiles = Vec::new();
    for r in &changes {
        // Keep individual DVC messages bounded, including noisy pixels.
        let rows = (128*1024/r.width).max(1);
        for y in (0..r.height).step_by(rows) {
            tiles.push(Rect::new(r.x,r.y+y,r.width,rows.min(r.height-y)));
        }
    }
    // Indexed parallel collection preserves copy-before-paint ordering.
    #[cfg(feature = "rayon")]
    let regions = {
        use rayon::prelude::*;
        tiles.into_par_iter().map(|r| region(b,r,surface_id)).collect::<Result<Vec<_>>>()?
    };
    #[cfg(not(feature = "rayon"))]
    let regions = tiles.into_iter().map(|r| region(b,r,surface_id)).collect::<Result<Vec<_>>>()?;
    out.extend(regions);
    out.push(GfxPdu::EndFrame(EndFramePdu {frame_id}));
    if let Some(fb) = old.as_mut() {
        fb.update_diffs(b,&changes);
    } else {
        let fb: Framebuffer = b.clone().try_into().map_err(anyhow::Error::msg)?;
        *old = Some(fb);
    }
    Ok(out)
}

pub(crate) fn wire(pdus: Vec<GfxPdu>, mut setup: Vec<DvcMessage>, channel:u32, svc:u16, user:u16) -> Result<Vec<Vec<u8>>> {
    let mut batches = Vec::new();
    #[cfg(feature = "rayon")]
    {
        use rayon::prelude::*;
        setup.extend(pdus.into_par_iter().map(pack).collect::<Result<Vec<_>>>()?);
    }
    #[cfg(not(feature = "rayon"))]
    for msg in pdus.into_iter().map(pack) { setup.push(msg?); }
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
// frames before its presentation window is ready. Rebind once after startup
// and on an explicit output resume, never on ordinary incremental frames.
#[derive(Default)]
pub(crate) struct Output {
    surface: Option<u16>,
    retry_pending: bool,
    /// 접속 직후의 다시 연결을 마쳤다. 그 전에 클라이언트가 새로고침을 요청해도
    /// 예약된 다시 연결을 취소하지 않고 뒤로 미룬다 (취소하면 검은 화면이 남는다).
    started: bool,
}

impl Output {
    pub(crate) fn finish_startup(&mut self) {
        if self.active() { self.started = true; }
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
        self.retry_pending = !self.started;
        tracing::info!(width, height, id, initial, "RDPGFX mapped lossless desktop");
        Ok((id, true))
    }

    pub(crate) fn take_retry(&mut self) -> bool {
        std::mem::take(&mut self.retry_pending)
    }
}

// Desktop frames are built outside the AVC encoder's frame tracker.
// Use the actual acknowledged ID: decoded totals can have a persistent offset.
pub(crate) struct Pacing {
    ack: tokio::sync::watch::Receiver<Option<u32>>,
    stalled: Option<u32>,
}

impl Pacing {
    pub(crate) fn new(ack: tokio::sync::watch::Receiver<Option<u32>>) -> Self {
        Self { ack, stalled: None }
    }

    pub(crate) async fn after_frame(&mut self, sent: u32) {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(48);
        loop {
            let Some(id) = *self.ack.borrow_and_update() else { return };
            let outstanding = sent.wrapping_sub(id);
            if !(3..(1 << 31)).contains(&outstanding) || self.stalled == Some(id) {
                return;
            }
            self.stalled = None;
            if !matches!(tokio::time::timeout_at(deadline, self.ack.changed()).await, Ok(Ok(()))) {
                // Missing acknowledgements must not throttle every future frame.
                self.stalled = Some(id);
                return;
            }
        }
    }
}
