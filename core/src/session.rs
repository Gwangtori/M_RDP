//! 연결 하나의 입력 상태(키 변환 엔진, 마우스)와 Swift 쪽으로 가는 콜백.

use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use ironrdp_server::{KeyboardEvent, MouseEvent, RdpServerInputHandler};
use tracing::{debug, info};

use crate::inject::{self, Button, Mouse, UiRequest};
use crate::keymap::{Config, KeyMapper};

/// Swift 쪽 콜백 요청 코드
pub const UI_TOGGLE_INPUT_SOURCE: i32 = 1;
pub const UI_TOGGLE_CAPS_LOCK: i32 = 2;
pub const UI_CAPS_LOCK_OFF: i32 = 3;

/// 연결 상태 코드
pub const STATE_LISTENING: i32 = 0;
pub const STATE_CONNECTED: i32 = 1;
pub const STATE_ERROR: i32 = 2;

pub type UiCallback = extern "C" fn(ctx: *mut c_void, request: i32);
pub type StateCallback = extern "C" fn(ctx: *mut c_void, state: i32);

#[derive(Clone, Copy)]
pub struct Callbacks {
    pub ctx: *mut c_void,
    pub on_ui: Option<UiCallback>,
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

struct Input {
    mapper: KeyMapper,
    mouse: Mouse,
    /// 클라이언트 좌표 → Mac 포인트 (여백·배율)
    map: crate::display::PointerMap,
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
            input: Mutex::new(Input { mapper: KeyMapper::new(config), mouse: Mouse::default(), map: Default::default() }),
            terminal_apps: Mutex::new(DEFAULT_TERMINAL_APPS.iter().map(|s| (*s).to_owned()).collect()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Input> {
        self.input.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn state(&self, state: i32) {
        self.cb.state(state);
    }

    pub fn on_connected(&self) {
        info!("client connected");
        // Mac Caps Lock은 항상 꺼진 상태에서 시작한다 (PLAN.md 4.3).
        self.cb.ui(UI_CAPS_LOCK_OFF);
        self.cb.state(STATE_CONNECTED);
    }

    pub fn on_disconnected(&self) {
        info!("client disconnected");
        self.release_all();
        self.cb.state(STATE_LISTENING);
    }

    pub fn release_all(&self) {
        let mut i = self.lock();
        let actions = i.mapper.release_all();
        inject::perform(actions, &|r| self.ui(r));
        i.mouse.release_all();
    }

    pub fn set_pointer_map(&self, map: crate::display::PointerMap) {
        self.lock().map = map;
    }

    pub fn set_frontmost_app(&self, bundle_id: &str) {
        let is_terminal = self.terminal_apps.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|a| a == bundle_id);
        let mut i = self.lock();
        if i.mapper.terminal_mode() != is_terminal {
            debug!(bundle_id, is_terminal, "terminal mode changed");
        }
        i.mapper.set_terminal_mode(is_terminal);
    }

    pub fn set_terminal_apps(&self, apps: Vec<String>) {
        *self.terminal_apps.lock().unwrap_or_else(|e| e.into_inner()) = apps;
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
            KeyboardEvent::Synchronize(flags) => info!(?flags, "synchronize"),
            _ => {}
        }
        let actions = {
            let mut i = s.lock();
            match event {
                KeyboardEvent::Pressed { code, extended } => i.mapper.key(code, extended, true),
                KeyboardEvent::Released { code, extended } => i.mapper.key(code, extended, false),
                KeyboardEvent::UnicodePressed(ch) => i.mapper.unicode(ch, true),
                KeyboardEvent::UnicodeReleased(ch) => i.mapper.unicode(ch, false),
                // 포커스가 돌아올 때 오는 동기화: 그 사이 뗀 키가 눌린 채 남지 않도록 모두 뗀다.
                // 토글 키(Caps Lock) 상태는 무시한다 — Mac Caps Lock은 서버가 관리한다.
                KeyboardEvent::Synchronize(_) => i.mapper.release_all(),
            }
        };
        inject::perform(actions, &|r| s.ui(r));
    }

    fn mouse(&mut self, event: MouseEvent) {
        let mut i = self.0.lock();
        let map = i.map;
        let m = &mut i.mouse;
        match event {
            MouseEvent::Move { x, y } => {
                // 가로 휠 이벤트가 (0,0) 이동으로 해석되는 경우를 막는다: 멀리서 (0,0)으로 한 번에 튀는 이동은 무시.
                let (cx, cy) = m.current_position();
                if x == 0 && y == 0 && (cx > 64.0 || cy > 64.0) {
                    return;
                }
                let (px, py) = map.point(f64::from(x), f64::from(y));
                m.move_to(px, py);
            }
            MouseEvent::RelMove { x, y } => {
                let (cx, cy) = m.current_position();
                m.move_to(
                    (cx + f64::from(x) * map.sx).clamp(0.0, map.max_x),
                    (cy + f64::from(y) * map.sy).clamp(0.0, map.max_y),
                );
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
