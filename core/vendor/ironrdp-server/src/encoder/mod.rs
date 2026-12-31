use core::fmt;
use core::num::NonZeroU16;

use anyhow::{Context as _, Result, anyhow};
use ironrdp_acceptor::DesktopSize;
use ironrdp_graphics::diff::{Rect, find_different_rects_sub};
use ironrdp_pdu::encode_vec;
use ironrdp_pdu::fast_path::UpdateCode;
use ironrdp_pdu::geometry::ExclusiveRectangle;
use ironrdp_pdu::pointer::{
    CachedPointerAttribute, ColorPointerAttribute, Point16, PointerAttribute, PointerPositionAttribute,
};
use ironrdp_pdu::rdp::capability_sets::{CmdFlags, EntropyBits};
use ironrdp_pdu::surface_commands::{FrameAction, FrameMarkerPdu, ExtendedBitmapDataPdu, SurfaceBitsPdu, SurfaceCommand};
use tracing::{debug, warn};

use self::bitmap::BitmapEncoder;
use self::rfx::RfxEncoder;
use super::BitmapUpdate;
use crate::macros::time_warn;
use crate::{ColorPointer, DisplayUpdate, Framebuffer, RGBAPointer};

mod bitmap;
mod fast_path;
mod slide;
#[cfg(feature = "egfx")]
pub(crate) mod desktop;
pub(crate) mod rfx;

pub(crate) use fast_path::*;
use ironrdp_graphics::rdp6::BitmapEncodeError;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
enum CodecId {
    None = 0x0,
}

impl CodecId {
    #[expect(
        clippy::as_conversions,
        reason = "guarantees discriminant layout, and as is the only way to cast enum -> primitive"
    )]
    fn as_u8(self) -> u8 {
        self as u8
    }
}

#[cfg_attr(feature = "__bench", visibility::make(pub))]
#[derive(Debug)]
pub(crate) struct UpdateEncoderCodecs {
    remotefx: Option<(EntropyBits, u8)>,
    #[cfg(feature = "qoi")]
    qoi: Option<u8>,
    #[cfg(feature = "qoiz")]
    qoiz: Option<u8>,
    /// `(codec_id, color_loss_level)` from the negotiated NsCodec capability.
    #[cfg(feature = "nscodec")]
    nscodec: Option<(u8, u8)>,
}

impl UpdateEncoderCodecs {
    #[cfg_attr(feature = "__bench", visibility::make(pub))]
    pub(crate) fn new() -> Self {
        Self {
            remotefx: None,
            #[cfg(feature = "qoi")]
            qoi: None,
            #[cfg(feature = "qoiz")]
            qoiz: None,
            #[cfg(feature = "nscodec")]
            nscodec: None,
        }
    }

    #[cfg_attr(feature = "__bench", visibility::make(pub))]
    pub(crate) fn set_remotefx(&mut self, remotefx: Option<(EntropyBits, u8)>) {
        self.remotefx = remotefx
    }

    #[cfg(feature = "qoi")]
    #[cfg_attr(feature = "__bench", visibility::make(pub))]
    pub(crate) fn set_qoi(&mut self, qoi: Option<u8>) {
        self.qoi = qoi
    }

    #[cfg(feature = "qoiz")]
    #[cfg_attr(feature = "__bench", visibility::make(pub))]
    pub(crate) fn set_qoiz(&mut self, qoiz: Option<u8>) {
        self.qoiz = qoiz
    }

    /// Record the negotiated NsCodec codec id and color-loss level so the
    /// encoder selection path can build an `NsCodecHandler` for this session.
    #[cfg(feature = "nscodec")]
    #[cfg_attr(feature = "__bench", visibility::make(pub))]
    pub(crate) fn set_nscodec(&mut self, nscodec: Option<(u8, u8)>) {
        self.nscodec = nscodec
    }
}

impl Default for UpdateEncoderCodecs {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg_attr(feature = "__bench", visibility::make(pub))]
pub(crate) struct UpdateEncoder {
    desktop_size: DesktopSize,
    framebuffer: Option<Framebuffer>,
    force_bitmap: bool,
    pub(crate) scrblt: bool,
    frame_markers: bool,
    pub(crate) frame_id: u32,
    pub(crate) sliding: bool,
    #[cfg(feature = "egfx")]
    pub(crate) motion: desktop::Motion,
    bitmap_updater: Option<BitmapUpdater>,
    /// Negotiated MultifragmentUpdate reassembly buffer size. Used to split
    /// oversized bitmaps into strips that fit within the limit when sent as
    /// uncompressed surface commands.
    max_request_size: usize,
    motion_limit: usize,
}

impl fmt::Debug for UpdateEncoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateEncoder")
            .field("bitmap_update", &self.bitmap_updater)
            .finish()
    }
}

impl UpdateEncoder {
    #[cfg_attr(feature = "__bench", visibility::make(pub))]
    pub(crate) fn new(
        desktop_size: DesktopSize,
        surface_flags: CmdFlags,
        codecs: UpdateEncoderCodecs,
        max_request_size: u32,
    ) -> Result<Self> {
        let bitmap_updater = if surface_flags.contains(CmdFlags::SET_SURFACE_BITS) {
            match codecs {
                #[cfg(feature = "qoiz")]
                UpdateEncoderCodecs { qoiz: Some(id), .. } => {
                    BitmapUpdater::Qoiz(QoizHandler::new(id).context("failed to initialize qoiz handler")?)
                }
                #[cfg(feature = "qoi")]
                UpdateEncoderCodecs { qoi: Some(id), .. } => BitmapUpdater::Qoi(QoiHandler::new(id)),
                // Prefer full-resolution chroma at minimum loss for fine text.
                // Keep RemoteFX when the client requires coarser NSC quantization.
                #[cfg(feature = "nscodec")]
                UpdateEncoderCodecs { nscodec: Some((id, 1)), .. } => {
                    BitmapUpdater::NsCodec(NsCodecHandler::new(id, 1))
                }
                UpdateEncoderCodecs {
                    remotefx: Some((algo, id)),
                    ..
                } => BitmapUpdater::RemoteFx(RemoteFxHandler::new(algo, id, desktop_size)),
                #[cfg(feature = "nscodec")]
                UpdateEncoderCodecs {
                    nscodec: Some((id, cll)),
                    ..
                } => BitmapUpdater::NsCodec(NsCodecHandler::new(id, cll)),
                _ => BitmapUpdater::None(NoneHandler),
            }
        } else {
            BitmapUpdater::Bitmap(BitmapHandler::new())
        };

        // Keep individual codec jobs small, but allow one complete moving
        // edge in a negotiated Fast-Path update. Never enlarge startup tiles.
        let motion_limit = usize::try_from(max_request_size.min(8 * 1024 * 1024))?;
        // M_RDP: keep NSCodec surface commands independently decodable in
        // small strips. Each plane is at most its raw size in our encoder.
        // Reserve space for the 20-byte NSC and SurfaceBits headers.
        #[cfg(feature = "nscodec")]
        let max_request_size = if matches!(bitmap_updater, BitmapUpdater::NsCodec(_)) {
            max_request_size.min(256 * 1024).saturating_sub(64).max(4)
        } else {
            max_request_size
        };

        Ok(Self {
            desktop_size,
            framebuffer: None,
            force_bitmap: false,
            scrblt: false,
            frame_markers: surface_flags.contains(CmdFlags::FRAME_MARKER),
            frame_id: 0,
            sliding: false,
            #[cfg(feature = "egfx")]
            motion: Default::default(),
            bitmap_updater: Some(bitmap_updater),
            motion_limit,
            max_request_size: usize::try_from(max_request_size).context("max_request_size")?,
        })
    }

    #[cfg_attr(feature = "__bench", visibility::make(pub))]
    pub(crate) fn update(&mut self, update: DisplayUpdate) -> EncoderIter<'_> {
        EncoderIter {
            encoder: self,
            state: State::Start(update),
            edge_end: 0,
            in_frame: false,
            pending_copy: None,
            prepared: None,
            pack_surface: false,
            first_surface: None,
            #[cfg(feature = "nscodec")]
            ahead: std::collections::VecDeque::new(),
        }
    }

    /// M_RDP patch: forget the last frame so the next one is sent whole.
    pub(crate) fn reset_framebuffer(&mut self) {
        self.framebuffer = None;
        self.sliding = false;
    }

    pub(crate) fn set_desktop_size(&mut self, size: DesktopSize) {
        self.reset_framebuffer();
        self.desktop_size = size;
        self.bitmap_updater
            .as_mut()
            .expect("bitmap updater always Some")
            .set_desktop_size(size);
    }

    fn rgba_pointer(ptr: RGBAPointer) -> Result<UpdateFragmenter> {
        let xor_mask = ptr.data;

        let hot_spot = Point16 {
            x: ptr.hot_x,
            y: ptr.hot_y,
        };
        let color_pointer = ColorPointerAttribute {
            cache_index: ptr.cache_index,
            hot_spot,
            width: ptr.width,
            height: ptr.height,
            xor_mask: &xor_mask,
            and_mask: &[],
        };
        let ptr = PointerAttribute {
            xor_bpp: 32,
            color_pointer,
        };
        Ok(UpdateFragmenter::new(UpdateCode::NewPointer, encode_vec(&ptr)?))
    }

    fn color_pointer(ptr: ColorPointer) -> Result<UpdateFragmenter> {
        let hot_spot = Point16 {
            x: ptr.hot_x,
            y: ptr.hot_y,
        };
        let ptr = ColorPointerAttribute {
            cache_index: ptr.cache_index,
            hot_spot,
            width: ptr.width,
            height: ptr.height,
            xor_mask: &ptr.xor_mask,
            and_mask: &ptr.and_mask,
        };
        Ok(UpdateFragmenter::new(UpdateCode::ColorPointer, encode_vec(&ptr)?))
    }

    fn cached_pointer(cache_index: u16) -> Result<UpdateFragmenter> {
        let ptr = CachedPointerAttribute { cache_index };
        Ok(UpdateFragmenter::new(UpdateCode::CachedPointer, encode_vec(&ptr)?))
    }

    fn default_pointer() -> Result<UpdateFragmenter> {
        Ok(UpdateFragmenter::new(UpdateCode::DefaultPointer, vec![]))
    }

    fn hide_pointer() -> Result<UpdateFragmenter> {
        Ok(UpdateFragmenter::new(UpdateCode::HiddenPointer, vec![]))
    }

    fn pointer_position(pos: PointerPositionAttribute) -> Result<UpdateFragmenter> {
        Ok(UpdateFragmenter::new(UpdateCode::PositionPointer, encode_vec(&pos)?))
    }

    pub(crate) fn is_full_frame(&self, bitmap: &BitmapUpdate) -> bool {
        bitmap.width.get() == self.desktop_size.width && bitmap.height.get() == self.desktop_size.height
    }

    pub(crate) fn is_nsc(&self) -> bool {
        #[cfg(feature = "nscodec")]
        if matches!(self.bitmap_updater, Some(BitmapUpdater::NsCodec(_))) { return true; }
        false
    }

    pub(crate) fn force_next_bitmap(&mut self) {
        self.force_bitmap = true;
    }

    fn bitmap_diffs(&mut self, bitmap: &BitmapUpdate) -> Vec<Rect> {
        // TODO: we may want to make it optional for servers that already provide damaged regions
        let use_diffs = !core::mem::take(&mut self.force_bitmap);

        let diffs = Self::changes(use_diffs.then_some(self.framebuffer.as_ref()).flatten(), bitmap);
        self.tile(diffs)
    }

    fn changes(fb: Option<&Framebuffer>, bitmap: &BitmapUpdate) -> Vec<Rect> {
        if let Some(Framebuffer {
            data,
            stride,
            width,
            height,
            ..
        }) = fb
        {
            find_different_rects_sub::<4>(
                data,
                *stride,
                width.get().into(),
                height.get().into(),
                &bitmap.data,
                bitmap.stride.get(),
                bitmap.width.get().into(),
                bitmap.height.get().into(),
                bitmap.x.into(),
                bitmap.y.into(),
            )
        } else {
            vec![Rect {
                x: 0,
                y: 0,
                width: bitmap.width.get().into(),
                height: bitmap.height.get().into(),
            }]
        }
    }

    fn tile(&self, diffs: Vec<Rect>) -> Vec<Rect> {
        // Subdivide diff rects whose uncompressed size would exceed the
        // MultifragmentUpdate reassembly buffer.
        let mut tiled = Vec::with_capacity(diffs.len());
        for rect in diffs {
            if rect.width <= 2048 && rect.width * rect.height * 4 <= self.max_request_size {
                tiled.push(rect);
            } else {
                let rects = self.split_diff(rect);
                tiled.extend(rects);
            }
        }
        tiled
    }

    /// Split a rect into tiles that fit within `max_request_size`.
    /// Splits by height first, then by width within each horizontal strip.
    fn split_diff(&self, rect: Rect) -> Vec<Rect> {
        let mut rects = Vec::new();

        let max_height = (self.max_request_size / (rect.width * 4)).max(1);
        let mut y = rect.y;
        let y_end = rect.y + rect.height;
        while y < y_end {
            let h = (y_end - y).min(max_height);
            // Limit individual surface updates, not the negotiated desktop.
            let max_width = (self.max_request_size / (h * 4)).clamp(1, 2048);
            let mut x = rect.x;
            let x_end = rect.x + rect.width;
            while x < x_end {
                let w = (x_end - x).min(max_width);
                rects.push(Rect {
                    x,
                    y,
                    width: w,
                    height: h,
                });
                x += max_width;
            }
            y += max_height;
        }

        rects
    }

    fn bitmap_update_framebuffer(&mut self, bitmap: BitmapUpdate, diffs: &[Rect]) {
        if bitmap.x == 0
            && bitmap.y == 0
            && bitmap.width.get() == self.desktop_size.width
            && bitmap.height.get() == self.desktop_size.height
        {
            match bitmap.try_into() {
                Ok(framebuffer) => self.framebuffer = Some(framebuffer),
                Err(err) => warn!("Failed to convert bitmap to framebuffer: {}", err),
            }
        } else if let Some(fb) = self.framebuffer.as_mut() {
            fb.update_diffs(&bitmap, diffs);
        }
    }

    async fn bitmap(&mut self, bitmap: BitmapUpdate) -> Result<UpdateFragmenter> {
        // Keep tiny, bounded NSCodec updates (caret, cursor, text) on the
        // current task. The display loop yields on both time and byte budgets.
        if self.is_nsc() && usize::from(bitmap.width.get()) * usize::from(bitmap.height.get()) <= 4096 {
            return self.bitmap_updater.as_mut().expect("bitmap updater always Some").handle(&bitmap);
        }
        // Move the bitmap updater to satisfy spawn_blocking 'static requirement.
        // It is restored after the blocking operation completes.
        let mut updater = self.bitmap_updater.take().expect("bitmap updater always Some");

        let (result, updater) = tokio::task::spawn_blocking(move || {
            let result = time_warn!("Encoding bitmap", 10, updater.handle(&bitmap));
            (result, updater)
        })
        .await?;

        self.bitmap_updater = Some(updater);

        result
    }
}

#[derive(Debug, Default)]
enum State {
    Start(DisplayUpdate),
    BitmapDiffs {
        diffs: Vec<Rect>,
        bitmap: BitmapUpdate,
        pos: usize,
    },
    #[default]
    Ended,
}

#[cfg_attr(feature = "__bench", visibility::make(pub))]
pub(crate) struct EncoderIter<'a> {
    encoder: &'a mut UpdateEncoder,
    state: State,
    edge_end: usize,
    in_frame: bool,
    pending_copy: Option<UpdateFragmenter>,
    prepared: Option<UpdateFragmenter>,
    pack_surface: bool,
    first_surface: Option<UpdateFragmenter>,
    #[cfg(feature = "nscodec")]
    ahead: std::collections::VecDeque<tokio::task::JoinHandle<Result<UpdateFragmenter>>>,
}

fn extract_tile(bitmap: &BitmapUpdate, rect: &Rect) -> Option<BitmapUpdate> {
    bitmap.sub(
        rect.x.try_into().ok()?, rect.y.try_into().ok()?,
        NonZeroU16::new(rect.width.try_into().ok()?)?,
        NonZeroU16::new(rect.height.try_into().ok()?)?,
    )
}

fn frame_marker(frame_action: FrameAction, id: u32) -> Result<UpdateFragmenter> {
    let marker = SurfaceCommand::FrameMarker(FrameMarkerPdu { frame_action, frame_id: Some(id) });
    Ok(UpdateFragmenter::new(UpdateCode::SurfaceCommands, encode_vec(&marker)?))
}

impl EncoderIter<'_> {
    fn begin_frame(&mut self) -> Result<UpdateFragmenter> {
        self.encoder.frame_id = self.encoder.frame_id.wrapping_add(1);
        self.in_frame = true;
        frame_marker(FrameAction::Begin, self.encoder.frame_id)
    }

    /// Called only after all fragments of the last rectangle were written.
    /// Keep the unsent region at its old values for the next diff.
    pub(crate) fn commit_sent_rects(&mut self) -> bool {
        // Never publish a partially translated frame or leave an unmatched BEGIN.
        if self.in_frame { return false; }
        let State::BitmapDiffs { diffs, bitmap, pos } = &self.state else { return false; };
        if *pos == 0 || *pos < self.edge_end || *pos >= diffs.len() { return false; }
        let Some(fb) = self.encoder.framebuffer.as_mut() else { return false; };
        fb.update_diffs(bitmap, &diffs[..*pos]);
        self.state = State::Ended;
        true
    }


    #[cfg_attr(feature = "__bench", visibility::make(pub))]
    pub(crate) async fn next(&mut self) -> Option<Result<UpdateFragmenter>> {
        if let Some(first) = self.first_surface.take() { return Some(Ok(first)); }
        if !self.pack_surface {
            if let Some(copy) = self.prepared.take() { return Some(Ok(copy)); }
            return self.next_part().await;
        }

        // Windows can present individual SurfaceCommands before END. Pack
        // compressed commands (not raw pixels) up to the actual receiver limit.
        // Keep at most one overflow tile. Never include END in the payload.
        let mut data = self.prepared.take().map(|p| p.data).unwrap_or_default();
        while matches!(&self.state, State::BitmapDiffs { diffs, pos, .. } if *pos < diffs.len()) {
            let tile = match self.next_part().await {
                Some(Ok(part)) => part,
                other => return other,
            };
            if data.len() + tile.data.len() > self.encoder.motion_limit {
                if data.is_empty() { return Some(Err(anyhow!("NSCodec tile exceeds negotiated buffer"))); }
                self.prepared = Some(tile);
                break;
            }
            data.extend_from_slice(&tile.data);
        }
        if data.is_empty() {
            self.pack_surface = false;
            return self.next_part().await;
        }
        let packet = UpdateFragmenter::new(UpdateCode::SurfaceCommands, data);
        if let Some(copy) = self.pending_copy.take() {
            // Finish encoding before the client starts moving the old pixels.
            self.first_surface = Some(packet);
            return Some(Ok(copy));
        }
        Some(Ok(packet))
    }

    async fn next_part(&mut self) -> Option<Result<UpdateFragmenter>> {
        loop {
            let state = core::mem::take(&mut self.state);
            let encoder = &mut self.encoder;

            let res = match state {
                State::Start(update) => match update {
                    DisplayUpdate::Bitmap(bitmap) => {
                        let ds = encoder.desktop_size;
                        if bitmap.x + bitmap.width.get() > ds.width || bitmap.y + bitmap.height.get() > ds.height {
                            debug!(
                                "Dropping bitmap update that exceeds desktop size: \
                                 bitmap ({}, {}) {}x{} vs desktop {}x{}",
                                bitmap.x, bitmap.y, bitmap.width, bitmap.height, ds.width, ds.height,
                            );
                            continue;
                        }
                        // The input reader and the display writer share a select! task.
                        // Move the expensive search, framebuffer copy and pixel comparison
                        // together. Only one worker owns the shadow; never queue old frames.
                        let full = encoder.is_full_frame(&bitmap);
                        let was_sliding = full && std::mem::take(&mut encoder.sliding);
                        let diffs = if full && encoder.is_nsc() && !encoder.force_bitmap
                            && encoder.framebuffer.is_some() {
                            let mut fb = encoder.framebuffer.take().expect("checked above");
                            let search = encoder.scrblt;
                            let frame = bitmap.clone();
                            let job = tokio::task::spawn_blocking(move || {
                                let movement = if search { slide::detect(&fb, &frame, was_sliding) } else { None };
                                let changes = if let Some(m) = movement {
                                    m.apply(&mut fb);
                                    slide::residuals(&fb, &frame, m)
                                } else {
                                    UpdateEncoder::changes(Some(&fb), &frame)
                                };
                                (fb, movement, changes)
                            });
                            let (fb, movement, residuals) = match job.await {
                                Ok(result) => result,
                                Err(e) => return Some(Err(e.into())),
                            };
                            encoder.framebuffer = Some(fb);
                            if let Some(movement) = movement {
                                // The first rect is the newly exposed edge. Send whole
                                // columns from the copied seam out, without advancing
                                // to another ScrBlt halfway through this edge.
                                let mut diffs = movement.columns(&residuals[0], encoder.max_request_size);
                                if diffs.is_empty() {
                                    diffs = encoder.split_diff(residuals[0].clone());
                                }
                                self.edge_end = diffs.len();
                                diffs.extend(encoder.tile(residuals.into_iter().skip(1).collect()));
                                encoder.sliding = true;
                                self.state = State::BitmapDiffs { diffs, bitmap, pos: 0 };
                                let copy = UpdateFragmenter::new(UpdateCode::Orders, movement.order());
                                if encoder.frame_markers {
                                    if encoder.motion_limit > 256 * 1024 {
                                        self.pack_surface = true;
                                        self.pending_copy = Some(copy);
                                    } else {
                                        let begin = self.begin_frame();
                                        self.prepared = Some(copy);
                                        return Some(begin);
                                    }
                                    return Some(self.begin_frame());
                                }
                                return Some(Ok(copy));
                            }
                            // A missed match can be a reversal or the final
                            // desktop. Send its real diff without a one-frame hold.
                            self.pack_surface = encoder.frame_markers && encoder.motion_limit > 256 * 1024
                                && !residuals.is_empty();
                            encoder.tile(residuals)
                        } else {
                            encoder.bitmap_diffs(&bitmap)
                        };
                        // One frame per changed NSCodec update, including small edits.
                        // An unchanged capture must never become a synthetic frame.
                        let group = encoder.frame_markers && encoder.is_nsc() && !diffs.is_empty();
                        self.state = State::BitmapDiffs { diffs, bitmap, pos: 0 };
                        if group { return Some(self.begin_frame()); }
                        continue;
                    }
                    DisplayUpdate::PointerPosition(pos) => UpdateEncoder::pointer_position(pos),
                    DisplayUpdate::RGBAPointer(ptr) => UpdateEncoder::rgba_pointer(ptr),
                    DisplayUpdate::ColorPointer(ptr) => UpdateEncoder::color_pointer(ptr),
                    DisplayUpdate::HidePointer => UpdateEncoder::hide_pointer(),
                    DisplayUpdate::DefaultPointer => UpdateEncoder::default_pointer(),
                    DisplayUpdate::CachedPointer(idx) => UpdateEncoder::cached_pointer(idx),
                    DisplayUpdate::Resize(_) => return None,
                },
                State::BitmapDiffs { diffs, bitmap, pos } => {
                    let Some(rect) = diffs.get(pos) else {
                        if encoder.sliding && encoder.is_full_frame(&bitmap) {
                            if let Some(fb) = encoder.framebuffer.as_mut() {
                                fb.update_diffs(&bitmap, &diffs);
                            }
                        } else {
                            encoder.bitmap_update_framebuffer(bitmap, &diffs);
                        }
                        self.state = State::Ended;
                        if std::mem::take(&mut self.in_frame) {
                            return Some(frame_marker(FrameAction::End, encoder.frame_id));
                        }
                        return None;
                    };
                    // NSC rectangles are independent. Overlap compression with
                    // socket writes, retaining wire order and a bounded backlog.
                    #[cfg(feature = "nscodec")]
                    if let Some(BitmapUpdater::NsCodec(codec)) = encoder.bitmap_updater.as_ref() {
                        if !self.ahead.is_empty() || (rect.width * rect.height > 4096 && diffs.len() > pos + 1) {
                            while self.ahead.len() < 3 {
                                let Some(r) = diffs.get(pos + self.ahead.len()) else { break };
                                if r.width * r.height <= 4096 { break; }
                                let Some(tile) = extract_tile(&bitmap, r) else {
                                    return Some(Err(anyhow!("invalid NSCodec tile")));
                                };
                                let mut worker = codec.clone();
                                self.ahead.push_back(tokio::task::spawn_blocking(move || worker.handle(&tile)));
                            }
                            if let Some(job) = self.ahead.pop_front() {
                                self.state = State::BitmapDiffs { diffs, bitmap, pos: pos + 1 };
                                return Some(job.await.unwrap_or_else(|e| Err(e.into())));
                            }
                        }
                    }
                    let Some(sub) = extract_tile(&bitmap, rect) else {
                        return Some(Err(anyhow!("invalid bitmap tile")));
                    };
                    self.state = State::BitmapDiffs {
                        diffs,
                        bitmap,
                        pos: pos + 1,
                    };
                    encoder.bitmap(sub).await
                }
                State::Ended => return None,
            };

            return Some(res);
        }
    }
}

#[derive(Debug)]
enum BitmapUpdater {
    None(NoneHandler),
    Bitmap(BitmapHandler),
    RemoteFx(RemoteFxHandler),
    #[cfg(feature = "qoi")]
    Qoi(QoiHandler),
    #[cfg(feature = "qoiz")]
    Qoiz(QoizHandler),
    #[cfg(feature = "nscodec")]
    NsCodec(NsCodecHandler),
}

impl BitmapUpdater {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> Result<UpdateFragmenter> {
        match self {
            Self::None(up) => up.handle(bitmap),
            Self::Bitmap(up) => up.handle(bitmap),
            Self::RemoteFx(up) => up.handle(bitmap),
            #[cfg(feature = "qoi")]
            Self::Qoi(up) => up.handle(bitmap),
            #[cfg(feature = "qoiz")]
            Self::Qoiz(up) => up.handle(bitmap),
            #[cfg(feature = "nscodec")]
            Self::NsCodec(up) => up.handle(bitmap),
        }
    }

    fn set_desktop_size(&mut self, size: DesktopSize) {
        if let Self::RemoteFx(up) = self {
            up.set_desktop_size(size)
        }
    }
}

trait BitmapUpdateHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> Result<UpdateFragmenter>;
}

#[derive(Clone, Debug)]
struct NoneHandler;

impl BitmapUpdateHandler for NoneHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> Result<UpdateFragmenter> {
        let stride = usize::from(bitmap.format.bytes_per_pixel()) * usize::from(bitmap.width.get());
        let mut data = Vec::with_capacity(stride * usize::from(bitmap.height.get()));
        for row in bitmap.data.chunks(bitmap.stride.get()).rev() {
            data.extend_from_slice(&row[..stride]);
        }
        set_surface(bitmap, CodecId::None.as_u8(), &data)
    }
}

#[derive(Clone)]
struct BitmapHandler {
    bitmap: BitmapEncoder,
}

impl fmt::Debug for BitmapHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BitmapHandler").finish()
    }
}

impl BitmapHandler {
    fn new() -> Self {
        Self {
            bitmap: BitmapEncoder::new(),
        }
    }
}

impl BitmapUpdateHandler for BitmapHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> Result<UpdateFragmenter> {
        let mut buffer = vec![0; bitmap.data.len() * 2]; // TODO: estimate bitmap encoded size
        let len = loop {
            match self.bitmap.encode(bitmap, buffer.as_mut_slice()) {
                Err(err) => match err {
                    BitmapEncodeError::Encode(e) => match e.kind() {
                        ironrdp_core::EncodeErrorKind::NotEnoughBytes { .. } => {
                            buffer.resize(buffer.len() * 2, 0);
                            debug!("encoder buffer resized to: {}", buffer.len() * 2);
                        }
                        _ => Err(e).context("bitmap encode error")?,
                    },
                    BitmapEncodeError::Rle(e) => Err(e).context("bitmap RLE encode error")?,
                },
                Ok(len) => break len,
            }
        };

        buffer.truncate(len);
        Ok(UpdateFragmenter::new(UpdateCode::Bitmap, buffer))
    }
}

#[derive(Debug, Clone)]
struct RemoteFxHandler {
    remotefx: RfxEncoder,
    codec_id: u8,
    desktop_size: Option<DesktopSize>,
}

impl RemoteFxHandler {
    fn new(algo: EntropyBits, codec_id: u8, desktop_size: DesktopSize) -> Self {
        Self {
            remotefx: RfxEncoder::new(algo),
            desktop_size: Some(desktop_size),
            codec_id,
        }
    }

    fn set_desktop_size(&mut self, size: DesktopSize) {
        self.desktop_size = Some(size);
    }
}

impl BitmapUpdateHandler for RemoteFxHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> Result<UpdateFragmenter> {
        let mut buffer = vec![0; bitmap.data.len()];
        let len = loop {
            match self
                .remotefx
                .encode(bitmap, buffer.as_mut_slice(), self.desktop_size.take())
            {
                Err(e) => match e.kind() {
                    ironrdp_core::EncodeErrorKind::NotEnoughBytes { .. } => {
                        buffer.resize(buffer.len() * 2, 0);
                        debug!("encoder buffer resized to: {}", buffer.len() * 2);
                    }
                    _ => Err(e).context("RemoteFX encode error")?,
                },
                Ok(len) => break len,
            }
        };

        set_surface(bitmap, self.codec_id, &buffer[..len])
    }
}

#[cfg(feature = "qoi")]
#[derive(Clone, Debug)]
struct QoiHandler {
    codec_id: u8,
}

#[cfg(feature = "qoi")]
impl QoiHandler {
    fn new(codec_id: u8) -> Self {
        Self { codec_id }
    }
}

#[cfg(feature = "qoi")]
impl BitmapUpdateHandler for QoiHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> Result<UpdateFragmenter> {
        let data = qoi_encode(bitmap)?;
        set_surface(bitmap, self.codec_id, &data)
    }
}

#[cfg(feature = "qoiz")]
struct QoizHandler {
    codec_id: u8,
    zctxt: zstd_safe::CCtx<'static>,
}

#[cfg(feature = "qoiz")]
impl fmt::Debug for QoizHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QoizHandler").field("codec_id", &self.codec_id).finish()
    }
}

#[cfg(feature = "qoiz")]
impl QoizHandler {
    fn new(codec_id: u8) -> Result<Self> {
        let mut zctxt = zstd_safe::CCtx::default();

        zctxt
            .set_parameter(zstd_safe::CParameter::CompressionLevel(3))
            .map_err(|code| {
                anyhow!(
                    "failed to set zstd compression level: {}",
                    zstd_safe::get_error_name(code)
                )
            })?;
        zctxt
            .set_parameter(zstd_safe::CParameter::EnableLongDistanceMatching(true))
            .map_err(|code| {
                anyhow!(
                    "failed to set zstd enable long distance matching: {}",
                    zstd_safe::get_error_name(code)
                )
            })?;

        Ok(Self { codec_id, zctxt })
    }
}

#[cfg(feature = "qoiz")]
impl BitmapUpdateHandler for QoizHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> Result<UpdateFragmenter> {
        let qoi = qoi_encode(bitmap)?;
        let mut inb = zstd_safe::InBuffer::around(&qoi);
        let mut data = vec![0; qoi.len()];
        let mut outb;
        let mut pos = 0;

        loop {
            outb = zstd_safe::OutBuffer::around_pos(data.as_mut_slice(), pos);
            let res = self
                .zctxt
                .compress_stream2(
                    &mut outb,
                    &mut inb,
                    zstd_safe::zstd_sys::ZSTD_EndDirective::ZSTD_e_flush,
                )
                .map_err(|code| anyhow!("failed to Zstd compress: {}", zstd_safe::get_error_name(code)))?;
            if res == 0 {
                break;
            }
            pos = outb.pos();
            data.resize(data.len() + res, 0);
        }

        set_surface(bitmap, self.codec_id, outb.as_slice())
    }
}

#[cfg(feature = "nscodec")]
#[derive(Clone, Debug)]
struct NsCodecHandler {
    codec_id: u8,
    color_loss_level: u8,
}

#[cfg(feature = "nscodec")]
impl NsCodecHandler {
    fn new(codec_id: u8, color_loss_level: u8) -> Self {
        Self {
            codec_id,
            color_loss_level,
        }
    }
}

#[cfg(feature = "nscodec")]
impl BitmapUpdateHandler for NsCodecHandler {
    fn handle(&mut self, bitmap: &BitmapUpdate) -> Result<UpdateFragmenter> {
        let data = ironrdp_nscodec::encoder::encode(
            &bitmap.data,
            bitmap.width.get(),
            bitmap.height.get(),
            bitmap.stride.get(),
            bitmap.format,
            self.color_loss_level,
        );
        set_surface(bitmap, self.codec_id, &data)
    }
}

#[cfg(feature = "qoi")]
fn qoi_encode(bitmap: &BitmapUpdate) -> Result<Vec<u8>> {
    use ironrdp_graphics::image_processing::PixelFormat::*;
    // Map every 4-byte input — whether it nominally has an alpha byte or
    // an "X" filler — to the 3-channel-output `*x` variant of
    // `RawChannels`. The qoi crate selects `Channels::Rgb` vs
    // `Channels::Rgba` for the QOI header from this enum: `*x` and `*r/g/b`
    // produce `Rgb`; `*a` produces `Rgba`. The `ironrdp-session` NSCodec-
    // free decode path in `fast_path.rs::qoi_apply` only supports
    // `Channels::Rgb` and explicitly drops `Channels::Rgba` frames with
    // `WARN: Unsupported RGBA QOI data`, so the previous "honest" mapping
    // (`BgrA32 -> Bgra`, etc.) produced output that no IronRDP client
    // could decode — every QOI session rendered a blank screen.
    //
    // Server-side bitmap captures are functionally opaque (the alpha byte
    // is either always 0xFF or treated as filler), so discarding it is
    // safe and matches what every successful legacy bitmap path
    // already does.
    let raw_channels = match bitmap.format {
        ARgb32 | XRgb32 => qoi::RawChannels::Xrgb,
        ABgr32 | XBgr32 => qoi::RawChannels::Xbgr,
        BgrA32 | BgrX32 => qoi::RawChannels::Bgrx,
        RgbA32 | RgbX32 => qoi::RawChannels::Rgbx,
    };
    let enc = qoi::EncoderBuilder::new(&bitmap.data, bitmap.width.get().into(), bitmap.height.get().into())
        .stride(bitmap.stride.get())
        .raw_channels(raw_channels)
        .build()?;
    Ok(enc.encode_to_vec()?)
}

fn set_surface(bitmap: &BitmapUpdate, codec_id: u8, data: &[u8]) -> Result<UpdateFragmenter> {
    let destination = ExclusiveRectangle {
        left: bitmap.x,
        top: bitmap.y,
        right: bitmap.x + bitmap.width.get(),
        bottom: bitmap.y + bitmap.height.get(),
    };
    let extended_bitmap_data = ExtendedBitmapDataPdu {
        bpp: bitmap.format.bytes_per_pixel() * 8,
        width: bitmap.width.get(),
        height: bitmap.height.get(),
        codec_id,
        header: None,
        data,
    };
    let pdu = SurfaceBitsPdu {
        destination,
        extended_bitmap_data,
    };
    let cmd = SurfaceCommand::SetSurfaceBits(pdu);
    Ok(UpdateFragmenter::new(UpdateCode::SurfaceCommands, encode_vec(&cmd)?))
}

#[cfg(all(test, feature = "nscodec"))]
mod snapshot_tests {
    use super::*;
    use crate::PixelFormat;

    #[tokio::test]
    async fn partial_send_keeps_only_written_pixels_for_next_diff() {
        let size = DesktopSize { width: 1024, height: 512 };
        let mut codecs = UpdateEncoderCodecs::new();
        codecs.set_nscodec(Some((1, 1)));
        let mut encoder = UpdateEncoder::new(size, CmdFlags::SET_SURFACE_BITS, codecs, 262144).unwrap();
        let frame = |color| BitmapUpdate { tiles: None,
            x: 0, y: 0, width: size.width.try_into().unwrap(), height: size.height.try_into().unwrap(),
            format: PixelFormat::BgrA32, stride: 4096usize.try_into().unwrap(),
            data: vec![color; 4096 * 512].into(),
        };
        let mut first = encoder.update(DisplayUpdate::Bitmap(frame(32)));
        first.next().await.unwrap().unwrap();
        assert!(!first.commit_sent_rects());
        while let Some(part) = first.next().await { part.unwrap(); }
        let mut slow = encoder.update(DisplayUpdate::Bitmap(frame(192)));
        slow.next().await.unwrap().unwrap();
        assert!(slow.commit_sent_rects());
        let fb = &encoder.framebuffer.as_ref().unwrap().data;
        assert_eq!(fb[0], 192);
        assert_eq!(fb[fb.len() - 1], 32);
        let mut latest = encoder.update(DisplayUpdate::Bitmap(frame(32)));
        latest.next().await.unwrap().unwrap();
        while let Some(part) = latest.next().await { part.unwrap(); }
        assert!(encoder.framebuffer.as_ref().unwrap().data.iter().all(|&v| v == 32));
    }
}
