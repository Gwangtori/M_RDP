//! Print converted events only. Does not inject input into the Mac.
use ironrdp_pdu::input::{mouse::PointerFlags as F, MousePdu};
use ironrdp_server::{KeyboardEvent, MouseEvent, RdpServerInputHandler};

struct Probe;
impl RdpServerInputHandler for Probe {
    fn keyboard(&mut self, _: KeyboardEvent) {}
    fn mouse(&mut self, event: MouseEvent) { print!(" {event:?}"); }
}
use mrdp_core::keymap::{Config, KeyMapper};

fn main() {
    for terminal in [false, true] {
        let mut keys = KeyMapper::new(Config::default());
        keys.set_terminal_mode(terminal);
        println!("terminal={terminal} PrintScreen {:?}", keys.key(0x37, true, true));
        keys.release_all();
        keys.key(0x38, false, true);
        println!("terminal={terminal} Alt+PrintScreen {:?}", keys.key(0x54, false, true));
    }
    for (x, y) in [(10, 20), (730, 560)] {
        for flags in [F::MOVE, F::MOVE | F::LEFT_BUTTON | F::DOWN] {
            print!("({x},{y}) {flags:?} ->");
            Probe.mouse_pdu(MousePdu {
                flags,
                x_position: x,
                y_position: y,
                number_of_wheel_rotation_units: 0,
            });
            println!();
        }
    }
}
