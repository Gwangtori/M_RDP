//! 클립보드 동기화 접속 테스트: IronRDP 클라이언트(클립보드 채널 포함)로 접속해서
//! Windows → Mac, Mac → Windows 텍스트가 실제로 오가는지 확인한다.

use std::io::Write as _;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ironrdp::connector::{self, ConnectionResult, Credentials as ClientCredentials};
use ironrdp::pdu::gcc::KeyboardType;
use ironrdp::pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp::pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput};
use ironrdp_cliprdr::backend::CliprdrBackend;
use ironrdp_cliprdr::pdu::{
    ClipboardFormat, ClipboardFormatId, ClipboardGeneralCapabilityFlags, FileContentsRequest, FileContentsResponse,
    FormatDataRequest, FormatDataResponse, LockDataId, OwnedFormatDataResponse,
};
use ironrdp_cliprdr::CliprdrClient;
use ironrdp_server::{Credentials, DesktopSize, KeyboardEvent, MouseEvent, RdpServer, RdpServerInputHandler};
use mrdp_core::clipboard::{ClipboardHub, Factory};
use mrdp_core::display::{Display, Frame, FrameStore};
use mrdp_core::keymap::Config;
use mrdp_core::session::{Callbacks, Session};
use tokio_rustls::rustls;

const W: u16 = 320;
const H: u16 = 200;
const USER: &str = "tester";
const PASS: &str = "correct-horse-1";

#[derive(Clone)]
struct NoInput;
impl RdpServerInputHandler for NoInput {
    fn keyboard(&mut self, _: KeyboardEvent) {}
    fn mouse(&mut self, _: MouseEvent) {}
}

/// 클라이언트(=Windows 역할) 쪽 클립보드 이벤트 기록
#[derive(Default)]
struct ClientLog {
    format_list_requested: bool,
    remote_formats: Vec<ClipboardFormatId>,
    data_requested: Option<ClipboardFormatId>,
    received_text: Option<String>,
    received_data: Vec<u8>,
}

#[derive(Debug)]
struct ClientBackend(Arc<Mutex<ClientLog>>);
ironrdp_core::impl_as_any!(ClientBackend);

impl CliprdrBackend for ClientBackend {
    fn temporary_directory(&self) -> &str { "C:\\tmp" }
    fn client_capabilities(&self) -> ClipboardGeneralCapabilityFlags {
        ClipboardGeneralCapabilityFlags::USE_LONG_FORMAT_NAMES
    }
    fn on_ready(&mut self) {}
    fn on_request_format_list(&mut self) { self.0.lock().unwrap().format_list_requested = true; }
    fn on_process_negotiated_capabilities(&mut self, _: ClipboardGeneralCapabilityFlags) {}
    fn on_remote_copy(&mut self, formats: &[ClipboardFormat]) {
        self.0.lock().unwrap().remote_formats = formats.iter().map(|f| f.id()).collect();
    }
    fn on_format_data_request(&mut self, r: FormatDataRequest) { self.0.lock().unwrap().data_requested = Some(r.format); }
    fn on_format_data_response(&mut self, r: FormatDataResponse<'_>) {
        self.0.lock().unwrap().received_data = r.data().to_vec();
        if r.data().len() < 1024 { self.0.lock().unwrap().received_text = r.to_unicode_string().ok(); }
    }
    fn on_file_contents_request(&mut self, _: FileContentsRequest) {}
    fn on_file_contents_response(&mut self, _: FileContentsResponse<'_>) {}
    fn on_lock(&mut self, _: LockDataId) {}
    fn on_unlock(&mut self, _: LockDataId) {}
}

impl std::fmt::Debug for ClientLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ClientLog") }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn start_server(port: u16, hub: Arc<ClipboardHub>, to_mac: Arc<Mutex<Vec<String>>>, image_sink: mrdp_core::clipboard::ImageSink) {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_env("TEST_LOG"))
        .with_test_writer()
        .try_init();
    let dir = std::env::temp_dir().join(format!("mrdp-cliptest-{port}"));
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let identity = mrdp_core::tls::load_or_create_identity(&dir).expect("cert");
            let acceptor = identity.make_acceptor().unwrap();
            let store = Arc::new(FrameStore::default());
            store.set_size_hint(DesktopSize { width: W, height: H });
            let stride = usize::from(W) * 4;
            store.push_frame(Frame { width: W, height: H, stride, data: vec![0x80; stride * usize::from(H)].into() });
            let session = Arc::new(Session::new(
                Callbacks { ctx: std::ptr::null_mut(), on_ui: None, on_keys: None, on_state: None },
                Config::default(),
            ));
            let sink: mrdp_core::clipboard::TextSink = Arc::new(move |t, _| to_mac.lock().unwrap().push(t));
            let mut server = RdpServer::builder()
                .with_addr(SocketAddr::from(([127, 0, 0, 1], port)))
                .with_hybrid(acceptor, identity.pub_key)
                .with_input_handler(NoInput)
                .with_display_handler(Display { store, session, send_cursor_shape: false })
                .with_cliprdr_factory(Some(Box::new(Factory { hub, sink, image_sink: Some(image_sink) })))
                .build();
            server.set_credentials(Some(Credentials {
                username: USER.into(),
                password: mrdp_core::nt_hash_secret(PASS),
                domain: None,
            }));
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            mrdp_core::serve(&mut server, addr, Arc::new(tokio::sync::Notify::new())).await.unwrap();
        });
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(Instant::now() < deadline, "server did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
}

type Upgraded = ironrdp_blocking::Framed<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>;

fn connect(port: u16, log: Arc<Mutex<ClientLog>>) -> (ConnectionResult, Upgraded) {
    let tcp = TcpStream::connect(("127.0.0.1", port)).unwrap();
    tcp.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let client_addr = tcp.local_addr().unwrap();
    let mut framed = ironrdp_blocking::Framed::new(tcp);
    let config = connector::Config {
        credentials: ClientCredentials::UsernamePassword { username: USER.into(), password: PASS.into() },
        domain: None,
        enable_tls: false,
        enable_credssp: true,
        keyboard_type: KeyboardType::IbmEnhanced,
        keyboard_subtype: 0,
        keyboard_layout: 0x0412,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: connector::DesktopSize { width: W, height: H },
        bitmap: Some(connector::BitmapConfig {
            lossy_compression: false,
            color_depth: 32,
            codecs: ironrdp::pdu::rdp::capability_sets::client_codecs_capabilities(&["remotefx:off", "qoi:off", "qoiz:off"]).unwrap(),
        }),
        client_build: 0,
        client_name: "cliptest".into(),
        client_dir: "C:\\Windows\\System32\\mstscax.dll".into(),
        platform: MajorPlatformType::WINDOWS,
        enable_server_pointer: false,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        compression_type: None,
        pointer_software_rendering: true,
        multitransport_flags: None,
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 0,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
    };
    let connector = connector::ClientConnector::new(config, client_addr)
        .with_static_channel(CliprdrClient::new(Box::new(ClientBackend(log))));
    let mut connector = connector;
    let should_upgrade = ironrdp_blocking::connect_begin(&mut framed, &mut connector).unwrap();
    let stream = framed.into_inner_no_leftover();
    #[allow(deprecated)]
    let mut cfg = rustls::client::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(danger::NoVerify))
        .with_no_client_auth();
    cfg.resumption = rustls::client::Resumption::disabled();
    let conn = rustls::ClientConnection::new(Arc::new(cfg), "localhost".try_into().unwrap()).unwrap();
    let mut tls = rustls::StreamOwned::new(conn, stream);
    tls.flush().unwrap();
    let cert = tls.conn.peer_certificates().and_then(|c| c.first()).cloned().expect("cert");
    let pub_key = {
        use x509_cert::der::Decode as _;
        let c = x509_cert::Certificate::from_der(&cert).unwrap();
        c.tbs_certificate.subject_public_key_info.subject_public_key.as_bytes().unwrap().to_owned()
    };
    let upgraded = ironrdp_blocking::mark_as_upgraded(should_upgrade, &mut connector);
    let mut framed = ironrdp_blocking::Framed::new(tls);
    let mut net = sspi::network_client::reqwest_network_client::ReqwestNetworkClient;
    let result = ironrdp_blocking::connect_finalize(
        upgraded, connector, &mut framed, &mut net, "localhost".into(), pub_key, None,
    )
    .unwrap();
    (result, framed)
}

/// 서버에서 오는 PDU를 처리하면서 cond가 참이 될 때까지 기다린다.
fn pump(st: &mut ActiveStage, framed: &mut Upgraded, image: &mut DecodedImage, secs: u64, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        let (action, payload) = match framed.read_pdu() {
            Ok(x) => x,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(e) => panic!("read: {e}"),
        };
        for out in st.process(image, action, &payload).expect("process") {
            if let ActiveStageOutput::ResponseFrame(f) = out {
                framed.write_all(&f).unwrap();
            }
        }
    }
    cond()
}

fn send(framed: &mut Upgraded, bytes: Vec<u8>) {
    framed.write_all(&bytes).unwrap();
    framed.get_inner_mut().0.flush().unwrap();
}

#[test]
fn clipboard_both_directions() {
    let port = free_port();
    let hub = ClipboardHub::new(true);
    let to_mac = Arc::new(Mutex::new(Vec::<String>::new()));
    let images = Arc::new(Mutex::new(Vec::new()));
    let dest = Arc::clone(&images);
    start_server(port, Arc::clone(&hub), Arc::clone(&to_mac),
        Arc::new(move |dib, _| dest.lock().unwrap().push(dib)));

    let log = Arc::new(Mutex::new(ClientLog::default()));
    let (result, mut framed) = connect(port, Arc::clone(&log));
    let mut image = DecodedImage::new(ironrdp::graphics::image_processing::PixelFormat::RgbA32, W, H);
    let mut st = ActiveStageBuilder {
        static_channels: result.static_channels,
        user_channel_id: result.user_channel_id,
        io_channel_id: result.io_channel_id,
        message_channel_id: result.message_channel_id,
        share_id: result.share_id,
        compression_type: result.compression_type,
        enable_server_pointer: result.enable_server_pointer,
        pointer_software_rendering: result.pointer_software_rendering,
    }
    .build();

    // 1) 초기화: 서버가 Monitor Ready를 보내면 클라이언트가 형식 목록(빈 목록)을 보낸다.
    assert!(pump(&mut st, &mut framed, &mut image, 10, || log.lock().unwrap().format_list_requested), "Monitor Ready 안 옴");
    let msgs = st.get_svc_processor_mut::<CliprdrClient>().unwrap().initiate_copy(&[]).unwrap();
    let bytes = st.process_svc_processor_messages(msgs).unwrap();
    send(&mut framed, bytes);

    // 2) Windows → Mac: 클라이언트가 텍스트를 복사했다고 알린다.
    let msgs = st
        .get_svc_processor_mut::<CliprdrClient>()
        .unwrap()
        .initiate_copy(&[ClipboardFormat::new(ClipboardFormatId::CF_UNICODETEXT)])
        .unwrap();
    let bytes = st.process_svc_processor_messages(msgs).unwrap();
    send(&mut framed, bytes);
    // 서버가 곧바로 텍스트를 요청해야 한다.
    assert!(
        pump(&mut st, &mut framed, &mut image, 10, || log.lock().unwrap().data_requested.is_some()),
        "서버가 Windows 클립보드를 요청하지 않음"
    );
    let msgs = st
        .get_svc_processor_mut::<CliprdrClient>()
        .unwrap()
        .submit_format_data(OwnedFormatDataResponse::new_unicode_string("윈도우에서 복사 ✓\r\n다음 줄 📷"))
        .unwrap();
    let bytes = st.process_svc_processor_messages(msgs).unwrap();
    send(&mut framed, bytes);
    assert!(
        pump(&mut st, &mut framed, &mut image, 10, || !to_mac.lock().unwrap().is_empty()),
        "Mac 쪽에 텍스트가 오지 않음"
    );
    assert_eq!(to_mac.lock().unwrap()[0], "윈도우에서 복사 ✓\n다음 줄 📷");

    // 3) Mac → Windows: Mac 클립보드가 바뀌면 클라이언트에 형식 목록이 가야 한다.
    hub.set_local_text("맥에서 복사 ✓\n두 번째 줄".into());
    assert!(
        pump(&mut st, &mut framed, &mut image, 10, || log
            .lock()
            .unwrap()
            .remote_formats
            .contains(&ClipboardFormatId::CF_UNICODETEXT)),
        "Windows 쪽에 복사 알림이 오지 않음"
    );
    // 붙여넣기: 클라이언트가 텍스트를 요청한다.
    let msgs = st
        .get_svc_processor_mut::<CliprdrClient>()
        .unwrap()
        .initiate_paste(ClipboardFormatId::CF_UNICODETEXT)
        .unwrap();
    let bytes = st.process_svc_processor_messages(msgs).unwrap();
    send(&mut framed, bytes);
    assert!(
        pump(&mut st, &mut framed, &mut image, 10, || log.lock().unwrap().received_text.is_some()),
        "Windows 쪽에 텍스트가 오지 않음"
    );
    assert_eq!(log.lock().unwrap().received_text.as_deref(), Some("맥에서 복사 ✓\r\n두 번째 줄"));

    // 4K capture crosses thousands of static channel fragments.
    let mut dib = vec![0u8; 40];
    dib[0] = 40;
    dib[4..8].copy_from_slice(&3840u32.to_le_bytes());
    dib[8..12].copy_from_slice(&2160u32.to_le_bytes());
    dib[12] = 1;
    dib[14] = 32;
    dib[20..24].copy_from_slice(&(3840u32 * 2160 * 4).to_le_bytes());
    dib.resize(40 + 3840 * 2160 * 4, 255);
    for (i, p) in dib[40..].chunks_exact_mut(4).enumerate() {
        p[0] = i as u8;
        p[1] = (i / 3840) as u8;
    }
    let format = ClipboardFormatId::CF_DIB;
    let msgs = st.get_svc_processor_mut::<CliprdrClient>().unwrap()
        .initiate_copy(&[ClipboardFormat::new(format)]).unwrap();
    send(&mut framed, st.process_svc_processor_messages(msgs).unwrap());
    assert!(pump(&mut st, &mut framed, &mut image, 10, ||
        log.lock().unwrap().data_requested == Some(format)));
    let msgs = st.get_svc_processor_mut::<CliprdrClient>().unwrap()
        .submit_format_data(OwnedFormatDataResponse::new_data(dib.clone())).unwrap();
    send(&mut framed, st.process_svc_processor_messages(msgs).unwrap());
    assert!(pump(&mut st, &mut framed, &mut image, 10, || !images.lock().unwrap().is_empty()));
    assert_eq!(images.lock().unwrap()[0], dib);
    dib[40] = 77;
    hub.set_local(None, Some(dib.clone()));
    assert!(pump(&mut st, &mut framed, &mut image, 10, ||
        log.lock().unwrap().remote_formats.contains(&format)));
    let msgs = st.get_svc_processor_mut::<CliprdrClient>().unwrap().initiate_paste(format).unwrap();
    send(&mut framed, st.process_svc_processor_messages(msgs).unwrap());
    assert!(pump(&mut st, &mut framed, &mut image, 30, || log.lock().unwrap().received_data == dib));
    // Same connection must still accept text after both large transfers.
    log.lock().unwrap().data_requested = None;
    let text = ClipboardFormatId::CF_UNICODETEXT;
    let msgs = st.get_svc_processor_mut::<CliprdrClient>().unwrap()
        .initiate_copy(&[ClipboardFormat::new(text)]).unwrap();
    send(&mut framed, st.process_svc_processor_messages(msgs).unwrap());
    assert!(pump(&mut st, &mut framed, &mut image, 10, || log.lock().unwrap().data_requested == Some(text)));
    let msgs = st.get_svc_processor_mut::<CliprdrClient>().unwrap()
        .submit_format_data(OwnedFormatDataResponse::new_unicode_string("다시 텍스트")).unwrap();
    send(&mut framed, st.process_svc_processor_messages(msgs).unwrap());
    assert!(pump(&mut st, &mut framed, &mut image, 10, ||
        to_mac.lock().unwrap().last().is_some_and(|s| s == "다시 텍스트")));
}

mod danger {
    use tokio_rustls::rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName, UnixTime};
    use tokio_rustls::rustls::{DigitallySignedStruct, Error, SignatureScheme};

    #[derive(Debug)]
    pub struct NoVerify;

    impl ServerCertVerifier for NoVerify {
        fn verify_server_cert(
            &self, _: &CertificateDer<'_>, _: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime,
        ) -> Result<ServerCertVerified, Error> {
            Ok(ServerCertVerified::assertion())
        }
        fn verify_tls12_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
            Ok(HandshakeSignatureValid::assertion())
        }
        fn verify_tls13_signature(&self, _: &[u8], _: &CertificateDer<'_>, _: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, Error> {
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
            ]
        }
    }
}
