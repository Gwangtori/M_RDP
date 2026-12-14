use ironrdp_pdu::input::{mouse::PointerFlags as F, MousePdu};
use ironrdp_server::MouseEvent;

fn main() {
    for flags in [F::VERTICAL_WHEEL, F::HORIZONTAL_WHEEL, F::MIDDLE_BUTTON_OR_WHEEL | F::DOWN, F::LEFT_BUTTON | F::DOWN] {
        let event = MouseEvent::from(MousePdu {
            flags,
            x_position: 250,
            y_position: 130,
            number_of_wheel_rotation_units: if flags.intersects(F::VERTICAL_WHEEL | F::HORIZONTAL_WHEEL) { 120 } else { 0 },
        });
        eprintln!("{flags:?} -> {event:?}");
    }
}
