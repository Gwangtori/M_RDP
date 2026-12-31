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

#[path = "support/nsc.rs"]
mod nsc;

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
            KeyboardEvent::Synchronize(_) => m.release_all(),
            KeyboardEvent::UnicodePressed(ch) => m.unicode(ch, true),
            KeyboardEvent::UnicodeReleased(ch) => m.unicode(ch, false),
        };
        if tracing::enabled!(target: "vm_shortcut", tracing::Level::DEBUG) {
            for action in &out {
                match action {
                    Action::Modifier { .. } | Action::ToggleInputSource | Action::ToggleCapsLock =>
                        tracing::debug!(target: "vm_shortcut", ?action),
                    Action::Key { code: 8 | 48, down: true, flags } =>
                        tracing::debug!(target: "vm_shortcut", flags, "C or Tab"),
                    _ => {}
                }
            }
        }
        self.actions.lock().unwrap().extend(out);
    }
    fn mouse(&mut self, event: MouseEvent) {
        tracing::debug!(target: "vm_pointer", ?event);
    }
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

thread_local! {
    /// 이 스레드에서 다음에 띄우는 서버에 붙일 클립보드
    static CLIPBOARD: std::cell::Cell<Option<Arc<mrdp_core::clipboard::ClipboardHub>>> = const { std::cell::Cell::new(None) };
    /// 다음에 접속하는 클라이언트가 그래픽 채널을 쓴다고 알린다. 안쪽이 `None`이면 알리기만 하고 열지 않는다.
    static CLIENT_GFX: std::cell::Cell<Option<Option<LateGfx>>> = const { std::cell::Cell::new(None) };
    /// 이 스레드에서 다음에 접속하는 클라이언트의 클립보드
    static CLIENT_CLIP: std::cell::Cell<Option<Arc<Mutex<ClientClip>>>> = const { std::cell::Cell::new(None) };
}

fn start_server(port: u16, recorder: Recorder) {
    start_with_frame(port, recorder, test_frame(), true);
}

fn start_with_frame(port: u16, recorder: Recorder, frame: Frame, repeat: bool)
    -> tokio::sync::mpsc::UnboundedSender<ironrdp_server::ServerEvent>
{
    let hint = DesktopSize { width: frame.width, height: frame.height };
    start_with_hint(port, recorder, frame, repeat, hint)
}

fn start_with_hint(port: u16, recorder: impl RdpServerInputHandler + 'static, frame: Frame, repeat: bool, hint: DesktopSize)
    -> tokio::sync::mpsc::UnboundedSender<ironrdp_server::ServerEvent>
{
    start_with_store(port, recorder, frame, repeat, hint, Arc::new(FrameStore::default()))
}

fn start_with_store(port: u16, recorder: impl RdpServerInputHandler + 'static, frame: Frame,
                    repeat: bool, hint: DesktopSize, store: Arc<FrameStore>)
    -> tokio::sync::mpsc::UnboundedSender<ironrdp_server::ServerEvent>
{
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_env("TEST_LOG"))
        .with_test_writer()
        .try_init();
    let dir = std::env::temp_dir().join(format!("mrdp-selftest-{port}"));
    let clip_hub = CLIPBOARD.take();
    let clip = move || clip_hub.map(|hub| Box::new(mrdp_core::clipboard::Factory {
        hub, sink: Arc::new(|_, _| {}), image_sink: Some(Arc::new(|_, _| {})),
    }) as Box<dyn ironrdp_server::CliprdrServerFactory>);
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let identity = mrdp_core::tls::load_or_create_identity(&dir).expect("cert");
            let acceptor = identity.make_acceptor().unwrap();
            store.set_size_hint(hint);
            if hint.width == 1800 && hint.height == 1169 {
                store.set_backing_scale(2.0);
            }
            store.push_frame(frame.clone());
            store.push_cursor(test_cursor());
            let session = Arc::new(Session::new(
                Callbacks { ctx: std::ptr::null_mut(), on_ui: None, on_keys: None, on_state: None },
                Config::default(),
            ));
            let feeder = Arc::clone(&store);
            // 연결 후에도 프레임이 들어오도록 주기적으로 같은 화면을 넣는다.
            tokio::spawn(async move {
                if !repeat { return; }
                loop {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    feeder.push_frame(frame.clone());
                }
            });
            let mut server = RdpServer::builder()
                .with_addr(SocketAddr::from(([127, 0, 0, 1], port)))
                .with_hybrid(acceptor, identity.pub_key)
                .with_input_handler(recorder)
                .with_display_handler(Display { store, session, send_cursor_shape: true })
                .with_honor_client_desktop_size(true)
                .with_bitmap_codecs(mrdp_core::server_codecs())
                .with_cliprdr_factory(clip())
                .build();
            server.set_credentials(Some(Credentials {
                username: USER.into(),
                // 앱은 평문 대신 NT 해시만 저장한다. 그 형식으로 인증되는지 확인.
                password: mrdp_core::nt_hash_secret(PASS),
                domain: None,
            }));
            tx.send(server.event_sender().clone()).unwrap();
            let _ = mrdp_core::serve(&mut server, SocketAddr::from(([127, 0, 0, 1], port)), Arc::new(tokio::sync::Notify::new())).await;
        });
    });
    // 서버가 포트를 열 때까지 기다린다.
    let deadline = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
    rx.recv_timeout(Duration::from_secs(2)).expect("event sender")
}

type Upgraded = ironrdp_blocking::Framed<Tls>;

/// 시험용 클라이언트는 그래픽 채널을 쓴다고 알리지 않는다. mstsc처럼 알리게 하려면 (`announce`)
/// 접속 요청의 Client Core Data에서 earlyCapabilityFlags에 표시를 넣는다.
struct Tls {
    inner: rustls::StreamOwned<rustls::ClientConnection, TcpStream>,
    announce: bool,
    /// 서버가 알린 입력 기능 (TS_INPUT_CAPABILITYSET의 inputFlags)
    input_flags: Option<u16>,
}
impl std::io::Read for Tls {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if self.input_flags.is_none() {
            // 종류 13, 길이 88
            self.input_flags = buf[..n].windows(6).find(|w| w.starts_with(&[13, 0, 88, 0]))
                .map(|w| u16::from_le_bytes([w[4], w[5]]));
        }
        Ok(n)
    }
}
impl std::io::Write for Tls {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.announce {
            const FLAGS: usize = 144;
            let core = (0..buf.len().saturating_sub(FLAGS + 2)).find(|&i| buf[i..].starts_with(&[0x01, 0xC0])
                && (FLAGS + 2..=300).contains(&usize::from(u16::from_le_bytes([buf[i + 2], buf[i + 3]]))));
            if let Some(i) = core {
                self.announce = false;
                let mut changed = buf.to_vec();
                changed[i + FLAGS + 1] |= 0x01; // SUPPORT_DYN_VC_GFX_PROTOCOL = 0x0100
                self.inner.write_all(&changed)?;
                return Ok(buf.len());
            }
        }
        self.inner.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> { self.inner.flush() }
}

fn client_config(username: &str, password: &str, codecs: &[&str], size: (u16, u16)) -> connector::Config {
    client_config_with(username, password, ironrdp::pdu::rdp::capability_sets::client_codecs_capabilities(codecs).unwrap(), size)
}

fn client_config_with(
    username: &str,
    password: &str,
    codecs: ironrdp::pdu::rdp::capability_sets::BitmapCodecs,
    size: (u16, u16),
) -> connector::Config {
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
        desktop_size: connector::DesktopSize { width: size.0, height: size.1 },
        bitmap: Some(connector::BitmapConfig {
            lossy_compression: false,
            color_depth: 32,
            codecs,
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
    connect_sized(port, username, password, codecs, (W, H))
}

fn connect_sized(port: u16, username: &str, password: &str, codecs: &[&str], size: (u16, u16)) -> anyhow::Result<(ConnectionResult, Upgraded)> {
    connect_config(port, client_config(username, password, codecs, size))
}

fn connect_config(port: u16, config: connector::Config) -> anyhow::Result<(ConnectionResult, Upgraded)> {
    let tcp = TcpStream::connect(("127.0.0.1", port))?;
    tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
    let client_addr = tcp.local_addr()?;
    let mut framed = ironrdp_blocking::Framed::new(tcp);
    let mut connector = connector::ClientConnector::new(config, client_addr);
    if let Some(state) = CLIENT_CLIP.take() {
        connector.attach_static_channel(ironrdp_cliprdr::CliprdrClient::new(Box::new(ClientClipBackend(state))));
    }
    let gfx = CLIENT_GFX.take();
    let announce = gfx.is_some();
    if let Some(gfx) = gfx {
        let dvc = ironrdp_dvc::DrdynvcClient::new();
        connector.attach_static_channel(match gfx { Some(gfx) => dvc.with_dynamic_channel(gfx), None => dvc });
    }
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
    let mut framed = ironrdp_blocking::Framed::new(Tls { inner: tls, announce, input_flags: None });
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

fn stage(r: &ConnectionResult) -> ActiveStage { stage_from(r, Default::default()) }

/// 접속할 때 붙인 채널까지 처리한다.
fn stage_with_channels(r: &mut ConnectionResult) -> ActiveStage {
    let channels = std::mem::take(&mut r.static_channels);
    stage_from(r, channels)
}

fn stage_from(r: &ConnectionResult, static_channels: ironrdp_svc::StaticChannelSet) -> ActiveStage {
    ActiveStageBuilder {
        static_channels,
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

    // 스캔코드와 유니코드를 섞어 보낸 뒤 Ctrl 해제 후 한글도 확인한다.
    let events = [
        key(0x1D, false, false), // Ctrl ↓
        key(0x2E, false, false), // C ↓
        key(0x2E, false, true),  // C ↑
        key(0x2C, false, false), // Z ↓
        key(0x2C, false, true),  // Z ↑
        FastPathInputEvent::UnicodeKeyboardEvent(KeyboardFlags::empty(), 'v' as u16),
        FastPathInputEvent::UnicodeKeyboardEvent(KeyboardFlags::RELEASE, 'v' as u16),
        key(0x4B, true, false),  // ← ↓ (Ctrl 누른 채)
        key(0x4B, true, true),   // ← ↑
        key(0x1D, false, true),  // Ctrl ↑
        FastPathInputEvent::UnicodeKeyboardEvent(KeyboardFlags::empty(), '한' as u16),
        FastPathInputEvent::UnicodeKeyboardEvent(KeyboardFlags::RELEASE, '한' as u16),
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
        Action::Key { code: vk::ANSI_Z, down: true, flags: flags::COMMAND },
        Action::Key { code: vk::ANSI_Z, down: false, flags: flags::COMMAND },
        Action::Key { code: vk::ANSI_V, down: true, flags: flags::COMMAND },
        Action::Key { code: vk::ANSI_V, down: false, flags: flags::COMMAND },
        Action::Key { code: vk::LEFT, down: true, flags: flags::OPTION },
        Action::Key { code: vk::LEFT, down: false, flags: flags::OPTION },
        Action::Modifier { code: vk::COMMAND, down: false, flags: 0 },
        Action::Unicode { ch: '한', down: true, flags: 0 },
        Action::Unicode { ch: '한', down: false, flags: 0 },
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

/// mstsc·안드로이드는 접속 직후 첫 화면을 버리는 일이 있다. 그래도 화면이
/// 바뀌지 않은 곳까지 몇 초 안에 다시 와야 한다 (예전엔 영영 검게 남았음).
#[test]
fn whole_screen_is_resent_after_client_drops_first_frames() {
    whole_screen_resent(MSTSC_RFX);
}

/// 코덱이 없는 클라이언트(폰 RDP 앱): 압축 비트맵으로도 화면 전체가 와야 한다.
#[test]
fn whole_screen_is_resent_plain_bitmap() {
    whole_screen_resent(PLAIN_BITMAP);
}

fn whole_screen_resent(codecs: &[&str]) {
    let port = free_port();
    let rec = Recorder {
        mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))),
        actions: Arc::new(Mutex::new(Vec::new())),
    };
    start_server(port, rec);
    let (result, mut framed) = connect(port, USER, PASS, codecs).expect("NLA 접속 실패");
    let fmt = ironrdp::graphics::image_processing::PixelFormat::RgbA32;
    let (w, h) = (result.desktop_size.width, result.desktop_size.height);
    let mut st = stage(&result);

    // 처음 받은 화면은 버린다 (아직 화면을 그릴 준비가 안 된 클라이언트 흉내).
    let mut thrown = DecodedImage::new(fmt, w, h);
    assert!(wait_for_image(&mut st, &mut framed, &mut thrown), "첫 화면을 받지 못함");

    // 새 빈 화면에 그 뒤로 오는 것만 그린다. 서버 화면은 그동안 그대로다.
    let mut image = DecodedImage::new(fmt, w, h);
    let deadline = Instant::now() + Duration::from_secs(6);
    let lit = |img: &DecodedImage| {
        img.data().chunks_exact(4).filter(|p| p[0] > 0xC0 && p[1] > 0x60).count() * 100
            / (usize::from(w) * usize::from(h))
    };
    while Instant::now() < deadline && lit(&image) < 99 {
        let (action, payload) = match framed.read_pdu() {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => panic!("read: {e}"),
        };
        for out in st.process(&mut image, action, &payload).expect("process") {
            if let ActiveStageOutput::ResponseFrame(f) = out {
                framed.write_all(&f).unwrap();
            }
        }
    }
    assert!(lit(&image) >= 99, "화면 전체가 다시 오지 않음: {}%만 그려짐", lit(&image));
}

/// 안드로이드 RDP 앱처럼 NSCodec만 지원하는 클라이언트: 서버가 NSCodec으로 압축해 보내고,
/// 클라이언트 방식으로 해독한 화면이 원래 화면과 같아야 한다.
#[test]
fn nscodec_only_client_gets_compressed_screen() {
    check_nsc(false, W, H);
}

#[test]
fn nscodec_static_mobile_recovers_missing_tiles_without_input() {
    check_nsc(true, 1080, 1196);
}

#[test]
fn nscodec_native_qhd_and_uhd() {
    for &(cw, ch, width, height, scale) in DESKTOP_CASES {
        check_nsc_size(false, width, height, (cw, ch), scale, false);
        eprintln!("NSC {cw}x{ch} {scale}% => {width}x{height} complete");
    }
}

fn check_nsc(recovery: bool, width: u16, height: u16) {
    check_nsc_size(recovery, width, height, (width, height), 0, false);
}

#[test]
fn qhd_prefers_fine_chroma_over_image_remotefx() {
    check_nsc_size(false, 2560, 1440, (2560, 1440), 125, true);
}

fn check_nsc_size(recovery: bool, width: u16, height: u16, request: (u16, u16), scale: u32, dual: bool) {
    use ironrdp::pdu::rdp::capability_sets::{BitmapCodecs, Codec, CodecProperty, NsCodec};
    use ironrdp::pdu::fast_path::{FastPathHeader, FastPathUpdate, FastPathUpdatePdu, Fragmentation};
    use ironrdp::pdu::surface_commands::SurfaceCommand;
    use ironrdp_core::{decode_cursor, ReadCursor};

    let port = free_port();
    let rec = Recorder {
        mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))),
        actions: Arc::new(Mutex::new(Vec::new())),
    };

    let (w, h) = (usize::from(width), usize::from(height));
    let store = pc_store();
    store.set_client_size(Some(DesktopSize { width: request.0, height: request.1 }));
    let (left, top, fw, fh) = store.output().unwrap().content;
    let (left, top, fw, fh) = (left as usize, top as usize, fw as usize, fh as usize);
    let expected = |x: usize, y: usize| {
        if recovery {
            let gray = (32 + (x * 17 + y * 31) % 192) as u8;
            [gray; 3]
        } else if x < left || y < top || x >= left + fw || y >= top + fh {
            [0; 3]
        } else if x == left || y == top || x == left + fw - 1 || y == top + fh - 1 {
            [80 + 40 * u8::from(x >= left + fw / 2) + 100 * u8::from(y >= top + fh / 2); 3]
        } else {
            if dual && y < top + 65 {
                [[255, 0, 0], [0, 0, 255], [255, 255, 255], [0, 0, 0]][x % 4]
            } else {
                [0xF0u8, 0x80, 0x10]
            }
        }
    };
    let stride = (w * 4 + 63) & !63;
    let mut data = vec![0; stride * h];
    for y in 0..h {
        for x in 0..w {
            let [r, g, b] = expected(x, y);
            let off = y * stride + x * 4;
            data[off..off + 4].copy_from_slice(&[b, g, r, 255]);
        }
    }
    let wire_store = Arc::new(FrameStore::default());
    let events = start_with_store(port, rec, Frame { width, height, stride, data: data.into() },
        false, DesktopSize { width, height }, wire_store.clone());
    let mut first_ready = false;
    let mut second = false;
    let mut marked = None;
    let mut tiles = 0;
    const NSC_ID: u8 = 1;
    let mut codecs = BitmapCodecs(vec![Codec {
        id: NSC_ID,
        property: CodecProperty::NsCodec(NsCodec {
            is_dynamic_fidelity_allowed: true,
            is_subsampling_allowed: true,
            color_loss_level: 3,
        }),
    }]);
    if dual {
        let rfx = ironrdp::pdu::rdp::capability_sets::client_codecs_capabilities(MSTSC_RFX).unwrap();
        let CodecProperty::RemoteFx(caps) = rfx.0.into_iter().next().unwrap().property else { panic!() };
        codecs.0.push(Codec { id: 5, property: CodecProperty::ImageRemoteFx(caps) });
    }
    let mut config = client_config_with(USER, PASS, codecs, request);
    config.desktop_scale_factor = scale;
    let (res, mut framed) = connect_config(port, config).expect("NLA 접속 실패");
    assert_eq!((res.desktop_size.width, res.desktop_size.height), (width, height));
    let mut image = vec![[0u8; 3]; w * h];
    let mut marker_client = dual.then(|| (stage(&res), DecodedImage::new(
        ironrdp::graphics::image_processing::PixelFormat::RgbA32, width, height,
    )));
    let mut nsc_bytes = 0usize;
    let mut other_codecs = vec![];
    let mut partial: Vec<u8> = vec![];
    let mut manual_requested = false;
    let mut passes = 0;
    let mut max_payload = 0;
    let mut complete = false;
    let deadline = Instant::now() + Duration::from_secs(9);
    while Instant::now() < deadline && !complete {
        let (action, payload) = match framed.read_pdu() {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(e) => panic!("read: {e}"),
        };
        if action != ironrdp::pdu::Action::FastPath {
            continue;
        }
        let mut cur = ReadCursor::new(&payload);
        let _hdr: FastPathHeader = decode_cursor(&mut cur).unwrap();
        while !cur.is_empty() {
            let upd: FastPathUpdatePdu<'_> = decode_cursor(&mut cur).unwrap();
            let data: Vec<u8> = match upd.fragmentation {
                Fragmentation::Single => upd.data.to_vec(),
                Fragmentation::First | Fragmentation::Next => {
                    partial.extend_from_slice(upd.data);
                    continue;
                }
                Fragmentation::Last => {
                    partial.extend_from_slice(upd.data);
                    std::mem::take(&mut partial)
                }
            };
            let Ok(FastPathUpdate::SurfaceCommands(cmds)) = FastPathUpdate::decode_with_code(&data, upd.update_code) else {
                continue;
            };
            for cmd in cmds {
                use ironrdp::pdu::surface_commands::FrameAction;
                // Exercise the client ACK encoder on the actual fast-path marker PDUs.
                if let (Some((client, screen)), SurfaceCommand::FrameMarker(m)) = (&mut marker_client, &cmd) {
                    let mut replies = 0;
                    for out in client.process(screen, action, &payload).unwrap() {
                        if let ActiveStageOutput::ResponseFrame(reply) = out {
                            if !reply.is_empty() {
                                assert_eq!(reply.get(reply.len()-4..), Some(&m.frame_id.unwrap().to_le_bytes()[..]));
                                framed.write_all(&reply).unwrap();
                                replies += 1;
                            }
                        }
                    }
                    assert_eq!(replies, usize::from(m.frame_action == FrameAction::End));
                }
                if dual && !second {
                    if let SurfaceCommand::FrameMarker(m) = &cmd {
                        assert_eq!(m.frame_id, Some(1));
                        if m.frame_action == FrameAction::Begin {
                            assert!(marked.replace(1).is_none());
                        } else {
                            assert!(first_ready && marked.take() == Some(1));
                            second = true;
                            wire_store.push_frame(Frame { width, height, stride, data: vec![64; stride*h].into() });
                        }
                        continue;
                    }
                    assert_eq!(marked, Some(1));
                }
                if second {
                    match cmd {
                        SurfaceCommand::FrameMarker(m) if m.frame_action == FrameAction::Begin => {
                            assert!(marked.is_none());
                            assert_eq!(m.frame_id, Some(2));
                            marked = m.frame_id;
                        }
                        SurfaceCommand::FrameMarker(m) => {
                            assert!(marked.is_some() && m.frame_id == marked);
                            assert!(tiles > 1 && image.iter().all(|p| *p == [64;3]));
                            eprintln!("QHD 125%: {tiles} NSCodec updates in one frame {:?}", marked);
                            complete = true;
                        }
                        SurfaceCommand::SetSurfaceBits(bits) => {
                            assert!(marked.is_some(), "surface update before BEGIN");
                            let e = &bits.extended_bitmap_data;
                            let (bw,bh) = (usize::from(e.width),usize::from(e.height));
                            let px = nsc::decode(e.data,bw,bh);
                            for y in 0..bh {
                                let i = (usize::from(bits.destination.top)+y)*w + usize::from(bits.destination.left);
                                image[i..i+bw].copy_from_slice(&px[y*bw..(y+1)*bw]);
                            }
                            tiles += 1;
                        }
                        _ => panic!("unexpected command"),
                    }
                    continue;
                }
                let (SurfaceCommand::SetSurfaceBits(bits) | SurfaceCommand::StreamSurfaceBits(bits)) = cmd else { continue };
                let e = &bits.extended_bitmap_data;
                if e.codec_id != NSC_ID {
                    other_codecs.push(e.codec_id);
                    continue;
                }
                assert_eq!(e.data[16], 1, "동적 화질 지원 시 최소 색 손실");
                nsc_bytes += e.data.len();
                let (bw, bh) = (usize::from(e.width), usize::from(e.height));
                let px = nsc::decode(e.data, bw, bh);
                let (x0, y0) = (usize::from(bits.destination.left), usize::from(bits.destination.top));
                max_payload = max_payload.max(data.len());
                if (x0, y0) == (0, 0) { passes += 1; }
                // 첫 세 번은 가운데 영역을 버린다. 캡처도 마우스 입력도 더 없다.
                for y in 0..bh {
                    if recovery && passes <= 3 && (480..672).contains(&(y0 + y)) { continue; }
                    for x in 0..bw {
                        image[(y0 + y) * w + x0 + x] = px[y * bw + x];
                    }
                }
                if x0 + bw == w && y0 + bh == h {
                    complete = image.iter().enumerate().all(|(i, p)| {
                        let want = expected(i % w, i / w);
                        (0..3).all(|c| p[c].abs_diff(want[c]) <= if recovery { 0 } else { 2 })
                    });
                    if dual && complete {
                        // Transition to a completely different desktop. Wait for
                        // the matching END before considering it presentable.
                        first_ready = true;
                        complete = false;
                    }
                    if recovery && complete && !manual_requested {
                        assert_eq!(passes, 4, "초기 전송과 두 번의 재전송 이후 띠 복구가 필요함");
                        image.fill([0; 3]);
                        complete = false;
                        manual_requested = true;
                        events.send(ironrdp_server::ServerEvent::RefreshScreen).unwrap();
                    }
                }
            }
        }
    }
    assert!(other_codecs.is_empty(), "unexpected codecs: {other_codecs:?}");
    assert!(complete, "incomplete static screen after {passes} passes, max payload {max_payload}");
    if recovery {
        assert!(manual_requested && passes == 5, "수동 새로 고침 실패");
        assert!(max_payload <= 256 * 1024, "oversized NSCodec update: {max_payload}");
    } else {
        assert!(nsc_bytes < w * h, "압축이 안 됨: {nsc_bytes} 바이트");
    }
}

/// 늦게 열리는 그래픽 채널
struct LateGfx { inner: ironrdp_egfx::client::GraphicsPipelineClient, delay: Duration }
struct GfxFrames(Arc<Mutex<Option<Instant>>>);
impl ironrdp_egfx::client::GraphicsPipelineHandler for GfxFrames {
    fn on_frame_complete(&mut self, _: u32) { self.0.lock().unwrap().get_or_insert_with(Instant::now); }
}
ironrdp_core::impl_as_any!(LateGfx);
impl ironrdp_dvc::DvcClientProcessor for LateGfx {}
impl ironrdp_dvc::DvcProcessor for LateGfx {
    fn channel_name(&self) -> &str { self.inner.channel_name() }
    fn start(&mut self, id: u32) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
        std::thread::sleep(self.delay);
        self.inner.start(id)
    }
    fn process(&mut self, id: u32, payload: &[u8]) -> ironrdp_pdu::PduResult<Vec<ironrdp_dvc::DvcMessage>> {
        self.inner.process(id, payload)
    }
}

fn plain_recorder() -> Recorder {
    Recorder { mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))), actions: Default::default() }
}

/// 옛 방식 화면이 먼저 나가면 mstsc 창이 검게 남는 일이 있었다. 채널이 늦게 열려도 기다려야 한다.
#[test]
fn a_late_graphics_channel_gets_the_first_frame() {
    let port = free_port();
    // 화면이 멈춰 있어도 (새 프레임이 없어도) 들고 있던 화면이 나가야 한다.
    start_with_frame(port, plain_recorder(), test_frame(), false);
    let first = Arc::new(Mutex::new(None));
    let inner = ironrdp_egfx::client::GraphicsPipelineClient::new(Box::new(GfxFrames(Arc::clone(&first))), None);
    CLIENT_GFX.set(Some(Some(LateGfx { inner, delay: Duration::from_millis(1000) })));
    let (mut r, mut framed) = connect(port, USER, PASS, MSTSC_RFX).expect("접속");
    let mut stage = stage_with_channels(&mut r);
    let mut image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    let start = Instant::now();
    while first.lock().unwrap().is_none() {
        assert!(start.elapsed() < Duration::from_millis(2800), "그래픽 채널로 화면이 안 옴");
        let Ok((action, payload)) = framed.read_pdu() else { continue };
        for out in stage.process(&mut image, action, &payload).expect("process") {
            match out {
                ActiveStageOutput::ResponseFrame(f) => framed.write_all(&f).unwrap(),
                ActiveStageOutput::GraphicsUpdate(r) => panic!("옛 방식 화면이 먼저 옴: {r:?}"),
                _ => {}
            }
        }
    }
    assert!(start.elapsed() >= Duration::from_millis(900), "채널이 늦게 열리지 않아 시험이 되지 않음");
}

/// 화면 전체가 계속 바뀌어도, 어느 방식이든 1초에 30Mbps를 넘지 않는다. 한도 가까이는 쓴다.
#[test]
fn the_screen_never_uses_more_than_30_mbps() {
    for graphics in [true, false] {
        let port = free_port();
        let store = Arc::new(FrameStore::default());
        let noise = |mut seed: u32| {
            let mut frame = test_frame();
            frame.data = (0..frame.data.len()).map(|_| {
                seed ^= seed << 13; seed ^= seed >> 17; seed ^= seed << 5;
                (seed >> 24) as u8
            }).collect::<Vec<u8>>().into();
            frame
        };
        let frames = [noise(1), noise(2), noise(3)];
        start_with_store(port, plain_recorder(), frames[0].clone(), false, DesktopSize { width: W, height: H }, Arc::clone(&store));
        let first = Arc::new(Mutex::new(None));
        if graphics {
            let inner = ironrdp_egfx::client::GraphicsPipelineClient::new(Box::new(GfxFrames(Arc::clone(&first))), None);
            CLIENT_GFX.set(Some(Some(LateGfx { inner, delay: Duration::ZERO })));
        }
        let (mut r, mut framed) = connect(port, USER, PASS, MSTSC_RFX).expect("접속");
        std::thread::spawn(move || for n in 0..360 {
            store.push_frame(frames[n % 3].clone());
            std::thread::sleep(Duration::from_millis(16));
        });
        let mut stage = stage_with_channels(&mut r);
        let mut image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
        let start = Instant::now();
        let mut got = Vec::new();
        while start.elapsed() < Duration::from_secs(5) {
            let Ok((action, payload)) = framed.read_pdu() else { continue };
            got.push((start.elapsed().as_secs_f64(), payload.len()));
            for out in stage.process(&mut image, action, &payload).expect("process") {
                if let ActiveStageOutput::ResponseFrame(f) = out { framed.write_all(&f).unwrap(); }
            }
        }
        let peak = got.iter().map(|&(from, _)| got.iter().filter(|g| g.0 >= from && g.0 < from + 1.0).map(|g| g.1).sum::<usize>())
            .max().unwrap() as f64 * 8.0 / 1e6;
        println!("그래픽 채널 {graphics}: 1초 최고 {peak:.1}Mbps, 모두 {:.1}MB", got.iter().map(|g| g.1).sum::<usize>() as f64 / 1e6);
        assert_eq!(first.lock().unwrap().is_some(), graphics);
        assert!((15.0..=30.0).contains(&peak), "{peak}");
    }
}

/// 쓴다고 알려 놓고 채널을 열지 않아도 검은 화면으로 남지 않는다.
#[test]
fn a_missing_graphics_channel_falls_back() {
    let port = free_port();
    start_with_frame(port, plain_recorder(), test_frame(), false);
    CLIENT_GFX.set(Some(None));
    let start = Instant::now();
    let (mut r, mut framed) = connect(port, USER, PASS, MSTSC_RFX).expect("접속");
    let mut image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    assert!(wait_for_image(&mut stage_with_channels(&mut r), &mut framed, &mut image), "화면이 끝내 안 옴");
    let took = start.elapsed();
    assert!((2900..6000).contains(&took.as_millis()), "{took:?}");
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


/// 실제로 돌고 있는 앱에 접속해서 받은 화면을 확인한다 (수동: LIVE_USER, LIVE_PASS)
#[test]
#[ignore]
fn live_app() {
    let user = std::env::var("LIVE_USER").unwrap();
    let pass = std::env::var("LIVE_PASS").unwrap();
    let (r, mut f) = connect_sized(3389, &user, &pass, MSTSC_RFX, (2560, 1440)).expect("접속");
    eprintln!("desktop {:?}", (r.desktop_size.width, r.desktop_size.height));
    let mut st = stage(&r);
    let mut image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, r.desktop_size.width, r.desktop_size.height);
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut pdus = 0;
    let mut kinds = std::collections::BTreeMap::new();
    while Instant::now() < deadline {
        let (action, payload) = match f.read_pdu() {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut => continue,
            Err(e) => { eprintln!("read err {e}"); break }
        };
        pdus += 1;
        match st.process(&mut image, action, &payload) {
            Ok(outs) => for out in outs {
                let k = format!("{:?}", std::mem::discriminant(&out));
                *kinds.entry(k).or_insert(0) += 1;
                if let ActiveStageOutput::ResponseFrame(fr) = out { f.write_all(&fr).unwrap(); }
            },
            Err(e) => { eprintln!("process err {e:?}"); }
        }
    }
    let d = image.data();
    let lit = d.chunks(4).step_by(97).filter(|p| p[0] > 12 || p[1] > 12 || p[2] > 12).count();
    let total = d.len() / 4 / 97;
    eprintln!("pdus {pdus}, outputs {kinds:?}, lit {}%", lit * 100 / total.max(1));
    let mut ppm = format!("P6 {} {} 255\n", image.width(), image.height()).into_bytes();
    for p in d.chunks(4) { ppm.extend_from_slice(&p[..3]); }
    std::fs::write(std::env::var("LIVE_OUT").unwrap(), ppm).unwrap();
}

// The same layout and transport as the app, with a deterministic desktop and
// a recording input handler. No capture, clipboard or Mac input injection.
fn pc_pattern(layout: mrdp_core::display::Layout) -> Frame {
    let DesktopSize { width, height } = layout.capture;
    let stride = usize::from(width) * 4;
    let mut data = vec![0u8; stride * usize::from(height)];
    let (x0, y0, w, h) = layout.content;
    for y in 0..h {
        for x in 0..w {
            let offset = usize::from(y + y0) * stride + usize::from(x + x0) * 4;
            let color = if x < 6 || x >= w - 6 || y < 6 || y >= h - 6 {
                [48, 224, 56, 255]
            } else if (x / 64 + y / 64) % 2 == 0 {
                [222, 146, 78, 255]
            } else {
                [90, 180, 240, 255]
            };
            data[offset..offset+4].copy_from_slice(&color);
        }
    }
    Frame { width, height, stride, data: data.into() }
}

fn pc_store() -> Arc<FrameStore> {
    let store = Arc::new(FrameStore::default());
    store.set_size_hint(DesktopSize { width: 1800, height: 1169 });
    store.set_backing_scale(2.0);
    store.set_fill_height(false);
    store
}

// Requested size, negotiated size, desktop scale percentage.
const DESKTOP_CASES: &[(u16, u16, u16, u16, u32)] = &[
    (1024, 768, 1024, 768, 100),
    (1080, 1196, 1080, 1196, 200),
    (1080, 1920, 1080, 1920, 150),
    (1280, 720, 1280, 720, 100),
    (1364, 768, 1364, 768, 125),
    (1366, 768, 1366, 768, 125),
    (1440, 900, 1440, 900, 100),
    (1536, 864, 1536, 864, 125),
    (1732, 1074, 1732, 1074, 125),
    (1920, 1080, 1920, 1080, 100),
    (1920, 1080, 1920, 1080, 125),
    (1920, 1200, 1920, 1200, 125),
    (2256, 1504, 2256, 1504, 150),
    (2560, 1440, 2560, 1440, 100),
    (2560, 1440, 2560, 1440, 125),
    (2560, 1600, 2560, 1600, 150),
    (2880, 1800, 2880, 1800, 200),
    (3440, 1440, 3440, 1440, 125),
    (3600, 2338, 3600, 2338, 200),
    (3840, 2160, 3840, 2160, 125),
    (3840, 2160, 3840, 2160, 150),
    (3840, 2160, 3840, 2160, 200),
    (5120, 2880, 3964, 2230, 200),
];

#[test]
fn pc_remote_fx_resolution_and_scale() {
    for &(cw, ch, w, h, scale) in DESKTOP_CASES {
        let store = pc_store();
        store.set_client_size(Some(DesktopSize { width: cw, height: ch }));
        let layout = store.output().unwrap();
        let mut frame = pc_pattern(layout);
        let (left, top, fw, fh) = layout.content;
        assert_eq!(layout.capture, layout.size);
        assert!(left + fw <= w && top + fh <= h);
        assert!((i32::from(w - fw) - 2 * i32::from(left)).abs() <= 3);
        assert!((i32::from(h - fh) - 2 * i32::from(top)).abs() <= 3);
        assert!((f64::from(fw) * 1169.0 / 1800.0 - f64::from(fh)).abs() <= 6.0);
        // Unique corner markers distinguish a crop, mirror or shifted scanline.
        let mut marked = frame.data.to_vec();
        for (index, (x0, y0)) in [(left, top), (left + fw - 24, top),
            (left, top + fh - 24), (left + fw - 24, top + fh - 24)].into_iter().enumerate() {
            for row in y0..y0 + 24 {
                for col in x0..x0 + 24 {
                    let off = usize::from(row) * frame.stride + usize::from(col) * 4;
                    marked[off..off+3].fill(75 + 55 * index as u8);
                }
            }
        }
        frame.data = marked.into();
        let port = free_port();
        let rec = Recorder {
            mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))),
            actions: Arc::new(Mutex::new(Vec::new())),
        };
        // The Mac display differs from the requested desktop before Demand Active.
        start_with_hint(port, rec, frame.clone(), false, DesktopSize { width: 1800, height: 1169 });
        let mut config = client_config(USER, PASS, MSTSC_RFX, (cw, ch));
        config.desktop_scale_factor = scale;
        let (r, mut f) = connect_config(port, config).unwrap();
        let (x, y, width, height) = layout.content;
        assert_eq!(layout.map.point(x.into(), y.into()), (0.0, 0.0));
        let (mx, my) = layout.map.point((x + width / 2).into(), (y + height / 2).into());
        assert!((mx - 900.0).abs() < 1.0 && (my - 584.5).abs() < 1.0);
        let (rx, ry) = layout.map.point(f64::from(w - 1), f64::from(h - 1));
        assert!(1799.0 - rx < layout.map.sx && 1168.0 - ry < layout.map.sy);
        assert_eq!((r.desktop_size.width, r.desktop_size.height), (w,h));
        let mut st = stage(&r);
        for pass in 1..=2 {
            let mut img = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, w, h);
            let started = Instant::now();
            let deadline = started + Duration::from_secs(if cfg!(debug_assertions) { 30 } else { 5 });
            let mut missing = usize::MAX;
            while Instant::now() < deadline && missing > 0 {
                let (action, payload) = f.read_pdu().unwrap();
                for out in st.process(&mut img, action, &payload).unwrap() {
                    match out {
                        ActiveStageOutput::ResponseFrame(bytes) => f.write_all(&bytes).unwrap(),
                        ActiveStageOutput::GraphicsUpdate(_) => {
                            // Avoid scanning millions of pixels for each partial update.
                            // Always compare the complete frame once the last corner arrives.
                            let last = usize::from(top + fh - 1) * frame.stride + usize::from(left + fw - 1) * 4;
                            if img.data()[last + 1] < 64 { continue; }
                            missing = img.data().chunks_exact(4).zip(frame.data.chunks_exact(4))
                                .filter(|(a,b)| (a[1] > 64) != (b[1] > 64)).count();
                        }
                        _ => {}
                    }
                }
            }
            eprintln!("PC {cw}x{ch} {scale}% => {w}x{h}, content {:?}, pass {pass}, missing={missing}, elapsed={:?}", layout.content, started.elapsed());
            assert_eq!(missing, 0);
            let check = |col: u16, row: u16| {
                let off = usize::from(row) * frame.stride + usize::from(col) * 4;
                let got = &img.data()[off..off+3];
                let expected = &frame.data[off..off+3];
                assert!(got.iter().zip(expected.iter().rev()).all(|(a,b)| a.abs_diff(*b) <= 45),
                    "{cw}x{ch} edge ({col},{row}) got {got:?}, expected BGR {expected:?}");
            };
            for col in left..left + fw {
                check(col, top + 2);
                check(col, top + fh - 3);
            }
            for row in top..top + fh {
                check(left + 2, row);
                check(left + fw - 3, row);
            }
        }
    }
}

// Opt-in VM probe. Never accesses the host clipboard or posts OS events.
struct VmProbe {
    enabled: bool,
    recorder: Recorder,
    hub: Arc<mrdp_core::clipboard::ClipboardHub>,
    buttons: u8,
    feedback: tokio::sync::watch::Sender<u64>,
}

fn vm_sample() -> Vec<u8> {
    let mut dib = vec![0; 40];
    dib[0] = 40;
    dib[4..8].copy_from_slice(&320u32.to_le_bytes());
    dib[8] = 180;
    dib[12] = 1;
    dib[14] = 24;
    for y in 0..180 {
        for x in 0..320 {
            dib.extend_from_slice(if x >= 160 { &[0,255,255] }
                else if y < 90 { &[255,0,0] } else { &[0,0,255] });
        }
    }
    dib
}

impl RdpServerInputHandler for VmProbe {
    fn keyboard(&mut self, ev: KeyboardEvent) {
        if !self.enabled { return self.recorder.keyboard(ev); }
        match ev {
            KeyboardEvent::Pressed { code: 0x40, .. } => self.hub.set_local_text("M_RDP 한글 43".into()),
            KeyboardEvent::Pressed { code: 0x41, .. } => self.hub.set_local(None, Some(vm_sample())),
            KeyboardEvent::Synchronize(_) => self.buttons = 0,
            _ => {}
        }
        self.recorder.keyboard(ev);
        for a in self.recorder.actions.lock().unwrap().drain(..) {
            if let Action::Key { code, down: true, flags: mask } = a {
                let label = if mask & flags::COMMAND != 0 {
                    match code {
                        vk::ANSI_Z => "undo",
                        0 => "select",
                        7 => "cut",
                        vk::ANSI_C => "copy",
                        vk::ANSI_V => "paste",
                        _ => "command",
                    }
                } else { "ordinary" };
                eprintln!("VM input {label}");
                self.feedback.send_modify(|n| *n += 1);
            } else if let Action::Unicode { down: true, .. } = a {
                eprintln!("VM input unicode");
                self.feedback.send_modify(|n| *n += 1);
            }
        }
    }
    fn mouse(&mut self, ev: MouseEvent) {
        if !self.enabled { return self.recorder.mouse(ev); }
        use MouseEvent::*;
        if matches!(ev, LeftPressed | RightPressed) {
            self.feedback.send_modify(|n| *n += 1);
        }
        match ev {
            LeftPressed => { self.buttons |= 1; eprintln!("VM left down"); }
            LeftReleased => { self.buttons &= !1; eprintln!("VM left up"); }
            RightPressed => eprintln!("VM right down"),
            RightReleased => eprintln!("VM right up"),
            Move { .. } if self.buttons != 0 => eprintln!("VM drag"),
            VerticalScroll { .. } | Scroll { .. } => eprintln!("VM scroll"),
            _ => {}
        }
    }
}

// A resize can require an initial paint during the 10 s stationary interval.
fn probe_rows(tick: usize, height: usize) -> std::ops::Range<usize> {
    let y = tick.min(399) * height.saturating_sub(8) / 399;
    y..(y + 8).min(height)
}

#[test]
fn fps_probe_resize_during_idle() {
    for height in [1, 8, 1074, 1440, 2160] {
        for tick in 0..600 {
            let rows = probe_rows(tick, height);
            assert!(rows.start < rows.end && rows.end <= height);
            if tick >= 400 { assert_eq!(rows, probe_rows(399, height)); }
        }
    }
}

#[test]
#[ignore = "manual mstsc test on a private VM interface"]
fn pc_vm_fixture() {
    let addr: SocketAddr = std::env::var("MRDP_VM_ADDR").unwrap().parse().unwrap();
    let password = std::env::var("MRDP_VM_PASS").unwrap();
    assert!(matches!(addr.ip(), std::net::IpAddr::V4(ip) if ip.is_private()));
    assert!(password.len() >= 16);
    let _ = tracing_subscriber::fmt().with_env_filter("info,vm_shortcut=debug,vm_pointer=debug,desktop_request=debug").try_init();
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async move {
        let dir = std::env::temp_dir().join(format!("mrdp-vm-{}", std::process::id()));
        let id = mrdp_core::tls::load_or_create_identity(&dir).unwrap();
        let store = pc_store();
        let feeder = store.clone();
        let fps_probe = std::env::var_os("MRDP_VM_FPS").is_some();
        let (feedback, mut signals) = tokio::sync::watch::channel(0u64);
        tokio::spawn(async move {
            let mut last = None;
            let mut tick = 0;
            let mut cadence = tokio::time::interval(Duration::from_millis(50));
            cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let l = feeder.output().unwrap();
                // 20 s at 20 Hz followed by 10 s still. Compare mstsc with server logs.
                if fps_probe {
                    cadence.tick().await;
                    tick = (tick + 1) % 600;
                    if tick < 400 || last != Some(l) {
                        let mut frame = pc_pattern(l);
                        let rows = probe_rows(tick, usize::from(frame.height));
                        let mut pixels = frame.data.to_vec();
                        pixels[rows.start * frame.stride..rows.end * frame.stride].fill(255);
                        frame.data = pixels.into();
                        feeder.push_frame(frame);
                        last = Some(l);
                    }
                    continue;
                }
                tick += 1;
                let changed = signals.has_changed().unwrap_or(false);
                let seq = *signals.borrow_and_update();
                if changed || last != Some(l) || tick % 20 == 0 {
                    if last != Some(l) { eprintln!("fixture {l:?}"); }
                    let mut frame = pc_pattern(l);
                    if seq > 0 {
                        let mut pixels = frame.data.to_vec();
                        let marker = if seq % 2 == 1 { 255 } else { 32 };
                        for row in pixels.chunks_exact_mut(frame.stride).skip(48).take(96) {
                            if let Some(square) = row.get_mut(192..576) { square.fill(marker); }
                        }
                        frame.data = pixels.into();
                    } else if tick % 40 == 0 {
                        let mut pixels = frame.data.to_vec();
                        let start = frame.stride * usize::from(frame.height/2);
                        pixels[start..start + frame.stride * 8].fill(255);
                        frame.data = pixels.into();
                    }
                    feeder.push_frame(frame);
                    last = Some(l);
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {},
                    result = signals.wait_for(|n| *n != seq) => {
                        if result.is_err() { break; }
                        last = None;
                    }
                }
            }
        });
        let session = Arc::new(Session::new(Callbacks { ctx: std::ptr::null_mut(), on_ui: None, on_keys: None, on_state: None }, Config::default()));
        let rec = Recorder { mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))), actions: Arc::new(Mutex::new(Vec::new())) };
        let probe = std::env::var_os("MRDP_VM_CLIPBOARD").is_some();
        let hub = mrdp_core::clipboard::ClipboardHub::new(probe);
        let factory = mrdp_core::clipboard::Factory {
            hub: hub.clone(),
            sink: Arc::new(|text, _| eprintln!("VM returned text matches={}", text == "M_RDP 한글 4377")),
            image_sink: Some(Arc::new(|data, _| {
                if data.len() >= 40 && data[0] == 40 {
                    let w = u32::from_le_bytes(data[4..8].try_into().unwrap());
                    let h = i32::from_le_bytes(data[8..12].try_into().unwrap());
                    eprintln!("VM returned DIB {w}x{h}");
                }
            })),
        };
        let mut server = RdpServer::builder().with_addr(addr)
            .with_hybrid(id.make_acceptor().unwrap(), id.pub_key)
            .with_input_handler(VmProbe { enabled: probe, recorder: rec, hub, buttons: 0, feedback })
            .with_display_handler(Display { store, session, send_cursor_shape: false })
            .with_cliprdr_factory(probe.then(|| Box::new(factory) as Box<dyn ironrdp_server::CliprdrServerFactory>))
            .with_honor_client_desktop_size(true)
            .with_bitmap_codecs(if std::env::var_os("MRDP_VM_NO_NSC").is_some() {
                ironrdp::pdu::rdp::capability_sets::server_codecs_capabilities(&[]).unwrap()
            } else { mrdp_core::server_codecs() }).build();
        server.set_bitmap_only(std::env::var_os("MRDP_VM_BITMAP").is_some());
        // mstsc remembers the user per host, even across ports.
        let username = std::env::var("MRDP_VM_USER").unwrap_or_else(|_| USER.into());
        server.set_credentials(Some(Credentials { username, password: mrdp_core::nt_hash_secret(&password), domain: None }));
        let stop = Arc::new(tokio::sync::Notify::new());
        let _ = tokio::time::timeout(Duration::from_secs(900), mrdp_core::serve(&mut server, addr, stop)).await;
    });
}

#[test]
fn unfinished_and_rejected_logins_preserve_active_input() {
    let port = free_port();
    let rec = Recorder {
        mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))),
        actions: Arc::new(Mutex::new(Vec::new())),
    };
    start_server(port, rec.clone());
    let (r, mut f) = connect(port, USER, PASS, MSTSC_RFX).unwrap();
    let mut st = stage(&r);
    let mut img = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    assert!(wait_for_image(&mut st, &mut f, &mut img));
    let _pending = TcpStream::connect(("127.0.0.1", port)).unwrap();
    assert!(connect(port, USER, "wrong-password", MSTSC_RFX).is_err());
    // Even correct credentials from this IP are deferred during the cooldown.
    assert!(connect(port, USER, PASS, MSTSC_RFX).is_err());
    for output in st.process_fastpath_input(&mut img, &[key(0x2e, false, false), key(0x2e, false, true)]).unwrap() {
        if let ActiveStageOutput::ResponseFrame(bytes) = output {
            f.write_all(&bytes).unwrap();
        }
    }
    f.get_inner_mut().0.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while rec.actions.lock().unwrap().len() < 2 {
        assert!(Instant::now() < deadline, "active session lost");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(1100));
    assert!(connect(port, USER, PASS, MSTSC_RFX).is_ok());
}

// Measure transport to the input handler, without synthesizing host events.
#[test]
fn input_to_decoded_pixels() {
    use ironrdp_pdu::input::{mouse::PointerFlags as F, MousePdu};
    // Synthetic app: shortcuts and mouse releases update a small patch.
    // Measures transport + codec + decode, excluding OS capture and presentation.
    struct Echo {
        store: Arc<FrameStore>,
        mapper: KeyMapper,
        dark: Frame,
        light: Frame,
    }
    impl RdpServerInputHandler for Echo {
        fn keyboard(&mut self, event: KeyboardEvent) {
            let (code, extended, down) = match event {
                KeyboardEvent::Pressed { code, extended } => (code, extended, true),
                KeyboardEvent::Released { code, extended } => (code, extended, false),
                _ => return,
            };
            for action in self.mapper.key(code, extended, down) {
                if matches!(action, Action::Key { code: vk::ANSI_Z, down: true, flags: mask }
                    if mask & flags::COMMAND != 0) {
                    self.store.push_frame(self.light.clone());
                }
            }
        }
        fn mouse(&mut self, event: MouseEvent) {
            if matches!(event, MouseEvent::LeftReleased) {
                self.store.push_frame(self.dark.clone());
            }
        }
    }
    let (width, height) = if cfg!(debug_assertions) { (640u16, 480u16) } else { (2560, 1440) };
    let stride = usize::from(width) * 4;
    let mut data = vec![32; stride * usize::from(height)];
    for p in data.chunks_exact_mut(4) { p[3] = 255; }
    let dark = Frame { width, height, stride, data: data.clone().into() };
    for y in 0..64 { data[y*stride..y*stride+256].fill(255); }
    let light = Frame { data: data.into(), ..dark.clone() };
    let store = Arc::new(FrameStore::default());
    let port = free_port();
    let echo = Echo { store: store.clone(), mapper: KeyMapper::new(Config::default()), dark: dark.clone(), light };
    start_with_store(port, echo, dark, false, DesktopSize { width, height }, store);
    let mut config = client_config(USER, PASS, MSTSC_RFX, (width, height));
    config.desktop_scale_factor = 125;
    let (r, mut f) = connect_config(port, config).unwrap();
    f.get_inner_mut().0.inner.sock.set_nodelay(true).unwrap();
    let mut st = stage(&r);
    let mut img = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, width, height);
    let click = |flags| FastPathInputEvent::MouseEvent(MousePdu {
        flags, x_position: 32, y_position: 32, number_of_wheel_rotation_units: 0,
    });
    let mut samples = [Vec::new(), Vec::new()];
    for n in 0..=30 {
        let inputs = if n == 0 { vec![] } else if n % 2 == 1 {
            vec![key(0x1d,false,false), key(0x2c,false,false), key(0x2c,false,true), key(0x1d,false,true)]
        } else { vec![click(F::LEFT_BUTTON | F::DOWN), click(F::LEFT_BUTTON)] };
        let start = Instant::now();
        if n != 0 {
            for out in st.process_fastpath_input(&mut img, &inputs).unwrap() {
                if let ActiveStageOutput::ResponseFrame(bytes) = out { f.write_all(&bytes).unwrap(); }
            }
            f.get_inner_mut().0.flush().unwrap();
        }
        loop {
            assert!(start.elapsed() < Duration::from_secs(10), "missing update {n}");
            let (action, payload) = f.read_pdu().unwrap();
            for out in st.process(&mut img, action, &payload).unwrap() {
                if let ActiveStageOutput::ResponseFrame(bytes) = out { f.write_all(&bytes).unwrap(); }
            }
            let offset = if n == 0 { img.data().len() - 4 } else { 32 * stride + 32 * 4 };
            if img.data()[offset].abs_diff(if n % 2 == 0 { 32 } else { 255 }) < 16 { break; }
        }
        if n != 0 { samples[n % 2].push(start.elapsed().as_micros()); }
    }
    for (name, mut times) in ["click", "Ctrl+Z"].into_iter().zip(samples) {
        times.sort_unstable();
        eprintln!("{width}x{height} 125% {name} to decoded pixels (us) median={} max={}", times[7], times[14]);
    }
}

#[test]
fn input_burst_order_and_latency() {
    use ironrdp_pdu::input::{mouse::PointerFlags as F, MousePdu};
    use std::sync::mpsc;
    struct Capture(mpsc::Sender<(Instant, u16)>);
    impl RdpServerInputHandler for Capture {
        fn keyboard(&mut self, event: KeyboardEvent) {
            let value = match event {
                KeyboardEvent::Pressed { code, .. } => u16::from(code),
                KeyboardEvent::Released { code, .. } => 256 + u16::from(code),
                KeyboardEvent::Synchronize(_) => return,
                _ => panic!("unexpected unicode"),
            };
            self.0.send((Instant::now(), value)).unwrap();
        }
        fn mouse(&mut self, event: MouseEvent) {
            let value = match event {
                MouseEvent::Move { x, y: 75 } => 1000 + x,
                MouseEvent::LeftPressed => 2000,
                MouseEvent::LeftReleased => 2001,
                MouseEvent::VerticalScroll { value: 120 } => 2002,
                _ => panic!("unexpected pointer {event:?}"),
            };
            self.0.send((Instant::now(), value)).unwrap();
        }
    }
    let (tx, rx) = mpsc::channel();
    let port = free_port();
    start_with_hint(port, Capture(tx), test_frame(), true, DesktopSize { width: W, height: H });
    let (res, mut framed) = connect(port, USER, PASS, MSTSC_RFX).unwrap();
    let mut st = stage(&res);
    let mut img = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    assert!(wait_for_image(&mut st, &mut framed, &mut img));
    framed.get_inner_mut().0.inner.sock.set_nodelay(true).unwrap();
    let mut delays = Vec::new();
    for x in 1..=100 {
        let mouse = |flags, pos| FastPathInputEvent::MouseEvent(MousePdu {
            flags, x_position: pos, y_position: 75,
            number_of_wheel_rotation_units: if flags == F::VERTICAL_WHEEL { 120 } else { 0 },
        });
        let events = [
            mouse(F::LEFT_BUTTON | F::DOWN, x),
            mouse(F::MOVE, x + 1),
            mouse(F::LEFT_BUTTON, x + 2),
            key(0x1d, false, false), key(0x2c, false, false),
            key(0x2c, false, true), key(0x1d, false, true),
            mouse(F::VERTICAL_WHEEL, x),
        ];
        let start = Instant::now();
        for out in st.process_fastpath_input(&mut img, &events).unwrap() {
            if let ActiveStageOutput::ResponseFrame(f) = out { framed.write_all(&f).unwrap(); }
        }
        framed.get_inner_mut().0.flush().unwrap();
        for expected in [1000+x, 2000, 1001+x, 1002+x, 2001, 29, 44, 300, 285, 2002] {
            let (time, actual) = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(actual, expected);
            if expected == 2002 { delays.push((time-start).as_micros()); }
        }
    }
    delays.sort_unstable();
    eprintln!("100 input batches (us): median={} p95={} max={}", delays[49], delays[94], delays[99]);
    // No per-key sleeps or receive barriers. Include both Ctrl and Win
    // and extended arrows alongside the UTM editor test sequence.
    let mut expected = Vec::new();
    for _ in 0..64 {
        for (modifier, code) in [(0x1d,0x1e), (0x1d,0x2e), (0x1d,0x2f),
                                 (0x1d,0x2c), (0x5b,0x4b), (0x5b,0x4d)] {
            let ext = modifier == 0x5b;
            let batch = [key(modifier,ext,false), key(code,ext,false),
                         key(code,ext,true), key(modifier,ext,true)];
            for out in st.process_fastpath_input(&mut img, &batch).unwrap() {
                if let ActiveStageOutput::ResponseFrame(f) = out { framed.write_all(&f).unwrap(); }
            }
            expected.extend([u16::from(modifier), u16::from(code),
                             256 + u16::from(code), 256 + u16::from(modifier)]);
        }
    }
    framed.get_inner_mut().0.flush().unwrap();
    for (index, value) in expected.into_iter().enumerate() {
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap().1, value, "event {index}");
    }
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    eprintln!("384 consecutive chords, 1536 ordered keyboard events");
}

#[test]
fn network_results_use_measured_samples_only() {
    use ironrdp_pdu::rdp::autodetect::*;
    use ironrdp_server::autodetect::AutoDetectManager;
    let mut ad = AutoDetectManager::new();
    assert!(ad.report().is_none());
    let seq = ad.send_rtt_request().sequence_number();
    assert!(ad.observe(&AutoDetectResponse::RttResponse { sequence_number: seq }));
    assert!(!ad.observe(&AutoDetectResponse::RttResponse { sequence_number: seq }));
    let bw = ad.begin_bandwidth(100_000).unwrap();
    let result = |sequence_number, time_delta_ms| AutoDetectResponse::BandwidthMeasureResults {
        sequence_number, response_type: BW_RESULTS_CONTINUOUS, time_delta_ms, byte_count: 100_000,
    };
    assert!(!ad.observe(&result(bw.wrapping_add(1), 10)));
    std::thread::sleep(Duration::from_millis(11));
    assert!(matches!(ad.report(), Some(AutoDetectRequest::NetworkCharacteristicsResult {
        bandwidth_kbps: None, request_type: NETCHAR_RESULT_RTT, ..
    })));
    assert!(ad.observe(&result(bw, 10)));
    assert!(!ad.observe(&result(bw, 20)));
    assert!(matches!(ad.report(), Some(AutoDetectRequest::NetworkCharacteristicsResult {
        bandwidth_kbps: Some(80_000), request_type: NETCHAR_RESULT_ALL, ..
    })));
}

#[test]
fn network_detection_roundtrip_on_message_channel() {
    use ironrdp_pdu::{mcs, rdp::autodetect::*};
    use ironrdp_pdu::rdp::capability_sets::{BitmapCodecs, Codec, CodecProperty, NsCodec};
    let port = free_port();
    let rec = Recorder {
        mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))),
        actions: Arc::new(Mutex::new(Vec::new())),
    };
    let mut frame = test_frame();
    frame.data = (0..frame.data.len()).map(|n| (n * 17 + n / 9) as u8).collect::<Vec<_>>().into();
    let _events = start_with_frame(port, rec, frame, false);
    let codecs = BitmapCodecs(vec![Codec { id: 1, property: CodecProperty::NsCodec(NsCodec {
        is_dynamic_fidelity_allowed: true, is_subsampling_allowed: false, color_loss_level: 1,
    }) }]);
    let (res, mut framed) = connect_config(port, client_config_with(USER, PASS, codecs, (W, H))).unwrap();
    let channel = res.message_channel_id.unwrap();
    let mut measuring = None;
    let mut bytes = 0;
    let mut rtt_sent = false;
    let deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < deadline {
        let (action, payload) = framed.read_pdu().unwrap();
        if action == ironrdp_pdu::Action::FastPath {
            if measuring.is_some() { bytes += payload.len() as u32; }
            continue;
        }
        let msg = mcs::decode_send_data_indication(&payload).unwrap();
        if msg.channel_id != channel { continue; }
        let pdu = ironrdp_core::decode::<AutoDetectReqPdu>(msg.user_data).unwrap();
        let response = match pdu.request {
            AutoDetectRequest::RttRequest { sequence_number, .. } => {
                rtt_sent = true;
                AutoDetectResponse::RttResponse { sequence_number }
            }
            AutoDetectRequest::BandwidthMeasureStart { sequence_number, .. } => {
                assert!(measuring.replace(sequence_number).is_none());
                bytes = 0;
                continue;
            }
            AutoDetectRequest::BandwidthMeasureStop { sequence_number, .. } => {
                assert_eq!(measuring.take(), Some(sequence_number));
                assert!(bytes >= 32 * 1024);
                std::thread::sleep(Duration::from_millis(11));
                AutoDetectResponse::BandwidthMeasureResults {
                    sequence_number, response_type: BW_RESULTS_CONTINUOUS, byte_count: bytes, time_delta_ms: 10,
                }
            }
            AutoDetectRequest::NetworkCharacteristicsResult {
                base_rtt_ms: Some(base), bandwidth_kbps: Some(rate), average_rtt_ms, ..
            } => {
                assert!(rtt_sent && base <= average_rtt_ms);
                assert_eq!(rate, bytes * 8 / 10);
                return;
            }
            _ => continue,
        };
        let mut buf = ironrdp_core::WriteBuf::new();
        mcs::encode_send_data_request(res.user_channel_id, channel, &AutoDetectRspPdu::new(response), &mut buf).unwrap();
        framed.write_all(&buf.into_inner()).unwrap();
    }
    panic!("no bandwidth and RTT report");
}

#[test]
fn mstsc_missing_fastpath_bytes_uses_acknowledged_payload() {
    use ironrdp_pdu::rdp::autodetect::*;
    use ironrdp_server::autodetect::AutoDetectManager;
    for (byte_count, time_delta_ms) in [(3, 8), (0, 0), (65_536, 0), (65_536, 999_999)] {
        let mut ad = AutoDetectManager::new();
        let seq = ad.send_rtt_request().sequence_number();
        ad.observe(&AutoDetectResponse::RttResponse { sequence_number: seq });
        let start = Instant::now();
        let sequence_number = ad.begin_bandwidth(65_536).unwrap();
        std::thread::sleep(Duration::from_millis(8));
        let reply = AutoDetectResponse::BandwidthMeasureResults {
            sequence_number, response_type: BW_RESULTS_CONTINUOUS, byte_count, time_delta_ms,
        };
        assert!(ad.observe(&reply));
        let elapsed = start.elapsed().as_millis() as u32 + 1;
        assert!(!ad.observe(&reply));
        let Some(AutoDetectRequest::NetworkCharacteristicsResult { bandwidth_kbps: Some(rate), .. }) = ad.report()
            else { panic!("missing rate") };
        assert!((65_536 * 8 / elapsed..=65_536 * 8 / 8).contains(&rate), "rate {rate}");
    }
}

#[test]
fn rapid_guest_shortcuts_over_fastpath() {
    use mrdp_core::session::{Callbacks, InputHandler, Session};
    static EVENTS: Mutex<Vec<i32>> = Mutex::new(Vec::new());
    extern "C" fn observe(batch: *mut std::ffi::c_void) {
        // Consume exactly once, without injecting anything into macOS.
        unsafe {
            let kind = mrdp_core::mrdp_input_kind(batch);
            let (mut x, mut y) = (0., 0.);
            let target = mrdp_core::mrdp_guest_target(batch, &mut x, &mut y);
            mrdp_core::mrdp_discard_keys(batch);
            if kind != 2 {
                EVENTS.lock().unwrap().push(if target == 3 && kind == 0 { 4 } else { kind });
            }
        }
    }
    let session = Arc::new(Session::new(Callbacks {
        ctx: std::ptr::null_mut(), on_ui: None, on_state: None, on_keys: Some(observe),
    }, Config::default()));
    session.set_guest_ctrl(true);
    let port = free_port();
    let _tx = start_with_hint(port, InputHandler(session), test_frame(), false, DesktopSize { width: W, height: H });
    let (result, mut framed) = connect(port, USER, PASS, PLAIN_BITMAP).unwrap();
    let mut image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    let mut st = stage(&result);
    assert!(wait_for_image(&mut st, &mut framed, &mut image));
    let mut input = Vec::new();
    let mut expected = Vec::new();
    for i in 0..200 {
        let edit = [0x1e, 0x2e, 0x2d, 0x2f, 0x2c][i % 5];
        let arrow = if i % 2 == 0 { 0x4b } else { 0x4d };
        for (code, extended) in [(edit, false), (arrow, true)] {
            input.push(key(29, false, false));
            if extended { input.push(key(91, true, false)); }
            input.push(key(code, extended, false));
            input.push(key(29, false, true));
            if extended { input.push(key(91, true, true)); }
            input.push(key(code, extended, true));
            expected.extend([if extended { 1 } else { 4 }, 3]);
        }
    }
    // Split inside chords, without artificial inter-key delays.
    for chunk in input.chunks(13) {
        for out in st.process_fastpath_input(&mut image, chunk).unwrap() {
            if let ActiveStageOutput::ResponseFrame(f) = out { framed.write_all(&f).unwrap(); }
        }
    }
    framed.get_inner_mut().0.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while EVENTS.lock().unwrap().len() < expected.len() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let got = EVENTS.lock().unwrap().clone();
    assert_eq!(got.len(), expected.len());
    assert_eq!(got, expected);
}

#[derive(Debug, Default)]
struct ClientClip {
    wants_list: bool,
    offered: bool,
    data: Option<Vec<u8>>,
}

#[derive(Debug)]
struct ClientClipBackend(Arc<Mutex<ClientClip>>);
ironrdp_core::impl_as_any!(ClientClipBackend);

mod clip_backend {
    use ironrdp_cliprdr::{backend::CliprdrBackend, pdu::*};
    impl CliprdrBackend for super::ClientClipBackend {
        fn temporary_directory(&self) -> &str { "" }
        fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags { ClipboardGeneralCapabilityFlags::empty() }
        fn on_ready(&mut self) {}
        fn on_request_format_list(&mut self) { self.0.lock().unwrap().wants_list = true; }
        fn on_process_negotiated_capabilities(&mut self, _: ClipboardGeneralCapabilityFlags) {}
        fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
            self.0.lock().unwrap().offered |= formats.iter().any(|f| f.id() == ClipboardFormatId::CF_DIB);
        }
        fn on_format_data_request(&mut self, _: FormatDataRequest) {}
        fn on_format_data_response(&mut self, r: FormatDataResponse<'_>) {
            self.0.lock().unwrap().data = Some(r.data().to_vec());
        }
        fn on_file_contents_request(&mut self, _: FileContentsRequest) {}
        fn on_file_contents_response(&mut self, _: FileContentsResponse<'_>) {}
        fn on_lock(&mut self, _: LockDataId) {}
        fn on_unlock(&mut self, _: LockDataId) {}
    }
}

/// 25MB 그림을 붙여넣는 동안에도 화면이 계속 와야 한다 (2026-12-24: 4~5초씩 멈춤).
#[test]
fn screen_keeps_updating_while_large_image_is_pasted() {
    use ironrdp_cliprdr::{pdu::ClipboardFormatId, CliprdrClient};
    let hub = mrdp_core::clipboard::ClipboardHub::new(true);
    let dib: Vec<u8> = (0..25_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    hub.set_local(None, Some(dib.clone()));
    let port = free_port();
    let rec = Recorder {
        mapper: Arc::new(Mutex::new(KeyMapper::new(Config::default()))),
        actions: Arc::new(Mutex::new(Vec::new())),
    };
    let store = Arc::new(FrameStore::default());
    CLIPBOARD.set(Some(hub));
    start_with_store(port, rec, test_frame(), false, DesktopSize { width: W, height: H }, Arc::clone(&store));
    let clip = Arc::new(Mutex::new(ClientClip::default()));
    CLIENT_CLIP.set(Some(Arc::clone(&clip)));
    let (mut result, mut framed) = connect(port, USER, PASS, PLAIN_BITMAP).expect("접속 실패");
    let mut st = ActiveStageBuilder {
        static_channels: std::mem::take(&mut result.static_channels),
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }.build();
    let mut image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    // 30ms마다 화면 위쪽이 바뀐다. 전체를 바꾸면 이 클라이언트는 압축을 못 해 화면 전송 한도(30Mbps)에 먼저 걸린다.
    let feeding = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let on = Arc::clone(&feeding);
    let feeder = std::thread::spawn(move || {
        let mut n = 0u8;
        while on.load(std::sync::atomic::Ordering::Relaxed) {
            n = n.wrapping_add(16);
            let mut f = test_frame();
            let mut data = f.data.to_vec();
            data[..usize::from(W) * 4 * 16].fill(n);
            f.data = data.into();
            store.push_frame(f);
            std::thread::sleep(Duration::from_millis(30));
        }
    });

    let (mut asked, mut clip_bytes, mut updates, mut frames_at_start) = (false, 0usize, 0usize, 0usize);
    let mut longest_gap = 0usize;
    let mut last_update_at = 0usize;
    let began = Instant::now();
    let deadline = began + Duration::from_secs(40);
    while clip.lock().unwrap().data.is_none() {
        assert!(Instant::now() < deadline, "그림이 다 오지 않음: {clip_bytes}바이트");
        let (action, payload) = framed.read_pdu().expect("read");
        if asked && action == ironrdp::pdu::Action::X224 && payload.len() > 1000 {
            if clip_bytes == 0 { frames_at_start = updates; last_update_at = 0; }
            clip_bytes += payload.len();
            // 약 40MB/s로 읽어 실제 네트워크처럼 보내는 쪽이 기다리게 한다.
            if clip_bytes % (400 * 1024) < payload.len() { std::thread::sleep(Duration::from_millis(10)); }
        }
        for out in st.process(&mut image, action, &payload).expect("process") {
            match out {
                ActiveStageOutput::ResponseFrame(f) => framed.write_all(&f).unwrap(),
                ActiveStageOutput::GraphicsUpdate(_) => {
                    updates += 1;
                    longest_gap = longest_gap.max(clip_bytes - last_update_at);
                    last_update_at = clip_bytes;
                }
                _ => {}
            }
        }
        let (list, paste) = {
            let mut c = clip.lock().unwrap();
            // 접속 직후에는 전체 화면을 여러 번 다시 보내느라 한도에 걸린다. 그 뒤에 붙여넣는다.
            (std::mem::take(&mut c.wants_list), c.offered && !asked && began.elapsed() > Duration::from_secs(7))
        };
        if list || paste {
            let c = st.get_svc_processor_mut::<CliprdrClient>().unwrap();
            let msgs = if list { c.initiate_copy(&[]) } else { asked = true; c.initiate_paste(ClipboardFormatId::CF_DIB) }.unwrap();
            let bytes = st.process_svc_processor_messages(msgs).unwrap();
            framed.write_all(&bytes).unwrap();
        }
        framed.get_inner_mut().0.flush().unwrap();
    }
    feeding.store(false, std::sync::atomic::Ordering::Relaxed);
    feeder.join().unwrap();
    let during = updates - frames_at_start;
    eprintln!("붙여넣는 동안 화면 갱신 {during}번, 가장 긴 공백 {longest_gap}바이트");
    assert!(clip.lock().unwrap().data.as_deref() == Some(&dib[..]), "받은 그림이 다름");
    assert!(during >= 5 && longest_gap < 8_000_000, "붙여넣는 동안 화면이 멈춤: {during}번, 공백 {longest_gap}");
}

/// 트랙패드의 가로 스크롤: Windows가 보내는 모양 그대로 보내 방향과 크기를 확인한다.
#[test]
fn trackpad_sideways_scroll_reaches_the_handler() {
    use ironrdp_pdu::input::{mouse::PointerFlags as F, MousePdu};
    #[derive(Clone, Default)]
    struct Wheel(Arc<Mutex<Vec<(i32, i32)>>>);
    impl RdpServerInputHandler for Wheel {
        fn keyboard(&mut self, _: KeyboardEvent) {}
        fn mouse(&mut self, event: MouseEvent) {
            match event {
                MouseEvent::Scroll { x, y } => self.0.lock().unwrap().push((x, y)),
                MouseEvent::VerticalScroll { value } => self.0.lock().unwrap().push((0, value.into())),
                _ => {}
            }
        }
    }
    let port = free_port();
    let wheel = Wheel::default();
    start_with_hint(port, wheel.clone(), test_frame(), true, DesktopSize { width: W, height: H });
    let (result, mut framed) = connect(port, USER, PASS, MSTSC_RFX).expect("접속");
    // INPUT_FLAG_MOUSE_HWHEEL: 이 표시가 없으면 Windows는 가로 스크롤을 아예 보내지 않는다.
    let advertised = framed.get_inner_mut().0.input_flags.expect("입력 기능을 받지 못함");
    assert_ne!(advertised & 0x0100, 0, "{advertised:#x}");
    let mut st = stage(&result);
    let mut image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    assert!(wait_for_image(&mut st, &mut framed, &mut image));
    let events: Vec<_> = [(F::HORIZONTAL_WHEEL, 120), (F::HORIZONTAL_WHEEL, 5), (F::HORIZONTAL_WHEEL, -3), (F::HORIZONTAL_WHEEL, -120), (F::VERTICAL_WHEEL, -120)]
        .into_iter().map(|(flags, n)| FastPathInputEvent::MouseEvent(MousePdu { flags, number_of_wheel_rotation_units: n, x_position: 50, y_position: 75 })).collect();
    for out in st.process_fastpath_input(&mut image, &events).unwrap() {
        if let ActiveStageOutput::ResponseFrame(f) = out { framed.write_all(&f).unwrap(); }
    }
    framed.get_inner_mut().0.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while wheel.0.lock().unwrap().len() < 5 {
        assert!(Instant::now() < deadline, "{:?}", wheel.0.lock().unwrap());
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(*wheel.0.lock().unwrap(), [(-120, 0), (-5, 0), (3, 0), (120, 0), (0, -120)]);
}
