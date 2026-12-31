//! 연결 하나의 입력 상태(키 변환 엔진, 마우스)와 Swift 쪽으로 가는 콜백.

use std::ffi::c_void;
use std::time::{Duration, Instant};
use std::sync::{Arc, Mutex};

use ironrdp_server::{KeyboardEvent, MouseEvent, RdpServerInputHandler};
use tracing::{debug, info};

use crate::inject::{self, Button, Mouse, UiRequest};
use crate::keymap::{Action, Config, KeyMapper};

/// Swift 쪽 콜백 요청 코드
pub const UI_TOGGLE_INPUT_SOURCE: i32 = 1;
pub const UI_TOGGLE_CAPS_LOCK: i32 = 2;
pub const UI_CAPS_LOCK_OFF: i32 = 3;

/// 연결 상태 코드
pub const STATE_LISTENING: i32 = 0;
pub const STATE_CONNECTED: i32 = 1;
pub const STATE_ERROR: i32 = 2;

// Route focus-changing pointer events through the same FIFO as shortcuts.
pub(crate) enum InputBatch {
    Keys(Vec<Action>),
    Pointer(Arc<Session>, MouseEvent, u64, u64),
    ReleasePointer(Arc<Session>),
}

impl InputBatch {
    // Resolve after queued moves have executed. Releases must always pass.
    pub(crate) fn press_position(&self) -> Option<(f64, f64)> {
        match self {
            Self::Pointer(s, MouseEvent::LeftPressed | MouseEvent::RightPressed
                | MouseEvent::MiddlePressed | MouseEvent::Button4Pressed | MouseEvent::Button5Pressed
                | MouseEvent::VerticalScroll { .. } | MouseEvent::Scroll { .. }, _, _) =>
                Some(s.lock().mouse.current_position()),
            _ => None,
        }
    }

    pub(crate) fn post(self) {
        match self {
            Self::Keys(keys) => inject::perform(keys, &|_| unreachable!("UI actions use on_ui")),
            Self::Pointer(session, event, flags, generation) => session.post_mouse(event, flags, generation),
            Self::ReleasePointer(session) => {
                let mut i = session.lock();
                i.mouse.release_all();
                i.pan = EdgePan::default();
            }
        }
    }
}

pub type KeyCallback = extern "C" fn(*mut c_void);
pub type UiCallback = extern "C" fn(ctx: *mut c_void, request: i32);
pub type StateCallback = extern "C" fn(ctx: *mut c_void, state: i32);

#[derive(Clone, Copy)]
pub struct Callbacks {
    pub ctx: *mut c_void,
    pub on_ui: Option<UiCallback>,
    pub on_keys: Option<KeyCallback>,
    pub on_state: Option<StateCallback>,
}

// SAFETY: ctx는 Swift 쪽이 앱 수명 동안 유지하는 객체 포인터이고, 콜백은 어느 스레드에서 불려도
// Swift 쪽이 메인 스레드로 넘겨서 처리한다.
unsafe impl Send for Callbacks {}
unsafe impl Sync for Callbacks {}

impl Callbacks {
    pub fn ui(&self, request: i32) {
        if let Some(f) = self.on_ui {
            f(self.ctx, request);
        }
    }
    pub fn state(&self, state: i32) {
        if let Some(f) = self.on_state {
            f(self.ctx, state);
        }
    }
}

#[derive(Default)]
struct EdgePan {
    pointer: Option<(u16, u16)>,
    direction: i8,
    next: Option<Instant>,
}

impl EdgePan {
    fn step(&mut self, width: u16, limit: u16, left: u16, now: Instant) -> u16 {
        let Some((x, _)) = self.pointer else { return left };
        let dir = if x < 12 { -1 } else if x >= width.saturating_sub(12) { 1 } else { 0 };
        if dir != self.direction {
            self.direction = dir;
            self.next = Some(now + Duration::from_millis(220));
        }
        if dir == 0 || self.next.is_none_or(|at| now < at) { return left; }
        self.next = Some(now + Duration::from_millis(95));
        let delta = (width / 12).clamp(16, 112);
        if dir < 0 { left.saturating_sub(delta) } else { left.saturating_add(delta).min(limit) }
    }
}

// Aggregate counts only. Do not log typed keys, text, or pointer coordinates.
#[derive(Default, Debug)]
struct InputCounts {
    horizontal_down: u64,
    horizontal_up: u64,
    space_chords: u64,
    /// Win을 누른 채 화살표를 눌렀지만 화면 전환이 아닌 것 (되풀이 포함)
    win_arrow_other: u64,
    /// 전환한 지 5초 안에 눌렀지만 보통 화살표로 나간 것. Win을 누르고 있었다면 놓친 전환이다.
    arrow_after_space: u64,
    win_down: u64,
    win_up: u64,
    repaired_edits: u64,
    ctrl_down: u64,
    ctrl_up: u64,
    ctrl_repeats: u64,
    command_chords: u64,
    pointer_moves: u64,
    button_down: u64,
    button_up: u64,
    wheel: u64,
    wheel_sideways: u64,
    dispatched: u64,
    handled: u64,
}

// One installed server. Invalidate pending main-queue work before queuing releases.
static INPUT_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[no_mangle]
pub extern "C" fn mrdp_input_epoch() -> u64 {
    INPUT_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

const MODIFIER_IDLE: Duration = Duration::from_secs(30);

// A short unused Ctrl tap is ambiguous. Only repair a complete edit pair
// bracketed by *two* releases of the same Ctrl in an ongoing guest burst.
#[derive(Default)]
struct GuestBurst {
    last_edit: Option<Instant>,
    tap: Option<(bool, Instant, bool)>, // side, start, first release seen
    pair: Option<(u16, bool)>, // Mac code, key-up received
}

impl GuestBurst {
    const WINDOW: Duration = Duration::from_millis(32);

    fn flush(&mut self, s: &Session, confirmed: bool) {
        self.tap = None;
        if let Some((code, up)) = self.pair.take() {
            let flags = if confirmed { crate::keymap::flags::COMMAND } else { 0 };
            s.dispatch_keys(vec![Action::Key { code, down: true, flags }]);
            if up { s.dispatch_keys(vec![Action::Key { code, down: false, flags }]); }
        }
    }

    fn filter(&mut self, s: &Arc<Session>, event: &KeyboardEvent, actions: &[Action], now: Instant) -> bool {
        use KeyboardEvent::{Pressed, Released};
        if let Some((side, start, released)) = self.tap {
            if now.saturating_duration_since(start) <= Self::WINDOW {
                match (event, actions, released, self.pair) {
                    (Released { code: 0x1d, extended }, [], false, None) if *extended == side => {
                        self.tap = Some((side, start, true));
                        return false;
                    }
                    (Pressed { extended: false, .. }, [Action::Key { code, down: true, flags: 0 }], true, None)
                        if matches!(*code, 0 | 6 | 7 | 8 | 9) => {
                        if let Ok(rt) = tokio::runtime::Handle::try_current() {
                            self.pair = Some((*code, false));
                            let weak = Arc::downgrade(s);
                            rt.spawn(async move {
                                tokio::time::sleep_until((start + Self::WINDOW).into()).await;
                                if let Some(s) = weak.upgrade() {
                                    let mut i = s.lock();
                                    if i.burst.tap == Some((side, start, true)) {
                                        i.burst.flush(&s, false);
                                    }
                                }
                            });
                            return true;
                        }
                    }
                    (Released { extended: false, .. }, [Action::Key { code, down: false, flags: 0 }], true, Some((held, false)))
                        if *code == held => {
                        self.pair = Some((held, true));
                        return true;
                    }
                    (Released { code: 0x1d, extended }, [], true, Some((_, true))) if *extended == side => {
                        self.flush(s, true);
                        self.last_edit = Some(now);
                        return true;
                    }
                    _ => {}
                }
            }
            self.flush(s, false);
        }
        if matches!(crate::guest_edit(actions), Some((_, true, _))) {
            self.last_edit = Some(now);
        } else if let Pressed { code: 0x1d, extended } = event {
            if actions.is_empty() && self.last_edit.take().is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(90)) {
                self.tap = Some((*extended, now, false));
            }
        } else if !matches!(event, Released { .. }) {
            self.last_edit = None;
        }
        false
    }
}

struct Input {
    space_timer: bool,
    burst: GuestBurst,
    generation: u64,
    counts: InputCounts,
    report_pending: bool,
    idle_pending: bool,
    last_event: Instant,
    ctrl_seen: [Option<Instant>; 2],
    pan: EdgePan,
    mapper: KeyMapper,
    mouse: Mouse,
    /// 클라이언트 좌표 → Mac 포인트 (여백·배율)
    map: crate::display::PointerMap,
}

impl Input {
    // mstsc can repeat Ctrl at ~30 Hz without any other input. These packets
    // must not indefinitely renew a stuck modifier, including after expiry.
    fn ctrl_repeat(&mut self, event: &KeyboardEvent, now: Instant) -> bool {
        match *event {
            KeyboardEvent::Pressed { code: 0x1d, extended } => {
                let previous = self.ctrl_seen[extended as usize].replace(now);
                if previous.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1)) {
                    self.counts.ctrl_repeats += 1;
                    return true;
                }
                self.counts.ctrl_down += 1;
            }
            KeyboardEvent::Released { code: 0x1d, extended } => {
                self.ctrl_seen[extended as usize] = None;
                self.counts.ctrl_up += 1;
            }
            _ => {}
        }
        false
    }

    // A client can lose a modifier-up (e.g. host desktop switching) without
    // sending Synchronize. Keep active chords and drags alive on every event.
    fn resume_input(&mut self, now: Instant) -> Vec<Action> {
        let gap = now.saturating_duration_since(self.last_event);
        self.last_event = now;
        if gap >= MODIFIER_IDLE && self.mapper.flags() != 0 {
            info!("releasing stale modifiers after input idle");
            self.mapper.release_all()
        } else {
            Vec::new()
        }
    }
}

pub struct Session {
    cb: Callbacks,
    input: Mutex<Input>,
    terminal_apps: Mutex<Vec<String>>,
}

const DEFAULT_TERMINAL_APPS: &[&str] = &[
    "com.apple.Terminal",
    "com.googlecode.iterm2",
    "com.mitchellh.ghostty",
    "dev.warp.Warp-Stable",
    "org.alacritty",
    "net.kovidgoyal.kitty",
    "com.github.wez.wezterm",
];

impl Session {
    pub fn new(cb: Callbacks, config: Config) -> Self {
        Self {
            cb,
            input: Mutex::new(Input { space_timer: false, burst: GuestBurst::default(), generation: 0, counts: InputCounts::default(), report_pending: false, idle_pending: false, last_event: Instant::now(), ctrl_seen: [None; 2], pan: EdgePan::default(), mapper: KeyMapper::new(config), mouse: Mouse::default(), map: Default::default() }),
            terminal_apps: Mutex::new(DEFAULT_TERMINAL_APPS.iter().map(|s| (*s).to_owned()).collect()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Input> {
        self.input.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn state(&self, state: i32) {
        self.cb.state(state);
    }

    // Lost modifier-up followed by silence must not latch Command on the Mac.
    // One weak timer per session, rechecking the most recent real input.
    fn watch_modifiers(self: &Arc<Self>) {
        let mut state = self.lock();
        if state.idle_pending || state.mapper.flags() == 0 { return; }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        state.idle_pending = true;
        let weak = Arc::downgrade(self);
        rt.spawn(async move {
            loop {
                let wait = {
                    let Some(session) = weak.upgrade() else { return };
                    let mut i = session.lock();
                    if i.mapper.flags() == 0 {
                        i.idle_pending = false;
                        return;
                    }
                    let now = Instant::now();
                    let elapsed = now.saturating_duration_since(i.last_event);
                    if elapsed >= MODIFIER_IDLE {
                        i.idle_pending = false;
                        // Queue releases before another packet can press a new modifier.
                        session.dispatch_keys(i.resume_input(now));
                        return;
                    }
                    MODIFIER_IDLE - elapsed
                };
                tokio::time::sleep(wait).await;
            }
        });
    }

    // The ordinary idle watcher may already be sleeping for 30 seconds.
    // Bound a guest-only Space chord independently, including lost arrow-up.
    fn watch_guest_space(self: &Arc<Self>) {
        const LIMIT: Duration = Duration::from_millis(1500);
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let mut i = self.lock();
        if i.space_timer || !i.mapper.guest_space_only() { return; }
        i.space_timer = true;
        let weak = Arc::downgrade(self);
        rt.spawn(async move {
            let mut wait = LIMIT;
            loop {
                tokio::time::sleep(wait).await;
                let Some(s) = weak.upgrade() else { return };
                let mut i = s.lock();
                if !i.mapper.guest_space_only() {
                    i.space_timer = false;
                    return;
                }
                wait = LIMIT.saturating_sub(i.last_event.elapsed());
                if wait.is_zero() {
                    i.space_timer = false;
                    i.ctrl_seen = [None; 2];
                    info!("releasing idle guest Space chord");
                    s.dispatch_keys(i.mapper.release_all());
                    return;
                }
            }
        });
    }

    fn schedule_counts(self: &Arc<Self>) {
        let mut i = self.lock();
        if i.report_pending { return; }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return; };
        i.report_pending = true;
        let generation = i.generation;
        let session = Arc::downgrade(self);
        rt.spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if let Some(session) = session.upgrade() {
                let mut i = session.lock();
                if generation != i.generation { return; }
                info!(counts = ?i.counts, "session input totals");
                i.report_pending = false;
            }
        });
    }

    pub fn on_connected(&self) {
        // Input can arrive before the display subscribes to updates.
        // Reset at disconnect so queued and completed counts stay paired.
        info!("client connected");
        // Connecting alone must not change the local keyboard lock state.
        self.cb.state(STATE_CONNECTED);
    }

    pub fn on_disconnected(self: &Arc<Self>) {
        info!("client disconnected");
        ironrdp_server::video_session_ended();
        {
            let mut i = self.lock();
            i.generation = i.generation.wrapping_add(1);
            i.counts = InputCounts::default();
            i.report_pending = false;
        }
        self.release_all();
        self.cb.state(STATE_LISTENING);
    }

    pub fn release_all(self: &Arc<Self>) {
        INPUT_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let actions = {
            let mut i = self.lock();
            i.burst = GuestBurst::default();
            i.ctrl_seen = [None; 2];
            i.mapper.release_all()
        };
        self.dispatch_keys(actions);
        self.dispatch_batch(InputBatch::ReleasePointer(self.clone()));
    }

    fn dispatch_batch(&self, batch: InputBatch) {
        if let Some(post) = self.cb.on_keys {
            post(Box::into_raw(Box::new(batch)).cast());
        } else {
            batch.post();
        }
    }

    pub fn set_pointer_map(&self, map: crate::display::PointerMap) {
        let mut i = self.lock();
        i.map = map;
        i.pan = EdgePan::default();
    }

    pub fn pan(&self, width: u16, limit: u16, left: &mut u16) -> bool {
        let mut i = self.lock();
        let new = i.pan.step(width, limit, *left, Instant::now());
        if new == *left { return false; }
        *left = new;
        i.map.ox = -f64::from(new);
        if let Some((x, y)) = i.pan.pointer {
            let (px, py) = i.map.point(f64::from(x), f64::from(y));
            i.mouse.move_to(px, py);
        }
        true
    }

    pub fn set_guest_ctrl(&self, enabled: bool) {
        let mut i = self.lock();
        if i.mapper.guest_ctrl != enabled {
            i.burst.flush(self, false);
            i.burst.last_edit = None;
            i.mapper.guest_ctrl = enabled;
        }
    }

    pub fn set_frontmost_app(&self, bundle_id: &str) {
        let is_terminal = self.terminal_apps.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|a| a == bundle_id);
        let mut i = self.lock();
        if i.mapper.terminal_mode() != is_terminal {
            i.burst.flush(self, false);
            i.burst.last_edit = None;
            debug!(bundle_id, is_terminal, "terminal mode changed");
        }
        i.mapper.set_terminal_mode(is_terminal);
    }

    pub fn set_terminal_apps(&self, apps: Vec<String>) {
        *self.terminal_apps.lock().unwrap_or_else(|e| e.into_inner()) = apps;
    }

    // Both callbacks enqueue on the same serial main queue. Never block
    // the RDP thread waiting for the main thread (stop joins this thread).
    fn dispatch_keys(&self, actions: Vec<Action>) {
        if actions.is_empty() { return; }
        match actions.as_slice() {
            [Action::ToggleInputSource] => self.ui(UiRequest::ToggleInputSource),
            [Action::ToggleCapsLock] => self.ui(UiRequest::ToggleCapsLock),
            _ => self.dispatch_batch(InputBatch::Keys(actions)),
        }
    }

    fn ui(&self, r: UiRequest) {
        info!(?r, "ui request");
        self.cb.ui(match r {
            UiRequest::ToggleInputSource => UI_TOGGLE_INPUT_SOURCE,
            UiRequest::ToggleCapsLock => UI_TOGGLE_CAPS_LOCK,
        });
    }
}

/// IronRDP 입력 핸들러. 세션을 공유하는 얇은 껍데기다.
#[derive(Clone)]
pub struct InputHandler(pub Arc<Session>);

impl RdpServerInputHandler for InputHandler {
    fn keyboard(&mut self, event: KeyboardEvent) {
        let s = &self.0;
        // 한/영·Caps Lock 관련 키는 문제 추적용으로 로그에 남긴다 (글자 키는 남기지 않음).
        match event {
            KeyboardEvent::Pressed { code, extended } | KeyboardEvent::Released { code, extended }
                if matches!(code, 0x3A | 0x71 | 0x72 | 0xF1 | 0xF2) || (code == 0x38 && extended) =>
            {
                let down = matches!(event, KeyboardEvent::Pressed { .. });
                info!(code = format_args!("{code:#04x}"), extended, down, "ime key");
            }
            KeyboardEvent::Synchronize(flags) => {
                info!(?flags, "synchronize");
                // Button-up can be lost when the client loses focus mid-drag.
                s.release_all();
                return;
            }
            _ => {}
        }
        // Release separately: a subsequent IME toggle needs its own UI callback.
        let now = Instant::now();
        let (stale, repeat) = {
            let mut i = s.lock();
            let repeat = i.ctrl_repeat(&event, now);
            if repeat && now.saturating_duration_since(i.last_event) < MODIFIER_IDLE {
                return;
            }
            (i.resume_input(now), repeat)
        };
        s.dispatch_keys(stale);
        if repeat { return; }
        let actions = {
            let mut i = s.lock();
            match event {
                KeyboardEvent::Pressed { code: 0x4b | 0x4d, extended: true } => i.counts.horizontal_down += 1,
                KeyboardEvent::Released { code: 0x4b | 0x4d, extended: true } => i.counts.horizontal_up += 1,
                _ => {}
            }
            match event {
                KeyboardEvent::Pressed { code, extended } => i.mapper.key(code, extended, true),
                KeyboardEvent::Released { code, extended } => i.mapper.key(code, extended, false),
                KeyboardEvent::UnicodePressed(ch) => i.mapper.unicode(ch, true),
                KeyboardEvent::UnicodeReleased(ch) => i.mapper.unicode(ch, false),
                // 포커스가 돌아올 때 오는 동기화: 그 사이 뗀 키가 눌린 채 남지 않도록 모두 뗀다.
                // 토글 키(Caps Lock) 상태는 무시한다 — Mac Caps Lock은 서버가 관리한다.
                KeyboardEvent::Synchronize(_) => unreachable!("handled before locking"),
            }
        };
        {
            let mut i = s.lock();
            if i.mapper.guest_ctrl && !i.mapper.terminal_mode() {
                let complete = matches!(i.burst.pair, Some((_, true)));
                if i.burst.filter(s, &event, &actions, now) {
                    if complete {
                        i.counts.repaired_edits += 1;
                        i.counts.command_chords += 1;
                    }
                    return;
                }
            }
        }
        if actions.iter().any(|a| matches!(a, Action::Key { down: true, flags, .. }
            if flags & crate::keymap::flags::COMMAND != 0)) {
            s.lock().counts.command_chords += 1;
        }
        // 화면 전환은 화살표 하나만 든 묶음으로 알아본다. 앞에 붙은 수정자 변경은 먼저 따로 보낸다.
        let mut actions = actions;
        if actions.len() > 1 && crate::is_space_chord(&actions[actions.len()-1..]) {
            let chord = actions.split_off(actions.len()-1);
            s.dispatch_keys(std::mem::replace(&mut actions, chord));
        }
        if matches!(event, KeyboardEvent::Pressed { code: 0x4b | 0x4d, extended: true }) && !crate::is_space_chord(&actions) {
            let mut i = s.lock();
            if i.mapper.win_held() { i.counts.win_arrow_other += 1; }
            else if i.mapper.recently_switched() { i.counts.arrow_after_space += 1; }
        }
        if let KeyboardEvent::Pressed { code: 0x5b | 0x5c, extended: true } = event { s.lock().counts.win_down += 1; }
        if let KeyboardEvent::Released { code: 0x5b | 0x5c, extended: true } = event { s.lock().counts.win_up += 1; }
        if crate::is_space_chord(&actions) {
            s.lock().counts.space_chords += 1;
            s.watch_guest_space();
        }
        let watch = matches!(event, KeyboardEvent::Pressed {code: 0x1d | 0x5b | 0x5c,..}) || actions.iter().any(|a| matches!(a, Action::Modifier { down: true, .. }));
        s.dispatch_keys(actions);
        if watch { s.watch_modifiers(); }
        s.schedule_counts();
    }

    fn mouse(&mut self, event: MouseEvent) {
        // Key-up may already have arrived when the main queue processes a click.
        let (stale, flags, generation) = {
            let mut i = self.0.lock();
            i.burst.flush(&self.0, false);
            i.burst.last_edit = None;
            i.counts.dispatched += 1;
            match event {
                MouseEvent::Move { .. } | MouseEvent::RelMove { .. } => i.counts.pointer_moves += 1,
                MouseEvent::Scroll { x, .. } if x != 0 => i.counts.wheel_sideways += 1,
                MouseEvent::VerticalScroll { .. } | MouseEvent::Scroll { .. } => i.counts.wheel += 1,
                MouseEvent::LeftPressed | MouseEvent::RightPressed | MouseEvent::MiddlePressed
                    | MouseEvent::Button4Pressed | MouseEvent::Button5Pressed => {
                    i.counts.button_down += 1;
                    i.mapper.end_space_chain();
                }
                _ => i.counts.button_up += 1,
            }
            let stale = i.resume_input(Instant::now());
            (stale, i.mapper.flags(), i.generation)
        };
        self.0.dispatch_keys(stale);
        self.0.dispatch_batch(InputBatch::Pointer(self.0.clone(), event, flags, generation));
        self.0.schedule_counts();
    }
}

impl Session {
    fn post_mouse(&self, event: MouseEvent, flags: u64, generation: u64) {
        let mut i = self.lock();
        if generation != i.generation { return; }
        i.counts.handled += 1;
        let map = i.map;
        let m = &mut i.mouse;
        m.set_modifiers(flags);
        match event {
            MouseEvent::Move { x, y } => {
                let (px, py) = map.point(f64::from(x), f64::from(y));
                // Avoid a spurious drag when button-up repeats the last position.
                if m.current_position() != (px, py) || i.pan.pointer.is_none() {
                    i.mouse.move_to(px, py);
                }
                i.pan.pointer = Some((x, y));
            }
            MouseEvent::RelMove { x, y } => {
                let (cx, cy) = m.current_position();
                m.move_to(
                    (cx + f64::from(x) * map.sx).clamp(0.0, map.max_x),
                    (cy + f64::from(y) * map.sy).clamp(0.0, map.max_y),
                );
                i.pan = EdgePan::default();
            }
            MouseEvent::LeftPressed => m.button(Button::Left, true),
            MouseEvent::LeftReleased => m.button(Button::Left, false),
            MouseEvent::RightPressed => m.button(Button::Right, true),
            MouseEvent::RightReleased => m.button(Button::Right, false),
            MouseEvent::MiddlePressed => m.button(Button::Middle, true),
            MouseEvent::MiddleReleased => m.button(Button::Middle, false),
            MouseEvent::Button4Pressed => m.button(Button::Back, true),
            MouseEvent::Button4Released => m.button(Button::Back, false),
            MouseEvent::Button5Pressed => m.button(Button::Forward, true),
            MouseEvent::Button5Released => m.button(Button::Forward, false),
            MouseEvent::VerticalScroll { value } => m.wheel(i32::from(value)),
            MouseEvent::Scroll { x, y } => m.scroll_pixels(x, y),
        }
    }
}

#[test]
fn edge_pan_waits_stops_and_reaches_both_edges() {
    let mut pan = EdgePan::default();
    let start = Instant::now();
    let mut left = 380;
    for (t, x, expected) in [(0, 1079, 380), (200, 1079, 380), (230, 1079, 470), (340, 600, 470)] {
        pan.pointer = Some((x, 500));
        left = pan.step(1080, 760, left, start + Duration::from_millis(t));
        assert_eq!(left, expected);
    }
    for (x, offset, end) in [(1079, 500, 760), (0, 2400, 0)] {
        pan.pointer = Some((x, 500));
        for n in 0..16 {
            left = pan.step(1080, 760, left, start + Duration::from_millis(offset + n * 100));
        }
        assert_eq!(left, end);
    }
}

#[cfg(test)]
mod ordering {
    use super::*;
    use std::sync::Mutex;

    static EVENTS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

    extern "C" fn ui(_: *mut c_void, request: i32) {
        EVENTS.lock().unwrap().push(request);
    }
    extern "C" fn key(batch: *mut c_void) {
        let batch = unsafe { Box::from_raw(batch.cast::<InputBatch>()) };
        let code = match *batch {
            InputBatch::Keys(ref keys) => match keys.first() {
                Some(Action::Key { code: 6, down: true, flags: crate::keymap::flags::COMMAND }) => 30,
                Some(Action::Key { down, .. }) => if *down { 10 } else { 11 },
                _ => return,
            },
            InputBatch::Pointer(_, MouseEvent::LeftPressed, crate::keymap::flags::SHIFT, _) => 23,
            InputBatch::Pointer(_, MouseEvent::LeftPressed, 0, _) => 20,
            InputBatch::Pointer(_, MouseEvent::LeftReleased, 0, _) => 21,
            InputBatch::ReleasePointer(_) => 22,
            _ => return,
        };
        EVENTS.lock().unwrap().push(code);
    }

    #[test]
    fn pointer_queued_before_display_start_is_counted_but_not_replayed_after_disconnect() {
        static QUEUE: Mutex<Vec<InputBatch>> = Mutex::new(Vec::new());
        extern "C" fn enqueue(batch: *mut c_void) {
            QUEUE.lock().unwrap().push(*unsafe { Box::from_raw(batch.cast::<InputBatch>()) });
        }
        let s = Arc::new(Session::new(Callbacks {
            ctx: std::ptr::null_mut(), on_ui: None, on_keys: Some(enqueue), on_state: None,
        }, Config::default()));
        let mut h = InputHandler(s.clone());
        h.mouse(MouseEvent::LeftReleased);
        s.on_connected();
        QUEUE.lock().unwrap().remove(0).post();
        let counts = || { let i = s.lock(); (i.counts.dispatched, i.counts.handled) };
        assert_eq!(counts(), (1, 1));
        h.mouse(MouseEvent::RightReleased);
        s.on_disconnected();
        s.on_connected();
        for event in QUEUE.lock().unwrap().drain(..) { event.post(); }
        assert_eq!(counts(), (0, 0));
    }

    #[tokio::test]
    async fn guest_edit_repair_requires_a_complete_pair_and_matching_duplicate_release() {
        use crate::keymap::flags::COMMAND;
        static SENT: Mutex<Vec<(bool, u64)>> = Mutex::new(Vec::new());
        extern "C" fn collect(ptr: *mut c_void) {
            if let InputBatch::Keys(keys) = *unsafe { Box::from_raw(ptr.cast::<InputBatch>()) } {
                for action in keys {
                    if let Action::Key { down, flags, .. } = action {
                        SENT.lock().unwrap().push((down, flags));
                    }
                }
            }
        }
        let s = Arc::new(Session::new(Callbacks {
            ctx: std::ptr::null_mut(), on_ui: None, on_keys: Some(collect), on_state: None,
        }, Config::default()));
        let mut h = InputHandler(s.clone());
        let press = |code| KeyboardEvent::Pressed { code, extended: false };
        let up = |code| KeyboardEvent::Released { code, extended: false };
        for guest in [true, false] {
            s.set_guest_ctrl(guest);
            for scan in [0x1e, 0x2c, 0x2d, 0x2e, 0x2f] {
                for case in 0..6 {
                    for e in [press(29), press(scan), up(scan), up(29)] { h.keyboard(e); }
                    SENT.lock().unwrap().clear();
                    for e in [press(29), up(29), press(scan), up(scan)] { h.keyboard(e); }
                    match case {
                        0 => h.keyboard(up(29)),
                        1 => h.keyboard(KeyboardEvent::Released {code:29, extended:true}),
                        2 => h.mouse(MouseEvent::LeftReleased),
                        3 => s.release_all(),
                        4 => tokio::time::sleep(Duration::from_millis(45)).await,
                        _ => {
                            if let Some((side, start, released)) = &mut s.lock().burst.tap {
                                assert!(!*side && *released);
                                *start -= Duration::from_millis(50);
                            }
                            h.keyboard(up(29));
                        }
                    }
                    let mut sent = SENT.lock().unwrap();
                    if guest && case == 3 {
                        assert!(sent.is_empty());
                    } else {
                        let f = if guest && case == 0 { COMMAND } else { 0 };
                        assert_eq!(*sent, [(true, f), (false, f)], "guest={guest} case={case}");
                    }
                    sent.clear();
                    assert_eq!(s.lock().mapper.flags(), 0);
                }
            }
        }
        assert_eq!(s.lock().counts.repaired_edits, 5);
    }

    #[test]
    fn lost_ctrl_release_expires_after_idle_but_not_during_active_chords() {
        let s = Session::new(Callbacks {
            ctx: std::ptr::null_mut(), on_ui: None, on_keys: None, on_state: None,
        }, Config::default());
        let mut i = s.lock();
        let start = i.last_event;
        i.mapper.key(0x1d, false, true);
        for seconds in [20, 40, 60] {
            assert!(i.resume_input(start + Duration::from_secs(seconds)).is_empty());
            assert_eq!(i.mapper.flags(), crate::keymap::flags::COMMAND);
        }
        let released = i.resume_input(start + Duration::from_secs(90));
        assert!(matches!(released.as_slice(), [Action::Modifier { down: false, flags: 0, .. }]));
        assert!(matches!(i.mapper.key(0x2c, false, true).as_slice(), [Action::Key { down: true, flags: 0, .. }]));
        assert!(i.mapper.key(0x1d, false, false).is_empty());
    }

    #[tokio::test]
    async fn guest_space_expires_missing_modifier_and_arrow_releases() {
        extern "C" fn discard(batch: *mut c_void) {
            drop(unsafe { Box::from_raw(batch.cast::<InputBatch>()) });
        }
        let s = Arc::new(Session::new(Callbacks {
            ctx: std::ptr::null_mut(), on_ui: None, on_keys: Some(discard), on_state: None,
        }, Config::default()));
        s.set_guest_ctrl(true);
        let mut h = InputHandler(s.clone());
        for (code, extended) in [(29,false),(91,true),(75,true)] {
            h.keyboard(KeyboardEvent::Pressed {code, extended});
        }
        assert_eq!(s.lock().counts.space_chords, 1);
        tokio::time::sleep(Duration::from_millis(1600)).await;
        assert_eq!(s.lock().mapper.flags(), 0);
        h.keyboard(KeyboardEvent::Pressed {code:75, extended:true});
        assert_eq!(s.lock().counts.horizontal_down, 2);
        assert_eq!(s.lock().counts.space_chords, 1);
    }

    #[tokio::test]
    async fn silent_client_releases_ctrl_without_another_packet() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static RELEASES: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn track(batch: *mut c_void) {
            let batch = unsafe { Box::from_raw(batch.cast::<InputBatch>()) };
            if let InputBatch::Keys(keys) = *batch {
                if matches!(keys.as_slice(), [Action::Modifier { down: false, flags: 0, .. }]) {
                    RELEASES.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
        let s = Arc::new(Session::new(Callbacks {
            ctx: std::ptr::null_mut(), on_ui: None, on_keys: Some(track), on_state: None,
        }, Config::default()));
        let mut h = InputHandler(s.clone());
        h.keyboard(KeyboardEvent::Pressed { code: 0x1d, extended: false });
        s.lock().last_event = Instant::now() - Duration::from_secs(31);
        tokio::task::yield_now().await;
        assert_eq!(s.lock().mapper.flags(), 0);
        h.keyboard(KeyboardEvent::Released { code: 0x1d, extended: false });
        assert_eq!(RELEASES.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn ctrl_repeat_storm_expires_and_next_chord_works() {
        extern "C" fn discard(batch: *mut c_void) {
            drop(unsafe { Box::from_raw(batch.cast::<InputBatch>()) });
        }
        let s = Arc::new(Session::new(Callbacks {
            ctx: std::ptr::null_mut(), on_ui: None, on_keys: Some(discard), on_state: None,
        }, Config::default()));
        let mut h = InputHandler(s.clone());
        let ctrl = || KeyboardEvent::Pressed { code: 0x1d, extended: false };
        h.keyboard(ctrl());
        let initial = s.lock().last_event;
        for _ in 0..100 { h.keyboard(ctrl()); }
        assert_eq!(s.lock().last_event, initial);
        s.lock().last_event = initial - Duration::from_secs(31);
        h.keyboard(ctrl());
        h.keyboard(ctrl());
        assert_eq!(s.lock().mapper.flags(), 0);
        assert_eq!(s.lock().counts.ctrl_repeats, 102);
        h.keyboard(KeyboardEvent::Released { code: 0x1d, extended: false });
        h.keyboard(ctrl());
        h.keyboard(KeyboardEvent::Pressed { code: 0x2c, extended: false });
        assert_eq!(s.lock().counts.command_chords, 1);
        assert_eq!(s.lock().counts.ctrl_down, 2);
    }

    #[test]
    fn repeated_edit_bursts_survive_focus_and_ctrl_repeats() {
        extern "C" fn discard(batch: *mut c_void) {
            drop(unsafe { Box::from_raw(batch.cast::<InputBatch>()) });
        }
        let s = Arc::new(Session::new(Callbacks {
            ctx: std::ptr::null_mut(), on_ui: None, on_keys: Some(discard), on_state: None,
        }, Config::default()));
        let mut h = InputHandler(s.clone());
        for n in 0..100 {
            h.keyboard(KeyboardEvent::Synchronize(ironrdp_pdu::input::fast_path::SynchronizeFlags::empty()));
            for (code, ch) in [(0x2c, 'z'), (0x1e, 'a'), (0x2e, 'c'), (0x2d, 'x'), (0x2f, 'v')] {
                for _ in 0..3 {
                    h.keyboard(KeyboardEvent::Pressed { code: 0x1d, extended: n % 2 == 0 });
                }
                if n % 3 == 0 {
                    h.keyboard(KeyboardEvent::Pressed { code, extended: false });
                } else {
                    h.keyboard(KeyboardEvent::UnicodePressed(ch as u16));
                }
                h.keyboard(KeyboardEvent::Released { code: 0x1d, extended: n % 2 == 0 });
                if n % 3 == 1 {
                    h.keyboard(KeyboardEvent::UnicodeReleased(ch as u16));
                } else {
                    h.keyboard(KeyboardEvent::Released { code, extended: false });
                }
                assert_eq!(s.lock().mapper.flags(), 0);
            }
        }
        let i = s.lock();
        assert_eq!(i.counts.command_chords, 500);
        assert_eq!(i.counts.ctrl_repeats, 1000);
    }

    #[test]
    fn input_source_and_keyboard_batches_have_one_order() {
        let session = Arc::new(Session::new(Callbacks {
            ctx: std::ptr::null_mut(), on_ui: Some(ui), on_keys: Some(key), on_state: None,
        }, Config::default()));
        let mut handler = InputHandler(session);
        for code in [0x3a, 0x22, 0x3a, 0x25] {
            handler.keyboard(KeyboardEvent::Pressed { code, extended: false });
            handler.keyboard(KeyboardEvent::Released { code, extended: false });
        }
        handler.mouse(MouseEvent::LeftPressed);
        handler.mouse(MouseEvent::LeftReleased);
        for code in [0x1d, 0x2c] {
            handler.keyboard(KeyboardEvent::Pressed { code, extended: false });
        }
        handler.keyboard(KeyboardEvent::Synchronize(ironrdp_pdu::input::fast_path::SynchronizeFlags::empty()));
        handler.keyboard(KeyboardEvent::Pressed { code: 0x2a, extended: false });
        handler.mouse(MouseEvent::LeftPressed);
        handler.keyboard(KeyboardEvent::Synchronize(ironrdp_pdu::input::fast_path::SynchronizeFlags::empty()));
        handler.mouse(MouseEvent::LeftPressed);
        handler.mouse(MouseEvent::LeftReleased);
        assert_eq!(*EVENTS.lock().unwrap(), [UI_TOGGLE_INPUT_SOURCE, 10, 11, UI_TOGGLE_INPUT_SOURCE, 10, 11, 20, 21, 30, 11, 22, 23, 22, 20, 21]);
    }
}
