//! PLAN.md §§4, 5, 9. Verify emitted actions, without posting Mac events.
use mrdp_core::keymap::{flags::*, Action, Config, KeyMapper};

#[test]
fn planned_command_shortcuts_and_terminal_exceptions() {
    // Set 1 scan code, Carbon virtual key, terminal copy/paste or tab/window shortcut.
    for (scan, code, terminal_shortcut) in [
        (0x2e, 8, true), (0x2f, 9, true), (0x2d, 7, false), (0x2c, 6, false),
        (0x1e, 0, false), (0x1f, 1, false), (0x10, 12, false), (0x11, 13, true),
        (0x26, 37, false), (0x14, 17, true), (0x39, 49, false), (0x29, 50, false),
        (0x21, 3, false), (0x31, 45, true), (0x04, 20, false), (0x05, 21, false),
        (0x06, 23, false),
    ] {
        for terminal in [false, true] {
            let mut m = KeyMapper::new(Config::default());
            m.set_terminal_mode(terminal);
            let shift = if terminal { terminal_shortcut } else { matches!(scan, 4..=6) };
            m.key(0x1d, false, true);
            if shift { m.key(0x2a, false, true); }
            let flags = match (terminal, shift) {
                (true, false) => CONTROL,
                (false, true) => COMMAND | SHIFT,
                _ => COMMAND,
            };
            for down in [true, false] {
                assert_eq!(m.key(scan, false, down), vec![Action::Key { code, down, flags }],
                    "scan={scan:#x}, terminal={terminal}");
            }
            m.release_all();
            assert_eq!(m.flags(), 0);
        }
    }
}

#[test]
fn rapid_caps_and_two_set_scancodes() {
    let mut m = KeyMapper::new(Config::default());
    for _ in 0..100 {
        assert_eq!(m.key(0x3a, false, true), vec![Action::ToggleInputSource]);
        assert!(m.key(0x3a, false, true).is_empty());
        assert!(m.key(0x3a, false, false).is_empty());
        // gks = 한 on the two-set layout. This only checks the physical keys.
        for (scan, code) in [(0x22, 5), (0x25, 40), (0x1f, 1)] {
            for down in [true, false] {
                assert_eq!(m.key(scan, false, down), vec![Action::Key { code, down, flags: 0 }]);
            }
        }
    }
}

#[test]
fn released_hangul_key_accepts_immediate_second_press() {
    let mut m = KeyMapper::new(Config::default());
    for _ in 0..10 {
        assert_eq!(m.key(0x72, false, true), vec![Action::ToggleInputSource]);
        assert!(m.key(0x72, false, false).is_empty());
    }
}

#[test]
fn standard_mouse_wheel_and_middle_button_are_not_moves() {
    use ironrdp_pdu::input::{mouse::PointerFlags as F, MousePdu};
    use ironrdp_server::MouseEvent;
    let event = |flags, delta| MouseEvent::from(MousePdu {
        flags, number_of_wheel_rotation_units: delta, x_position: 20, y_position: 30,
    });
    assert!(matches!(event(F::HORIZONTAL_WHEEL, 120), MouseEvent::Scroll { x: -120, y: 0 }));
    assert!(matches!(event(F::HORIZONTAL_WHEEL, -120), MouseEvent::Scroll { x: 120, y: 0 }));
    assert!(matches!(event(F::VERTICAL_WHEEL, 120), MouseEvent::VerticalScroll { value: 120 }));
    assert!(matches!(event(F::MIDDLE_BUTTON_OR_WHEEL | F::DOWN, 0), MouseEvent::MiddlePressed));
    assert!(matches!(event(F::MIDDLE_BUTTON_OR_WHEEL, 0), MouseEvent::MiddleReleased));
}

#[test]
fn terminal_capture_keys_never_type_digits() {
    for (scan, extended, alt, expected) in [
        (0x37, true, false, 20), (0x37, true, true, 21), (0x54, false, true, 21)
    ] {
        for terminal in [true, false] {
            let mut m = KeyMapper::new(Config::default());
            m.set_terminal_mode(terminal);
            if alt { m.key(0x38, false, true); }
            for down in [true, true, false] {
                let keys = m.key(scan, extended, down);
                if terminal {
                    assert!(keys.is_empty());
                } else {
                    assert_eq!(keys, vec![Action::Key { code: expected, down, flags: COMMAND | SHIFT }]);
                }
                m.set_terminal_mode(!terminal);
            }
            if alt { m.key(0x38, false, false); }
            assert!(m.release_all().is_empty());
        }
    }
}

#[derive(Default)]
struct PointerLog(Vec<ironrdp_server::MouseEvent>);
impl ironrdp_server::RdpServerInputHandler for PointerLog {
    fn keyboard(&mut self, _: ironrdp_server::KeyboardEvent) {}
    fn mouse(&mut self, event: ironrdp_server::MouseEvent) { self.0.push(event); }
}

#[test]
fn button_position_precedes_press_and_drag_release() {
    use ironrdp_pdu::input::{mouse::PointerFlags as F, MousePdu};
    use ironrdp_server::{MouseEvent::*, RdpServerInputHandler};
    let mut log = PointerLog::default();
    for (flags, x, y) in [
        (F::MOVE | F::LEFT_BUTTON | F::DOWN, 10, 20),
        (F::MOVE, 300, 200),
        (F::MOVE | F::LEFT_BUTTON, 730, 560),
        (F::RIGHT_BUTTON | F::DOWN, 0, 0),
        (F::RIGHT_BUTTON, 0, 0),
        (F::MIDDLE_BUTTON_OR_WHEEL | F::DOWN, 22, 44),
        (F::MIDDLE_BUTTON_OR_WHEEL, 22, 44),
        (F::VERTICAL_WHEEL, 0, 0),
    ] {
        log.mouse_pdu(MousePdu {
            flags, x_position: x, y_position: y,
            number_of_wheel_rotation_units: if flags == F::VERTICAL_WHEEL { 120 } else { 0 },
        });
    }
    assert!(matches!(log.0.as_slice(), [
        Move { x: 10, y: 20 }, LeftPressed, Move { x: 300, y: 200 },
        Move { x: 730, y: 560 }, LeftReleased,
        Move { x: 0, y: 0 }, RightPressed, Move { x: 0, y: 0 }, RightReleased,
        Move { x: 22, y: 44 }, MiddlePressed, Move { x: 22, y: 44 }, MiddleReleased,
        VerticalScroll { value: 120 }
    ]));
}

#[test]
fn moving_and_scrolling_targets_the_new_position() {
    use ironrdp_pdu::input::{mouse::PointerFlags as F, MousePdu};
    use ironrdp_server::{MouseEvent::*, RdpServerInputHandler};
    let mut log = PointerLog::default();
    for flags in [F::MOVE | F::VERTICAL_WHEEL, F::MOVE | F::HORIZONTAL_WHEEL, F::VERTICAL_WHEEL] {
        log.mouse_pdu(MousePdu {
            flags, x_position: 123, y_position: 456, number_of_wheel_rotation_units: 120,
        });
    }
    assert!(matches!(log.0.as_slice(), [
        Move { x: 123, y: 456 }, VerticalScroll { value: 120 },
        Move { x: 123, y: 456 }, Scroll { x: -120, y: 0 },
        VerticalScroll { value: 120 }
    ]));
}

#[test]
fn extended_and_relative_buttons_keep_motion() {
    use ironrdp_pdu::input::{mouse_x::PointerXFlags as X, mouse_rel::PointerRelFlags as R, MouseXPdu, MouseRelPdu};
    use ironrdp_server::{MouseEvent::*, RdpServerInputHandler};
    let mut log = PointerLog::default();
    for flags in [X::BUTTON1 | X::DOWN, X::BUTTON1, X::BUTTON2 | X::DOWN, X::BUTTON2] {
        log.mouse_x_pdu(MouseXPdu { flags, x_position: 5, y_position: 9 });
    }
    log.mouse_rel_pdu(MouseRelPdu { flags: R::MOVE | R::BUTTON1 | R::DOWN, x_delta: -2, y_delta: 7 });
    log.mouse_rel_pdu(MouseRelPdu { flags: R::BUTTON1, x_delta: 0, y_delta: 0 });
    assert!(matches!(log.0.as_slice(), [
        Move { x: 5, y: 9 }, Button4Pressed, Move { .. }, Button4Released,
        Move { .. }, Button5Pressed, Move { .. }, Button5Released,
        RelMove { x: -2, y: 7 }, LeftPressed, LeftReleased
    ]));
}

#[test]
fn alt_tab_and_physical_command_release_in_either_order() {
    for terminal in [false, true] {
        for alt_first in [true, false] {
            let mut m = KeyMapper::new(Config::default());
            m.set_terminal_mode(terminal);
            let (owner, ext) = if terminal { (0x5b, true) } else { (0x1d, false) };
            for _ in 0..100 {
                m.key(0x38, false, true);
                m.key(0x0f, false, true);
                m.key(0x0f, false, false);
                assert!(m.key(owner, ext, true).is_empty());
                m.set_terminal_mode(!terminal);
                let (first, last) = if alt_first {
                    ((0x38, false), (owner, ext))
                } else {
                    ((owner, ext), (0x38, false))
                };
                assert!(m.key(first.0, first.1, false).is_empty());
                assert_eq!(m.flags(), COMMAND);
                if alt_first {
                    for down in [true, false] {
                        assert_eq!(m.key(0x2e, false, down), vec![Action::Key { code: 8, down, flags: COMMAND }]);
                    }
                }
                assert!(matches!(m.key(last.0, last.1, false).as_slice(),
                    [Action::Modifier { down: false, flags: 0, .. }]));
                assert!(m.release_all().is_empty());
                m.set_terminal_mode(terminal);
            }
        }
    }
}

#[test]
fn unicode_pairs_are_atomic_and_reset_on_focus_change() {
    let mut m = KeyMapper::new(Config::default());
    for down in [true, false] {
        assert!(m.unicode(0xd83d, down).is_empty());
    }
    for down in [true, false] {
        assert!(matches!(m.unicode(0xdcf7, down).as_slice(),
            [Action::Unicode { ch, down: d, flags: 0 }] if *ch as u32 == 0x1f4f7 && *d == down));
    }
    m.unicode(0xd83d, true);
    m.release_all();
    assert!(m.unicode(0xdcf7, true).is_empty());
    m.unicode(0xd83d, true);
    assert!(matches!(m.unicode(0xd55c, true).as_slice(),
        [Action::Unicode { ch, .. }] if *ch as u32 == 0xd55c));
    assert!(m.unicode(0xdcf7, true).is_empty());
}

#[test]
fn screenshot_clipboard_shortcuts_preserve_plain_capture() {
    for ctrl in [false, true] {
        for alt in [false, true] {
            let mut m = KeyMapper::new(Config::default());
            if ctrl { m.key(0x1d, false, true); }
            if alt { m.key(0x38, false, true); }
            let flags = COMMAND | SHIFT | if ctrl { CONTROL } else { 0 };
            for down in [true, false] {
                assert_eq!(m.key(0x37, true, down), vec![Action::Key {
                    code: if alt { 21 } else { 20 }, down, flags,
                }]);
            }
        }
    }
}

#[test]
fn simultaneous_buttons_and_wheel_keep_all_transitions() {
    use ironrdp_pdu::input::{mouse::PointerFlags as F, MousePdu};
    use ironrdp_server::{MouseEvent::*, RdpServerInputHandler};
    let mut log = PointerLog::default();
    let buttons = F::LEFT_BUTTON | F::RIGHT_BUTTON;
    for flags in [buttons | F::DOWN, buttons | F::VERTICAL_WHEEL] {
        log.mouse_pdu(MousePdu { flags, x_position: 12, y_position: 18,
            number_of_wheel_rotation_units: if flags.contains(F::DOWN) { 0 } else { 120 } });
    }
    assert!(matches!(log.0.as_slice(), [
        Move { x: 12, y: 18 }, LeftPressed, RightPressed,
        Move { x: 12, y: 18 }, LeftReleased, RightReleased, VerticalScroll { value: 120 }
    ]));
}

#[test]
fn unicode_ctrl_edits_follow_scancode_rules_even_when_ctrl_releases_first() {
    for (letter, code) in [('a',0), ('C',8), ('x',7), ('V',9), ('z',6), ('y',6)] {
        let mut m = KeyMapper::new(Config::default());
        m.key(0x1d, false, true);
        let flags = if letter == 'y' { COMMAND | SHIFT } else { COMMAND };
        assert_eq!(m.unicode(letter as u16, true), vec![Action::Key { code, down: true, flags }]);
        m.key(0x1d, false, false);
        assert!(matches!(m.unicode(letter as u16, false).as_slice(),
            [Action::Key { code: released, down: false, .. }] if *released == code));
        assert!(matches!(m.unicode(letter as u16, true).as_slice(), [Action::Unicode { flags: 0, .. }]));
    }
}

#[test]
fn unicode_shortcuts_match_physical_keys_in_apps_and_terminals() {
    for (keys, base) in [("qwertyuiop", 0x10), ("asdfghjkl", 0x1e), ("zxcvbnm", 0x2c), ("1234567890", 2)] {
        for (offset, ch) in keys.bytes().enumerate() {
            for terminal in [false, true] {
                for shift in [false, true] {
                    let mut a = KeyMapper::new(Config::default());
                    let mut b = KeyMapper::new(Config::default());
                    for mapper in [&mut a, &mut b] {
                        mapper.set_terminal_mode(terminal);
                        mapper.key(0x1d, false, true);
                        if shift { mapper.key(0x2a, false, true); }
                    }
                    for down in [true, false] {
                        let letter = if shift && down { ch.to_ascii_uppercase() } else { ch };
                        assert_eq!(a.unicode(letter.into(), down), b.key(base + offset as u8, false, down));
                        if down {
                            a.key(0x1d, false, false);
                            b.key(0x1d, false, false);
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn rapid_make_only_ime_and_alias_pairs() {
    let mut m = KeyMapper::new(Config::default());
    for _ in 0..32 {
        assert_eq!(m.key(0xf2,true,true), vec![Action::ToggleInputSource]);
        assert!(m.key(0x72,false,true).is_empty());
    }
}

#[test]
fn held_edit_keys_follow_live_ctrl_and_shift() {
    for (scan,ext,code,modified) in [(0x4b,true,123,OPTION),(0x4d,true,124,OPTION),
        (0x0e,false,51,OPTION),(0x53,true,117,OPTION),(0x0f,false,48,CONTROL)] {
        let mut m = KeyMapper::new(Config::default());
        for (modifier,down,flags) in [(0x1d,true,modified),(0x2a,true,modified|SHIFT),
            (0x1d,false,SHIFT),(0x2a,false,0),(0x1d,true,modified)] {
            m.key(modifier,false,down);
            assert_eq!(m.key(scan,ext,true),vec![Action::Key {code,down:true,flags}]);
        }
    }
}

#[test]
fn win_spaces_preserves_fresh_presses_but_not_repeat_floods() {
    let mut m = KeyMapper::new(Config::default());
    m.key(0x5b,true,true);
    for i in 0..100 {
        let (scan,code) = if i%2==0 {(0x4b,123)} else {(0x4d,124)};
        assert_eq!(m.key(scan,true,true),vec![Action::Key{code,down:true,flags:CONTROL}]);
        for _ in 0..10 {assert!(m.key(scan,true,true).is_empty());}
        assert_eq!(m.key(scan,true,false),vec![Action::Key{code,down:false,flags:CONTROL}]);
    }
    m.key(0x5b,true,false);
    assert_eq!(m.flags(),0);
}

#[test]
fn desktop_chord_precedes_word_navigation_and_survives_early_modifier_up() {
    for terminal in [false, true] {
        for right in [false, true] {
            let mut m = KeyMapper::new(Config::default());
            m.set_terminal_mode(terminal);
            let win = if right { 0x5c } else { 0x5b };
            for i in 0..100 {
                let (scan, code) = if i % 2 == 0 { (0x4b, 123) } else { (0x4d, 124) };
                m.key(win, true, true);
                m.key(0x1d, right, true);
                assert_eq!(m.key(scan, true, true), vec![Action::Key { code, down: true, flags: CONTROL }]);
                assert!(m.key(scan, true, true).is_empty());
                m.key(0x1d, right, false);
                m.key(win, true, false);
                assert_eq!(m.key(scan, true, false), vec![Action::Key { code, down: false, flags: CONTROL }]);
                assert_eq!(m.flags(), 0);
            }
        }
    }
}

#[test]
fn overlapping_directions_are_not_same_key_autorepeat() {
    let mut m = KeyMapper::new(Config::default());
    m.key(0x5b, true, true);
    for i in 0..32 {
        let (scan,code) = if i%2==0 { (0x4b,123) } else { (0x4d,124) };
        assert_eq!(m.key(scan,true,true),vec![Action::Key{code,down:true,flags:CONTROL}]);
        assert!(m.key(scan,true,true).is_empty());
    }
    m.release_all();
    assert_eq!(m.flags(), 0);
}
