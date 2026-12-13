//! 자체 접속 테스트: 실제 RDP 클라이언트(IronRDP)로 M_RDP 서버에 접속해서
//! TLS + NLA(CredSSP) 인증, 화면 수신, 키 입력 변환까지 확인한다.
//! 입력은 Mac에 주입하지 않고 기록만 한다 (테스트 중 실제 키 입력이 생기지 않음).

use std::io::Write as _;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use ironrdp::connector::{self, ConnectionResult, Credentials as ClientCredentials};
use ironrdp::pdu::gcc::KeyboardType;
use ironrdp::pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use ironrdp::pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp::pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_server::{Credentials, DesktopSize, KeyboardEvent, MouseEvent, RdpServer, RdpServerInputHandler};
use mrdp_core::display::{Cursor, Display, Frame, FrameStore};
use mrdp_core::keymap::{flags, vk, Action, Config, KeyMapper};
use mrdp_core::session::{Callbacks, Session};
use tokio_rustls::rustls;

const W: u16 = 640;
const H: u16 = 400;
const USER: &str = "tester";
const PASS: &str = "correct-horse-1";

/// 받은 키 이벤트를 키 변환 엔진에 통과시켜 결과만 기록한다.
#[derive(Clone)]
struct Recorder {
    mapper: Arc<Mutex<KeyMapper>>,
    actions: Arc<Mutex<Vec<Action>>>,
}

impl RdpServerInputHandler for Recorder {
    fn keyboard(&mut self, event: KeyboardEvent) {
        let mut m = self.mapper.lock().unwrap();
        let out = match event {
            KeyboardEvent::Pressed { code, extended } => m.key(code, extended, true),
            KeyboardEvent::Released { code, extended } => m.key(code, extended, false),
            _ => vec![],
        };
        self.actions.lock().unwrap().extend(out);
    }
    fn mouse(&mut self, _: MouseEvent) {}
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn test_frame() -> Frame {
    // B=0x10, G=0x80, R=0xF0 (주황색) 단색 화면
    let mut data = Vec::with_capacity(usize::from(W) * usize::from(H) * 4);
    for _ in 0..(usize::from(W) * usize::from(H)) {
        data.extend_from_slice(&[0x10, 0x80, 0xF0, 0xFF]);
    }
    Frame { width: W, height: H, stride: usize::from(W) * 4, data: Bytes::from(data) }
}

fn test_cursor() -> Cursor {
    // 반투명 가장자리가 있는 16x16 커서 (macOS 커서처럼 알파가 섞임)
    let mut bgra = Vec::new();
    for y in 0..16u16 {
        for x in 0..16u16 {
            let a = if x <= y { if x == y { 0x80 } else { 0xFF } } else { 0 };
            bgra.extend_from_slice(&[0, 0, 0, a]);
        }
    }
    Cursor { width: 16, height: 16, hot_x: 0, hot_y: 0, bgra }
}

fn start_server(port: u16, recorder: Recorder) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_env("TEST_LOG"))
        .with_test_writer()
        .try_init();
    let dir = std::env::temp_dir().join(format!("mrdp-selftest-{port}"));
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let identity = mrdp_core::tls::load_or_create_identity(&dir).expect("cert");
            let acceptor = identity.make_acceptor().unwrap();
            let store = Arc::new(FrameStore::default());
            store.set_size_hint(DesktopSize { width: W, height: H });
            store.push_frame(test_frame());
            store.push_cursor(test_cursor());
            let session = Arc::new(Session::new(
                Callbacks { ctx: std::ptr::null_mut(), on_ui: None, on_state: None },
                Config::default(),
            ));
            let feeder = Arc::clone(&store);
            // 연결 후에도 프레임이 들어오도록 주기적으로 같은 화면을 넣는다.
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    feeder.push_frame(test_frame());
                }
            });
            let mut server = RdpServer::builder()
                .with_addr(SocketAddr::from(([127, 0, 0, 1], port)))
                .with_hybrid(acceptor, identity.pub_key)
                .with_input_handler(recorder)
                .with_display_handler(Display { store, session, send_cursor_shape: true })
                .build();
            server.set_credentials(Some(Credentials {
                username: USER.into(),
                // 앱은 평문 대신 NT 해시만 저장한다. 그 형식으로 인증되는지 확인.
                password: mrdp_core::nt_hash_secret(PASS),
                domain: None,
            }));
            let _ = mrdp_core::serve(&mut server, SocketAddr::from(([127, 0, 0, 1], port)), Arc::new(tokio::sync::Notify::new())).await;
        });
    });
    // 서버가 포트를 열 때까지 기다린다.
    let deadline = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
}

type Upgraded = ironrdp_blocking::Framed<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>;

fn client_config(username: &str, password: &str, codecs: &[&str]) -> connector::Config {
    connector::Config {
        credentials: ClientCredentials::UsernamePassword { username: username.into(), password: password.into() },
        domain: None,
        enable_tls: false,
        enable_credssp: true,
        keyboard_type: KeyboardType::IbmEnhanced,
        keyboard_subtype: 0,
        keyboard_layout: 0x0412, // 한국어
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: connector::DesktopSize { width: W, height: H },
        bitmap: Some(connector::BitmapConfig {
            lossy_compression: false,
            color_depth: 32,
            codecs: ironrdp::pdu::rdp::capability_sets::client_codecs_capabilities(codecs).unwrap(),
        }),
        client_build: 0,
        client_name: "mrdp-selftest".into(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".into(),
        platform: MajorPlatformType::WINDOWS,
        enable_server_pointer: true,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        compression_type: None,
        pointer_software_rendering: false,
        multitransport_flags: None,
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 0,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
    }
}

fn connect(port: u16, username: &str, password: &str, codecs: &[&str]) -> anyhow::Result<(ConnectionResult, Upgraded)> {
    let tcp = TcpStream::connect(("127.0.0.1", port))?;
    tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
    let client_addr = tcp.local_addr()?;
    let mut framed = ironrdp_blocking::Framed::new(tcp);
    let mut connector = connector::ClientConnector::new(client_config(username, password, codecs), client_addr);
    let should_upgrade = ironrdp_blocking::connect_begin(&mut framed, &mut connector)?;
    let stream = framed.into_inner_no_leftover();

    #[allow(deprecated)]
    let mut cfg = rustls::client::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(danger::NoVerify))
        .with_no_client_auth();
    cfg.resumption = rustls::client::Resumption::disabled();
    let conn = rustls::ClientConnection::new(Arc::new(cfg), "localhost".try_into()?)?;
    let mut tls = rustls::StreamOwned::new(conn, stream);
    tls.flush()?;
    let cert = tls.conn.peer_certificates().and_then(|c| c.first()).cloned().expect("cert");
    let pub_key = {
        use x509_cert::der::Decode as _;
        let c = x509_cert::Certificate::from_der(&cert)?;
        c.tbs_certificate.subject_public_key_info.subject_public_key.as_bytes().unwrap().to_owned()
    };

    let upgraded = ironrdp_blocking::mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed = ironrdp_blocking::Framed::new(tls);
    let mut net = sspi::network_client::reqwest_network_client::ReqwestNetworkClient;
    let result = ironrdp_blocking::connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut net,
        "localhost".into(),
        pub_key,
        None,
    )?;
    Ok((result, framed))
}

fn stage(r: &ConnectionResult) -> ActiveStage {
    ActiveStageBuilder {
        static_channels: Default::default(),
        user_channel_id: r.user_channel_id,
        io_channel_id: r.io_channel_id,
        message_channel_id: r.message_channel_id,
        share_id: r.share_id,
        compression_type: r.compression_type,
        enable_server_pointer: r.enable_server_pointer,
        pointer_software_rendering: r.pointer_software_rendering,
    }
    .build()
}

/// 화면을 받다가 (10,10) 픽셀이 테스트 색이 되면 true
fn wait_for_image(stage: &mut ActiveStage, framed: &mut Upgraded, image: &mut DecodedImage) -> bool {
    let mut got_pointer = false;
    let mut got_image = false;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut pdus = 0;
    let mut last = [0u8; 4];
    while Instant::now() < deadline {
        let (action, payload) = match framed.read_pdu() {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => panic!("read: {e}"),
        };
        for out in stage.process(image, action, &payload).expect("process") {
            match out {
                ActiveStageOutput::ResponseFrame(f) => framed.write_all(&f).unwrap(),
                ActiveStageOutput::PointerBitmap(p) => {
                    assert_eq!((p.width, p.height), (16, 16), "커서 크기");
                    got_pointer = true;
                }
                _ => {}
            }
        }
        pdus += 1;
        let w = usize::from(image.width());
        let px = &image.data()[(10 * w + 10) * 4..(10 * w + 10) * 4 + 4];
        last.copy_from_slice(px);
        let near = |a: u8, b: u8| a.abs_diff(b) <= 16;
        if near(px[0], 0xF0) && near(px[1], 0x80) && near(px[2], 0x10) {
            got_image = true;
        }
        if got_image && got_pointer {
            return true;
        }
    }
    eprintln!("받은 PDU {pdus}개, 마지막 픽셀 {last:02X?}, 화면 {got_image}, 커서 {got_pointer}");
    false
}

fn key(code: u8, extended: bool, release: bool) -> FastPathInputEvent {
    let mut f = KeyboardFlags::empty();
    if release {
        f |= KeyboardFlags::RELEASE;
    }
    if extended {
        f |= KeyboardFlags::EXTENDED;
    }
    FastPathInputEvent::KeyboardEvent(f, code)
}

/// mstsc가 LAN에서 쓰는 조합: RemoteFX
const MSTSC_RFX: &[&str] = &["remotefx:on", "qoi:off", "qoiz:off"];
/// 코덱 없음: 기본 비트맵 (RemoteFX를 끈 클라이언트)
const PLAIN_BITMAP: &[&str] = &["remotefx:off", "qoi:off", "qoiz:off"];

#[test]
fn remotefx_client() {
    full_session(MSTSC_RFX);
}

#[test]
fn plain_bitmap_client() {
    full_session(PLAIN_BITMAP);
}

fn full_session(codecs: &[&str]) {
    let port = free_port();
    let rec = Recorder {
        mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))),
        actions: Arc::new(Mutex::new(Vec::new())),
    };
    start_server(port, rec.clone());

    let (result, mut framed) = connect(port, USER, PASS, codecs).expect("NLA 접속 실패");
    assert_eq!((result.desktop_size.width, result.desktop_size.height), (W, H));

    let mut image = DecodedImage::new(
        ironrdp::graphics::image_processing::PixelFormat::RgbA32,
        result.desktop_size.width,
        result.desktop_size.height,
    );
    let mut st = stage(&result);
    assert!(wait_for_image(&mut st, &mut framed, &mut image), "서버 화면을 받지 못함");

    // Ctrl+C, Caps Lock, Ctrl+← 를 Windows 스캔코드로 보낸다.
    let events = [
        key(0x1D, false, false), // Ctrl ↓
        key(0x2E, false, false), // C ↓
        key(0x2E, false, true),  // C ↑
        key(0x4B, true, false),  // ← ↓ (Ctrl 누른 채)
        key(0x4B, true, true),   // ← ↑
        key(0x1D, false, true),  // Ctrl ↑
        key(0x3A, false, false), // Caps ↓
        key(0x3A, false, true),  // Caps ↑
    ];
    for out in st.process_fastpath_input(&mut image, &events).unwrap() {
        if let ActiveStageOutput::ResponseFrame(f) = out {
            framed.write_all(&f).unwrap();
        }
    }
    framed.get_inner_mut().0.flush().unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    let expected = vec![
        Action::Modifier { code: vk::COMMAND, down: true, flags: flags::COMMAND },
        Action::Key { code: vk::ANSI_C, down: true, flags: flags::COMMAND },
        Action::Key { code: vk::ANSI_C, down: false, flags: flags::COMMAND },
        Action::Key { code: vk::LEFT, down: true, flags: flags::OPTION },
        Action::Key { code: vk::LEFT, down: false, flags: flags::OPTION },
        Action::Modifier { code: vk::COMMAND, down: false, flags: 0 },
        Action::ToggleInputSource,
    ];
    loop {
        let got = rec.actions.lock().unwrap().clone();
        if got.len() >= expected.len() {
            assert_eq!(got, expected);
            break;
        }
        assert!(Instant::now() < deadline, "키 이벤트가 서버에 도착하지 않음: {got:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn new_connection_takes_over() {
    // 휴대폰이 붙어 있는 동안 PC로 접속하면 PC가 화면을 받아야 한다 (예전엔 검은 화면으로 기다림)
    let port = free_port();
    let rec = Recorder {
        mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))),
        actions: Arc::new(Mutex::new(Vec::new())),
    };
    start_server(port, rec);
    let (r1, mut f1) = connect(port, USER, PASS, MSTSC_RFX).expect("첫 접속");
    let mut img1 = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    assert!(wait_for_image(&mut stage(&r1), &mut f1, &mut img1), "첫 접속 화면");
    // 첫 연결은 열어 둔 채로 두 번째 접속
    let (r2, mut f2) = connect(port, USER, PASS, MSTSC_RFX).expect("두 번째 접속");
    let mut img2 = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    assert!(wait_for_image(&mut stage(&r2), &mut f2, &mut img2), "두 번째 접속도 화면을 받아야 함");
    drop(f1);
}

#[test]
fn wrong_password_is_rejected() {
    let port = free_port();
    let rec = Recorder {
        mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))),
        actions: Arc::new(Mutex::new(Vec::new())),
    };
    start_server(port, rec);
    assert!(connect(port, USER, "wrong-password", MSTSC_RFX).is_err(), "틀린 비밀번호로 접속되면 안 됨");
}

mod danger {
    use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use tokio_rustls::rustls::{pki_types, DigitallySignedStruct, Error, SignatureScheme};

    #[derive(Debug)]
    pub(super) struct NoVerify;

    impl ServerCertVerifier for NoVerify {
        fn verify_server_cert(
            &self,
            _: &pki_types::CertificateDer<'_>,
            _: &[pki_types::CertificateDer<'_>],
            _: &pki_types::ServerName<'_>,
            _: &[u8],
            _: pki_types::UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &pki_types::CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &pki_types::CertificateDer<'_>,
            _: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            vec![
                SignatureScheme::RSA_PKCS1_SHA256,
                SignatureScheme::RSA_PKCS1_SHA384,
                SignatureScheme::RSA_PKCS1_SHA512,
                SignatureScheme::RSA_PSS_SHA256,
                SignatureScheme::RSA_PSS_SHA384,
                SignatureScheme::RSA_PSS_SHA512,
                SignatureScheme::ECDSA_NISTP256_SHA256,
                SignatureScheme::ED25519,
            ]
        }
    }
}
