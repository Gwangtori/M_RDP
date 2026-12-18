//! Bidirectional Unicode text and screenshot transfer over CLIPRDR.
use std::sync::{Arc, Mutex};

use ironrdp_cliprdr::backend::{ClipboardMessage, CliprdrBackend, CliprdrBackendFactory};
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse,
    FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use ironrdp_core::impl_as_any;
use ironrdp_server::{CliprdrServerFactory, ServerEvent, ServerEventSender};
use tokio::sync::mpsc::UnboundedSender;
use tracing::info;

/// Windows에서 복사한 텍스트를 Mac에 넣는 콜백
pub type TextSink = Arc<dyn Fn(String, u64) + Send + Sync>;
/// Windows에서 복사한 그림(CF_DIB 바이트)을 Mac에 넣는 콜백
pub type ImageSink = Arc<dyn Fn(Vec<u8>, u64) + Send + Sync>;

/// CF_DIB (BITMAPINFO + 픽셀)
pub const CF_DIB: ClipboardFormatId = ClipboardFormatId::CF_DIB;

// Reject incomplete offers before handing them to the asynchronous Mac decoder.
// Only the channel backend can still request another format for this copy.
fn plausible_image(data: &[u8]) -> bool {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        return data.len() >= 57 && &data[12..16] == b"IHDR" &&
            data.windows(8).any(|s| s == b"\0\0\0\0IEND");
    }
    if !(40..=160_001_200).contains(&data.len()) { return false; }
    let word = |n: usize| u32::from_le_bytes(data[n..n+4].try_into().unwrap());
    let size = word(0);
    let w = word(4);
    let h = (word(8) as i32).unsigned_abs();
    let bpp = word(12) >> 16;
    if !matches!(size, 40 | 52 | 56 | 108 | 124) || size as usize >= data.len()
        || word(12) & 0xffff != 1 || !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32)
        || h == 0 || w == 0 || w > 40_000_000 / h || word(32) > 256 {
        return false;
    }
    let palette = if bpp <= 8 && word(32) == 0 { 1 << bpp } else { word(32) };
    let masks = if size == 40 && word(16) == 3 { 12 } else { 0 };
    let pixels = match word(16) {
        0 | 3 => (w * bpp).div_ceil(32) * 4 * h,
        1 | 2 => word(20).max(1),
        _ => return false,
    };
    (size + masks + palette * 4) as usize + pixels as usize <= data.len()
}

/// 공유 상태: 지금 연결의 이벤트 채널과 Mac 쪽 최신 텍스트
#[derive(Default)]
pub struct ClipboardHub {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    sender: Option<UnboundedSender<ServerEvent>>,
    /// 클라이언트에 알린 Mac 클립보드 텍스트·그림(CF_DIB)
    local_text: Option<String>,
    local_dib: Option<Vec<u8>>,
    /// 클립보드 채널이 준비됨 (연결 중)
    ready: bool,
    enabled: bool,
    epoch: u64,
    offered: Option<u64>,
    offer_id: u64,
    runtime: Option<tokio::runtime::Handle>,
    hub: std::sync::Weak<ClipboardHub>,
    retries: u8,
    local_owner: bool,
    session: Arc<()>,
    sharing: Arc<()>,
}

impl ClipboardHub {
    pub fn new(enabled: bool) -> Arc<Self> {
        let hub = Arc::new(Self::default());
        hub.lock().enabled = enabled;
        hub.lock().hub = Arc::downgrade(&hub);
        hub
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_enabled(&self, on: bool) {
        let mut i = self.lock();
        if i.enabled == on { return; }
        i.enabled = on;
        i.invalidate();
        if !on && i.ready {
            i.offer();
        }
    }

    pub fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    fn send(inner: &Inner, msg: ClipboardMessage) {
        if let Some(s) = &inner.sender {
            // Data and offers must not outlive the sharing setting. An in-flight
            // request stays paired with its response until the channel closes.
            let scope = if matches!(msg, ClipboardMessage::SendInitiatePaste(_)) {
                &inner.session
            } else {
                &inner.sharing
            };
            let _ = s.send(ServerEvent::ScopedClipboard(Arc::downgrade(scope), msg));
        }
    }

    /// Mac 클립보드가 바뀌었다 (텍스트)
    pub fn set_local_text(&self, text: String) {
        self.set_local(Some(text), None);
    }

    /// Mac 클립보드가 바뀌었다 (텍스트 그리고/또는 그림)
    pub fn set_local(&self, text: Option<String>, dib: Option<Vec<u8>>) {
        let mut i = self.lock();
        if !i.enabled {
            return;
        }
        // Swift already filters unchanged pasteboard generations. After ACK
        // the same bytes can be a fresh copy following a Windows clear or
        // failed paste. Only coalesce outstanding offers and empty clears.
        if i.local_owner && (i.offered.is_some() || (text.is_none() && dib.is_none()))
            && text == i.local_text && dib == i.local_dib {
            return;
        }
        i.epoch = i.epoch.wrapping_add(1);
        i.local_owner = true;
        i.retries = 0;
        info!(
            text_len = text.as_ref().map(|t| t.chars().count()),
            image_bytes = dib.as_ref().map(Vec::len),
            ready = i.ready,
            "clipboard: Mac에서 복사됨"
        );
        i.local_text = text;
        i.local_dib = dib;
        if i.ready {
            i.offer();
        }
    }
}

impl Inner {
    // CLIPRDR acknowledgements do not contain an ID. Keep one list in
    // flight and coalesce intervening copies into the newest snapshot.
    fn offer(&mut self) {
        if self.offered.is_none() && self.ready && self.sender.is_some() {
            self.offered = Some(self.epoch);
            self.offer_id = self.offer_id.wrapping_add(1);
            let id = self.offer_id;
            let formats = self.formats();
            info!(id, count = formats.len(), "clipboard format list sent");
            ClipboardHub::send(self, ClipboardMessage::SendInitiateCopy(formats));
            // Mac copies arrive on AppKit's queue, outside the Tokio runtime.
            // A lost response must not block all subsequent copies forever.
            if let Some(rt) = &self.runtime {
                let weak = self.hub.clone();
                rt.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    if let Some(hub) = weak.upgrade() {
                        hub.lock().expire_offer(id);
                    }
                });
            }
        }
    }

    fn expire_offer(&mut self, id: u64) {
        if id != self.offer_id { return; }
        let Some(old) = self.offered.take() else { return };
        info!(id, "clipboard format list response timed out");
        // Never reassert old data over the Windows clipboard.
        if self.local_owner && self.enabled && self.epoch != old {
            self.offer();
        }
    }

    fn invalidate(&mut self) {
        self.offered = None;
        self.local_owner = false;
        self.retries = 0;
        self.epoch = self.epoch.wrapping_add(1);
        self.sharing = Arc::new(());
        self.local_text = None;
        self.local_dib = None;
    }

    fn formats(&self) -> Vec<ClipboardFormat> {
        let mut v = Vec::new();
        if self.enabled && self.local_text.is_some() {
            v.push(ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT));
        }
        if self.enabled && self.local_dib.is_some() {
            v.push(ClipboardFormat::new(CF_DIB));
        }
        v
    }
}

/// 연결마다 만들어지는 백엔드
#[derive(Debug)]
pub struct Backend {
    hub: HubRef,
    sink: SinkRef,
    image_sink: ImageSinkRef,
    /// 마지막으로 Windows에 요청한 형식
    pending: Option<(ClipboardFormatId, u64)>,
    /// pending을 보낸 시각. 응답이 끝내 안 오면 다음 복사가 영원히 막히므로 일정 시간 뒤 버린다.
    pending_at: Option<std::time::Instant>,
    deferred: Option<(ClipboardFormatId, u64)>,
    alternatives: std::collections::VecDeque<ClipboardFormatId>,
}

impl_as_any!(Backend);

/// 붙여넣기 요청에 이 시간 안에 응답이 없으면 버린다. 큰 그림도 보통 몇 초 안에 온다.
const PENDING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// 붙여넣기를 요청하고 보낸 시각을 남긴다. (hub 잠금을 쥔 채로 부르므로 &mut self 메서드 대신 매크로)
macro_rules! request_paste {
    ($self:ident, $i:expr, $format:expr, $epoch:expr) => {{
        let format = $format;
        $self.pending = Some((format, $epoch));
        $self.pending_at = Some(std::time::Instant::now());
        ClipboardHub::send($i, ClipboardMessage::SendInitiatePaste(format));
    }};
}

// Debug 구현을 위한 얇은 감싸개
#[derive(Clone)]
struct HubRef(Arc<ClipboardHub>);
impl std::fmt::Debug for HubRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ClipboardHub") }
}
#[derive(Clone)]
struct SinkRef(TextSink);
impl std::fmt::Debug for SinkRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("TextSink") }
}

#[derive(Clone)]
struct ImageSinkRef(Option<ImageSink>);
impl std::fmt::Debug for ImageSinkRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ImageSink") }
}

impl CliprdrBackend for Backend {
    fn temporary_directory(&self) -> &str {
        ".cliprdr"
    }

    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }

    fn on_ready(&mut self) {
        let mut i = self.hub.0.lock();
        i.ready = true;
        i.runtime = tokio::runtime::Handle::try_current().ok();
        info!("clipboard ready");
        if !i.formats().is_empty() { i.offer(); }
    }

    fn on_request_format_list(&mut self) {
        self.hub.0.lock().offer();
    }

    fn on_format_list_response(&mut self, ok: bool) {
        let mut i = self.hub.0.lock();
        let Some(epoch) = i.offered.take() else { return };
        info!(id = i.offer_id, ok, "clipboard format list response");
        if !i.local_owner || !i.enabled { return; }
        if epoch != i.epoch {
            i.offer();
        } else if !ok && i.retries < 3 && !i.formats().is_empty() {
            let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
            let delay = 150u64 << i.retries;
            i.retries += 1;
            let hub = self.hub.0.clone();
            rt.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                let mut i = hub.lock();
                if i.enabled && i.ready && i.local_owner && i.epoch == epoch { i.offer(); }
            });
        }
    }

    fn on_process_negotiated_capabilities(&mut self, _capabilities: ClipboardGeneralCapabilityFlags) {}

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        let mut i = self.hub.0.lock();
        if !i.enabled { return; }
        let has = |id| available_formats.iter().any(|f| f.id() == id);
        // Windows can advertise several formats but fail to render the first.
        // Only try alternatives from the same copy and in the same epoch.
        self.alternatives.clear();
        if self.image_sink.0.is_some() {
            for id in [CF_DIB, ClipboardFormatId::CF_DIBV5] {
                if has(id) { self.alternatives.push_back(id); }
            }
            if let Some(png) = available_formats.iter().find(|f| f.id().value() >= 0xc000 &&
                f.name().is_some_and(|n| n.value().eq_ignore_ascii_case("PNG"))) {
                self.alternatives.push_back(png.id());
            }
        }
        if has(ClipboardFormatId::CF_UNICODETEXT) {
            self.alternatives.push_back(ClipboardFormatId::CF_UNICODETEXT);
        }
        let want = self.alternatives.pop_front();
        // A completed response may still be converting on the Mac. A clear
        // or unsupported format supersedes it even after pending was consumed.
        // A pending Windows request can predate the current Mac copy. Its
        // presence alone must not let an empty format list revoke that copy.
        if !i.local_owner || !available_formats.is_empty() {
            // Windows took ownership while a previous list was in flight.
            // Discard the barrier and any unsent local format/data events.
            i.offered = None;
            i.sharing = Arc::new(());
            i.epoch = i.epoch.wrapping_add(1);
            i.local_owner = false;
            i.local_text = None;
            i.local_dib = None;
        }
        if self.pending.is_some() && self.pending_at.is_some_and(|t| t.elapsed() >= PENDING_TIMEOUT) {
            // Windows가 붙여넣기 요청에 답하지 않았다 (클립보드를 가진 프로그램이 멈춤 등).
            // 버리지 않으면 이 접속이 끝날 때까지 Windows→Mac 복사가 멈춘다.
            info!("clipboard: Windows가 붙여넣기 요청에 답하지 않아 버림");
            self.pending = None;
            self.deferred = None;
        }
        if self.pending.is_some() {
            self.deferred = want.map(|f| (f, i.epoch));
            return;
        }
        if let Some(f) = want {
            request_paste!(self, &i, f, i.epoch);
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let i = self.hub.0.lock();
        info!(format = request.format.value(), have = i.formats().iter().any(|f| f.id() == request.format), "clipboard: Windows가 붙여넣기 요청");
        let resp = match request.format {
            ClipboardFormatId::CF_UNICODETEXT if i.enabled && i.local_text.is_some() => {
                OwnedFormatDataResponse::new_unicode_string(&i.local_text.as_deref().unwrap_or_default().replace("\r\n", "\n").replace('\n', "\r\n"))
            }
            f if f == CF_DIB && i.enabled && i.local_dib.is_some() => {
                OwnedFormatDataResponse::new_data(i.local_dib.clone().unwrap_or_default())
            }
            _ => OwnedFormatDataResponse::new_error(),
        };
        ClipboardHub::send(&i, ClipboardMessage::SendFormatData(resp));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        let Some((format, epoch)) = self.pending.take() else { return };
        let i = self.hub.0.lock();
        if let Some((next, generation)) = self.deferred.take() {
            if i.enabled && generation == i.epoch {
                request_paste!(self, &i, next, generation);
            }
            return;
        }
        if !i.enabled || epoch != i.epoch { return; }
        info!(format = format.value(), bytes = response.data().len(), failed = response.is_error(),
              "clipboard: Windows 응답");
        if response.is_error() || response.data().is_empty()
            || (format != ClipboardFormatId::CF_UNICODETEXT && !plausible_image(response.data())) {
            if let Some(next) = self.alternatives.pop_front() {
                request_paste!(self, &i, next, epoch);
            }
            return;
        }
        drop(i);
        if format != ClipboardFormatId::CF_UNICODETEXT {
            if let Some(sink) = &self.image_sink.0 {
                sink(response.data().to_vec(), epoch);
            }
        } else if let Ok(text) = response.to_unicode_string() {
            (self.sink.0)(text.replace("\r\n", "\n"), epoch);
        }
    }

    fn on_file_contents_request(&mut self, request: FileContentsRequest) {
        let i = self.hub.0.lock();
        ClipboardHub::send(
            &i,
            ClipboardMessage::SendFileContentsResponse(FileContentsResponse::new_error(request.stream_id)),
        );
    }

    fn on_file_contents_response(&mut self, _response: FileContentsResponse<'_>) {}
    fn on_lock(&mut self, _data_id: LockDataId) {}
    fn on_unlock(&mut self, _data_id: LockDataId) {}
}

impl Drop for Backend {
    fn drop(&mut self) {
        let mut i = self.hub.0.lock();
        i.ready = false;
        i.runtime = None;
        i.session = Arc::new(());
        i.invalidate();
    }
}

/// IronRDP에 넘기는 팩토리
pub struct Factory {
    pub hub: Arc<ClipboardHub>,
    pub sink: TextSink,
    pub image_sink: Option<ImageSink>,
}

impl CliprdrBackendFactory for Factory {
    fn build_cliprdr_backend(&self) -> Box<dyn CliprdrBackend> {
        Box::new(Backend {
            hub: HubRef(Arc::clone(&self.hub)),
            sink: SinkRef(Arc::clone(&self.sink)),
            image_sink: ImageSinkRef(self.image_sink.clone()),
            pending: None,
            pending_at: None,
            deferred: None,
            alternatives: Default::default(),
        })
    }
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        self.hub.lock().sender = Some(sender);
    }
}

impl CliprdrServerFactory for Factory {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabling_and_reconnecting_expire_offers_and_late_replies() {
        let hub = ClipboardHub::new(true);
        let text = Arc::new(Mutex::new(Vec::new()));
        let images = Arc::new(Mutex::new(Vec::new()));
        let out = text.clone();
        let pics = images.clone();
        let factory = Factory {
            hub: hub.clone(),
            sink: Arc::new(move |s, _| out.lock().unwrap().push(s)),
            image_sink: Some(Arc::new(move |d, _| pics.lock().unwrap().push(d))),
        };
        let mut backend = factory.build_cliprdr_backend();
        backend.on_ready();
        let epoch = hub.epoch();
        hub.set_local(Some("old".into()), Some(vec![1, 2, 3]));
        let scope = Arc::downgrade(&hub.lock().sharing);
        backend.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)]);
        hub.set_enabled(false);
        assert!(scope.upgrade().is_none());
        assert_ne!(epoch, hub.epoch());
        hub.set_enabled(true);
        assert!(hub.lock().formats().is_empty());
        backend.on_remote_copy(&[ClipboardFormat::new(CF_DIB)]);
        backend.on_format_data_response(FormatDataResponse::new_unicode_string("stale"));
        assert!(text.lock().unwrap().is_empty());
        let mut pixel = vec![0; 44];
        pixel[0] = 40;
        pixel[4] = 1;
        pixel[8] = 1;
        pixel[12] = 1;
        pixel[14] = 24;
        backend.on_format_data_response(FormatDataResponse::new_data(pixel.clone()));
        assert_eq!(*images.lock().unwrap(), vec![pixel]);
        backend.on_remote_copy(&[ClipboardFormat::new(CF_DIB)]);
        hub.set_enabled(false);
        backend.on_format_data_response(FormatDataResponse::new_data(vec![7]));
        assert_eq!(images.lock().unwrap().len(), 1);
        hub.set_enabled(true);
        hub.set_local_text("before disconnect".into());
        let before = hub.epoch();
        drop(backend);
        assert_ne!(hub.epoch(), before);
        assert!(hub.lock().formats().is_empty());
    }

    #[test]
    fn recopy_after_windows_clear_reoffers_text_and_image() {
        let hub = ClipboardHub::new(true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut factory = Factory { hub: hub.clone(), sink: Arc::new(|_, _| {}), image_sink: None };
        factory.set_sender(tx);
        let mut backend = factory.build_cliprdr_backend();
        backend.on_ready();
        for (text, dib) in [(Some("한글".to_owned()), None), (None, Some(vec![1, 2, 3]))] {
            hub.set_local(text.clone(), dib.clone());
            assert!(rx.try_recv().is_ok());
            backend.on_format_list_response(true);
            backend.on_remote_copy(&[]);
            assert!(rx.try_recv().is_err());
            hub.set_local(text, dib);
            assert!(matches!(rx.try_recv(), Ok(ServerEvent::ScopedClipboard(_, ClipboardMessage::SendInitiateCopy(_)))));
            backend.on_format_list_response(true);
        }
    }

    #[test]
    fn windows_copy_supersedes_unanswered_clear() {
        let hub = ClipboardHub::new(true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut factory = Factory { hub: hub.clone(), sink: Arc::new(|_, _| {}), image_sink: Some(Arc::new(|_, _| {})) };
        factory.set_sender(tx);
        let mut backend = factory.build_cliprdr_backend();
        backend.on_ready();
        hub.set_local(None, None);
        let Ok(ServerEvent::ScopedClipboard(scope, ClipboardMessage::SendInitiateCopy(f))) = rx.try_recv() else { panic!() };
        assert!(f.is_empty());
        backend.on_remote_copy(&[ClipboardFormat::new(CF_DIB)]);
        assert!(scope.upgrade().is_none());
        assert!(matches!(rx.try_recv(), Ok(ServerEvent::ScopedClipboard(_, ClipboardMessage::SendInitiatePaste(_)))));
        hub.set_local(None, Some(vec![1,2,3]));
        assert!(matches!(rx.try_recv(), Ok(ServerEvent::ScopedClipboard(_, ClipboardMessage::SendInitiateCopy(f))) if f[0].id() == CF_DIB));
    }

    #[tokio::test]
    async fn missing_ack_unblocks_only_latest_copy() {
        let hub = ClipboardHub::new(true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut factory = Factory { hub: hub.clone(), sink: Arc::new(|_, _| {}), image_sink: None };
        factory.set_sender(tx);
        let mut backend = factory.build_cliprdr_backend();
        backend.on_ready();
        hub.set_local_text("first".into());
        rx.try_recv().unwrap();
        let first = hub.lock().offer_id;
        hub.set_local_text("second".into());
        hub.set_local(None, Some(vec![4,5,6]));
        assert!(rx.try_recv().is_err());
        let msg = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv()).await.unwrap();
        assert!(matches!(msg, Some(ServerEvent::ScopedClipboard(_, ClipboardMessage::SendInitiateCopy(f))) if f[0].id() == CF_DIB));
        hub.lock().expire_offer(first);
        assert!(hub.lock().offered.is_some());
        let last = hub.lock().offer_id;
        hub.lock().expire_offer(last);
        assert!(rx.try_recv().is_err());
        assert!(hub.lock().offered.is_none());
    }

    #[tokio::test]
    async fn coalesce_and_retry_only_current_offer() {
        let hub = ClipboardHub::new(true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut factory = Factory { hub: hub.clone(), sink: Arc::new(|_, _| {}), image_sink: None };
        factory.set_sender(tx);
        let mut backend = factory.build_cliprdr_backend();
        backend.on_ready();
        hub.set_local_text("A".into());
        assert!(rx.try_recv().is_ok());
        hub.set_local_text("A".into());
        assert!(rx.try_recv().is_err());
        hub.set_local_text("B".into());
        hub.set_local(None, Some(vec![1,2,3]));
        assert!(rx.try_recv().is_err());
        backend.on_format_list_response(true);
        assert!(matches!(rx.try_recv(), Ok(ServerEvent::ScopedClipboard(_, ClipboardMessage::SendInitiateCopy(f))) if f[0].id() == CF_DIB));
        backend.on_format_list_response(false);
        assert!(tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv()).await.unwrap().is_some());
        backend.on_format_list_response(false);
        hub.set_enabled(false);
        let _ = rx.try_recv().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(350)).await;
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn failed_image_request_tries_only_current_alternatives() {
        let hub = ClipboardHub::new(true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let text = Arc::new(Mutex::new(String::new()));
        let out = text.clone();
        let mut factory = Factory { hub: hub.clone(),
            sink: Arc::new(move |s, _| *out.lock().unwrap() = s),
            image_sink: Some(Arc::new(|_, _| panic!("empty image"))) };
        factory.set_sender(tx);
        let mut backend = factory.build_cliprdr_backend();
        backend.on_ready();
        let ids = [CF_DIB, ClipboardFormatId::CF_DIBV5, ClipboardFormatId::CF_UNICODETEXT];
        backend.on_remote_copy(&ids.map(ClipboardFormat::new));
        for id in ids {
            assert!(matches!(rx.try_recv(), Ok(ServerEvent::ScopedClipboard(_, ClipboardMessage::SendInitiatePaste(f))) if f == id));
            if id == CF_DIB { backend.on_format_data_response(FormatDataResponse::new_error()); }
            else if id == ClipboardFormatId::CF_DIBV5 { backend.on_format_data_response(FormatDataResponse::new_data(vec![])); }
            else { backend.on_format_data_response(FormatDataResponse::new_unicode_string("한글")); }
        }
        assert_eq!(*text.lock().unwrap(), "한글");
        backend.on_remote_copy(&ids.map(ClipboardFormat::new));
        rx.try_recv().unwrap();
        let mut truncated = vec![0; 248];
        truncated[0] = 40;
        truncated[4] = 100;
        truncated[8] = 100;
        truncated[12] = 1;
        truncated[14] = 32;
        backend.on_format_data_response(FormatDataResponse::new_data(truncated));
        assert!(matches!(rx.try_recv(), Ok(ServerEvent::ScopedClipboard(_, ClipboardMessage::SendInitiatePaste(f))) if f == ClipboardFormatId::CF_DIBV5));
        backend.on_format_data_response(FormatDataResponse::new_error());
        rx.try_recv().unwrap();
        backend.on_format_data_response(FormatDataResponse::new_error());
        backend.on_remote_copy(&ids.map(ClipboardFormat::new));
        rx.try_recv().unwrap();
        hub.set_local_text("new".into());
        rx.try_recv().unwrap();
        backend.on_format_data_response(FormatDataResponse::new_error());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn remote_clear_expires_an_image_already_queued_for_conversion() {
        let hub = ClipboardHub::new(true);
        let factory = Factory { hub: hub.clone(), sink: Arc::new(|_, _| {}),
            image_sink: Some(Arc::new(|_, _| {})) };
        let mut backend = factory.build_cliprdr_backend();
        backend.on_ready();
        backend.on_remote_copy(&[ClipboardFormat::new(CF_DIB)]);
        let mut pixel = vec![0; 44];
        pixel[0] = 40;
        pixel[4] = 1;
        pixel[8] = 1;
        pixel[12] = 1;
        pixel[14] = 24;
        backend.on_format_data_response(FormatDataResponse::new_data(pixel));
        let converting = hub.epoch();
        backend.on_remote_copy(&[]);
        assert_ne!(hub.epoch(), converting);
    }

    #[test]
    fn stale_pending_request_and_empty_list_do_not_erase_new_mac_copy() {
        let hub = ClipboardHub::new(true);
        let factory = Factory { hub: hub.clone(), sink: Arc::new(|_, _| panic!("stale text")),
            image_sink: Some(Arc::new(|_, _| panic!("stale screenshot"))) };
        let mut backend = factory.build_cliprdr_backend();
        backend.on_ready();
        backend.on_remote_copy(&[ClipboardFormat::new(CF_DIB)]);
        hub.set_local_text("한글".into());
        let epoch = hub.epoch();
        backend.on_remote_copy(&[]);
        backend.on_format_data_response(FormatDataResponse::new_error());
        assert_eq!(hub.epoch(), epoch);
        assert_eq!(hub.lock().local_text.as_deref(), Some("한글"));
    }

    #[test]
    fn new_local_copy_supersedes_remote_response() {
        let hub = ClipboardHub::new(true);
        let factory = Factory { hub: hub.clone(), sink: Arc::new(|_, _| panic!("stale text")),
            image_sink: Some(Arc::new(|_, _| panic!("stale screenshot"))) };
        let mut backend = factory.build_cliprdr_backend();
        backend.on_ready();
        backend.on_remote_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_DIBV5)]);
        hub.set_local_text("new".into());
        backend.on_format_data_response(FormatDataResponse::new_data(vec![1]));
        assert_eq!(hub.lock().local_text.as_deref(), Some("new"));
    }

    #[test]
    fn unanswered_paste_request_stops_blocking_after_timeout() {
        let hub = ClipboardHub::new(true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut factory = Factory { hub: hub.clone(), sink: Arc::new(|_, _| {}), image_sink: None };
        factory.set_sender(tx);
        let mut boxed = factory.build_cliprdr_backend();
        boxed.on_ready();
        while rx.try_recv().is_ok() {}
        let text = [ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)];
        boxed.on_remote_copy(&text);
        assert!(matches!(rx.try_recv(), Ok(ServerEvent::ScopedClipboard(_, ClipboardMessage::SendInitiatePaste(_)))));
        // Windows가 답하지 않는 동안의 새 복사는 기다린다
        boxed.on_remote_copy(&text);
        assert!(rx.try_recv().is_err());
        // 시간이 지나면 버리고 새로 요청한다
        let backend = boxed.as_any_mut().downcast_mut::<Backend>().unwrap();
        backend.pending_at = Some(std::time::Instant::now() - PENDING_TIMEOUT);
        backend.on_remote_copy(&text);
        assert!(matches!(rx.try_recv(), Ok(ServerEvent::ScopedClipboard(_, ClipboardMessage::SendInitiatePaste(_)))));
    }
}
