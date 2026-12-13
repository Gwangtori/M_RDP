//! 클립보드 동기화 (텍스트, 양방향).
//!
//! Mac → Windows: Swift가 NSPasteboard 변화를 감지해 `set_local_text`로 알려 주면, 클라이언트에
//! "복사할 게 있다"(format list)를 보내고, 클라이언트가 붙여넣을 때 요청하면 텍스트를 보낸다.
//! Windows → Mac: 클라이언트가 복사하면 바로 텍스트를 받아 와서 Swift 콜백으로 Mac 클립보드에 넣는다.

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
pub type TextSink = Arc<dyn Fn(String) + Send + Sync>;
/// Windows에서 복사한 그림(CF_DIB 바이트)을 Mac에 넣는 콜백
pub type ImageSink = Arc<dyn Fn(Vec<u8>) + Send + Sync>;

/// CF_DIB (BITMAPINFO + 픽셀)
pub const CF_DIB: ClipboardFormatId = ClipboardFormatId::CF_DIB;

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
}

impl ClipboardHub {
    pub fn new(enabled: bool) -> Arc<Self> {
        let hub = Arc::new(Self::default());
        hub.lock().enabled = enabled;
        hub
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_enabled(&self, on: bool) {
        self.lock().enabled = on;
    }

    fn send(inner: &Inner, msg: ClipboardMessage) {
        if let Some(s) = &inner.sender {
            let _ = s.send(ServerEvent::Clipboard(msg));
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
        info!(
            text_len = text.as_ref().map(|t| t.chars().count()),
            image_bytes = dib.as_ref().map(Vec::len),
            ready = i.ready,
            "clipboard: Mac에서 복사됨"
        );
        i.local_text = text;
        i.local_dib = dib;
        if i.ready {
            Self::send(&i, ClipboardMessage::SendInitiateCopy(i.formats()));
        }
    }
}

impl Inner {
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
    pending: Option<ClipboardFormatId>,
}

impl_as_any!(Backend);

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
        info!("clipboard ready");
        // 연결 직전에 Mac에서 복사한 텍스트도 바로 붙여넣을 수 있게 알린다.
        let f = i.formats();
        if !f.is_empty() {
            ClipboardHub::send(&i, ClipboardMessage::SendInitiateCopy(f));
        }
    }

    fn on_request_format_list(&mut self) {
        let i = self.hub.0.lock();
        ClipboardHub::send(&i, ClipboardMessage::SendInitiateCopy(i.formats()));
    }

    fn on_process_negotiated_capabilities(&mut self, _capabilities: ClipboardGeneralCapabilityFlags) {}

    fn on_remote_copy(&mut self, available_formats: &[ClipboardFormat]) {
        let i = self.hub.0.lock();
        let ids: Vec<u32> = available_formats.iter().map(|f| f.id().value()).collect();
        info!(?ids, enabled = i.enabled, "clipboard: Windows에서 복사됨");
        if !i.enabled {
            return;
        }
        let has = |id: ClipboardFormatId| available_formats.iter().any(|f| f.id() == id);
        // 텍스트가 있으면 텍스트, 없으면 그림
        let want = if has(ClipboardFormatId::CF_UNICODETEXT) {
            Some(ClipboardFormatId::CF_UNICODETEXT)
        } else if has(CF_DIB) && self.image_sink.0.is_some() {
            Some(CF_DIB)
        } else {
            None
        };
        self.pending = want;
        if let Some(f) = want {
            ClipboardHub::send(&i, ClipboardMessage::SendInitiatePaste(f));
        }
    }

    fn on_format_data_request(&mut self, request: FormatDataRequest) {
        let i = self.hub.0.lock();
        info!(format = request.format.value(), have = i.local_text.is_some(), "clipboard: Windows가 붙여넣기 요청");
        let resp = match request.format {
            ClipboardFormatId::CF_UNICODETEXT if i.enabled && i.local_text.is_some() => {
                OwnedFormatDataResponse::new_unicode_string(i.local_text.as_deref().unwrap_or_default())
            }
            f if f == CF_DIB && i.enabled && i.local_dib.is_some() => {
                OwnedFormatDataResponse::new_data(i.local_dib.clone().unwrap_or_default())
            }
            _ => OwnedFormatDataResponse::new_error(),
        };
        ClipboardHub::send(&i, ClipboardMessage::SendFormatData(resp));
    }

    fn on_format_data_response(&mut self, response: FormatDataResponse<'_>) {
        if response.is_error() {
            info!("clipboard: Windows가 오류 응답");
            return;
        }
        if self.pending.take() == Some(CF_DIB) {
            let data = response.data().to_vec();
            info!(bytes = data.len(), "clipboard: Windows 그림 받음 → Mac");
            if let Some(sink) = &self.image_sink.0 {
                sink(data);
            }
            return;
        }
        match response.to_unicode_string() {
            Ok(text) => {
                info!(len = text.chars().count(), "clipboard: Windows 텍스트 받음 → Mac");
                // 받은 텍스트가 다시 Mac → Windows로 되돌아가 알려지는 것은 해롭지 않지만, 상태는 맞춰 둔다.
                self.hub.0.lock().local_text = Some(text.clone());
                (self.sink.0)(text);
            }
            Err(e) => info!(?e, "clipboard: 텍스트 해석 실패"),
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
        self.hub.0.lock().ready = false;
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
        })
    }
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        self.hub.lock().sender = Some(sender);
    }
}

impl CliprdrServerFactory for Factory {}
