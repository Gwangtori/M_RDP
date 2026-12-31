//! EGFX (Graphics Pipeline Extension) server integration.
//!
//! Provides the bridge between `ironrdp-egfx`'s `GraphicsPipelineServer` and
//! `ironrdp-server`'s `RdpServer`, enabling H.264 video streaming via DVC.
//!
//! The bridge pattern (`GfxDvcBridge`) wraps an `Arc<Mutex<GraphicsPipelineServer>>`
//! so the display handler can call `send_avc420_frame()` proactively while the
//! DVC infrastructure handles client messages (capability negotiation, frame acks).

use std::sync::{Arc, Mutex};

use ironrdp_core::impl_as_any;
use ironrdp_dvc::{DvcMessage, DvcProcessor, DvcServerProcessor};
use ironrdp_egfx::server::{GraphicsPipelineHandler, GraphicsPipelineServer};
use ironrdp_pdu::PduResult;
use ironrdp_svc::SvcMessage;

use crate::server::ServerEventSender;

/// Shared handle to a `GraphicsPipelineServer`.
///
/// Uses `std::sync::Mutex` (not tokio) because `DvcProcessor` trait methods
/// are synchronous and cannot hold async locks.
pub type GfxServerHandle = Arc<Mutex<GraphicsPipelineServer>>;

/// Factory for creating EGFX graphics pipeline handlers.
///
/// Implements `ServerEventSender` so the factory can signal the server event loop
/// when EGFX frames are ready to be drained and sent.
pub trait GfxServerFactory: ServerEventSender + Send {
    /// Create a handler for EGFX callbacks (caps negotiation, frame acks).
    fn build_gfx_handler(&self) -> Box<dyn GraphicsPipelineHandler>;

    /// Create a bridge and shared server handle for proactive frame sending.
    ///
    /// When returning `Some`, the bridge is registered with DrdynvcServer for
    /// client messages, and the handle is available for direct frame submission.
    /// Returns `None` by default, falling back to `build_gfx_handler()`.
    fn build_server_with_handle(&self) -> Option<(GfxDvcBridge, GfxServerHandle)> {
        None
    }
}

/// DVC bridge wrapping a shared `GraphicsPipelineServer`.
///
/// Delegates all `DvcProcessor` methods to the inner server through a mutex,
/// enabling shared access from both the DVC layer and the display handler.
pub struct GfxDvcBridge {
    inner: GfxServerHandle,
}

impl GfxDvcBridge {
    pub fn new(server: GfxServerHandle) -> Self {
        Self { inner: server }
    }

    pub fn server(&self) -> &GfxServerHandle {
        &self.inner
    }
}

impl_as_any!(GfxDvcBridge);

impl DvcProcessor for GfxDvcBridge {
    fn channel_name(&self) -> &str {
        ironrdp_egfx::CHANNEL_NAME
    }

    fn start(&mut self, channel_id: u32) -> PduResult<Vec<DvcMessage>> {
        self.inner
            .lock()
            .expect("GfxServerHandle mutex poisoned")
            .start(channel_id)
    }

    fn process(&mut self, channel_id: u32, payload: &[u8]) -> PduResult<Vec<DvcMessage>> {
        self.inner
            .lock()
            .expect("GfxServerHandle mutex poisoned")
            .process(channel_id, payload)
    }

    fn close(&mut self, channel_id: u32) {
        self.inner
            .lock()
            .expect("GfxServerHandle mutex poisoned")
            .close(channel_id)
    }
}

impl DvcServerProcessor for GfxDvcBridge {}

/// Message for routing EGFX PDUs to the wire via `ServerEvent`.
#[derive(Debug)]
pub enum EgfxServerMessage {
    /// Pre-encoded DVC messages from `GraphicsPipelineServer::drain_output()`.
    SendMessages { messages: Vec<SvcMessage> },
}

impl core::fmt::Display for EgfxServerMessage {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::SendMessages { messages } => {
                write!(f, "SendMessages(count={})", messages.len())
            }
        }
    }
}

static VIDEO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// M_RDP: 크게 움직이는 화면을 H.264로 보낼지. 지원 여부는 접속할 때 협상하므로, 켠 것은 다음 접속부터 적용된다.
pub fn set_video_enabled(on: bool) { VIDEO.store(on, std::sync::atomic::Ordering::Relaxed); }
pub(crate) fn video_enabled() -> bool { VIDEO.load(std::sync::atomic::Ordering::Relaxed) }

/// H.264로 붙었다가 금방 끊기를 두 번 이어서 하면 화면이 잘못 나온 것일 수 있다. 바로 다시 접속하면 한 번은
/// H.264 없이 보낸다. 한 번만으로 정하면 그냥 다시 접속한 사람이 그 접속 내내 뭉개진 화면을 본다.
/// Mac을 만질 수 없는 곳에서도 이렇게 화면을 되찾을 수 있다.
#[derive(Default)]
pub struct VideoTrial { since: Option<std::time::Instant>, cut: Option<std::time::Instant>, short: u32 }

impl VideoTrial {
    /// 끊고 나서 이 안에 다시 접속해야 이어진 것으로 본다.
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
    /// 화면이 잘못 나왔다면 이 안에 끊는다.
    const SHORT: std::time::Duration = std::time::Duration::from_secs(20);
    const TIMES: u32 = 2;
    pub const fn new() -> Self { Self { since: None, cut: None, short: 0 } }
    /// 새 접속에서 H.264를 써도 되는지
    pub fn allow(&mut self, now: std::time::Instant) -> bool {
        let again = self.cut.take().is_some_and(|at| now.duration_since(at) < Self::LIMIT);
        if again && self.short < Self::TIMES { return true; }
        self.short = 0;
        !again
    }
    pub fn started(&mut self, now: std::time::Instant) { self.since.get_or_insert(now); }
    pub fn ended(&mut self, now: std::time::Instant) {
        let Some(at) = self.since.take() else { return; };
        if now.duration_since(at) < Self::SHORT {
            self.short += 1;
            self.cut = Some(now);
        } else {
            self.short = 0;
            self.cut = None;
        }
    }
}

static TRIAL: Mutex<VideoTrial> = Mutex::new(VideoTrial::new());
fn trial() -> std::sync::MutexGuard<'static, VideoTrial> { TRIAL.lock().unwrap_or_else(|e| e.into_inner()) }

/// 접속이 끝났을 때 부른다.
pub fn video_session_ended() { trial().ended(std::time::Instant::now()); }

fn video_for_next_session() -> bool {
    if !video_enabled() { return false; }
    let allowed = trial().allow(std::time::Instant::now());
    if !allowed { tracing::info!("접속이 두 번 이어서 금방 끊겨 이번에는 H.264 없이 보냄"); }
    allowed
}

// M_RDP uses the standard graphics channel for lossless desktop frames.
pub(crate) struct DesktopHandler {
    ack: tokio::sync::watch::Sender<crate::encoder::desktop::Ack>,
    pub refresh: Arc<tokio::sync::Notify>,
    pub last: Option<std::time::Instant>,
    /// 채널이 열린 시각과 받은 응답 수 (기록용). 검은 화면일 때 클라이언트가 화면을 풀고 있었는지 알 수 있다.
    opened: Option<std::time::Instant>,
    acks: u32,
    acks_logged: bool,
    /// 이 접속에서 H.264를 쓸지. 처음 협상할 때 정한다.
    video: Option<bool>,
}

impl GraphicsPipelineHandler for DesktopHandler {
    fn capabilities_advertise(&mut self, pdu: &ironrdp_egfx::pdu::CapabilitiesAdvertisePdu) {
        // 클라이언트가 H.264를 받을 수 있는지 알아보려고 남긴다.
        let offered: Vec<_> = pdu.0.iter().take(16).collect();
        tracing::info!(?offered, "RDPGFX 클라이언트 지원 목록");
        if self.video.is_none() { self.video = Some(video_for_next_session()); }
    }
    fn preferred_capabilities(&self) -> Vec<ironrdp_egfx::pdu::CapabilitySet> {
        use ironrdp_egfx::pdu::*;
        if self.video == Some(true) {
            // H.264를 받는 가장 낮은 버전(10)을 고른다. 그보다 위에서 더해진 기능은 쓰지 않는다.
            return vec![
                CapabilitySet::V10 { flags: CapabilitiesV10Flags::SMALL_CACHE | CapabilitiesV10Flags::AVC_DISABLED },
                CapabilitySet::V8_1 { flags: CapabilitiesV81Flags::SMALL_CACHE | CapabilitiesV81Flags::AVC420_ENABLED },
                CapabilitySet::V8 { flags: CapabilitiesV8Flags::SMALL_CACHE },
            ];
        }
        vec![
            CapabilitySet::V8_1 { flags: CapabilitiesV81Flags::SMALL_CACHE },
            CapabilitySet::V8 { flags: CapabilitiesV8Flags::SMALL_CACHE },
        ]
    }
    fn on_ready(&mut self, caps: &ironrdp_egfx::pdu::CapabilitySet) {
        tracing::info!(?caps, "RDPGFX desktop ready");
        self.opened.get_or_insert_with(std::time::Instant::now);
        if self.video == Some(true) { trial().started(std::time::Instant::now()); }
        self.refresh.notify_one();
    }
    fn on_frame_ack(&mut self, id: u32, depth: u32, decoded: u32) {
        self.acks += 1;
        let after = self.opened.map_or(0, |at| at.elapsed().as_millis());
        if self.acks == 1 || (after >= 5000 && !self.acks_logged) {
            self.acks_logged |= after >= 5000;
            tracing::info!(count = self.acks, id, depth, decoded, after_ms = after, "RDPGFX 클라이언트가 화면을 받음");
        }
        self.ack.send_replace((depth != u32::MAX).then(|| (id, tokio::time::Instant::now())));
        if self.last.is_none_or(|at| at.elapsed().as_secs() >= 5) {
            tracing::debug!(id, depth, decoded, "RDPGFX client acknowledged");
            self.last = Some(std::time::Instant::now());
        }
    }
    fn on_close(&mut self) { self.refresh.notify_one(); }
}

pub(crate) fn desktop(ack: tokio::sync::watch::Sender<crate::encoder::desktop::Ack>, refresh: Arc<tokio::sync::Notify>) -> GfxServerHandle {
    Arc::new(Mutex::new(GraphicsPipelineServer::new(Box::new(DesktopHandler { ack, refresh, last: None, opened: None, acks: 0, acks_logged: false, video: None }))))
}
