//! Remote input uses a private event source at the login session boundary.
//! Never inject into the physical HID event stream, including cleanup.
//! "손쉬운 사용" 권한이 필요하다.

use std::time::{Duration, Instant};

use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField, ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;
use foreign_types::ForeignType;

extern "C" {
    fn CGEventSetLocation(event: core_graphics::sys::CGEventRef, point: CGPoint);
}

use crate::keymap::{flags, vk, Action};

/// 우리가 만든 이벤트 표시 (디버깅용)
const MRDP_EVENT_TAG: i64 = 0x4D52_4450; // "MRDP"

fn source() -> Option<CGEventSource> {
    // All Swift-dispatched input runs on the main queue. Reuse a private
    // table so remote modifiers and mouse buttons share state with each
    // other without borrowing the Mac hardware keyboard's state.
    thread_local! {
        static REMOTE: std::cell::OnceCell<CGEventSource> = const { std::cell::OnceCell::new() };
    }
    REMOTE.with(|slot| {
        if let Some(src) = slot.get() { return Some(src.clone()); }
        let src = CGEventSource::new(CGEventSourceStateID::Private).ok()?;
        let _ = slot.set(src.clone());
        Some(src)
    })
}

// Local UTM can observe a Command flag even on a non-modifier HID event.
// Route only app-local editing shortcuts directly to the foreground process.
pub(crate) fn post_guest_edit(pid: i32, code: u16, down: bool, flags: u64) {
    let Some(src) = source() else { return };
    if let Ok(ev) = CGEvent::new_keyboard_event(src, code, down) {
        ev.set_flags(CGEventFlags::from_bits_retain(flags));
        ev.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, MRDP_EVENT_TAG);
        ev.post_to_pid(pid);
    }
}

const REMOTE_TAP: CGEventTapLocation = CGEventTapLocation::Session;

fn post(ev: &CGEvent) {
    ev.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, MRDP_EVENT_TAG);
    ev.post(REMOTE_TAP);
}

// Track only modifier downs actually sent by this process. The mapper also
// sees events that are cancelled in the Swift queue or filtered for UTM.
#[derive(Default)]
struct PostedModifiers(Vec<u16>);

impl PostedModifiers {
    fn update(&mut self, code: u16, down: bool) -> bool {
        match (self.0.iter().position(|&held| held == code), down) {
            (None, true) => self.0.push(code),
            (Some(i), false) => { self.0.remove(i); }
            _ => return false,
        }
        true
    }

    fn flags(&self) -> u64 {
        self.0.iter().fold(0, |mask, &code| mask | crate::keymap::modifier_flag(code))
    }
}

thread_local! {
    static POSTED: std::cell::RefCell<PostedModifiers> = std::cell::RefCell::default();
}

fn modifier(code: u16, down: bool) {
    let Some(src) = source() else { return };
    let Ok(ev) = CGEvent::new_keyboard_event(src, code, down) else { return };
    POSTED.with(|held| {
        let mut held = held.borrow_mut();
        if !held.update(code, down) { return; }
        ev.set_type(CGEventType::FlagsChanged);
        ev.set_flags(CGEventFlags::from_bits_retain(held.flags()));
        post(&ev);
    });
}

/// Called synchronously on the same main thread as injection, even on quit.
/// Never look at local key state to decide which keys to release.
#[no_mangle]
pub extern "C" fn mrdp_release_remote_modifiers() {
    let pending = POSTED.with(|held| held.borrow().0.clone());
    for code in pending.into_iter().rev() { modifier(code, false); }
}

#[test]
fn only_remote_downs_can_release_and_both_sides_are_independent() {
    assert!(matches!(REMOTE_TAP, CGEventTapLocation::Session));
    let mut held = PostedModifiers::default();
    for code in [vk::COMMAND, vk::SHIFT, vk::CONTROL, vk::OPTION] {
        assert!(!held.update(code, false));
    }
    for _ in 0..500 {
        for code in [vk::COMMAND, vk::RIGHT_COMMAND, vk::SHIFT] {
            assert!(held.update(code, true));
            assert!(!held.update(code, true));
        }
        assert!(held.update(vk::COMMAND, false));
        assert_eq!(held.flags(), flags::COMMAND | flags::SHIFT);
        assert!(held.update(vk::RIGHT_COMMAND, false));
        assert_eq!(held.flags(), flags::SHIFT);
        assert!(held.update(vk::SHIFT, false));
        assert_eq!(held.flags(), 0);
    }
}

// Quartz can keep the last arrow-up flags in combinedSessionState.
// A virtual Space chord has no later Control-up to clear that bit.
// Preserve Control only if this injector actually posted its modifier down.
fn key_flags(code: u16, down: bool, mask: u64) -> u64 {
    let mask = if !down && matches!(code, vk::LEFT | vk::RIGHT) && mask == flags::CONTROL {
        POSTED.with(|held| held.borrow().flags() & flags::CONTROL)
    } else {
        mask
    };
    mask | extra_flags(code)
}

#[test]
fn virtual_space_releases_control_without_touching_real_modifier_owners() {
    for code in [vk::LEFT, vk::RIGHT] {
        assert_eq!(key_flags(code, true, flags::CONTROL), flags::CONTROL | extra_flags(code));
        assert_eq!(key_flags(code, false, flags::CONTROL), extra_flags(code));
        POSTED.with(|held| held.borrow_mut().update(vk::RIGHT_CONTROL, true));
        assert_eq!(key_flags(code, false, flags::CONTROL), flags::CONTROL | extra_flags(code));
        POSTED.with(|held| held.borrow_mut().update(vk::RIGHT_CONTROL, false));
        assert_eq!(key_flags(code, false, flags::OPTION), flags::OPTION | extra_flags(code));
    }
}

/// 실제 Mac 키보드가 붙이는 보조 플래그 (화살표는 숫자패드+fn, 기능키 등은 fn)
fn extra_flags(code: u16) -> u64 {
    match code {
        vk::LEFT | vk::RIGHT | vk::UP | vk::DOWN => flags::NUMPAD | flags::FN,
        vk::HOME | vk::END | vk::PAGE_UP | vk::PAGE_DOWN | vk::FORWARD_DELETE | vk::HELP => flags::FN,
        // F1~F12
        0x7A | 0x78 | 0x63 | 0x76 | 0x60 | 0x61 | 0x62 | 0x64 | 0x65 | 0x6D | 0x67 | 0x6F => flags::FN,
        // 키패드
        0x41 | 0x43 | 0x45 | 0x47 | 0x4B | 0x4C | 0x4E | 0x51..=0x5C => flags::NUMPAD,
        _ => 0,
    }
}

/// 키 변환 엔진이 만든 동작을 실행한다. 입력 소스 전환과 Caps Lock은 `ui` 콜백으로 넘긴다.
pub fn perform(actions: Vec<Action>, ui: &dyn Fn(UiRequest)) {
    for a in actions {
        match a {
            Action::Key { code, down, flags } => {
                let Some(src) = source() else { continue };
                if let Ok(ev) = CGEvent::new_keyboard_event(src, code, down) {
                    ev.set_flags(CGEventFlags::from_bits_retain(key_flags(code, down, flags)));
                    post(&ev);
                }
            }
            Action::Modifier { code, down, .. } => modifier(code, down),
            Action::Unicode { ch, down, flags } => {
                let Some(src) = source() else { continue };
                if let Ok(ev) = CGEvent::new_keyboard_event(src, 0, down) {
                    ev.set_flags(CGEventFlags::from_bits_retain(flags));
                    ev.set_string_from_utf16_unchecked(ch.encode_utf16(&mut [0; 2]));
                    post(&ev);
                }
            }
            Action::ToggleInputSource => ui(UiRequest::ToggleInputSource),
            Action::ToggleCapsLock => ui(UiRequest::ToggleCapsLock),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiRequest {
    ToggleInputSource,
    ToggleCapsLock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl Button {
    fn number(self) -> i64 {
        match self {
            Button::Left => 0,
            Button::Right => 1,
            Button::Middle => 2,
            Button::Back => 3,
            Button::Forward => 4,
        }
    }
}

/// 마우스 상태: 위치, 눌린 버튼, 더블클릭 판정
pub struct Mouse {
    positioned: bool,
    x: f64,
    y: f64,
    down: [bool; 5],
    last_click: Option<(Button, Instant, f64, f64)>,
    click_count: i64,
    scroll_acc: i32,
    modifiers: u64,
}

impl Default for Mouse {
    fn default() -> Self {
        Self { positioned: false, x: 0.0, y: 0.0, down: [false; 5], last_click: None, click_count: 1, scroll_acc: 0, modifiers: 0 }
    }
}

const DOUBLE_CLICK_TIME: Duration = Duration::from_millis(500);
const DOUBLE_CLICK_DIST: f64 = 5.0;

impl Mouse {
    pub fn set_modifiers(&mut self, flags: u64) {
        self.modifiers = flags;
    }

    fn post_pointer(&self, ev: &CGEvent) {
        let mask = flags::COMMAND | flags::CONTROL | flags::SHIFT | flags::OPTION;
        let flags = (ev.get_flags().bits() & !mask) | (self.modifiers & mask);
        ev.set_flags(CGEventFlags::from_bits_retain(flags));
        post(ev);
    }

    fn track_position(&mut self, x: f64, y: f64) {
        self.positioned = true;
        if let Some((button, _, start_x, start_y)) = self.last_click {
            if self.down[button.number() as usize]
                && ((x - start_x).abs() > DOUBLE_CLICK_DIST || (y - start_y).abs() > DOUBLE_CLICK_DIST)
            {
                // Returning to the drag origin must not turn the next click into a double-click.
                self.last_click = None;
            }
        }
        self.x = x;
        self.y = y;
    }

    pub fn move_to(&mut self, x: f64, y: f64) {
        self.track_position(x, y);
        let dragging = self.down.iter().any(|down| *down);
        let (ty, btn) = if self.down[0] {
            (CGEventType::LeftMouseDragged, CGMouseButton::Left)
        } else if self.down[1] {
            (CGEventType::RightMouseDragged, CGMouseButton::Right)
        } else if self.down[2] || self.down[3] || self.down[4] {
            (CGEventType::OtherMouseDragged, CGMouseButton::Center)
        } else {
            (CGEventType::MouseMoved, CGMouseButton::Left)
        };
        let Some(src) = source() else { return };
        if let Ok(ev) = CGEvent::new_mouse_event(src, ty, CGPoint::new(x, y), btn) {
            if dragging {
                if let Some(button) = self.down.iter().position(|down| *down) {
                    ev.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, button as i64);
                }
                ev.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, self.click_count);
            }
            self.post_pointer(&ev);
        }
    }

    pub fn current_position(&self) -> (f64, f64) {
        (self.x, self.y)
    }

    pub fn button(&mut self, button: Button, pressed: bool) {
        let idx = button.number() as usize;
        if self.down[idx] == pressed {
            return; // 중복 이벤트
        }
        self.down[idx] = pressed;

        if pressed {
            let now = Instant::now();
            self.click_count = match self.last_click {
                Some((b, t, x, y))
                    if b == button
                        && now.duration_since(t) <= DOUBLE_CLICK_TIME
                        && (x - self.x).abs() <= DOUBLE_CLICK_DIST
                        && (y - self.y).abs() <= DOUBLE_CLICK_DIST =>
                {
                    self.click_count + 1
                }
                _ => 1,
            };
            self.last_click = Some((button, now, self.x, self.y));
        }

        let (ty, cg) = match (button, pressed) {
            (Button::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
            (Button::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
            (Button::Right, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
            (Button::Right, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
            (_, true) => (CGEventType::OtherMouseDown, CGMouseButton::Center),
            (_, false) => (CGEventType::OtherMouseUp, CGMouseButton::Center),
        };
        let Some(src) = source() else { return };
        if let Ok(ev) = CGEvent::new_mouse_event(src, ty, CGPoint::new(self.x, self.y), cg) {
            ev.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, self.click_count);
            ev.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, button.number());
            self.post_pointer(&ev);
        }
    }

    // Unlike button events, Quartz creates a scroll event at the host
    // cursor. It can differ from the queued remote position.
    fn locate_scroll(&self, ev: &CGEvent) {
        if self.positioned {
            // SAFETY: ev remains alive during this synchronous Quartz call.
            unsafe { CGEventSetLocation(ev.as_ptr(), CGPoint::new(self.x, self.y)) }
        }
    }

    /// RDP 휠 값 (한 칸 = 120, 위로 굴리면 양수) → Mac 줄 단위 스크롤 (한 칸 = 3줄)
    pub fn wheel(&mut self, value: i32) {
        self.scroll_acc += value;
        let lines = self.scroll_acc / 40;
        if lines == 0 {
            return;
        }
        self.scroll_acc -= lines * 40;
        let Some(src) = source() else { return };
        if let Ok(ev) = CGEvent::new_scroll_event(src, ScrollEventUnit::LINE, 1, lines, 0, 0) {
            self.locate_scroll(&ev);
            self.post_pointer(&ev);
        }
    }

    /// 픽셀 단위 스크롤 (가로·세로, 터치패드 등)
    pub fn scroll_pixels(&mut self, x: i32, y: i32) {
        let Some(src) = source() else { return };
        if let Ok(ev) = CGEvent::new_scroll_event(src, ScrollEventUnit::PIXEL, 2, y, x, 0) {
            self.locate_scroll(&ev);
            self.post_pointer(&ev);
        }
    }

    /// 포커스 재동기화 또는 연결 종료 시 입력 상태를 초기화한다.
    pub fn release_all(&mut self) {
        self.modifiers = 0;
        for b in [Button::Left, Button::Right, Button::Middle, Button::Back, Button::Forward] {
            if self.down[b.number() as usize] {
                self.button(b, false);
            }
        }
        self.scroll_acc = 0;
        self.positioned = false;
        self.click_count = 1;
        self.last_click = None;
    }
}

#[test]
fn scroll_targets_remote_position_until_resync() {
    let mut mouse = Mouse::default();
    for unit in [ScrollEventUnit::PIXEL, ScrollEventUnit::LINE] {
        let ev = CGEvent::new_scroll_event(source().unwrap(), unit, 1, 1, 0, 0).unwrap();
        let initial = ev.location();
        mouse.locate_scroll(&ev);
        assert_eq!((ev.location().x, ev.location().y), (initial.x, initial.y));
        mouse.track_position(135.0, 201.0);
        mouse.locate_scroll(&ev);
        assert_eq!((ev.location().x, ev.location().y), (135.0, 201.0));
        mouse.release_all();
    }
}

#[test]
fn drag_breaks_click_chain_but_small_jitter_does_not() {
    let mut mouse = Mouse::default();
    mouse.last_click = Some((Button::Left, Instant::now(), 10.0, 10.0));
    mouse.down[0] = true;
    mouse.track_position(11.0, 12.0);
    assert!(mouse.last_click.is_some());
    mouse.track_position(10.0, 60.0);
    mouse.track_position(10.0, 10.0);
    assert!(mouse.last_click.is_none());
}

#[test]
fn remote_events_use_their_own_state_table() {
    let key = CGEvent::new_keyboard_event(source().unwrap(), vk::COMMAND, true).unwrap();
    let motion = CGEvent::new_mouse_event(source().unwrap(), CGEventType::MouseMoved,
        CGPoint::new(1.0, 1.0), CGMouseButton::Left).unwrap();
    // Private (-1) requests a fresh ID. Quartz assigns the actual ID.
    let field = EventField::EVENT_SOURCE_STATE_ID;
    let remote = key.get_integer_value_field(field);
    assert_ne!(remote, CGEventSourceStateID::HIDSystemState as i64);
    assert_ne!(remote, CGEventSourceStateID::CombinedSessionState as i64);
    assert_eq!(remote, motion.get_integer_value_field(field));
    let other = CGEvent::new_keyboard_event(
        CGEventSource::new(CGEventSourceStateID::Private).unwrap(), vk::COMMAND, true
    ).unwrap();
    assert_ne!(remote, other.get_integer_value_field(field));
}

/// 원격의 가로 스크롤이 가로축으로만, 받은 양 그대로 들어가는지 (Quartz는 왼쪽이 양수)
#[test]
fn sideways_scroll_uses_only_the_horizontal_axis() {
    // kCGScrollWheelEventPointDeltaAxis1, 2
    for x in [-120, -7, 9, 120] {
        let ev = CGEvent::new_scroll_event(source().unwrap(), ScrollEventUnit::PIXEL, 2, 0, x, 0).unwrap();
        assert_eq!((ev.get_integer_value_field(96), ev.get_integer_value_field(97)), (0, i64::from(x)));
    }
}
