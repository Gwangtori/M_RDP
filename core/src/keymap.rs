//! 키 변환 엔진 (PLAN.md 4장, 5장).
//!
//! Windows mstsc가 보내는 PC 스캔코드(Set 1)를 Mac 가상 키코드와 수정자 플래그로 바꾼다.
//! - 기본 모드:   Ctrl = ⌘, Win = ⌃, Alt = ⌥ + Windows 손버릇 보정 규칙
//! - 터미널 모드: Ctrl = ⌃, Win = ⌘ + Ctrl+Shift+C/V 등
//! - Caps Lock / 한/영 키 = 입력 소스 전환, Shift+Caps Lock = 진짜 Caps Lock
//!
//! 이 모듈은 OS API를 부르지 않는 순수 로직이라 단위 테스트로 검증한다.

use std::collections::HashMap;

/// CGEventFlags 비트 (CoreGraphics와 같은 값)
pub mod flags {
    pub const SHIFT: u64 = 0x0002_0000;
    pub const CONTROL: u64 = 0x0004_0000;
    pub const OPTION: u64 = 0x0008_0000;
    pub const COMMAND: u64 = 0x0010_0000;
    pub const NUMPAD: u64 = 0x0020_0000;
    pub const FN: u64 = 0x0080_0000;
}

/// Mac 가상 키코드 (Carbon kVK_*)
pub mod vk {
    pub const RETURN: u16 = 0x24;
    pub const TAB: u16 = 0x30;
    pub const DELETE: u16 = 0x33; // Backspace
    pub const ESCAPE: u16 = 0x35;
    pub const COMMAND: u16 = 0x37;
    pub const SHIFT: u16 = 0x38;
    pub const CAPS_LOCK: u16 = 0x39;
    pub const OPTION: u16 = 0x3A;
    pub const CONTROL: u16 = 0x3B;
    pub const RIGHT_SHIFT: u16 = 0x3C;
    pub const RIGHT_OPTION: u16 = 0x3D;
    pub const RIGHT_CONTROL: u16 = 0x3E;
    pub const RIGHT_COMMAND: u16 = 0x36;
    pub const FORWARD_DELETE: u16 = 0x75;
    pub const HOME: u16 = 0x73;
    pub const END: u16 = 0x77;
    pub const PAGE_UP: u16 = 0x74;
    pub const PAGE_DOWN: u16 = 0x79;
    pub const LEFT: u16 = 0x7B;
    pub const RIGHT: u16 = 0x7C;
    pub const DOWN: u16 = 0x7D;
    pub const UP: u16 = 0x7E;
    pub const HELP: u16 = 0x72;
    pub const ANSI_3: u16 = 0x14;
    pub const ANSI_4: u16 = 0x15;
    pub const ANSI_Z: u16 = 0x06;
    pub const ANSI_C: u16 = 0x08;
    pub const ANSI_X: u16 = 0x07;
    pub const ANSI_V: u16 = 0x09;
    pub const ANSI_T: u16 = 0x11;
    pub const ANSI_W: u16 = 0x0D;
    pub const ANSI_N: u16 = 0x2D;
    pub const ANSI_Q: u16 = 0x0C;
}

/// 스캔코드 (Set 1). `(code, extended)`로 키를 구분한다.
pub mod sc {
    pub const ESC: u8 = 0x01;
    pub const BACKSPACE: u8 = 0x0E;
    pub const TAB: u8 = 0x0F;
    pub const Y: u8 = 0x15;
    pub const C: u8 = 0x2E;
    pub const V: u8 = 0x2F;
    pub const T: u8 = 0x14;
    pub const W: u8 = 0x11;
    pub const N: u8 = 0x31;
    pub const CTRL: u8 = 0x1D; // E0 = 오른쪽
    pub const LSHIFT: u8 = 0x2A;
    pub const RSHIFT: u8 = 0x36;
    pub const ALT: u8 = 0x38; // E0 = 오른쪽
    pub const CAPS: u8 = 0x3A;
    pub const F4: u8 = 0x3E;
    pub const SYSRQ: u8 = 0x54; // Alt+PrintScreen
    pub const HANJA: u8 = 0x71;
    pub const HANGUL: u8 = 0x72;
    pub const HANJA_ALT: u8 = 0xF1;
    pub const HANGUL_ALT: u8 = 0xF2;
    // E0 확장 키
    pub const PRTSC: u8 = 0x37;
    pub const HOME: u8 = 0x47;
    pub const LEFT: u8 = 0x4B;
    pub const RIGHT: u8 = 0x4D;
    pub const END: u8 = 0x4F;
    pub const DELETE: u8 = 0x53;
    pub const LWIN: u8 = 0x5B;
    pub const RWIN: u8 = 0x5C;
}

/// 엔진이 만들어 내는 동작. 실제 주입은 `inject` 모듈이 한다.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// 일반 키. `flags`는 이벤트에 그대로 넣을 수정자 플래그.
    Key { code: u16, down: bool, flags: u64 },
    /// 수정자 키 (⌘⌃⌥⇧). flagsChanged 이벤트로 보낸다. `flags`는 변경 후 상태.
    Modifier { code: u16, down: bool, flags: u64 },
    /// 유니코드 문자 입력 (mstsc의 Unicode 이벤트)
    Unicode { ch: char, down: bool, flags: u64 },
    /// 한/영 입력 소스 전환
    ToggleInputSource,
    /// Mac Caps Lock(대문자 고정) 토글
    ToggleCapsLock,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// 오른쪽 Alt를 한/영 키로 쓴다 (한국 노트북 대응). false면 오른쪽 ⌥.
    pub right_alt_is_hangul: bool,
    /// Alt+F4 → ⌘Q
    pub alt_f4_quits: bool,
    /// Windows 손버릇 보정 규칙 (단어 이동, Home/End, Ctrl+Tab, Ctrl+Y 등)
    pub windows_habits: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { right_alt_is_hangul: true, alt_f4_quits: false, windows_habits: true }
    }
}

type PhysKey = (u8, bool);

/// 누른 키 하나가 Mac 쪽에 무엇으로 나갔는지 기록한다. 뗄 때 같은 키를 떼기 위해서다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Emitted {
    Key { code: u16, flags_override: Option<u64>, guest_release: Option<u64> },
    Modifier { code: u16 },
    /// Mac 쪽에 아무것도 보내지 않은 키 (Caps Lock, 한/영 등)
    Nothing,
}

/// 이 안에 이어 누른 화살표는 Win을 아직 누르고 있는 것으로 본다.
const SPACE_CHAIN: std::time::Duration = std::time::Duration::from_millis(2000);

#[derive(Debug, Default, Clone, Copy)]
struct WinMods {
    lctrl: bool,
    rctrl: bool,
    lalt: bool,
    ralt: bool,
    lshift: bool,
    rshift: bool,
    lwin: bool,
    rwin: bool,
}

impl WinMods {
    fn ctrl(&self) -> bool { self.lctrl || self.rctrl }
    fn alt(&self) -> bool { self.lalt || self.ralt }
    fn shift(&self) -> bool { self.lshift || self.rshift }
}

pub struct KeyMapper {
    pub config: Config,
    terminal_mode: bool,
    win: WinMods,
    // Key-down and key-up units can be interleaved by the RDP client.
    high_surrogate: [Option<u16>; 2],
    unicode_shortcuts: [bool; 64],
    /// 현재 Mac 쪽에 눌려 있는 수정자 키코드
    mac_mods: Vec<u16>,
    // In a guest on the same Mac a standalone Cmd can feed back as Win.
    // Preserve the flags on keys, Unicode and clicks, including their releases.
    pub(crate) guest_ctrl: bool,
    virtual_mods: Vec<u16>,
    guest_caps: Option<std::time::Instant>,
    pressed: HashMap<PhysKey, Emitted>,
    /// Alt+Tab으로 ⌘를 대신 누르고 있는 중
    alt_tab_active: bool,
    last_space: Option<(u8, std::time::Instant)>,
    /// Win+←/→로 화면을 전환한 마지막 시각. mstsc는 Win을 계속 누르고 있어도 첫 화살표 뒤에 Win을 뗐다고
    /// 보내므로, 바로 이어진 화살표도 화면 전환으로 본다. 다른 키나 마우스 버튼을 누르면 끝난다.
    space_chain: Option<std::time::Instant>,
    /// Win+←/→로 마지막에 전환한 시각 (기록용)
    last_win_space: Option<std::time::Instant>,
    /// 한국어 키보드의 한/영·한자 전용 키를 마지막으로 누른 시각.
    /// 이 키들은 뗌 신호 없이 누름만 오는 경우가 있어서, "눌린 상태"로 추적하면 두 번째부터 무시된다.
    last_ime_key: Option<(u8, std::time::Instant)>,
}

pub(crate) fn modifier_flag(code: u16) -> u64 {
    match code {
        vk::COMMAND | vk::RIGHT_COMMAND => flags::COMMAND,
        vk::CONTROL | vk::RIGHT_CONTROL => flags::CONTROL,
        vk::OPTION | vk::RIGHT_OPTION => flags::OPTION,
        vk::SHIFT | vk::RIGHT_SHIFT => flags::SHIFT,
        _ => 0,
    }
}

impl KeyMapper {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            terminal_mode: false,
            win: WinMods::default(),
            high_surrogate: [None; 2],
            unicode_shortcuts: [false; 64],
            mac_mods: Vec::new(),
            guest_ctrl: false,
            virtual_mods: Vec::new(),
            guest_caps: None,
            pressed: HashMap::new(),
            alt_tab_active: false,
            last_space: None,
            space_chain: None,
            last_win_space: None,
            last_ime_key: None,
        }
    }

    /// 맨 앞 앱이 터미널인지 알려 준다. 이미 눌린 키에는 영향이 없다 (뗄 때 누른 그대로 뗀다).
    pub fn set_terminal_mode(&mut self, on: bool) {
        self.terminal_mode = on;
    }

    pub fn terminal_mode(&self) -> bool {
        self.terminal_mode
    }

    /// 방금(5초 안) Win+←/→로 전환했는지
    pub fn recently_switched(&self) -> bool {
        self.last_win_space.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(5))
    }

    pub fn end_space_chain(&mut self) { self.space_chain = None; }

    pub fn win_held(&self) -> bool { self.win.lwin || self.win.rwin }

    /// 현재 Mac 수정자 플래그
    pub fn flags(&self) -> u64 {
        self.mac_mods.iter().fold(0, |mask, &code| mask | modifier_flag(code))
    }

    // A Space switch can take focus away from the local VM before Win or
    // Ctrl comes up. Never time out an unrelated key, IME or Alt-Tab chord.
    pub(crate) fn guest_space_only(&self) -> bool {
        self.guest_ctrl && self.last_space.is_some() && !self.pressed.is_empty()
            && !self.alt_tab_active && self.pressed.iter().all(|(phys, key)| {
                matches!(phys, (sc::LWIN | sc::RWIN, true) | (sc::CTRL, _))
                    || matches!(key, Emitted::Key { code: vk::LEFT | vk::RIGHT,
                        flags_override: Some(flags::CONTROL), .. })
            })
    }

    /// 스캔코드 키 이벤트 처리
    pub fn key(&mut self, code: u8, extended: bool, down: bool) -> Vec<Action> {
        if (code, extended) != (sc::CAPS, false) { self.guest_caps = None; }
        self.high_surrogate = [None; 2];
        if !down && !extended {
            if let Some(held) = self.unicode_shortcuts.get_mut(usize::from(code)) { *held = false; }
        }
        if down { self.key_down(code, extended) } else { self.key_up(code, extended) }
    }

    /// 유니코드 입력 (화상 키보드 등)
    pub fn unicode(&mut self, ch: u16, down: bool) -> Vec<Action> {
        self.guest_caps = None;
        let pending = &mut self.high_surrogate[down as usize];
        let high = pending.take();
        let scalar = match ch {
            0xd800..=0xdbff => {
                *pending = Some(ch);
                return Vec::new();
            }
            0xdc00..=0xdfff => {
                let Some(high) = high else { return Vec::new() };
                0x10000 + ((u32::from(high) - 0xd800) << 10) + u32::from(ch) - 0xdc00
            }
            _ => u32::from(ch),
        };
        let Some(ch) = char::from_u32(scalar) else { return Vec::new() };
        // Some clients mix modifier scan codes with Unicode letters. Quartz
        // needs the actual virtual key for shortcuts. Leave AltGr text alone.
        // US Set 1 scan codes for unambiguous alphanumerics. Do not
        // reinterpret punctuation, composed text or layout-specific symbols.
        let scan = match ch.to_ascii_lowercase() {
            'a'..='z' => Some([
                0x1e_u8, 0x30, 0x2e, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17,
                0x24, 0x25, 0x26, 0x32, 0x31, 0x18, 0x19, 0x10, 0x13,
                0x1f, 0x14, 0x16, 0x2f, 0x11, 0x2d, 0x15, 0x2c,
            ][usize::from(ch.to_ascii_lowercase() as u8 - b'a')]),
            '1'..='9' => Some(ch as u8 - b'1' + 2),
            '0' => Some(0x0b),
            _ => None,
        };
        if let Some(scan) = scan {
            let index = usize::from(scan);
            if self.unicode_shortcuts[index] || (down && self.win.ctrl() && !self.win.alt()
                && !self.pressed.contains_key(&(scan, false))) {
                self.unicode_shortcuts[index] = down;
                return self.key(scan, false, down);
            }
        }
        vec![Action::Unicode { ch, down, flags: self.flags() }]
    }

    /// 눌린 키를 모두 뗀다. 연결 종료, 포커스 복귀(Synchronize) 때 호출한다.
    pub fn release_all(&mut self) -> Vec<Action> {
        let mut out = Vec::new();
        let keys: Vec<(PhysKey, Emitted)> = self.pressed.drain().collect();
        // 일반 키를 먼저 떼고 수정자를 나중에 뗀다.
        for (_, e) in keys.iter() {
            if let Emitted::Key { code, flags_override, guest_release } = *e {
                out.push(Action::Key { code, down: false, flags: guest_release.or(flags_override).unwrap_or(self.flags()) });
            }
        }
        while let Some(code) = self.mac_mods.pop() {
            if self.take_virtual(code) { continue; }
            out.push(Action::Modifier { code, down: false, flags: self.flags() });
        }
        self.last_ime_key = None;
        self.guest_caps = None;
        self.last_space = None;
        self.space_chain = None;
        self.high_surrogate = [None; 2];
        self.unicode_shortcuts.fill(false);
        self.win = WinMods::default();
        self.alt_tab_active = false;
        out
    }

    // ---------------------------------------------------------------

    fn set_win_mod(&mut self, code: u8, ext: bool, down: bool) -> bool {
        let w = &mut self.win;
        match (code, ext) {
            (sc::CTRL, false) => w.lctrl = down,
            (sc::CTRL, true) => w.rctrl = down,
            (sc::ALT, false) => w.lalt = down,
            (sc::ALT, true) => w.ralt = down,
            (sc::LSHIFT, false) => w.lshift = down,
            (sc::RSHIFT, false) => w.rshift = down,
            (sc::LWIN, true) => w.lwin = down,
            (sc::RWIN, true) => w.rwin = down,
            _ => return false,
        }
        true
    }

    /// Windows 수정자 키 → Mac 수정자 키코드 (모드에 따라 다름)
    fn modifier_target(&self, code: u8, ext: bool) -> Option<u16> {
        let term = self.terminal_mode;
        Some(match (code, ext) {
            (sc::CTRL, false) => if term { vk::CONTROL } else { vk::COMMAND },
            (sc::CTRL, true) => if term { vk::RIGHT_CONTROL } else { vk::RIGHT_COMMAND },
            (sc::LWIN, true) => if term { vk::COMMAND } else { vk::CONTROL },
            (sc::RWIN, true) => if term { vk::RIGHT_COMMAND } else { vk::RIGHT_CONTROL },
            (sc::ALT, false) => vk::OPTION,
            (sc::ALT, true) => vk::RIGHT_OPTION,
            (sc::LSHIFT, false) => vk::SHIFT,
            (sc::RSHIFT, false) => vk::RIGHT_SHIFT,
            _ => return None,
        })
    }

    fn press_mac_mod(&mut self, code: u16, out: &mut Vec<Action>) {
        if !self.mac_mods.contains(&code) {
            self.mac_mods.push(code);
            out.push(Action::Modifier { code, down: true, flags: self.flags() });
        }
    }

    fn take_virtual(&mut self, code: u16) -> bool {
        if let Some(i) = self.virtual_mods.iter().position(|&c| c == code) {
            self.virtual_mods.swap_remove(i);
            return true;
        }
        false
    }

    fn release_mac_mod(&mut self, code: u16, out: &mut Vec<Action>) {
        if let Some(i) = self.mac_mods.iter().position(|&c| c == code) {
            self.mac_mods.remove(i);
            if self.take_virtual(code) { return; }
            out.push(Action::Modifier { code, down: false, flags: self.flags() });
        }
    }

    // Physical keys and Alt+Tab can hold the same Command key.
    // Release it only after the last owner lets go, in either order.
    fn release_if_unused(&mut self, code: u16, out: &mut Vec<Action>) {
        if self.alt_tab_active && code == vk::COMMAND {
            return;
        }
        if !self.pressed.values().any(|e| matches!(e, Emitted::Modifier { code: c } if *c == code)) {
            self.release_mac_mod(code, out);
        }
    }

    fn key_down(&mut self, code: u8, ext: bool) -> Vec<Action> {
        let mut out = Vec::new();
        let phys = (code, ext);

        // --- 한/영, 한자, Caps Lock ---------------------------------------
        // 한국어 키보드 전용 키 (0x72/0xF2 한/영, 0x71/0xF1 한자): 뗌 신호가 오지 않을 수 있으므로
        // 눌린 상태를 기억하지 않고 누를 때마다 처리한다. 한 번의 누름이 두 가지 코드로 연달아 온 경우만 합친다.
        if matches!(code, sc::HANGUL | sc::HANGUL_ALT | sc::HANJA | sc::HANJA_ALT) {
            let now = std::time::Instant::now();
            let is_hangul_key = matches!(code, sc::HANGUL | sc::HANGUL_ALT);
            let dup = matches!(self.last_ime_key, Some((c, t))
                if c != code && (matches!(c, sc::HANGUL | sc::HANGUL_ALT) == is_hangul_key)
                    && now.duration_since(t) < std::time::Duration::from_millis(20));
            if dup { self.last_ime_key = None; return out; }
            self.last_ime_key = Some((code, now));
            if is_hangul_key {
                out.push(Action::ToggleInputSource);
            } else {
                // 한자 변환: ⌥Return 을 바로 누르고 뗀다
                out.push(Action::Key { code: vk::RETURN, down: true, flags: flags::OPTION });
                out.push(Action::Key { code: vk::RETURN, down: false, flags: flags::OPTION });
            }
            return out;
        }
        let is_hangul = self.config.right_alt_is_hangul && phys == (sc::ALT, true);
        if is_hangul {
            if !self.pressed.contains_key(&phys) {
                out.push(Action::ToggleInputSource);
            }
            self.pressed.insert(phys, Emitted::Nothing);
            return out;
        }
        if phys == (sc::CAPS, false) {
            if !self.pressed.contains_key(&phys) {
                // UTM can send two complete make/break pairs 0–24 ms apart.
                // Only pair adjacent plain Caps events, never dedicated IME keys.
                if self.guest_ctrl && !self.win.shift() {
                    let now = std::time::Instant::now();
                    let paired = self.guest_caps.take().is_some_and(|t|
                        now.duration_since(t) < std::time::Duration::from_millis(35));
                    if paired {
                        self.pressed.insert(phys, Emitted::Nothing);
                        return out;
                    }
                    self.guest_caps = Some(now);
                }
                out.push(if self.win.shift() { Action::ToggleCapsLock } else { Action::ToggleInputSource });
            }
            self.pressed.insert(phys, Emitted::Nothing);
            return out;
        }

        // --- 수정자 키 ------------------------------------------------------
        if self.set_win_mod(code, ext, true) {
            if self.pressed.contains_key(&phys) {
                return out; // 오토리피트
            }
            // A fresh modifier press starts another chord even if mstsc
            // dropped the previous arrow-up. A held modifier repeats above.
            if self.guest_ctrl && matches!(phys, (sc::CTRL, _) | (sc::LWIN | sc::RWIN, true)) {
                self.last_space = None;
            }
            if let Some(target) = self.modifier_target(code, ext) {
                // Posting a separate Win-as-Control event can feed back
                // into the local VM before its next arrow reaches mstsc.
                let guest_win = matches!(phys, (sc::LWIN | sc::RWIN, true));
                if self.guest_ctrl && (guest_win || matches!(target, vk::COMMAND | vk::RIGHT_COMMAND))
                    && !self.mac_mods.contains(&target) {
                    self.mac_mods.push(target);
                    self.virtual_mods.push(target);
                } else {
                    self.press_mac_mod(target, &mut out);
                }
                self.pressed.insert(phys, Emitted::Modifier { code: target });
            }
            return out;
        }

        self.last_ime_key = None;
        // 터미널이 앞에 있으면 Win은 ⌘이다. 그래도 Win+←/→는 화면 전환(⌃)이어야 한다. 아니면 터미널이 있는
        // 화면으로 넘어간 뒤부터 전환이 먹지 않는다. Win을 떼지 않고 이어 누를 수 있게 누른 키 자체를 바꾼다.
        if matches!(phys, (sc::LEFT | sc::RIGHT, true)) && (self.win.lwin || self.win.rwin)
            && !self.win.ctrl() && !self.win.alt() && !self.win.shift() {
            for (win, command, control) in [(sc::LWIN, vk::COMMAND, vk::CONTROL), (sc::RWIN, vk::RIGHT_COMMAND, vk::RIGHT_CONTROL)] {
                let held = self.pressed.get(&(win, true));
                if matches!(held, Some(Emitted::Modifier { code }) if *code == command) {
                    let guest = self.guest_ctrl;
                    self.pressed.insert((win, true), Emitted::Modifier { code: control });
                    self.release_if_unused(command, &mut out);
                    if guest && !self.mac_mods.contains(&control) {
                        self.mac_mods.push(control);
                        self.virtual_mods.push(control);
                    } else {
                        self.press_mac_mod(control, &mut out);
                    }
                }
            }
        }
        // UTM and Windows may consume the Windows key before mstsc sees
        // it. Provide a guest-only chord which does not use that key.
        let plain_ctrl = self.win.ctrl() && !self.win.alt() && !self.win.shift()
            && !self.win.lwin && !self.win.rwin;
        let guest_space = self.guest_ctrl && plain_ctrl && matches!(phys, (0x57 | 0x58, false));
        let desktop_chord = self.win.ctrl() && (self.win.lwin || self.win.rwin)
            && !self.win.alt() && !self.win.shift();
        let arrow_space = matches!(phys, (sc::LEFT | sc::RIGHT, true))
            && (self.flags() == flags::CONTROL || desktop_chord || (self.flags() == 0
                && self.space_chain.is_some_and(|t| t.elapsed() < SPACE_CHAIN)));
        let by_win = !self.guest_ctrl && !self.win.ctrl() && !self.win.alt() && !self.win.shift();
        if !arrow_space { self.space_chain = None; }
        // Never turn a held desktop key into a plain arrow or F-key when
        // the modifier is released first, or change a held F-key into an arrow.
        let held_space = matches!(self.pressed.get(&phys), Some(Emitted::Key {
            code: vk::LEFT | vk::RIGHT, flags_override: Some(flags::CONTROL), ..
        }));
        if held_space && !(guest_space || arrow_space) { return out; }
        if (guest_space || arrow_space) && (held_space || !self.pressed.contains_key(&phys)) {
            if held_space && self.last_space.is_some_and(|(last, t)| last == code
                && t.elapsed() < std::time::Duration::from_millis(520)) {
                return out;
            }
            self.last_space = Some((code, std::time::Instant::now()));
            // 넘기는 동안 이어지고, 멈추면 화살표는 다시 보통 화살표다.
            if by_win && arrow_space {
                self.space_chain = Some(std::time::Instant::now());
                self.last_win_space = self.space_chain;
            }
            let arrow = if matches!(code, sc::LEFT | 0x57) { vk::LEFT } else { vk::RIGHT };
            self.emit_key(phys, arrow, Some(flags::CONTROL), &mut out);
            return out;
        }
        self.last_space = None;
        // Re-evaluate word movement, deletion and tab switching on repeat.
        // Keep the original virtual key for key-up and for all remapped keys.
        if matches!(phys, (sc::LEFT | sc::RIGHT | sc::DELETE, true)
            | (sc::BACKSPACE | sc::TAB, false)) && !self.alt_tab_active && !self.win.alt()
            && self.config.windows_habits && !self.terminal_mode {
            if let Some(Emitted::Key { code: mac, .. }) = self.pressed.get(&phys).copied() {
                let target = if self.win.ctrl() {
                    let modifier = if code == sc::TAB { flags::CONTROL } else { flags::OPTION };
                    Some((self.flags() & !flags::COMMAND) | modifier)
                } else { None };
                self.emit_key(phys, mac, target, &mut out);
                return out;
            }
        }
        // Other repeats keep the original mapping.
        if let Some(&prev) = self.pressed.get(&phys) {
            if let Emitted::Key { code, flags_override, .. } = prev {
                out.push(Action::Key { code, down: true, flags: flags_override.unwrap_or(self.flags()) });
            }
            return out;
        }

        // PrintScreen/SysRq has no ordinary Mac key. Never fall through
        // to a digit when terminal mode disables shortcut translation.
        if matches!(phys, (sc::PRTSC, true) | (sc::SYSRQ, false)) {
            if self.terminal_mode {
                self.pressed.insert(phys, Emitted::Nothing);
            } else {
                let key = if self.win.alt() || code == sc::SYSRQ { vk::ANSI_4 } else { vk::ANSI_3 };
                let capture = flags::COMMAND | flags::SHIFT;
                let target = if self.win.ctrl() { capture | flags::CONTROL } else { capture };
                self.emit_key(phys, key, Some(target), &mut out);
            }
            return out;
        }
        let Some(mac) = scancode_to_mac(code, ext) else {
            self.pressed.insert(phys, Emitted::Nothing);
            return out;
        };

        // --- 조합 규칙 ------------------------------------------------------
        let w = self.win;
        let cur = self.flags();

        // Alt+Tab → ⌘Tab (두 모드 공통). Alt를 뗄 때까지 ⌘를 누르고 있어야 앱 전환기가 유지된다.
        if phys == (sc::TAB, false) && w.alt() && !w.ctrl() {
            if !self.alt_tab_active {
                self.release_mac_mod(vk::OPTION, &mut out);
                self.release_mac_mod(vk::RIGHT_OPTION, &mut out);
                self.press_mac_mod(vk::COMMAND, &mut out);
                self.alt_tab_active = true;
            }
            self.emit_key(phys, vk::TAB, None, &mut out);
            return out;
        }

        if self.terminal_mode {
            // Ctrl+Shift+C/V/T/W/N → ⌘C/V/T/W/N (Windows Terminal 관례)
            if w.ctrl() && w.shift() && !w.alt() {
                let target = match phys {
                    (sc::C, false) => Some(vk::ANSI_C),
                    (sc::V, false) => Some(vk::ANSI_V),
                    (sc::T, false) => Some(vk::ANSI_T),
                    (sc::W, false) => Some(vk::ANSI_W),
                    (sc::N, false) => Some(vk::ANSI_N),
                    _ => None,
                };
                if let Some(t) = target {
                    let f = (cur & !(flags::CONTROL | flags::SHIFT)) | flags::COMMAND;
                    self.emit_key(phys, t, Some(f), &mut out);
                    return out;
                }
            }
            self.emit_key(phys, mac, None, &mut out);
            return out;
        }

        // 기본 모드 규칙
        let habits = self.config.windows_habits;
        let rule: Option<(u16, u64)> = match phys {
            // Ctrl+Alt+End → ⌘⌥Esc (강제 종료). Ctrl+Alt+Del 대신.
            (sc::END, true) if w.ctrl() && w.alt() => Some((vk::ESCAPE, flags::COMMAND | flags::OPTION)),
            // Alt+F4 → ⌘Q (옵션)
            (sc::F4, false) if w.alt() && !w.ctrl() && self.config.alt_f4_quits => Some((vk::ANSI_Q, flags::COMMAND)),
            // Ctrl+Tab → ⌃Tab (탭 전환)
            (sc::TAB, false) if habits && w.ctrl() => Some((vk::TAB, (cur & !flags::COMMAND) | flags::CONTROL)),
            // Ctrl+←/→ → ⌥←/→ (단어 이동)
            (sc::LEFT, true) | (sc::RIGHT, true) if habits && w.ctrl() => {
                Some((mac, (cur & !flags::COMMAND) | flags::OPTION))
            }
            // Ctrl+Backspace/Delete → ⌥Backspace/Delete (단어 삭제)
            (sc::BACKSPACE, false) if habits && w.ctrl() => Some((vk::DELETE, (cur & !flags::COMMAND) | flags::OPTION)),
            (sc::DELETE, true) if habits && w.ctrl() => {
                Some((vk::FORWARD_DELETE, (cur & !flags::COMMAND) | flags::OPTION))
            }
            // Ctrl+Home/End → ⌘↑/↓ (문서 처음/끝), Home/End → ⌘←/→ (줄 처음/끝)
            (sc::HOME, true) if habits && w.ctrl() => Some((vk::UP, cur | flags::COMMAND)),
            (sc::END, true) if habits && w.ctrl() => Some((vk::DOWN, cur | flags::COMMAND)),
            (sc::HOME, true) if habits => Some((vk::LEFT, cur | flags::COMMAND)),
            (sc::END, true) if habits => Some((vk::RIGHT, cur | flags::COMMAND)),
            // Ctrl+Y → ⌘⇧Z (다시 실행)
            (sc::Y, false) if habits && w.ctrl() && !w.shift() && !w.alt() => {
                Some((vk::ANSI_Z, cur | flags::SHIFT))
            }
            _ => None,
        };

        match rule {
            Some((code, f)) => self.emit_key(phys, code, Some(f), &mut out),
            None => self.emit_key(phys, mac, None, &mut out),
        }
        out
    }

    fn emit_key(&mut self, phys: PhysKey, code: u16, flags_override: Option<u64>, out: &mut Vec<Action>) {
        out.push(Action::Key { code, down: true, flags: flags_override.unwrap_or(self.flags()) });
        // Keep the key-up on the same PID delivery path even if Ctrl came
        // up first. Repeats must still follow the current modifier state.
        let guest_release = if self.guest_ctrl { crate::guest_edit(out).map(|(_, _, f)| f) } else { None };
        self.pressed.insert(phys, Emitted::Key { code, flags_override, guest_release });
    }

    fn key_up(&mut self, code: u8, ext: bool) -> Vec<Action> {
        let mut out = Vec::new();
        let phys = (code, ext);

        if matches!(code, sc::HANGUL | sc::HANGUL_ALT | sc::HANJA | sc::HANJA_ALT) {
            self.last_ime_key = None;
        }
        // 한/영(오른쪽 Alt)을 누름 없이 뗌만 받으면 아무것도 하지 않는다.
        // mstsc는 창에 포커스가 올 때마다 "동기화 + 오른쪽 Alt 뗌"을 보낸다 (실제 로그). 한/영 키가 아니다.
        if self.config.right_alt_is_hangul && phys == (sc::ALT, true) {
            self.pressed.remove(&phys);
            self.win.ralt = false;
            return out;
        }
        let is_win_mod = self.set_win_mod(code, ext, false);
        let emitted = self.pressed.remove(&phys);

        // Alt를 떼면 Alt+Tab으로 누르고 있던 ⌘도 뗀다.
        if self.alt_tab_active && is_win_mod && !self.win.alt() && matches!(phys, (sc::ALT, _)) {
            self.alt_tab_active = false;
            self.release_if_unused(vk::COMMAND, &mut out);
        }

        match emitted {
            Some(Emitted::Key { code, flags_override, guest_release }) => {
                out.push(Action::Key { code, down: false, flags: guest_release.or(flags_override).unwrap_or(self.flags()) });
            }
            Some(Emitted::Modifier { code }) => {
                self.release_if_unused(code, &mut out);
            }
            Some(Emitted::Nothing) | None => {}
        }
        out
    }
}

/// 스캔코드(Set 1) → Mac 키코드. 물리 위치 기준(ANSI). 수정자와 특수키는 여기서 다루지 않는다.
pub fn scancode_to_mac(code: u8, ext: bool) -> Option<u16> {
    if ext {
        return Some(match code {
            0x1C => 0x4C, // 키패드 Enter
            0x35 => 0x4B, // 키패드 /
            0x47 => vk::HOME,
            0x48 => vk::UP,
            0x49 => vk::PAGE_UP,
            0x4B => vk::LEFT,
            0x4D => vk::RIGHT,
            0x4F => vk::END,
            0x50 => vk::DOWN,
            0x51 => vk::PAGE_DOWN,
            0x52 => vk::HELP, // Insert
            0x53 => vk::FORWARD_DELETE,
            0x20 => 0x4A, // 음소거
            0x2E => 0x49, // 볼륨 -
            0x30 => 0x48, // 볼륨 +
            _ => return None,
        });
    }
    Some(match code {
        0x01 => vk::ESCAPE,
        0x02 => 0x12, // 1
        0x03 => 0x13, // 2
        0x04 => 0x14, // 3
        0x05 => 0x15, // 4
        0x06 => 0x17, // 5
        0x07 => 0x16, // 6
        0x08 => 0x1A, // 7
        0x09 => 0x1C, // 8
        0x0A => 0x19, // 9
        0x0B => 0x1D, // 0
        0x0C => 0x1B, // -
        0x0D => 0x18, // =
        0x0E => vk::DELETE,
        0x0F => vk::TAB,
        0x10 => 0x0C, // Q
        0x11 => 0x0D, // W
        0x12 => 0x0E, // E
        0x13 => 0x0F, // R
        0x14 => 0x11, // T
        0x15 => 0x10, // Y
        0x16 => 0x20, // U
        0x17 => 0x22, // I
        0x18 => 0x1F, // O
        0x19 => 0x23, // P
        0x1A => 0x21, // [
        0x1B => 0x1E, // ]
        0x1C => vk::RETURN,
        0x1E => 0x00, // A
        0x1F => 0x01, // S
        0x20 => 0x02, // D
        0x21 => 0x03, // F
        0x22 => 0x05, // G
        0x23 => 0x04, // H
        0x24 => 0x26, // J
        0x25 => 0x28, // K
        0x26 => 0x25, // L
        0x27 => 0x29, // ;
        0x28 => 0x27, // '
        0x29 => 0x32, // `
        0x2B => 0x2A, // \
        0x2C => 0x06, // Z
        0x2D => 0x07, // X
        0x2E => 0x08, // C
        0x2F => 0x09, // V
        0x30 => 0x0B, // B
        0x31 => 0x2D, // N
        0x32 => 0x2E, // M
        0x33 => 0x2B, // ,
        0x34 => 0x2F, // .
        0x35 => 0x2C, // /
        0x37 => 0x43, // 키패드 *
        0x39 => 0x31, // Space
        0x3B => 0x7A, // F1
        0x3C => 0x78, // F2
        0x3D => 0x63, // F3
        0x3E => 0x76, // F4
        0x3F => 0x60, // F5
        0x40 => 0x61, // F6
        0x41 => 0x62, // F7
        0x42 => 0x64, // F8
        0x43 => 0x65, // F9
        0x44 => 0x6D, // F10
        0x57 => 0x67, // F11
        0x58 => 0x6F, // F12
        0x45 => 0x47, // NumLock → 키패드 Clear
        0x47 => 0x59, // 키패드 7
        0x48 => 0x5B, // 키패드 8
        0x49 => 0x5C, // 키패드 9
        0x4A => 0x4E, // 키패드 -
        0x4B => 0x56, // 키패드 4
        0x4C => 0x57, // 키패드 5
        0x4D => 0x58, // 키패드 6
        0x4E => 0x45, // 키패드 +
        0x4F => 0x53, // 키패드 1
        0x50 => 0x54, // 키패드 2
        0x51 => 0x55, // 키패드 3
        0x52 => 0x52, // 키패드 0
        0x53 => 0x41, // 키패드 .
        0x56 => 0x0A, // ISO 추가 키
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flags::*;

    fn km() -> KeyMapper { KeyMapper::new(Config::default()) }

    fn keys(actions: &[Action]) -> Vec<(u16, bool, u64)> {
        actions
            .iter()
            .filter_map(|a| match *a {
                Action::Key { code, down, flags } => Some((code, down, flags)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn guest_edit_keyup_stays_local_after_ctrl_up_without_extending_shortcuts() {
        let mut m = km();
        m.guest_ctrl = true;
        for scan in [0x1e, 0x2c, 0x2d, 0x2e, 0x2f] {
            m.key(sc::CTRL, false, true);
            let mac = scancode_to_mac(scan, false).unwrap();
            assert_eq!(keys(&m.key(scan, false, true)), [(mac, true, COMMAND)]);
            m.key(sc::CTRL, false, false);
            assert_eq!(keys(&m.key(scan, false, false)), [(mac, false, COMMAND)]);
            assert_eq!(keys(&m.key(scan, false, true)), [(mac, true, 0)]);
            assert_eq!(keys(&m.key(scan, false, false)), [(mac, false, 0)]);
        }
    }

    #[test]
    fn rapid_ctrl_alphabet_both_sides_with_and_without_shift() {
        // PC Set 1 and Mac ANSI codes in alphabetical order, independent of the mapper.
        let pc = [30,48,46,32,18,33,34,35,23,36,37,38,50,49,24,25,16,19,31,20,22,47,17,45,21,44];
        let mac = [0,11,8,2,14,3,5,4,34,38,40,37,46,45,31,35,12,15,1,17,32,9,13,7,16,6];
        for guest in [false, true] {
            for right in [false, true] {
                for shift in [false, true] {
                    let mut m = km();
                    m.guest_ctrl = guest;
                    m.key(sc::CTRL, right, true);
                    if shift { m.key(0x2a, false, true); }
                    for (code, target) in pc.into_iter().zip(mac) {
                        let redo = code == sc::Y && !shift;
                        let expected = if redo { vk::ANSI_Z } else { target };
                        let flags = COMMAND | if shift || redo { SHIFT } else { 0 };
                        for down in [true, false] {
                            assert_eq!(keys(&m.key(code, false, down)), vec![(expected, down, flags)]);
                        }
                    }
                    if shift { m.key(0x2a, false, false); }
                    m.key(sc::CTRL, right, false);
                    assert_eq!(m.flags(), 0);
                    assert!(m.release_all().is_empty());
                }
            }
        }
    }

    #[test]
    fn guest_space_new_chord_after_missing_arrow_release() {
        let mut m = km();
        m.guest_ctrl = true;
        for _ in 0..8 {
            m.key(sc::CTRL, false, true);
            m.key(sc::LWIN, true, true);
            assert_eq!(keys(&m.key(sc::LEFT, true, true)), [(vk::LEFT, true, CONTROL)]);
            assert!(m.key(sc::LEFT, true, true).is_empty());
            assert!(m.guest_space_only());
            m.key(sc::LWIN, true, false);
            m.key(sc::CTRL, false, false);
        }
        m.release_all();
        assert!(!m.guest_space_only());
    }

    #[test]
    fn local_windows_chords_do_not_feed_control_back_into_the_guest() {
        let mut m = km();
        m.guest_ctrl = true;
        for win in [sc::LWIN, sc::RWIN] {
            for scan in [sc::LEFT, sc::RIGHT].into_iter().cycle().take(100) {
                assert!(m.key(sc::CTRL,false,true).is_empty());
                assert!(m.key(win,true,true).is_empty());
                let arrow = if scan == sc::LEFT { vk::LEFT } else { vk::RIGHT };
                assert_eq!(keys(&m.key(scan,true,true)), [(arrow,true,CONTROL)]);
                assert!(m.key(win,true,false).is_empty());
                assert!(m.key(sc::CTRL,false,false).is_empty());
                assert_eq!(keys(&m.key(scan,true,false)), [(arrow,false,CONTROL)]);
                assert_eq!(m.flags(),0);
            }
        }
    }

    #[test]
    fn guest_terminal_win_does_not_emit_a_standalone_command() {
        let mut m = km();
        m.guest_ctrl = true;
        m.set_terminal_mode(true);
        for win in [sc::LWIN, sc::RWIN] {
            assert!(m.key(win, true, true).is_empty());
            assert_eq!(keys(&m.key(sc::C, false, true)), [(vk::ANSI_C, true, COMMAND)]);
            m.key(sc::C, false, false);
            assert!(m.key(win, true, false).is_empty());
            assert_eq!(m.flags(), 0);
        }
    }

    /// mstsc는 Win을 누르고 있어도 첫 화살표 뒤에 Win을 뗐다고 보낸다 (실제 기록: Win 2번, 화살표 11번).
    #[test]
    fn arrows_keep_switching_spaces_after_an_early_win_release() {
        let tap = |m: &mut KeyMapper, scan| { let a = keys(&m.key(scan, true, true)); m.key(scan, true, false); a };
        let start = |m: &mut KeyMapper| {
            m.key(sc::LWIN, true, true);
            assert_eq!(keys(&m.key(sc::RIGHT, true, true)), [(vk::RIGHT, true, CONTROL)]);
            m.key(sc::LWIN, true, false);
            assert_eq!(keys(&m.key(sc::RIGHT, true, false)), [(vk::RIGHT, false, CONTROL)]);
        };
        let mut m = km();
        start(&mut m);
        for (scan, arrow) in [(sc::LEFT, vk::LEFT), (sc::RIGHT, vk::RIGHT), (sc::RIGHT, vk::RIGHT)] {
            assert_eq!(tap(&mut m, scan), [(arrow, true, CONTROL)]);
        }
        // 다른 키나 클릭이 끼면, 또는 잠시 쉬면 보통 화살표다.
        m.key(sc::C, false, true); m.key(sc::C, false, false);
        assert_eq!(tap(&mut m, sc::LEFT), [(vk::LEFT, true, 0)]);
        start(&mut m);
        m.end_space_chain();
        assert_eq!(tap(&mut m, sc::LEFT), [(vk::LEFT, true, 0)]);
        start(&mut m);
        m.space_chain = m.space_chain.map(|t| t - SPACE_CHAIN);
        assert_eq!(tap(&mut m, sc::LEFT), [(vk::LEFT, true, 0)]);
        // 처음부터 화살표만 누르면 전환하지 않는다.
        assert_eq!(tap(&mut km(), sc::LEFT), [(vk::LEFT, true, 0)]);
        assert_eq!(m.flags(), 0);
    }

    /// 터미널이 있는 화면으로 넘어간 뒤에도 Win+←/→가 계속 화면을 전환한다.
    #[test]
    fn win_arrows_switch_spaces_in_a_terminal_too() {
        for win in [sc::LWIN, sc::RWIN] {
            let mut m = km();
            m.key(win, true, true);
            assert_eq!(keys(&m.key(sc::RIGHT, true, true)), [(vk::RIGHT, true, CONTROL)]);
            m.key(sc::RIGHT, true, false);
            // 넘어간 화면의 맨 앞이 터미널: 누르고 있던 Win으로도, 다시 누른 Win으로도 된다.
            m.set_terminal_mode(true);
            for again in [false, true, true] {
                if again { m.key(win, true, false); assert_eq!(m.flags(), 0); m.key(win, true, true); }
                for (scan, arrow) in [(sc::LEFT, vk::LEFT), (sc::RIGHT, vk::RIGHT)] {
                    assert_eq!(keys(&m.key(scan, true, true)), [(arrow, true, CONTROL)]);
                    assert_eq!(keys(&m.key(scan, true, false)), [(arrow, false, CONTROL)]);
                }
            }
            m.key(win, true, false);
            assert_eq!(m.flags(), 0);
            // 다른 단축키는 터미널에서 그대로 ⌘이다.
            m.key(win, true, true);
            assert_eq!(keys(&m.key(sc::C, false, true)), [(vk::ANSI_C, true, COMMAND)]);
        }
    }

    #[test]
    fn guest_spaces_keep_direction_across_early_ctrl_release() {
        let mut m = km();
        for (scan, arrow) in [(0x57, vk::LEFT), (0x58, vk::RIGHT)] {
            m.key(sc::CTRL, false, true);
            assert_eq!(keys(&m.key(scan,false,true))[0].0, scancode_to_mac(scan,false).unwrap());
            m.release_all();
            m.guest_ctrl = true;
            for _ in 0..100 {
                m.key(sc::CTRL,false,true);
                assert_eq!(keys(&m.key(scan,false,true)), vec![(arrow,true,flags::CONTROL)]);
                m.key(sc::CTRL,false,false);
                assert!(m.key(scan,false,true).is_empty());
                assert_eq!(keys(&m.key(scan,false,false)), vec![(arrow,false,flags::CONTROL)]);
                assert_eq!(m.flags(),0);
            }
            m.guest_ctrl = false;
        }
    }

    #[test]
    fn guest_ctrl_no_standalone_win_feedback() {
        let mut m = km();
        m.guest_ctrl = true;
        for _ in 0..100 {
            for code in [0x1e, sc::C, 0x2d, sc::V, 0x2c] {
                assert!(m.key(sc::CTRL,false,true).is_empty());
                assert_eq!(m.flags(), flags::COMMAND);
                for down in [true,false] {
                    assert_eq!(keys(&m.key(code,false,down)), vec![(scancode_to_mac(code,false).unwrap(),down,flags::COMMAND)]);
                }
                assert!(m.key(sc::CTRL,false,false).is_empty());
                assert_eq!(m.flags(),0);
            }
        }
        m.key(sc::CTRL,true,true);
        assert!(m.release_all().is_empty());
        m.set_terminal_mode(true);
        assert!(!m.key(sc::CTRL,false,true).is_empty());
        assert_eq!(m.flags(),flags::CONTROL);
        m.release_all();
        m.set_terminal_mode(false);
        m.key(sc::ALT,false,true);
        assert!(m.key(sc::TAB,false,true).iter().any(|a| matches!(a,Action::Modifier {code:vk::COMMAND,down:true,..})));
        assert!(m.release_all().iter().any(|a| matches!(a,Action::Modifier {code:vk::COMMAND,down:false,..})));
    }

    #[test]
    fn ctrl_c_becomes_cmd_c() {
        let mut m = km();
        let a = m.key(sc::CTRL, false, true);
        assert_eq!(a, vec![Action::Modifier { code: vk::COMMAND, down: true, flags: COMMAND }]);
        let a = m.key(sc::C, false, true);
        assert_eq!(keys(&a), vec![(vk::ANSI_C, true, COMMAND)]);
        m.key(sc::C, false, false);
        let a = m.key(sc::CTRL, false, false);
        assert_eq!(a, vec![Action::Modifier { code: vk::COMMAND, down: false, flags: 0 }]);
    }

    #[test]
    fn win_is_control_alt_is_option() {
        let mut m = km();
        assert_eq!(m.key(sc::LWIN, true, true)[0], Action::Modifier { code: vk::CONTROL, down: true, flags: CONTROL });
        assert_eq!(m.key(sc::ALT, false, true)[0], Action::Modifier { code: vk::OPTION, down: true, flags: CONTROL | OPTION });
    }

    #[test]
    fn guest_caps_pairs_do_not_cancel_the_language_change() {
        let mut m = km();
        m.guest_ctrl = true;
        let tap = |m: &mut KeyMapper| {
            let a = m.key(sc::CAPS, false, true);
            m.key(sc::CAPS, false, false);
            a
        };
        assert_eq!(tap(&mut m), vec![Action::ToggleInputSource]);
        assert!(tap(&mut m).is_empty());
        assert_eq!(tap(&mut m), vec![Action::ToggleInputSource]);
        m.key(sc::C,false,true);
        m.key(sc::C,false,false);
        assert_eq!(tap(&mut m), vec![Action::ToggleInputSource]);
        m.guest_caps = Some(std::time::Instant::now() - std::time::Duration::from_millis(50));
        assert_eq!(tap(&mut m), vec![Action::ToggleInputSource]);
        m.release_all();
        assert_eq!(tap(&mut m), vec![Action::ToggleInputSource]);
        for _ in 0..2 { assert_eq!(m.key(sc::HANGUL,false,true), vec![Action::ToggleInputSource]); }
    }

    #[test]
    fn caps_lock_toggles_input_source_only_once() {
        let mut m = km();
        assert_eq!(m.key(sc::CAPS, false, true), vec![Action::ToggleInputSource]);
        assert!(m.key(sc::CAPS, false, true).is_empty(), "오토리피트는 무시");
        assert!(m.key(sc::CAPS, false, false).is_empty());
        assert_eq!(m.key(sc::CAPS, false, true), vec![Action::ToggleInputSource]);
    }

    #[test]
    fn shift_caps_is_real_caps_lock() {
        let mut m = km();
        m.key(sc::LSHIFT, false, true);
        assert_eq!(m.key(sc::CAPS, false, true), vec![Action::ToggleCapsLock]);
    }

    #[test]
    fn hangul_keys_toggle() {
        let mut m = km();
        assert_eq!(m.key(sc::HANGUL, false, true), vec![Action::ToggleInputSource]);
        assert_eq!(km().key(sc::HANGUL_ALT, false, true), vec![Action::ToggleInputSource]);
        assert_eq!(m.key(sc::ALT, true, true), vec![Action::ToggleInputSource]);
        assert!(m.key(sc::ALT, true, false).is_empty());
        assert_eq!(m.flags(), 0, "오른쪽 Alt가 ⌥로 눌린 채 남으면 안 됨");
    }

    #[test]
    fn right_alt_is_option_when_configured() {
        let mut m = KeyMapper::new(Config { right_alt_is_hangul: false, ..Config::default() });
        assert_eq!(m.key(sc::ALT, true, true)[0], Action::Modifier { code: vk::RIGHT_OPTION, down: true, flags: OPTION });
    }

    #[test]
    fn hanja_is_option_return() {
        let mut m = km();
        assert_eq!(keys(&m.key(sc::HANJA, false, true)), vec![(vk::RETURN, true, OPTION), (vk::RETURN, false, OPTION)]);
    }

    /// 한국어 키보드의 한/영 키는 뗌 신호 없이 누름만 올 수 있다. 그래도 누를 때마다 전환돼야 한다.
    #[test]
    fn hangul_key_without_release_still_toggles_every_press() {
        let mut m = km();
        for _ in 0..3 {
            assert_eq!(m.key(sc::HANGUL_ALT, false, true), vec![Action::ToggleInputSource]);
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        // 같은 누름의 별칭 코드가 연이어 오면 한 번만
        assert_eq!(m.key(sc::HANGUL, false, true), vec![Action::ToggleInputSource]);
        assert!(m.key(sc::HANGUL_ALT, false, true).is_empty());
        // 뗌이 와도 문제없다
        assert!(m.key(sc::HANGUL, false, false).is_empty());
        assert_eq!(m.flags(), 0);
    }

    /// mstsc는 포커스를 얻을 때 "동기화 + 오른쪽 Alt 뗌"을 보낸다. 이걸로 한/영이 바뀌면 안 된다.
    /// 진짜 한/영 키는 0xF2(확장)로 누름만 온다 (실제 mstsc 로그).
    #[test]
    fn focus_sync_does_not_toggle_but_hangul_key_does() {
        let mut m = km();
        for _ in 0..3 {
            assert!(m.release_all().is_empty());
            assert!(m.key(sc::ALT, true, false).is_empty());
        }
        assert_eq!(m.key(sc::HANGUL_ALT, true, true), vec![Action::ToggleInputSource]);
        assert_eq!(m.flags(), 0);
    }

    /// 연결이 끊겼다 다시 붙어도(release_all) Caps Lock 한/영 전환이 계속 동작한다.
    #[test]
    fn caps_toggle_survives_reconnect() {
        let mut m = km();
        m.key(sc::LSHIFT, false, true);
        m.key(sc::CAPS, false, true); // 끊기기 직전에 Shift+Caps를 누른 채로
        m.release_all(); // 연결 종료
        assert_eq!(m.key(sc::CAPS, false, true), vec![Action::ToggleInputSource]);
        assert!(m.key(sc::CAPS, false, false).is_empty());
        assert_eq!(m.key(sc::CAPS, false, true), vec![Action::ToggleInputSource]);
    }

    #[test]
    fn ctrl_arrows_move_by_word() {
        let mut m = km();
        m.key(sc::CTRL, false, true);
        m.key(sc::LSHIFT, false, true);
        assert_eq!(keys(&m.key(sc::LEFT, true, true)), vec![(vk::LEFT, true, OPTION | SHIFT)]);
        assert_eq!(keys(&m.key(sc::LEFT, true, false)), vec![(vk::LEFT, false, OPTION | SHIFT)]);
    }

    #[test]
    fn ctrl_backspace_deletes_word() {
        let mut m = km();
        m.key(sc::CTRL, false, true);
        assert_eq!(keys(&m.key(sc::BACKSPACE, false, true)), vec![(vk::DELETE, true, OPTION)]);
        assert_eq!(keys(&m.key(sc::DELETE, true, true)), vec![(vk::FORWARD_DELETE, true, OPTION)]);
    }

    #[test]
    fn home_end() {
        let mut m = km();
        assert_eq!(keys(&m.key(sc::HOME, true, true)), vec![(vk::LEFT, true, COMMAND)]);
        m.key(sc::HOME, true, false);
        m.key(sc::LSHIFT, false, true);
        assert_eq!(keys(&m.key(sc::END, true, true)), vec![(vk::RIGHT, true, COMMAND | SHIFT)]);
        m.key(sc::END, true, false);
        m.key(sc::CTRL, false, true);
        assert_eq!(keys(&m.key(sc::HOME, true, true)), vec![(vk::UP, true, COMMAND | SHIFT)]);
    }

    #[test]
    fn ctrl_tab_switches_tabs() {
        let mut m = km();
        m.key(sc::CTRL, false, true);
        assert_eq!(keys(&m.key(sc::TAB, false, true)), vec![(vk::TAB, true, CONTROL)]);
    }

    #[test]
    fn alt_tab_holds_command_until_alt_released() {
        let mut m = km();
        m.key(sc::ALT, false, true);
        let a = m.key(sc::TAB, false, true);
        assert_eq!(
            a,
            vec![
                Action::Modifier { code: vk::OPTION, down: false, flags: 0 },
                Action::Modifier { code: vk::COMMAND, down: true, flags: COMMAND },
                Action::Key { code: vk::TAB, down: true, flags: COMMAND },
            ]
        );
        m.key(sc::TAB, false, false);
        // 두 번째 Tab: ⌘는 이미 눌려 있음
        assert_eq!(m.key(sc::TAB, false, true), vec![Action::Key { code: vk::TAB, down: true, flags: COMMAND }]);
        m.key(sc::TAB, false, false);
        let a = m.key(sc::ALT, false, false);
        assert_eq!(a, vec![Action::Modifier { code: vk::COMMAND, down: false, flags: 0 }]);
        assert_eq!(m.flags(), 0);
    }

    #[test]
    fn ctrl_y_is_redo() {
        let mut m = km();
        m.key(sc::CTRL, false, true);
        assert_eq!(keys(&m.key(sc::Y, false, true)), vec![(vk::ANSI_Z, true, COMMAND | SHIFT)]);
    }

    #[test]
    fn ctrl_alt_end_force_quit() {
        let mut m = km();
        m.key(sc::CTRL, false, true);
        m.key(sc::ALT, false, true);
        assert_eq!(keys(&m.key(sc::END, true, true)), vec![(vk::ESCAPE, true, COMMAND | OPTION)]);
    }

    #[test]
    fn print_screen() {
        let mut m = km();
        assert_eq!(keys(&m.key(sc::PRTSC, true, true)), vec![(vk::ANSI_3, true, COMMAND | SHIFT)]);
        assert_eq!(keys(&m.key(sc::SYSRQ, false, true)), vec![(vk::ANSI_4, true, COMMAND | SHIFT)]);
    }

    #[test]
    fn terminal_mode_ctrl_is_control() {
        let mut m = km();
        m.set_terminal_mode(true);
        assert_eq!(m.key(sc::CTRL, false, true)[0], Action::Modifier { code: vk::CONTROL, down: true, flags: CONTROL });
        assert_eq!(keys(&m.key(sc::C, false, true)), vec![(vk::ANSI_C, true, CONTROL)]);
        m.key(sc::C, false, false);
        m.key(sc::LSHIFT, false, true);
        assert_eq!(keys(&m.key(sc::V, false, true)), vec![(vk::ANSI_V, true, COMMAND)]);
    }

    #[test]
    fn terminal_mode_win_is_command_and_no_habits() {
        let mut m = km();
        m.set_terminal_mode(true);
        assert_eq!(m.key(sc::LWIN, true, true)[0], Action::Modifier { code: vk::COMMAND, down: true, flags: COMMAND });
        m.key(sc::LWIN, true, false);
        assert_eq!(keys(&m.key(sc::HOME, true, true)), vec![(vk::HOME, true, 0)]);
    }

    #[test]
    fn mode_switch_while_holding_releases_same_key() {
        let mut m = km();
        m.key(sc::CTRL, false, true); // ⌘
        m.set_terminal_mode(true);
        let a = m.key(sc::CTRL, false, false);
        assert_eq!(a, vec![Action::Modifier { code: vk::COMMAND, down: false, flags: 0 }]);
    }

    #[test]
    fn autorepeat_repeats_same_mapping() {
        let mut m = km();
        m.key(sc::CTRL, false, true);
        m.key(sc::LEFT, true, true);
        assert_eq!(keys(&m.key(sc::LEFT, true, true)), vec![(vk::LEFT, true, OPTION)]);
        assert!(m.key(sc::CTRL, false, true).is_empty(), "수정자 오토리피트는 무시");
    }

    #[test]
    fn release_all_clears_everything() {
        let mut m = km();
        m.key(sc::CTRL, false, true);
        m.key(sc::LSHIFT, false, true);
        m.key(sc::C, false, true);
        let a = m.release_all();
        assert_eq!(keys(&a), vec![(vk::ANSI_C, false, COMMAND | SHIFT)]);
        assert_eq!(m.flags(), 0);
        assert!(m.key(sc::C, false, false).is_empty());
    }

    #[test]
    fn both_ctrls_hold_command_until_last_release() {
        let mut m = km();
        m.key(sc::CTRL, false, true);
        m.key(sc::CTRL, true, true);
        assert_eq!(m.mac_mods.len(), 2);
        m.key(sc::CTRL, false, false);
        assert_eq!(m.flags(), COMMAND);
        m.key(sc::CTRL, true, false);
        assert_eq!(m.flags(), 0);
    }

    #[test]
    fn letters_map_to_ansi_positions() {
        assert_eq!(scancode_to_mac(0x1E, false), Some(0x00)); // A
        assert_eq!(scancode_to_mac(0x2C, false), Some(0x06)); // Z
        assert_eq!(scancode_to_mac(0x39, false), Some(0x31)); // Space
        assert_eq!(scancode_to_mac(0x48, true), Some(vk::UP));
        assert_eq!(scancode_to_mac(0x48, false), Some(0x5B)); // 키패드 8
    }
}
