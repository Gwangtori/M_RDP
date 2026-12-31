//! 크게 움직이는 동안만 H.264로 보내고, 멈추면 원본을 다시 보낸다. H.264를 못 쓰면 색 단계를 조금
//! 줄여 (채널마다 오차 2 이하) 보내는 양을 줄인다.
//! 회선이 넉넉하거나, 변화가 작거나, 화면이 한 번만 바뀔 때는 늘 원본 그대로 보낸다.
//!
//! `UpdateEncoder::framebuffer`에는 원본을 넣는다. 그래야 줄여 보낸 곳도 실제로 바뀔 때만 다시 보낸다.
//! 어디를 줄여 보냈는지는 여기에 타일 단위로 적어 둔다.
use super::Rect;
use super::desktop_diff::{self, TILE};
#[cfg(target_os = "macos")]
use super::desktop_video::{self, Video};
use std::time::{Duration, Instant};

/// 이만큼(픽셀) 넘게 바뀌어야 크게 움직이는 것으로 본다.
const LARGE: usize = 400_000;
/// 큰 변화가 이 간격 안에 이어지면 움직이는 중이다.
const GAP: Duration = Duration::from_millis(250);
/// 한 장을 보내는 데 이보다 오래 걸리면 (초당 40장 미만) 회선이 밀리는 것이다.
const SLOW: Duration = Duration::from_millis(25);
/// 줄여 보낸 곳이 이만큼 그대로면 원본을 보낸다.
const REST: Duration = Duration::from_millis(250);
/// 한 번에 되돌리는 타일 수. 되돌리는 도중에 다시 움직여도 바로 새 화면을 보낼 수 있게 나눈다.
/// 한꺼번에 되돌리면 멈출 때마다 회선이 가득 찬다. 이만큼씩 `REFINE_GAP`을 두고 나눠 보낸다 (화면 전체에 0.4초쯤).
/// 타일 수가 아니라 양으로 나눈다. 사진이 있는 타일은 글자뿐인 타일보다 몇 배 크다.
const REFINE: usize = 64;
const REFINE_GAP: Duration = Duration::from_millis(16);
/// 한 번에 되돌릴 양 (Planar로 압축한 뒤, 바이트)과, 다른 곳이 움직이는 동안의 양
const REFINE_BYTES: f64 = 120_000.0;
const REFINE_BYTES_WHILE_MOVING: f64 = 30_000.0;

/// H.264 비트율의 범위와, 회선 빠르기를 재기 전에 쓸 값
/// 화면 전체의 한도(`desktop::RATE`)보다 낮게 둔다. 그래야 장마다 크기가 들쭉날쭉해도 밀리지 않는다.
const BITRATE_START: i64 = 18_000_000;
const BITRATE: std::ops::RangeInclusive<f64> = 3e6..=18e6;
/// 회선이 빨라졌는지 다시 알아볼 때 한 장마다 올리는 비율과, 그 끝 (바이트)
const RATE_GROWTH: f64 = 1.03;
const RATE_ENOUGH: f64 = 5e6;
/// 이만큼 이어서 느리게 재져야 회선이 느려진 것으로 본다. Wi-Fi는 한두 장씩 멈칫하는데, 그때마다 낮추면
/// 화질이 최저까지 떨어졌다가 1초 넘게 걸려 돌아온다.
const DIPS: usize = 3;
/// 막히지 않은 장이 이만큼 이어지면 그 전에 느리게 잰 것은 잊는다.
const CLEAN: u32 = 30;
/// H.264를 못 쓸 때 움직이는 화면 한 장의 크기 (Planar로 압축한 뒤, 바이트). 넘으면 더 뭉치고, 한참 작으면 덜 뭉친다.
const COARSE_BYTES: std::ops::RangeInclusive<usize> = 70_000..=350_000;
const COARSEST: usize = 4;
/// 압축이 이만큼 이어서 실패하면 이 접속에서는 더 쓰지 않는다.
const MAX_FAILURES: u32 = 3;

#[derive(Default)]
pub(crate) struct Motion {
    /// 클라이언트가 H.264를 받고, 설정도 켜져 있다.
    video_allowed: bool,
    failures: u32,
    /// H.264로 보낸 장 수 (기록용)
    pub(crate) videos: u32,
    /// 마지막 장이 크게 움직이는 중이었는지 (기록용)
    pub(crate) moving: bool,
    /// 회선이 실제로 보낸 빠르기 (초당 바이트). 밀릴 때만 잰다.
    rate: f64,
    /// 최근에 지금보다 느리게 잰 값들과 그 수, 그 뒤로 막히지 않고 나간 장 수
    dips: [f64; DIPS],
    dipped: usize,
    clean: u32,
    /// 지난번에 물은 뒤로 가장 낮았던 H.264 비트율 (기록용)
    lowest: Option<i64>,
    #[cfg(target_os = "macos")]
    video: Option<Video>,
    #[cfg(target_os = "macos")]
    warming: Option<std::sync::mpsc::Receiver<Option<Video>>>,
    slow: bool,
    active: bool,
    last_large: Option<Instant>,
    across: usize,
    /// H.264를 못 쓸 때 몇 픽셀씩 뭉칠지. 0은 아직 정하지 않은 것이다.
    block: usize,
    /// 이 접속에서 화면 전체를 원본으로 한 번 보냈다.
    pub(super) shown: bool,
    /// 되돌리는 타일 하나의 평균 크기 (바이트)
    tile_bytes: f64,
    /// 타일마다, 줄인 색으로 마지막에 보낸 시각
    coarse: Vec<Option<Instant>>,
    /// 시험에서 시각을 정한다.
    #[cfg(test)]
    pub(crate) clock: Option<Instant>,
}

/// 한 채널을 64단계로 줄인다. 0과 255는 그대로이고 오차는 2 이하다.
#[inline(always)]
fn reduce(v: u8) -> u8 {
    let t = u16::from(v) * 63 + 128;
    let q = ((t + (t >> 8)) >> 8) as u8;
    (q << 2) | (q >> 4)
}

/// 이 영역만 색을 줄여 따로 담는다. `block`이 1보다 크면 그만큼씩 (가로세로) 한 색으로 뭉친다.
pub(super) fn reduced(data: &[u8], stride: usize, r: &Rect, block: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(r.width * r.height * 4);
    if block <= 1 {
        for y in r.y..r.y + r.height {
            out.extend(data[y * stride + r.x * 4..][..r.width * 4].iter().map(|v| reduce(*v)));
        }
        return out;
    }
    let row = r.width * 4;
    let mut sums = vec![[0u32; 3]; r.width.div_ceil(block)];
    for top in (0..r.height).step_by(block) {
        let rows = block.min(r.height - top);
        sums.fill([0; 3]);
        for y in r.y + top..r.y + top + rows {
            let line = &data[y * stride + r.x * 4..][..row];
            for (sum, pixels) in sums.iter_mut().zip(line.chunks(block * 4)) {
                for p in pixels.chunks_exact(4) {
                    for c in 0..3 { sum[c] += u32::from(p[c]); }
                }
            }
        }
        let start = out.len();
        for (n, sum) in sums.iter().enumerate() {
            let columns = block.min(r.width - n * block);
            let [b, g, red] = sum.map(|v| reduce((v / (columns * rows) as u32) as u8));
            for _ in 0..columns { out.extend_from_slice(&[b, g, red, 255]); }
        }
        for _ in 1..rows { out.extend_from_within(start..start + row); }
    }
    out
}

impl Motion {
    pub(super) fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(t) = self.clock { return t; }
        Instant::now()
    }

    /// 한 장을 준비해서 보내기까지 걸린 시간과, 그중 보내는 데만 걸린 시간
    pub(crate) fn sent(&mut self, took: Duration, link: Duration, bytes: usize) {
        self.slow = took > SLOW;
        if bytes >= 32 * 1024 && link > SLOW / 2 {
            self.sample(bytes as f64 / link.as_secs_f64());
        } else if bytes >= 4 * 1024 && !self.slow {
            self.clean += 1;
            if self.clean >= CLEAN { self.dipped = 0; }
            // 막히지 않고 나갔다. 느릴 때 잰 값이 남아 화질이 계속 낮게 묶이지 않게 조금씩 올려 본다.
            // 너무 올리면 다시 막히고, 그때 위에서 새로 잰다.
            if self.rate < RATE_ENOUGH { self.rate *= RATE_GROWTH; }
        }
    }

    /// 잰 빠르기를 반영한다. 빨라진 것은 바로, 느려진 것은 `DIPS`번 이어질 때만 그중 가장 빠른 값으로 낮춘다.
    fn sample(&mut self, now: f64) {
        self.clean = 0;
        if self.rate > 0.0 && now >= self.rate {
            self.dipped = 0;
            self.rate = self.rate * 0.7 + now * 0.3;
            return;
        }
        self.dips[self.dipped % DIPS] = now;
        self.dipped += 1;
        if self.dipped < DIPS { return; }
        let now = self.dips.iter().copied().fold(0.0, f64::max);
        self.rate = if self.rate > 0.0 { self.rate * 0.6 + now * 0.4 } else { now };
    }

    /// 받는 쪽의 응답으로 잰 회선의 빠르기. 보내기 대기열이 차지 않아도 알 수 있다.
    pub(crate) fn measured(&mut self, rate: f64) {
        // 넉넉한 회선에서는 우리가 보내는 속도를 잰 것이라 쓰지 않는다.
        if rate >= RATE_ENOUGH / 2.0 { return; }
        self.sample(rate);
    }

    /// 지난번에 물은 뒤로 가장 낮았던 H.264 비트율
    pub(crate) fn take_lowest(&mut self) -> Option<i64> { self.lowest.take() }

    /// 회선의 빠르기 (초당 바이트). 밀린 적이 없으면 0이다.
    pub(crate) fn rate(&self) -> f64 { self.rate }

    /// 원본으로 한 번에 보내도 되는 양. 느린 회선에서는 0.25초에 보낼 수 있는 만큼이다.
    pub(super) fn affordable(&self, most: usize) -> usize {
        if self.rate > 0.0 { most.min(((self.rate * 0.25) as usize).max(60_000)) } else { most }
    }

    pub(crate) fn allow_video(&mut self, allowed: bool) { self.video_allowed = allowed; }

    pub(super) fn clear(&mut self) {
        self.coarse.clear();
        #[cfg(target_os = "macos")]
        if let Some(v) = &mut self.video { v.restart(); }
    }

    /// 압축기를 다른 스레드에서 미리 만들어 둔다. 화면을 보내는 일은 기다리지 않는다.
    #[cfg(target_os = "macos")]
    pub(super) fn prepare(&mut self, width: usize, height: usize) {
        use std::sync::mpsc::{TryRecvError, sync_channel};
        if !self.video_allowed || self.failures >= MAX_FAILURES { return; }
        if let Some(warming) = &self.warming {
            let ready = match warming.try_recv() {
                Ok(video) => video,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => None,
            };
            self.warming = None;
            tracing::info!(ok = ready.is_some(), "H.264 전송 준비");
            if ready.is_none() { self.failures += 1; }
            self.video = ready;
        }
        if self.failures < MAX_FAILURES && !self.video.as_ref().is_some_and(|v| v.fits(width, height)) {
            self.video = None;
            let (done, warming) = sync_channel(1);
            let started = std::thread::Builder::new().name("h264-prepare".into())
                .spawn(move || { let _ = done.send(Video::warmed(width, height, BITRATE_START)); });
            if started.is_ok() { self.warming = Some(warming); } else { self.failures += 1; }
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn video_ready(&self, width: usize, height: usize) -> bool {
        self.video_allowed && self.failures < MAX_FAILURES && self.video.as_ref().is_some_and(|v| v.fits(width, height))
    }
    #[cfg(not(target_os = "macos"))]
    pub(super) fn video_ready(&self, _: usize, _: usize) -> bool { false }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn prepare(&mut self, _: usize, _: usize) {}

    /// `regions`를 H.264로 압축한다 (AVC420 비트맵). 못 하면 `None`.
    #[cfg(target_os = "macos")]
    pub(super) fn video(&mut self, data: &[u8], stride: usize, width: usize, height: usize,
                        surface: u16, regions: &[Rect]) -> Option<Vec<u8>> {
        if !self.video_allowed || self.failures >= MAX_FAILURES { return None; }
        // 회선을 다 채우지 않아야 줄이 생기지 않고, 멈춘 곳을 되돌릴 자리도 남는다.
        let bitrate = if self.rate > 0.0 { self.rate * 8.0 * 0.6 } else { BITRATE_START as f64 }.clamp(*BITRATE.start(), *BITRATE.end()) as i64;
        // 아직 준비 중이면 이번 장은 색만 줄여 보낸다.
        let v = self.video.as_mut().filter(|v| v.fits(width, height))?;
        v.set_bitrate(bitrate);
        self.lowest = Some(self.lowest.map_or(bitrate, |low| low.min(bitrate)));
        let out = v.encode(data, stride, surface);
        match out {
            Some(h264) => {
                self.failures = 0;
                self.videos += 1;
                Some(desktop_video::bitmap_stream(regions, &h264))
            }
            None => {
                self.failures += 1;
                self.video = None;
                tracing::warn!(failures = self.failures, "H.264 압축 안 됨: 원래 방식으로 보냄");
                None
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) fn video(&mut self, _: &[u8], _: usize, _: usize, _: usize, _: u16, _: &[Rect]) -> Option<Vec<u8>> { None }

    /// 크게 움직이는 화면을 H.264로 보내는 중인지
    pub(super) fn streaming(&self, width: usize, height: usize, now: Instant) -> bool {
        self.active && self.video_ready(width, height) && self.last_large.is_some_and(|t| now.duration_since(t) < GAP)
    }

    /// 화면을 옮긴 뒤 고칠 곳이 많아 H.264가 나은지
    pub(super) fn prefers_video(&self, repairs: &[Rect], width: usize, height: usize) -> bool {
        self.video_ready(width, height) && repairs.iter().map(|r| r.width * r.height).sum::<usize>() >= LARGE
    }

    fn any(&self) -> bool { self.coarse.iter().any(Option::is_some) }

    /// 이번 변화를 줄인 색으로 보낼지 정하고 표시한다.
    pub(super) fn update(&mut self, changes: &[Rect], width: usize, height: usize, now: Instant) -> bool {
        let (across, down) = (width.div_ceil(TILE), height.div_ceil(TILE));
        if self.across != across || self.coarse.len() != across * down {
            self.across = across;
            self.coarse = vec![None; across * down];
        }
        let moving = self.last_large.is_some_and(|t| now.duration_since(t) < GAP);
        let area = changes.iter().map(|r| r.width * r.height).sum::<usize>();
        let large = area >= LARGE;
        // 원본 한 장은 1~2MB라 보내는 동안 화면이 멈춘다. H.264가 준비됐으면 회선이 밀리기를 기다리지 않고,
        // 화면 절반 넘게 바뀌면 (데스크톱 전환, 큰 창) 첫 장부터 쓴다.
        let video = self.video_ready(width, height);
        let sudden = video && area * 2 >= width * height;
        if large { self.last_large = Some(now); }
        self.moving = moving && large;
        self.active = sudden || (moving && (self.active || (large && (self.slow || video))));
        let reduce = self.active && large;
        for r in changes {
            for ty in r.y / TILE..(r.y + r.height).div_ceil(TILE) {
                for tx in r.x / TILE..(r.x + r.width).div_ceil(TILE) {
                    let whole = r.x <= tx * TILE && r.y <= ty * TILE
                        && r.x + r.width >= ((tx + 1) * TILE).min(width) && r.y + r.height >= ((ty + 1) * TILE).min(height);
                    let tile = &mut self.coarse[ty * across + tx];
                    if reduce { *tile = Some(now); } else if whole { *tile = None; }
                }
            }
        }
        reduce
    }

    /// 화면을 옮긴 뒤 고칠 곳도 줄여 보낼지 (H.264를 못 쓸 때, 움직이는 동안)
    pub(super) fn coarse_slide(&mut self, changes: &[Rect], width: usize, height: usize, now: Instant) -> bool {
        let large = changes.iter().map(|r| r.width * r.height).sum::<usize>() >= LARGE;
        let moving = self.last_large.is_some_and(|t| now.duration_since(t) < GAP);
        if !large || self.video_ready(width, height) { return false; }
        self.moving = moving;
        self.last_large = Some(now);
        self.active &= moving;
        self.active
    }

    /// 원본은 너무 커서 이번 장부터 뭉쳐 보낸다.
    pub(super) fn start_coarse(&mut self, now: Instant) {
        self.active = true;
        self.last_large = Some(now);
        self.block = self.block.max(2);
    }

    pub(super) fn block(&self) -> usize { self.block.max(1) }

    /// 뭉쳐 보낸 한 장의 크기를 보고 다음 장을 정한다.
    pub(super) fn coarse_sent(&mut self, bytes: usize) {
        if bytes > *COARSE_BYTES.end() { self.block = (self.block() * 2).min(COARSEST); }
        else if bytes < *COARSE_BYTES.start() { self.block = (self.block() / 2).max(1); }
    }

    /// 이 영역들을 H.264로 보냈다. 그대로 있으면 원본으로 되돌린다.
    pub(super) fn mark(&mut self, changes: &[Rect], width: usize, height: usize, now: Instant) {
        self.across = width.div_ceil(TILE);
        self.coarse.resize(self.across * height.div_ceil(TILE), None);
        for r in changes {
            for ty in r.y / TILE..(r.y + r.height).div_ceil(TILE) {
                self.coarse[ty * self.across..][r.x / TILE..(r.x + r.width).div_ceil(TILE)].fill(Some(now));
            }
        }
    }

    /// `rested`가 준 영역들을 원본으로 압축한 크기
    pub(super) fn refined(&mut self, regions: &[Rect], bytes: usize) {
        let tiles = regions.iter().map(|r| r.width * r.height).sum::<usize>() as f64 / (TILE * TILE) as f64;
        let now = bytes as f64 / tiles.max(1.0);
        self.tile_bytes = if self.tile_bytes > 0.0 { (self.tile_bytes + now) / 2.0 } else { now };
    }

    /// 화면을 옮기면 줄여 보낸 곳도 함께 옮겨 간다. 드문 일이라 자리를 따지지 않고 모두 다시 보내게 한다.
    pub(super) fn moved(&mut self, now: Instant) {
        if self.any() { self.coarse.fill(Some(now)); }
    }

    /// 그대로 멈춰 있어 이제 원본으로 되돌릴 영역
    pub(super) fn rested(&mut self, width: usize, height: usize, now: Instant) -> Vec<Rect> {
        // 느린 회선에서는 0.1초(움직이는 동안은 0.025초)에 보낼 만큼만 되돌린다. 더 보내면 새 화면이 그 뒤에 줄을 선다.
        let link = if self.rate > 0.0 { self.rate } else { f64::INFINITY };
        let bytes = if self.active { REFINE_BYTES_WHILE_MOVING.min(link * 0.025) } else { REFINE_BYTES.min(link * 0.1) };
        let most = if self.tile_bytes > 0.0 { ((bytes / self.tile_bytes) as usize).clamp(4, REFINE) } else { REFINE / 4 };
        let mut left = most;
        let mut due = vec![false; self.coarse.len()];
        for (tile, due) in self.coarse.iter_mut().zip(&mut due) {
            if left == 0 { break; }
            if tile.is_some_and(|t| now.duration_since(t) >= REST) {
                *tile = None;
                *due = true;
                left -= 1;
            }
        }
        if left == most || due.is_empty() { return Vec::new(); }
        desktop_diff::group(due, self.across, width, height)
    }

    /// 새 화면이 오지 않아도 원본으로 되돌리러 와야 할 때까지 남은 시간
    pub(crate) fn rest_delay(&self) -> Option<Duration> {
        let oldest = self.coarse.iter().flatten().min()?;
        Some(REST.saturating_sub(self.now().duration_since(*oldest)).max(REFINE_GAP))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduced_color_stays_within_two_levels() {
        for v in 0..=255u8 {
            assert!(reduce(v).abs_diff(v) <= 2, "{v} → {}", reduce(v));
            assert_eq!(reduce(reduce(v)), reduce(v));
        }
        assert_eq!((reduce(0), reduce(255)), (0, 255));
    }

    #[test]
    fn a_link_that_recovers_gets_its_bitrate_back() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        for _ in 0..20 { m.sent(ms(110), ms(100), 60_000); }
        assert!(m.rate < 700_000.0);
        // 영상 한 장이 8KB로 작아져 있어도 막히지 않으면 2초 (60장) 안에 돌아온다.
        for _ in 0..120 { m.sent(ms(8), ms(1), 8_000); }
        assert!(m.rate * 8.0 * 0.6 >= *BITRATE.end(), "{}", m.rate);
        // 다시 막히면 곧 내려간다.
        for _ in 0..10 { m.sent(ms(110), ms(100), 60_000); }
        assert!(m.rate < 800_000.0, "{}", m.rate);
    }

    #[test]
    fn a_single_stall_does_not_lower_the_bitrate() {
        let ms = Duration::from_millis;
        let mut m = Motion::default();
        for _ in 0..5 {
            for _ in 0..100 { m.sent(ms(8), ms(1), 40_000); }
            // 한두 장이 멈칫한다.
            for _ in 0..DIPS - 1 { m.sent(ms(110), ms(100), 60_000); }
            assert!(m.rate == 0.0, "{}", m.rate);
        }
        // 이어서 막히면 낮춘다.
        for _ in 0..DIPS { m.sent(ms(110), ms(100), 60_000); }
        assert!(m.rate > 0.0 && m.rate < 700_000.0, "{}", m.rate);
    }

    #[test]
    fn blocks_average_and_cover_uneven_edges() {
        let (w, h) = (7usize, 5usize);
        let data: Vec<u8> = (0..w * h).flat_map(|n| [if n % w < 4 { 0 } else { 255 }, 100, 200, 9]).collect();
        for block in [1, 2, 4] {
            let out = reduced(&data, w * 4, &Rect::new(0, 0, w, h), block);
            assert_eq!(out.len(), data.len());
            for (o, p) in out.chunks_exact(4).zip(data.chunks_exact(4)) {
                for c in 0..3 { assert!(o[c].abs_diff(p[c]) <= 2, "{block}: {o:?} {p:?}"); }
            }
        }
    }

    #[test]
    fn only_sustained_motion_on_a_busy_link_is_reduced() {
        let (w, h) = (2560, 1600);
        let big = [Rect::new(0, 0, 1280, 640)];
        let small = [Rect::new(0, 0, 128, 64)];
        let ms = Duration::from_millis;
        let t = Instant::now();
        let mut m = Motion::default();
        // 회선이 넉넉하면 줄이지 않는다.
        for n in 0..5 { m.sent(ms(12), ms(12), 500_000); assert!(!m.update(&big, w, h, t + ms(20) * n)); }
        // 한 번만 바뀌는 화면도 줄이지 않는다.
        let t = t + ms(1000);
        m.sent(ms(80), ms(80), 500_000);
        assert!(!m.update(&big, w, h, t));
        assert!(m.update(&big, w, h, t + ms(80)));
        // 빨라졌다고 곧바로 되돌아가 오락가락하지 않는다.
        m.sent(ms(12), ms(12), 500_000);
        assert!(m.update(&big, w, h, t + ms(100)));
        // 작은 변화는 움직이는 중에도 원본이고, 아직 쉬지 않은 곳은 되돌리지 않는다.
        assert!(!m.update(&small, w, h, t + ms(120)));
        assert!(m.rested(w, h, t + ms(130)).is_empty());
        // 멈추면 (이미 원본으로 보낸 두 타일을 빼고) 모두 한 번씩만 되돌린다.
        assert!(!m.update(&[], w, h, t + ms(400)));
        let mut left = 1280 * 640 - 128 * 64;
        for n in 0.. {
            let area = m.rested(w, h, t + ms(400) + REFINE_GAP * n).iter().map(|r| r.width * r.height).sum::<usize>();
            assert!(area <= REFINE * TILE * TILE);
            if area == 0 { break; }
            left -= area;
        }
        assert_eq!(left, 0);
        assert!(m.rest_delay().is_none());
    }
}
