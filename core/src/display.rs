//! 화면 프레임 전달.
//! Swift 쪽(ScreenCaptureKit)이 `push_frame`으로 최신 화면을 넣으면,
//! RDP 연결이 그 프레임을 가져가 IronRDP 인코더로 보낸다. 바뀐 영역 계산은 IronRDP가 한다.

use std::collections::VecDeque;
use std::num::{NonZeroU16, NonZeroUsize};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use ironrdp_server::{
    BitmapUpdate, DesktopSize, DisplayUpdate, PixelFormat, RGBAPointer, RdpServerDisplay, RdpServerDisplayUpdates,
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
    cursor: Option<Cursor>,
    cursor_seq: u64,
}

/// 최신 화면과 커서를 보관한다. 캡처 쪽과 RDP 연결 쪽이 공유한다.
#[derive(Default)]
pub struct FrameStore {
    state: Mutex<State>,
    notify: Notify,
    /// 캡처가 아직 시작되지 않았을 때 알려 줄 화면 크기 (Swift가 미리 알려 줌, 포인트)
    size_hint: Mutex<Option<DesktopSize>>,
    /// 화면 배율 (Retina = 2). 이 배율까지는 포인트보다 크게 보낼 수 있다.
    backing_scale: Mutex<Option<f64>>,
    /// 접속한 클라이언트 창 크기
    client_size: Mutex<Option<DesktopSize>>,
}

/// 보낼 화면 크기: Mac 화면 비율을 지키면서 클라이언트 창에 꼭 맞게.
/// 클라이언트가 Mac 화면(포인트)보다 작으면 Mac에서 고품질로 줄여 보내고(mstsc가 줄이면 글자가 뭉개짐),
/// 크면 Retina 실제 픽셀을 써서 더 선명하게 보낸다.
pub fn fit_size(points: DesktopSize, client: DesktopSize, max_scale: f64) -> DesktopSize {
    let (pw, ph) = (f64::from(points.width), f64::from(points.height));
    let (cw, ch) = (f64::from(client.width), f64::from(client.height));
    if pw <= 0.0 || ph <= 0.0 || cw <= 0.0 || ch <= 0.0 {
        return points;
    }
    let s = (cw / pw).min(ch / ph).min(max_scale.max(1.0));
    let even = |v: f64| -> u16 { ((v.floor() as u32) & !1).clamp(2, 8192) as u16 };
    DesktopSize { width: even(pw * s), height: even(ph * s) }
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

    /// 지금 보내야 할 화면 크기와, 클라이언트 좌표 → Mac 포인트 배율
    pub fn output(&self) -> Option<(DesktopSize, f64, f64)> {
        let points = self.hinted_size()?;
        let out = match *self.client_size.lock().unwrap_or_else(|e| e.into_inner()) {
            Some(c) => {
                let scale = self.backing_scale.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or(1.0);
                fit_size(points, c, scale)
            }
            None => points,
        };
        Some((
            out,
            f64::from(points.width) / f64::from(out.width),
            f64::from(points.height) / f64::from(out.height),
        ))
    }

    /// 연결이 끝나면 오래된 프레임을 버린다 (다음 연결에 이전 화면이 잠깐 보이지 않게).
    pub fn clear_frame(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.frame = None;
    }

    pub fn push_frame(&self, frame: Frame) {
        {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.frame = Some(frame);
            s.frame_seq += 1;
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
        if let Some((size, sx, sy)) = self.store.output() {
            self.session.set_pointer_scale(sx, sy);
            return size;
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

    async fn updates(&mut self) -> anyhow::Result<Box<dyn RdpServerDisplayUpdates>> {
        self.session.on_connected();
        let size = self.store.output().map(|o| o.0).or_else(|| self.store.current_size()).unwrap_or(DEFAULT_SIZE);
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
}

impl Drop for Updates {
    /// 연결이 끝나면 이 객체가 사라진다 → 눌린 키·버튼을 모두 떼고 상태를 알린다.
    fn drop(&mut self) {
        self.store.clear_frame();
        self.session.on_disconnected();
    }
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    async fn next_update(&mut self) -> anyhow::Result<Option<DisplayUpdate>> {
        loop {
            if let Some(u) = self.pending.pop_front() {
                tracing::trace!(update = ?std::mem::discriminant(&u), "display update");
                return Ok(Some(u));
            }
            let (frame, cursor) = {
                let s = self.store.state.lock().unwrap_or_else(|e| e.into_inner());
                let cursor = if self.send_cursor_shape && s.cursor_seq != self.cursor_seq {
                    self.cursor_seq = s.cursor_seq;
                    s.cursor.clone()
                } else {
                    None
                };
                let frame = if s.frame_seq != self.frame_seq {
                    self.frame_seq = s.frame_seq;
                    s.frame.clone()
                } else {
                    None
                };
                (frame, cursor)
            };

            if let Some(c) = cursor {
                if let Some(p) = rgba_pointer(&c) {
                    self.pending.push_back(DisplayUpdate::RGBAPointer(p));
                }
            }
            if let Some(f) = frame {
                if f.width != self.size.width || f.height != self.size.height {
                    self.size = DesktopSize { width: f.width, height: f.height };
                    if let Some((_, sx, sy)) = self.store.output() {
                        self.session.set_pointer_scale(sx, sy);
                    }
                    self.pending.push_back(DisplayUpdate::Resize(self.size));
                }
                if let Some(b) = bitmap(f) {
                    self.pending.push_back(DisplayUpdate::Bitmap(b));
                }
            }
            if self.pending.is_empty() {
                self.store.notify.notified().await;
            }
        }
    }
}

fn bitmap(f: Frame) -> Option<BitmapUpdate> {
    Some(BitmapUpdate {
        x: 0,
        y: 0,
        width: NonZeroU16::new(f.width)?,
        height: NonZeroU16::new(f.height)?,
        format: PixelFormat::BgrA32,
        data: f.data,
        stride: NonZeroUsize::new(f.stride)?,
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
    fn smaller_client_gets_downscaled_fit() {
        // 실제 사례: Mac 1800x1169, mstsc 1920x1080
        let o = fit_size(d(1800, 1169), d(1920, 1080), 2.0);
        assert!(o.width <= 1920 && o.height <= 1080);
        assert_eq!(o.height, 1080);
    }

    #[test]
    fn bigger_client_uses_retina_pixels_up_to_scale() {
        assert_eq!(fit_size(d(1512, 982), d(2560, 1600), 2.0).width, 2462);
        assert_eq!(fit_size(d(1000, 500), d(5000, 2500), 2.0), d(2000, 1000));
        assert_eq!(fit_size(d(1000, 500), d(5000, 2500), 1.0), d(1000, 500));
    }
}
