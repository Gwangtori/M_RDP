//! Mac에 키보드·마우스 입력을 넣는다 (CGEventPost, HID 레벨).
//! HID 레벨로 넣어야 한글 입력기(IME)를 거쳐 한글 조합이 정상적으로 된다.
//! "손쉬운 사용" 권한이 필요하다.

use std::time::{Duration, Instant};

use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField, ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;

use crate::keymap::{flags, vk, Action};

/// 우리가 만든 이벤트 표시 (디버깅용)
const MRDP_EVENT_TAG: i64 = 0x4D52_4450; // "MRDP"

fn source() -> Option<CGEventSource> {
    CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()
}

fn post(ev: &CGEvent) {
    ev.set_integer_value_field(EventField::EVENT_SOURCE_USER_DATA, MRDP_EVENT_TAG);
    ev.post(CGEventTapLocation::HID);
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
                    ev.set_flags(CGEventFlags::from_bits_retain(flags | extra_flags(code)));
                    post(&ev);
                }
            }
            Action::Modifier { code, down, flags } => {
                let Some(src) = source() else { continue };
                if let Ok(ev) = CGEvent::new_keyboard_event(src, code, down) {
                    ev.set_type(CGEventType::FlagsChanged);
                    ev.set_flags(CGEventFlags::from_bits_retain(flags));
                    post(&ev);
                }
            }
            Action::Unicode { ch, down, flags } => {
                let Some(src) = source() else { continue };
                if let Ok(ev) = CGEvent::new_keyboard_event(src, 0, down) {
                    ev.set_flags(CGEventFlags::from_bits_retain(flags));
                    ev.set_string_from_utf16_unchecked(&[ch]);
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
    x: f64,
    y: f64,
    down: [bool; 5],
    last_click: Option<(Button, Instant, f64, f64)>,
    click_count: i64,
    scroll_acc: i32,
}

impl Default for Mouse {
    fn default() -> Self {
        Self { x: 0.0, y: 0.0, down: [false; 5], last_click: None, click_count: 1, scroll_acc: 0 }
    }
}

const DOUBLE_CLICK_TIME: Duration = Duration::from_millis(500);
const DOUBLE_CLICK_DIST: f64 = 5.0;

impl Mouse {
    pub fn move_to(&mut self, x: f64, y: f64) {
        self.x = x;
        self.y = y;
        let dragging = self.down[0] || self.down[1];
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
                ev.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, self.click_count);
            }
            post(&ev);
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
            post(&ev);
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
            post(&ev);
        }
    }

    /// 픽셀 단위 스크롤 (가로·세로, 터치패드 등)
    pub fn scroll_pixels(&mut self, x: i32, y: i32) {
        let Some(src) = source() else { return };
        if let Ok(ev) = CGEvent::new_scroll_event(src, ScrollEventUnit::PIXEL, 2, y, x, 0) {
            post(&ev);
        }
    }

    /// 눌린 버튼을 모두 뗀다 (연결 종료 시)
    pub fn release_all(&mut self) {
        for b in [Button::Left, Button::Right, Button::Middle, Button::Back, Button::Forward] {
            if self.down[b.number() as usize] {
                self.button(b, false);
            }
        }
    }
}
