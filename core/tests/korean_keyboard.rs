//! 한국어 키보드 Windows의 mstsc는 Client Core Data의 keyboardType에 8을 보낸다.
//! 원래 ironrdp-pdu는 1~7만 받아서 접속이 "0x904 / 확장 0x7"로 끊겼다 (vendor 패치로 수정).

use ironrdp::pdu::gcc::{ClientCoreData, KeyboardType};

fn client_core_data(keyboard_type: u32) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(&0x0008_0004u32.to_le_bytes()); // version (RDP 5+)
    b.extend_from_slice(&1920u16.to_le_bytes()); // desktopWidth
    b.extend_from_slice(&1080u16.to_le_bytes()); // desktopHeight
    b.extend_from_slice(&0xCA01u16.to_le_bytes()); // colorDepth: 8bpp
    b.extend_from_slice(&0xAA03u16.to_le_bytes()); // SASSequence
    b.extend_from_slice(&0x0412u32.to_le_bytes()); // keyboardLayout: 한국어
    b.extend_from_slice(&22631u32.to_le_bytes()); // clientBuild
    b.extend_from_slice(&[0u8; 32]); // clientName
    b.extend_from_slice(&keyboard_type.to_le_bytes()); // keyboardType
    b.extend_from_slice(&0u32.to_le_bytes()); // keyboardSubType
    b.extend_from_slice(&12u32.to_le_bytes()); // keyboardFunctionKey
    b.extend_from_slice(&[0u8; 64]); // imeFileName
    b
}

#[test]
fn korean_keyboard_type_8_is_accepted() {
    let bytes = client_core_data(8);
    let data: ClientCoreData = ironrdp::core::decode(&bytes).expect("한국어 키보드(8)로 접속이 거부되면 안 됨");
    assert_eq!(data.keyboard_type, KeyboardType::IbmEnhanced);
    assert_eq!(data.keyboard_layout, 0x0412);
}

#[test]
fn normal_keyboard_type_still_decodes() {
    let data: ClientCoreData = ironrdp::core::decode(&client_core_data(4)).unwrap();
    assert_eq!(data.keyboard_type, KeyboardType::IbmEnhanced);
    let data: ClientCoreData = ironrdp::core::decode(&client_core_data(7)).unwrap();
    assert_eq!(data.keyboard_type, KeyboardType::Japanese);
}
