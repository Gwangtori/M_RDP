//! 화면 프레임 전달.
//! Swift 쪽(ScreenCaptureKit)이 `push_frame`으로 최신 화면을 넣으면,
//! RDP 연결이 그 프레임을 가져가 IronRDP 인코더로 보낸다. 바뀐 영역 계산은 IronRDP가 한다.

use std::collections::VecDeque;
use std::num::{NonZeroU16, NonZeroUsize};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use ironrdp_server::{
    BitmapUpdate, DesktopSize, DisplayUpdate, PixelFormat, RGBAPointer, RdpServerDisplay, RdpServerDisplayUpdates, Tiles,
};
use tokio::sync::Notify;

use crate::session::Session;

#[derive(Clone)]
pub struct Frame {
    pub width: u16,
    pub height: u16,
    pub stride: usize,
    /// BGRA (B, G, R, A 순서)
    pub data: Bytes,
}

/// 타일 한 변. 인코더(desktop_diff)와 앱(DesktopResampler)이 같은 크기를 쓴다.
const TILE: usize = 64;

#[derive(Clone)]
pub struct Cursor {
    pub width: u16,
    pub height: u16,
    pub hot_x: u16,
    pub hot_y: u16,
    /// BGRA, 위→아래 행 순서
    pub bgra: Vec<u8>,
}

#[derive(Default)]
struct State {
    frame: Option<Frame>,
    frame_seq: u64,
    /// 타일마다 마지막으로 바뀐 frame_seq. 앞 화면과의 차이를 모르면 None
    changed: Option<Vec<u64>>,
    cursor: Option<Cursor>,
    cursor_seq: u64,
    /// 연결이 끝났다. 다음 연결까지 들어오는 화면은 버린다.
    closed: bool,
}

/// 최신 화면과 커서를 보관한다. 캡처 쪽과 RDP 연결 쪽이 공유한다.
#[derive(Default)]
pub struct FrameStore {
    state: Mutex<State>,
    notify: Notify,
    /// 캡처가 아직 시작되지 않았을 때 알려 줄 화면 크기 (Swift가 미리 알려 줌, 포인트)
    size_hint: Mutex<Option<DesktopSize>>,
    /// 클라이언트가 화면을 보내지 말라고 했다 (mstsc 창 최소화). 서버와 함께 쓴다.
    pub suppressed: Arc<std::sync::atomic::AtomicBool>,
    /// 접속한 클라이언트 창 크기
    client_size: Mutex<Option<DesktopSize>>,
    /// 화면 배율 (Retina = 2)
    backing_scale: Mutex<Option<f64>>,
    /// Mac 주 화면이 지원하는 해상도들 (포인트)
    modes: Mutex<Vec<DesktopSize>>,
    /// 접속하는 동안 Mac 해상도를 클라이언트 창에 맞춰 바꾼다
    match_mode: Mutex<bool>,
    fill_height: Mutex<bool>,
}

/// Mac 화면을 클라이언트 창에 꽉 차게 넣을 크기 (비율 유지). Retina 원본 픽셀이 있으니
/// `max_scale`(화면 배율)까지는 키워도 선명하다. 너비는 8의 배수 — mstsc는 너비가 4의 배수가
/// 아니면 줄 단위가 어긋나 화면이 비뚤어진다.
pub fn fit_size(points: DesktopSize, client: DesktopSize, max_scale: f64) -> DesktopSize {
    let (pw, ph) = (f64::from(points.width), f64::from(points.height));
    let (cw, ch) = (f64::from(client.width), f64::from(client.height));
    let s = if pw <= 0.0 || ph <= 0.0 || cw <= 0.0 || ch <= 0.0 {
        1.0
    } else {
        (cw / pw).min(ch / ph).min(max_scale.max(1.0))
    };
    DesktopSize {
        width: (((pw * s).floor() as u32) & !7).clamp(8, 8192) as u16,
        height: (((ph * s).floor() as u32) & !1).clamp(2, 8192) as u16,
    }
}

/// 클라이언트 창 안에 들어가는 Mac 해상도 중 가장 큰 것 (너비가 8의 배수인 것만)
pub fn best_mode(modes: &[DesktopSize], client: DesktopSize) -> Option<DesktopSize> {
    modes
        .iter()
        .copied()
        // 너무 작은 해상도로는 바꾸지 않는다 (작은 창이면 대신 화면을 줄여서 보냄)
        .filter(|m| m.width % 8 == 0 && m.width >= 1280 && m.width <= client.width && m.height <= client.height)
        .max_by_key(|m| u32::from(m.width) * u32::from(m.height))
}

pub use ironrdp_server::{cap_width, MAX_WIDTH};

/// 보낼 화면 배치
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub capture: DesktopSize,
    /// RDP 화면 크기 (= 클라이언트 창)
    pub size: DesktopSize,
    /// 그 안에서 Mac 화면이 놓일 자리 (x, y, w, h)
    pub content: (u16, u16, u16, u16),
    pub map: PointerMap,
}

/// 클라이언트 좌표 → Mac 포인트: ((x - ox) * sx, (y - oy) * sy), 화면 안으로 자름
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointerMap {
    pub ox: f64,
    pub oy: f64,
    pub sx: f64,
    pub sy: f64,
    pub max_x: f64,
    pub max_y: f64,
}

impl Default for PointerMap {
    fn default() -> Self {
        Self { ox: 0.0, oy: 0.0, sx: 1.0, sy: 1.0, max_x: f64::MAX, max_y: f64::MAX }
    }
}

impl PointerMap {
    pub fn point(&self, x: f64, y: f64) -> (f64, f64) {
        (((x - self.ox) * self.sx).clamp(0.0, self.max_x), ((y - self.oy) * self.sy).clamp(0.0, self.max_y))
    }
}

impl FrameStore {
    pub fn set_size_hint(&self, size: DesktopSize) {
        *self.size_hint.lock().unwrap_or_else(|e| e.into_inner()) = Some(size);
    }

    fn hinted_size(&self) -> Option<DesktopSize> {
        *self.size_hint.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_backing_scale(&self, scale: f64) {
        *self.backing_scale.lock().unwrap_or_else(|e| e.into_inner()) = Some(scale);
    }

    pub fn set_client_size(&self, size: Option<DesktopSize>) {
        *self.client_size.lock().unwrap_or_else(|e| e.into_inner()) = size;
    }

    pub fn set_modes(&self, modes: Vec<DesktopSize>) {
        *self.modes.lock().unwrap_or_else(|e| e.into_inner()) = modes;
    }

    pub fn set_match_mode(&self, on: bool) {
        *self.match_mode.lock().unwrap_or_else(|e| e.into_inner()) = on;
    }

    /// 접속 중 바꿔야 할 Mac 해상도 (없으면 None)
    pub fn wanted_mode(&self) -> Option<DesktopSize> {
        if !*self.match_mode.lock().unwrap_or_else(|e| e.into_inner()) {
            return None;
        }
        let client = cap_width((*self.client_size.lock().unwrap_or_else(|e| e.into_inner()))?);
        best_mode(&self.modes.lock().unwrap_or_else(|e| e.into_inner()), client)
    }

    pub fn set_fill_height(&self, enabled: bool) {
        *self.fill_height.lock().unwrap_or_else(|e| e.into_inner()) = enabled;
    }

    /// 지금 보낼 화면 배치
    pub fn output(&self) -> Option<Layout> {
        let points = self.hinted_size()?;
        let client = (*self.client_size.lock().unwrap_or_else(|e| e.into_inner())).map(cap_width);
        // 세로로 긴 창은 Mac 전체를 높이에 맞춰 먼저 캡처한 뒤 가로로 자른다.
        // 초대형 캡처는 기존 전체 보기로 돌려 메모리 사용을 제한한다.
        if let Some(size) = client.filter(|_| *self.fill_height.lock().unwrap_or_else(|e| e.into_inner())) {
            let width = (u32::from(size.height) * u32::from(points.width))
                .div_ceil(u32::from(points.height.max(1))).next_multiple_of(2);
            if width > u32::from(size.width) && width <= 4096 && size.height <= 2560 {
                let capture = DesktopSize { width: width as u16, height: size.height };
                return Some(Layout {
                    size, capture, content: (0, 0, capture.width, capture.height),
                    map: PointerMap {
                        ox: -f64::from((capture.width - size.width) / 2), oy: 0.0,
                        sx: f64::from(points.width) / f64::from(capture.width),
                        sy: f64::from(points.height) / f64::from(capture.height),
                        max_x: f64::from(points.width) - 1.0,
                        max_y: f64::from(points.height) - 1.0,
                    },
                });
            }
        }
        let content = match (self.wanted_mode(), client) {
            (Some(m), _) => m,
            (None, Some(c)) => {
                let scale = self.backing_scale.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or(1.0);
                fit_size(points, c, scale)
            }
            (None, None) => points,
        };
        // 화면 크기는 클라이언트 창과 똑같이 하고, Mac 화면은 가운데에 둔다(나머지는 검정).
        // 창보다 작은 화면을 보내면 mstsc가 남는 곳을 지우지 않아 예전 화면이 겹쳐 보인다.
        let size = match client {
            Some(c) if c.width >= content.width && c.height >= content.height => c,
            _ => content,
        };
        let x = ((size.width - content.width) / 2) & !1;
        let y = ((size.height - content.height) / 2) & !1;
        Some(Layout {
            capture: size,
            size,
            content: (x, y, content.width, content.height),
            map: PointerMap {
                ox: f64::from(x),
                oy: f64::from(y),
                sx: f64::from(points.width) / f64::from(content.width),
                sy: f64::from(points.height) / f64::from(content.height),
                max_x: f64::from(points.width) - 1.0,
                max_y: f64::from(points.height) - 1.0,
            },
        })
    }

    /// 연결이 끝나면 오래된 프레임을 버린다 (다음 연결에 이전 화면이 잠깐 보이지 않게).
    pub fn clear_frame(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.frame = None;
        s.changed = None;
        s.closed = true;
    }

    /// 새 연결이 시작됐다. 앱은 접속할 때마다 캡처를 새로 시작하므로 첫 화면이 곧 들어온다.
    fn open(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed = false;
    }

    pub fn push_frame(&self, frame: Frame) {
        self.push_changed(frame, None);
    }

    /// `changed`: 바로 앞에 넣은 화면과 다른 64×64 타일이 0이 아닌 값 (왼쪽 위부터 가로로). 모르면 None
    pub fn push_changed(&self, frame: Frame, changed: Option<&[u8]>) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            // 연결이 끝난 뒤 캡처가 멈추기 전에 들어온 화면이다. 두면 다음 연결의 첫 화면으로 나간다.
            if s.closed { return; }
            s.frame_seq += 1;
            let seq = s.frame_seq;
            let tiles = usize::from(frame.width).div_ceil(TILE) * usize::from(frame.height).div_ceil(TILE);
            let same_size = s.frame.as_ref().is_some_and(|f| f.width == frame.width && f.height == frame.height);
            s.changed = changed.filter(|c| c.len() == tiles).map(|c| match s.changed.take() {
                Some(mut old) if same_size => {
                    old.iter_mut().zip(c).filter(|(_, c)| **c != 0).for_each(|(old, _)| *old = seq);
                    old
                }
                _ => vec![seq; tiles],
            });
            s.frame = Some(frame);
        }
        self.notify.notify_one();
    }

    pub fn push_cursor(&self, cursor: Cursor) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.cursor = Some(cursor);
            s.cursor_seq += 1;
        }
        self.notify.notify_one();
    }

    fn current_size(&self) -> Option<DesktopSize> {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.frame.as_ref().map(|f| DesktopSize { width: f.width, height: f.height })
    }
}

/// RDP 서버에 화면을 제공하는 핸들러
pub struct Display {
    pub store: Arc<FrameStore>,
    pub session: Arc<Session>,
    pub send_cursor_shape: bool,
}

const DEFAULT_SIZE: DesktopSize = DesktopSize { width: 1512, height: 982 };

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn request_initial_size(&mut self, client_size: DesktopSize) -> DesktopSize {
        self.store.set_client_size(Some(client_size));
        let size = self.size().await;
        tracing::info!(?client_size, ?size, "negotiated desktop size");
        size
    }

    async fn size(&mut self) -> DesktopSize {
        if let Some(l) = self.store.output() {
            self.session.set_pointer_map(l.map);
            return l.size;
        }
        // 크기를 모르면 첫 프레임을 잠깐 기다린다.
        for _ in 0..30 {
            if let Some(size) = self.store.current_size() {
                return size;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        DEFAULT_SIZE
    }

    /// 클라이언트 창 크기가 바뀜 (모바일 회전, mstsc 창 크기 조절). 앱이 보고 캡처 크기를 바꾼다.
    fn request_layout(&mut self, layout: ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout) {
        let m = layout.monitors().iter().find(|m| m.is_primary()).or_else(|| layout.monitors().first());
        if let Some(m) = m {
            let (w, h) = m.dimensions();
            let size = DesktopSize { width: w.clamp(200, 8192) as u16, height: h.clamp(200, 8192) as u16 };
            tracing::info!(?size, "client layout changed");
            self.store.set_client_size(Some(size));
        }
    }

    async fn updates(&mut self) -> anyhow::Result<Box<dyn RdpServerDisplayUpdates>> {
        self.store.open();
        self.session.on_connected();
        let size = self.store.output().map(|l| l.size).or_else(|| self.store.current_size()).unwrap_or(DEFAULT_SIZE);
        let mut pending = VecDeque::new();
        if !self.send_cursor_shape {
            pending.push_back(DisplayUpdate::HidePointer);
        }
        Ok(Box::new(Updates {
            store: Arc::clone(&self.store),
            session: Arc::clone(&self.session),
            send_cursor_shape: self.send_cursor_shape,
            size,
            frame_seq: 0,
            cursor_seq: 0,
            pending,
            sent: 0,
            viewport: None,
        }))
    }
}

struct Updates {
    store: Arc<FrameStore>,
    session: Arc<Session>,
    send_cursor_shape: bool,
    size: DesktopSize,
    frame_seq: u64,
    cursor_seq: u64,
    pending: VecDeque<DisplayUpdate>,
    sent: u64,
    viewport: Option<(Layout, u16)>,
}

impl Drop for Updates {
    /// 연결이 끝나면 이 객체가 사라진다 → 눌린 키·버튼을 모두 떼고 상태를 알린다.
    fn drop(&mut self) {
        self.store.clear_frame();
        self.store.set_client_size(None);
        self.session.on_disconnected();
    }
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    fn newer_snapshot(&self) -> bool {
        let s = self.store.state.lock().unwrap_or_else(|e| e.into_inner());
        // 높이 맞추기(휴대폰)에서는 캡처한 프레임이 보내는 크기보다 넓고 잘라서 보낸다.
        // 그때는 캡처 크기와 비교해야 밀린 프레임을 건너뛸 수 있다.
        let want = match self.viewport {
            Some((l, _)) => l.capture,
            None => self.size,
        };
        s.frame_seq != self.frame_seq && s.frame.as_ref().is_some_and(|f|
            f.width == want.width && f.height == want.height)
    }

    async fn next_update(&mut self) -> anyhow::Result<Option<DisplayUpdate>> {
        loop {
            if let Some(u) = self.pending.pop_front() {
                tracing::trace!(update = ?std::mem::discriminant(&u), "display update");
                return Ok(Some(u));
            }
            // 최소화된 동안에는 비교·압축·전송을 하지 않는다. 프레임은 가져오지 않은 채 두므로,
            // 다시 열면 그사이 화면이 멈춰 있었어도 가장 최근 화면이 나간다.
            if self.store.suppressed.load(std::sync::atomic::Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(50)).await;
                continue;
            }
            let layout = self.store.output();
            let mut moved = false;
            let mut pan_enabled = false;
            if let Some(l) = layout {
                let max = l.capture.width - l.size.width;
                pan_enabled = max > 0;
                if self.viewport.map(|v| v.0) != Some(l) {
                    self.viewport = Some((l, max / 2));
                    self.session.set_pointer_map(l.map);
                    tracing::info!(capture = ?l.capture, desktop = ?l.size, "viewport");
                    moved = true;
                }
                if let Some((_, left)) = &mut self.viewport {
                    if pan_enabled {
                        moved |= self.session.pan(l.size.width, max, left);
                    }
                }
            }
            let (frame, mut tiles, cursor) = {
                let s = self.store.state.lock().unwrap_or_else(|e| e.into_inner());
                let cursor = if self.send_cursor_shape && s.cursor_seq != self.cursor_seq {
                    self.cursor_seq = s.cursor_seq;
                    s.cursor.clone()
                } else {
                    None
                };
                let (frame, tiles) = if moved || s.frame_seq != self.frame_seq {
                    self.frame_seq = s.frame_seq;
                    (s.frame.clone(), s.changed.as_ref().map(|c| Tiles { seq: s.frame_seq, changed: c[..].into() }))
                } else {
                    (None, None)
                };
                (frame, tiles, cursor)
            };

            if let Some(c) = cursor {
                if let Some(p) = rgba_pointer(&c) {
                    self.pending.push_back(DisplayUpdate::RGBAPointer(p));
                }
            }
            if let Some(mut f) = frame {
                if let Some((l, left)) = self.viewport {
                    // 이전 캡처 스트림에서 늦게 도착한 프레임은 무시한다.
                    if f.width != l.capture.width || f.height != l.capture.height { continue; }
                    if l.capture.width > l.size.width {
                        f = f.crop(left, l.size.width);
                        tiles = None; // 잘라 낸 자리는 타일 경계와 어긋난다.
                    }
                }
                if f.width != self.size.width || f.height != self.size.height {
                    self.size = DesktopSize { width: f.width, height: f.height };
                    self.pending.push_back(DisplayUpdate::Resize(self.size));
                }
                if let Some(b) = bitmap(f, tiles) {
                    self.sent += 1;
                    if self.sent == 1 || self.sent % 300 == 0 {
                        tracing::info!(n = self.sent, w = b.width.get(), h = b.height.get(), "화면 보냄");
                    }
                    self.pending.push_back(DisplayUpdate::Bitmap(b));
                }
            }
            if self.pending.is_empty() {
                tokio::select! {
                    _ = self.store.notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(40)), if pan_enabled => {}
                }
            }
        }
    }
}

impl Frame {
    fn crop(self, left: u16, width: u16) -> Self {
        let start = usize::from(left) * 4;
        let stride = usize::from(width) * 4;
        let mut data = Vec::with_capacity(stride * usize::from(self.height));
        for row in self.data.chunks_exact(self.stride).take(usize::from(self.height)) {
            data.extend_from_slice(&row[start..start + stride]);
        }
        Self { width, height: self.height, stride, data: data.into() }
    }
}

fn bitmap(f: Frame, tiles: Option<Tiles>) -> Option<BitmapUpdate> {
    Some(BitmapUpdate {
        x: 0,
        y: 0,
        width: NonZeroU16::new(f.width)?,
        height: NonZeroU16::new(f.height)?,
        format: PixelFormat::BgrA32,
        data: f.data,
        stride: NonZeroUsize::new(f.stride)?,
        tiles,
    })
}

/// RDP 32비트 포인터: BGRA, 아래→위 행 순서
fn rgba_pointer(c: &Cursor) -> Option<RGBAPointer> {
    let w = usize::from(c.width);
    let h = usize::from(c.height);
    if w == 0 || h == 0 || c.bgra.len() < w * h * 4 || w > 384 || h > 384 {
        return None;
    }
    let row = w * 4;
    let mut data = Vec::with_capacity(w * h * 4);
    for y in (0..h).rev() {
        data.extend_from_slice(&c.bgra[y * row..(y + 1) * row]);
    }
    Some(RGBAPointer { cache_index: 0, width: c.width, height: c.height, hot_x: c.hot_x, hot_y: c.hot_y, data })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn d(width: u16, height: u16) -> DesktopSize { DesktopSize { width, height } }

    #[test]
    fn fit_fills_window_and_width_is_multiple_of_8() {
        // 실제 사례: Mac 1800x1169, mstsc 1920x1080 → 예전엔 1662(4의 배수 아님)
        let o = fit_size(d(1800, 1169), d(1920, 1080), 2.0);
        assert!(o.width <= 1920 && o.height <= 1080);
        assert_eq!(o.width % 8, 0);
        // 큰 창: Retina 픽셀로 꽉 채움
        let o = fit_size(d(1800, 1169), d(2560, 1440), 2.0);
        assert_eq!(o.height, 1440 - (1440 % 2));
        // 좁은 세로 창 (실제 로그 1080x1196): Mac 해상도를 바꾸지 않고 줄여서 넣음
        let o = fit_size(d(1800, 1169), d(1080, 1196), 2.0);
        assert!(o.width <= 1080 && o.width >= 1072);
    }

    /// 화면을 건너뛰어도 그 사이에 바뀐 타일을 모두 알아야 한다. 하나라도 모르면 전체를 비교하게 한다.
    #[test]
    fn tiles_remember_changes_of_skipped_frames() {
        let store = FrameStore::default();
        let frame = |width| Frame { width, height: 64, stride: usize::from(width) * 4, data: vec![0; usize::from(width) * 256].into() };
        let ages = || store.state.lock().unwrap().changed.clone();
        store.push_changed(frame(192), Some(&[0, 1, 0]));
        assert_eq!(ages(), Some(vec![1, 1, 1]), "앞 화면을 모르면 모두 바뀐 것으로");
        store.push_changed(frame(192), Some(&[0, 1, 0]));
        store.push_changed(frame(192), Some(&[0, 0, 1]));
        assert_eq!(ages(), Some(vec![1, 2, 3]));
        store.push_changed(frame(128), Some(&[0, 0]));
        assert_eq!(ages(), Some(vec![4, 4]), "크기가 바뀌면 모두");
        store.push_changed(frame(128), Some(&[0]));
        assert_eq!(ages(), None, "개수가 다르면 모름");
        store.push_changed(frame(128), Some(&[0, 0]));
        assert_eq!(ages(), Some(vec![6, 6]));
        store.push_frame(frame(128));
        assert_eq!(ages(), None);
        store.push_changed(frame(128), Some(&[0, 0]));
        store.clear_frame();
        store.push_changed(frame(128), Some(&[0, 0])); // 끊긴 뒤라 버려진다
        store.open();
        store.push_changed(frame(128), Some(&[0, 0]));
        assert_eq!(ages(), Some(vec![9, 9]));
    }

    #[test]
    fn best_mode_fits_client() {
        let modes = [d(1147, 745), d(1352, 878), d(1512, 945), d(1512, 982), d(1800, 1169), d(1920, 1200), d(2294, 1432)];
        assert_eq!(best_mode(&modes, d(1920, 1080)), Some(d(1512, 982)));
        assert_eq!(best_mode(&modes, d(2560, 1440)), Some(d(1920, 1200)));
        assert_eq!(best_mode(&modes, d(800, 600)), None);
        assert_eq!(best_mode(&[d(1024, 665), d(1800, 1169)], d(1080, 1196)), None, "작은 해상도로는 안 바꿈");
    }

    #[test]
    fn high_resolution_bounds_keep_aspect_and_limit_memory() {
        for size in [d(2560, 1440), d(3440, 1440), d(3840, 2160), d(2160, 3840)] {
            assert_eq!(cap_width(size), size);
        }
        for size in [d(7680, 4320), d(4096, 4096), d(2160, 5120)] {
            let out = cap_width(size);
            assert!(out.width.max(out.height) <= 4096);
            assert!(u32::from(out.width) * u32::from(out.height) <= 4096 * 2160);
            assert_eq!(out, cap_width(out));
        }
    }

    #[test]
    fn output_pads_to_client_and_maps_pointer() {
        let s = FrameStore::default();
        s.set_size_hint(d(1800, 1169));
        s.set_modes(vec![d(1512, 982), d(1800, 1169), d(2048, 1330)]);
        s.set_match_mode(true);
        s.set_client_size(Some(d(2560, 1440)));
        let l = s.output().unwrap();
        assert_eq!(l.size, d(2560, 1440), "QHD 원본 크기 유지");
        assert_eq!(l.content.2 % 8, 0);
        // Mac이 그 해상도로 바뀐 뒤: 1:1, 여백만큼 빼기
        let mode = s.wanted_mode().unwrap();
        assert_eq!(mode, d(2048, 1330), "QHD 안에 들어가는 가장 큰 해상도");
        s.set_size_hint(mode);
        let l = s.output().unwrap();
        let (x, y) = (f64::from(l.content.0), f64::from(l.content.1));
        let m = l.map;
        assert_eq!(m.point(x, y), (0.0, 0.0));
        assert_eq!(m.point(x + 100.0, y + 50.0), (100.0, 50.0));
        assert_eq!(m.point(0.0, 0.0), (0.0, 0.0), "여백은 가장자리로");
        // 해상도를 안 바꿀 때: 줄여서 가운데
        s.set_match_mode(false);
        s.set_size_hint(d(1800, 1169));
        s.set_backing_scale(2.0);
        s.set_client_size(Some(d(1920, 1080)));
        let l = s.output().unwrap();
        assert_eq!(l.size, d(1920, 1080));
        assert_eq!(l.content.2 % 8, 0);
    }

    #[test]
    fn mobile_height_fill_and_padded_crop() {
        let s = FrameStore::default();
        s.set_size_hint(d(1800, 1169));
        s.set_client_size(Some(d(1080, 1196)));
        s.set_fill_height(true);
        let l = s.output().unwrap();
        assert_eq!(l.size, d(1080, 1196));
        assert_eq!(l.capture, d(1842, 1196));
        assert_eq!(l.content, (0, 0, 1842, 1196));
        assert_eq!(l.map.point(540.0, 598.0), (900.0, 584.5));
        let f = Frame { width: 4, height: 2, stride: 20, data: Bytes::from((0..40).collect::<Vec<u8>>()) };
        let cropped = f.crop(2, 2);
        assert_eq!(cropped.stride, 8);
        assert_eq!(&cropped.data[..], &[8,9,10,11,12,13,14,15,28,29,30,31,32,33,34,35]);
        s.set_fill_height(false);
        assert_eq!(s.output().unwrap().content, (0, 248, 1080, 700));
    }

    #[test]
    fn newer_snapshot_works_when_cropping_for_phone() {
        use ironrdp_server::RdpServerDisplayUpdates as _;
        let store = Arc::new(FrameStore::default());
        store.set_size_hint(d(1800, 1169));
        store.set_client_size(Some(d(1080, 1196)));
        store.set_fill_height(true);
        let l = store.output().unwrap();
        let session = Arc::new(crate::session::Session::new(crate::session::Callbacks {
            ctx: std::ptr::null_mut(), on_ui: None, on_keys: None, on_state: None,
        }, crate::keymap::Config::default()));
        let u = Updates {
            store: Arc::clone(&store), session, send_cursor_shape: true, size: l.size,
            frame_seq: 0, cursor_seq: 0, pending: VecDeque::new(), sent: 0, viewport: Some((l, 0)),
        };
        let (w, h) = (l.capture.width, l.capture.height);
        let frame = Frame { width: w, height: h, stride: usize::from(w) * 4,
            data: Bytes::from(vec![0u8; usize::from(w) * usize::from(h) * 4]) };
        store.push_frame(frame);
        assert!(u.newer_snapshot(), "잘라 보내는 모드에서도 새 프레임을 알아챔");
    }

    #[tokio::test]
    async fn minimized_client_gets_nothing_then_the_latest_frame() {
        use ironrdp_server::RdpServerDisplayUpdates as _;
        use std::sync::atomic::Ordering;
        let store = Arc::new(FrameStore::default());
        let session = Arc::new(crate::session::Session::new(crate::session::Callbacks {
            ctx: std::ptr::null_mut(), on_ui: None, on_keys: None, on_state: None,
        }, crate::keymap::Config::default()));
        let mut u = Updates {
            store: Arc::clone(&store), session, send_cursor_shape: true, size: d(8, 8),
            frame_seq: 0, cursor_seq: 0, pending: VecDeque::new(), sent: 0, viewport: None,
        };
        let push = |v: u8| store.push_frame(Frame { width: 8, height: 8, stride: 32, data: Bytes::from(vec![v; 256]) });
        store.suppressed.store(true, Ordering::Relaxed);
        for v in 1..=5 { push(v); }
        assert!(tokio::time::timeout(Duration::from_millis(200), u.next_update()).await.is_err(), "최소화 중에 화면이 나감");
        // 그 뒤로 새 프레임이 없어도 마지막 화면이 나와야 한다.
        store.suppressed.store(false, Ordering::Relaxed);
        let got = tokio::time::timeout(Duration::from_millis(500), u.next_update()).await.expect("다시 열었는데 화면이 안 옴");
        let Ok(Some(DisplayUpdate::Bitmap(b))) = got else { panic!("화면이 아님") };
        assert_eq!(b.data[0], 5);
    }

    /// 연결이 끝난 뒤 캡처가 멈추기 전에 들어온 화면이 다음 연결의 첫 화면으로 나가면 안 된다.
    #[test]
    fn frames_after_a_session_do_not_reach_the_next_one() {
        let store = FrameStore::default();
        let frame = |v: u8| Frame { width: 8, height: 8, stride: 32, data: Bytes::from(vec![v; 256]) };
        store.push_frame(frame(1));
        store.clear_frame();
        store.push_frame(frame(2));
        assert!(store.state.lock().unwrap().frame.is_none());
        store.open();
        assert!(store.state.lock().unwrap().frame.is_none());
        store.push_frame(frame(3));
        assert_eq!(store.state.lock().unwrap().frame.as_ref().unwrap().data[0], 3);
    }
}
