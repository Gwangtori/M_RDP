//! M_RDP 서버 코어.
//!
//! 메뉴바 앱(Swift)에 정적 라이브러리로 링크된다. 앱과 같은 프로세스에서 돌기 때문에
//! 화면 기록·손쉬운 사용 권한을 앱과 함께 쓴다. C API는 `include/mrdp_core.h` 참고.

pub mod display;
pub mod inject;
pub mod keymap;
mod admission;
mod link;
pub mod session;
pub mod clipboard;
pub mod tls;

use std::ffi::{c_char, c_void, CStr};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

use anyhow::Context as _;
use bytes::Bytes;
use ironrdp_server::{Credentials, RdpServer, ServerEvent};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{error, info};

use display::{Cursor, Display, Frame, FrameStore};
use session::{Callbacks, InputHandler, Session, StateCallback, UiCallback, STATE_ERROR, STATE_LISTENING};

/// Swift에서 넘겨주는 시작 설정
#[repr(C)]
pub struct MrdpConfig {
    pub port: u16,
    pub username: *const c_char,
    pub password: *const c_char,
    /// 인증서·로그를 둘 폴더 (~/Library/Application Support/M_RDP)
    pub data_dir: *const c_char,
    pub send_cursor_shape: bool,
    pub right_alt_is_hangul: bool,
    pub ctx: *mut c_void,
    pub on_ui: Option<UiCallback>,
    pub on_keys: Option<session::KeyCallback>,
    pub on_state: Option<StateCallback>,
    /// Windows에서 복사한 텍스트를 Mac 클립보드에 넣는 콜백 (UTF-8)
    pub on_clipboard: Option<ClipboardCallback>,
    pub clipboard_sync: bool,
    /// Windows에서 복사한 그림(CF_DIB 바이트)을 Mac 클립보드에 넣는 콜백
    pub on_clipboard_image: Option<ClipboardImageCallback>,
}

/// # Safety
/// Borrow a live on_keys batch before posting or discarding it.
#[no_mangle]
pub unsafe extern "C" fn mrdp_input_kind(batch: *const c_void) -> i32 {
    use keymap::{Action, flags, vk};
    match unsafe { batch.cast::<session::InputBatch>().as_ref() } {
        Some(session::InputBatch::ReleasePointer(_)) => 2,
        Some(session::InputBatch::Keys(keys)) => match keys.as_slice() {
            [Action::Key { code: vk::LEFT | vk::RIGHT, down: true, flags: flags::CONTROL }] => 1,
            _ if keys.iter().all(|a| matches!(a, Action::Key {down:false,..}
                | Action::Modifier {down:false,..} | Action::Unicode {down:false,..})) => 3,
            _ => 0,
        },
        _ => 0,
    }
}

#[test]
fn two_quickly_cut_video_sessions_are_followed_by_one_without_video() {
    let (t, s) = (std::time::Instant::now(), std::time::Duration::from_secs);
    let mut v = ironrdp_server::VideoTrial::new();
    assert!(v.allow(t));
    // 한 번 금방 끊은 것은 그냥 다시 접속한 것이다.
    v.started(t); v.ended(t + s(10));
    assert!(v.allow(t + s(12)));
    v.started(t + s(12)); v.ended(t + s(20));
    assert!(!v.allow(t + s(22)));
    // 그 접속이 끝나면 다시 H.264를 쓴다.
    v.ended(t + s(30));
    assert!(v.allow(t + s(31)));
    // 오래 썼으면 (34초도) 그 앞에 금방 끊은 것은 잊는다.
    v.started(t + s(31)); v.ended(t + s(40));
    assert!(v.allow(t + s(41)));
    v.started(t + s(41)); v.ended(t + s(75));
    assert!(v.allow(t + s(76)));
    v.started(t + s(76)); v.ended(t + s(80));
    assert!(v.allow(t + s(81)));
    // 한참 뒤에 다시 접속해도 잊는다.
    v.started(t + s(81)); v.ended(t + s(85));
    assert!(v.allow(t + s(300)));
    v.started(t + s(300)); v.ended(t + s(305));
    assert!(v.allow(t + s(306)));
}

/// 밀린 화면 전환을 정리할 때 쓴다. -1 왼쪽, 1 오른쪽 전환, 2 순서가 바뀌어도 되는 것(수정자만, 마우스 이동), 0 그 밖.
///
/// # Safety
/// Borrow a live on_keys batch before posting or discarding it.
#[no_mangle]
pub unsafe extern "C" fn mrdp_space_step(batch: *const c_void) -> i32 {
    use keymap::{Action, vk};
    match unsafe { batch.cast::<session::InputBatch>().as_ref() } {
        Some(session::InputBatch::Keys(keys)) => match keys.as_slice() {
            chord if is_space_chord(chord) => if matches!(chord[0], Action::Key { code: vk::LEFT, .. }) { -1 } else { 1 },
            _ if keys.iter().all(|a| matches!(a, Action::Modifier { .. })) => 2,
            _ => 0,
        },
        Some(session::InputBatch::Pointer(_, ironrdp_server::MouseEvent::Move { .. } | ironrdp_server::MouseEvent::RelMove { .. }, ..)) => 2,
        _ => 0,
    }
}

/// Win+←/→가 바뀐 ⌃← / ⌃→ 하나
pub(crate) fn is_space_chord(actions: &[keymap::Action]) -> bool {
    matches!(actions, [keymap::Action::Key { code: keymap::vk::LEFT | keymap::vk::RIGHT, down: true, flags: keymap::flags::CONTROL }])
}

#[test]
fn only_control_horizontal_arrows_are_space_shortcuts() {
    use keymap::{flags::*, vk::{LEFT, RIGHT, UP}};
    for (code, down, flags, kind) in [(LEFT,true,CONTROL,1),(RIGHT,true,CONTROL,1),
        (LEFT,true,OPTION,0),(LEFT,true,COMMAND,0),(LEFT,true,0,0),(UP,true,CONTROL,0),
        (RIGHT,false,CONTROL,3)] {
        let batch = session::InputBatch::Keys(vec![keymap::Action::Key{code,down,flags}]);
        assert_eq!(unsafe { mrdp_input_kind(std::ptr::from_ref(&batch).cast()) },kind);
        let step = match (kind, code) { (1, LEFT) => -1, (1, _) => 1, _ => 0 };
        assert_eq!(unsafe { mrdp_space_step(std::ptr::from_ref(&batch).cast()) },step);
    }
}

/// # Safety
/// Borrow a live on_keys batch before it is posted or discarded.
#[no_mangle]
pub unsafe extern "C" fn mrdp_is_paste(batch: *const c_void) -> bool {
    let Some(session::InputBatch::Keys(keys)) = (unsafe { batch.cast::<session::InputBatch>().as_ref() })
        else { return false };
    keys.iter().any(|a| matches!(a, keymap::Action::Key {
        code: keymap::vk::ANSI_V, down: true, flags
    } if flags & keymap::flags::COMMAND != 0))
}

/// # Safety
/// Borrow a live on_keys batch before it is posted or discarded.
#[no_mangle]
pub unsafe extern "C" fn mrdp_is_copy_or_cut(batch: *const c_void) -> bool {
    let Some(session::InputBatch::Keys(keys)) = (unsafe { batch.cast::<session::InputBatch>().as_ref() })
        else { return false };
    keys.iter().any(|a| matches!(a, keymap::Action::Key {
        code: keymap::vk::ANSI_C | keymap::vk::ANSI_X, down: true, flags: keymap::flags::COMMAND
    }))
}

#[test]
fn clipboard_commands_require_command_down() {
    for (code, down, flags, copy, paste) in [
        (8, true, keymap::flags::COMMAND, true, false),
        (7, true, keymap::flags::COMMAND, true, false),
        (8, false, keymap::flags::COMMAND, false, false),
        (8, true, keymap::flags::CONTROL, false, false),
        (9, true, keymap::flags::COMMAND, false, true),
        (9, true, 0, false, false),
    ] {
        let batch = session::InputBatch::Keys(vec![keymap::Action::Key { code, down, flags }]);
        let ptr = std::ptr::addr_of!(batch).cast();
        assert_eq!(unsafe { mrdp_is_copy_or_cut(ptr) }, copy);
        assert_eq!(unsafe { mrdp_is_paste(ptr) }, paste);
    }
}

/// # Safety
/// Consumes an unposted paste batch when the incoming image failed.
#[no_mangle]
pub unsafe extern "C" fn mrdp_discard_keys(batch: *mut c_void) {
    if !batch.is_null() { drop(unsafe { Box::from_raw(batch.cast::<session::InputBatch>()) }); }
}

fn guest_edit(keys: &[keymap::Action]) -> Option<(u16, bool, u64)> {
    use keymap::{Action, flags, vk};
    match keys {
        [Action::Key { code: code @ (0x00 | vk::ANSI_Z | vk::ANSI_X | vk::ANSI_C | vk::ANSI_V), down, flags: f }]
            if *f == flags::COMMAND || *f == flags::COMMAND | flags::SHIFT => Some((*code, *down, *f)),
        _ => None,
    }
}

#[test]
fn guest_allows_only_system_space_chords_with_utm_in_front() {
    use keymap::{flags::*, vk::{LEFT,RIGHT,UP}};
    for (code, flags, target) in [(LEFT,CONTROL,0),(RIGHT,CONTROL,0),
        (LEFT,OPTION,1),(RIGHT,0,1),(LEFT,COMMAND,1),(UP,CONTROL,1)] {
        let batch = session::InputBatch::Keys(vec![keymap::Action::Key{code,down:true,flags}]);
        let (mut x,mut y) = (0.,0.);
        assert_eq!(unsafe { mrdp_guest_target(std::ptr::from_ref(&batch).cast(),&mut x,&mut y) },target);
    }
}

#[test]
fn only_app_edit_events_bypass_the_guest_keyboard() {
    use keymap::{Action, flags, vk};
    for down in [true, false] {
        for code in [0x00, vk::ANSI_Z, vk::ANSI_C, vk::ANSI_X, vk::ANSI_V] {
            for flags in [flags::COMMAND,flags::COMMAND | flags::SHIFT] {
                assert_eq!(guest_edit(&[Action::Key {code,down,flags}]),Some((code,down,flags)));
            }
            assert_eq!(guest_edit(&[Action::Key {code,down,flags:flags::CONTROL}]),None);
        }
        for code in [vk::TAB,vk::ANSI_3,vk::LEFT,vk::RIGHT] {
            assert_eq!(guest_edit(&[Action::Key {code,down,flags:flags::COMMAND}]),None);
        }
    }
}

/// # Safety
/// Borrow a live batch and two writable coordinates on the input queue.
#[no_mangle]
pub unsafe extern "C" fn mrdp_guest_target(batch: *const c_void, x: *mut f64, y: *mut f64) -> i32 {
    let Some(b) = (unsafe { batch.cast::<session::InputBatch>().as_ref() }) else { return 0 };
    if let session::InputBatch::Keys(keys) = b {
        if guest_edit(keys).is_some() { return 3; }
        // The system consumes a Spaces chord even when UTM is frontmost.
        // Do not forward standalone modifier downs or ordinary keys to UTM.
        return match unsafe { mrdp_input_kind(batch) } {
            1 | 3 => 0,
            _ => 1,
        };
    }
    if let Some((px, py)) = b.press_position() {
        unsafe { *x = px; *y = py; }
        return 2;
    }
    0
}

/// # Safety
/// Call exactly once on the main queue for each non-discarded opaque batch from on_keys.
#[no_mangle]
pub unsafe extern "C" fn mrdp_post_keys(batch: *mut c_void, guest_pid: i32) {
    if batch.is_null() { return; }
    let batch = unsafe { Box::from_raw(batch.cast::<session::InputBatch>()) };
    if guest_pid > 0 {
        if let session::InputBatch::Keys(keys) = batch.as_ref() {
            if let Some((code, down, flags)) = guest_edit(keys) {
                inject::post_guest_edit(guest_pid, code, down, flags);
                return;
            }
        }
    }
    batch.post();
}

pub type ClipboardImageCallback = extern "C" fn(ctx: *mut c_void, data: *const u8, len: usize, epoch: u64);

/// Mac 클립보드가 바뀌었다: 텍스트(없으면 NULL)와 그림(CF_DIB, 없으면 NULL/0)
///
/// # Safety
/// `text`는 NULL이거나 NUL로 끝나는 UTF-8, `dib`는 NULL이거나 `len` 바이트를 읽을 수 있어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_clipboard_set_local(text: *const c_char, dib: *const u8, len: usize) {
    // SAFETY: 위 문서 참고
    let t = if text.is_null() { None } else { Some(unsafe { cstr(text) }) };
    let d = if dib.is_null() || len == 0 { None } else { Some(unsafe { std::slice::from_raw_parts(dib, len) }.to_vec()) };
    clipboard_hub().set_local(t, d);
}

pub type ClipboardCallback = extern "C" fn(ctx: *mut c_void, text: *const c_char, epoch: u64);

/// 클립보드 공유 상태 (앱 수명 동안 하나)
fn clipboard_hub() -> &'static Arc<clipboard::ClipboardHub> {
    static HUB: OnceLock<Arc<clipboard::ClipboardHub>> = OnceLock::new();
    HUB.get_or_init(|| clipboard::ClipboardHub::new(true))
}

#[no_mangle]
pub extern "C" fn mrdp_clipboard_epoch() -> u64 {
    clipboard_hub().epoch()
}

/// 지금 클립보드의 주인이 Windows인지 (접속 직후 Mac 것으로 덮어쓰지 않기 위해)
#[no_mangle]
pub extern "C" fn mrdp_clipboard_remote_owned() -> bool {
    clipboard_hub().remote_owned()
}

/// Windows가 복사한 내용이 오는 중인지
#[no_mangle]
pub extern "C" fn mrdp_clipboard_expecting() -> bool {
    clipboard_hub().expecting()
}

/// 클립보드 동기화 켜기/끄기
#[no_mangle]
pub extern "C" fn mrdp_set_clipboard_sync(on: bool) {
    clipboard_hub().set_enabled(on);
}

/// Mac 클립보드 텍스트가 바뀌었다고 알린다.
///
/// # Safety
/// `text`는 NUL로 끝나는 UTF-8 문자열이어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_clipboard_set_local_text(text: *const c_char) {
    // SAFETY: 위 문서 참고
    let t = unsafe { cstr(text) };
    clipboard_hub().set_local_text(t);
}

struct Running {
    credentials: tokio::sync::watch::Sender<Option<Credentials>>,
    events: UnboundedSender<ServerEvent>,
    stop: Arc<tokio::sync::Notify>,
    thread: JoinHandle<()>,
    session: Arc<Session>,
}

static FRAMES: OnceLock<Arc<FrameStore>> = OnceLock::new();
static RUNNING: Mutex<Option<Running>> = Mutex::new(None);
static LOG_INIT: OnceLock<()> = OnceLock::new();

fn frames() -> &'static Arc<FrameStore> {
    FRAMES.get_or_init(|| Arc::new(FrameStore::default()))
}

fn running() -> std::sync::MutexGuard<'static, Option<Running>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

unsafe fn cstr(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: 호출자가 NUL로 끝나는 유효한 문자열을 넘긴다.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// 로그 파일이 5MB를 넘으면 mrdp.log.1로 넘기고 새로 쓴다 (최대 약 10MB).
/// 앱은 며칠씩 켜져 있으므로 시작할 때만이 아니라 쓰는 도중에도 확인한다.
struct RotatingLog {
    path: std::path::PathBuf,
    file: std::fs::File,
    size: u64,
}

impl RotatingLog {
    const LIMIT: u64 = 5 * 1024 * 1024;

    fn open(path: std::path::PathBuf) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mut log = Self { path, file, size };
        if log.size >= Self::LIMIT {
            log.rotate()?;
        }
        Ok(log)
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        let old = self.path.with_extension("log.1");
        let _ = std::fs::rename(&self.path, old);
        self.file = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
        self.size = 0;
        Ok(())
    }
}

impl std::io::Write for RotatingLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.size >= Self::LIMIT {
            let _ = self.rotate();
        }
        let n = self.file.write(buf)?;
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

fn init_logging(data_dir: &std::path::Path) {
    LOG_INIT.get_or_init(|| {
        use tracing_subscriber::EnvFilter;
        let filter = EnvFilter::try_from_env("MRDP_LOG").unwrap_or_else(|_| EnvFilter::new("info,ironrdp_server::encoder=error,ironrdp_server::encoder::desktop::desktop_motion=info"));
        let file = RotatingLog::open(data_dir.join("mrdp.log"));
        match file {
            Ok(f) => {
                let _ = tracing_subscriber::fmt()
                    .with_env_filter(filter)
                    .with_ansi(false)
                    .with_writer(Mutex::new(f))
                    .try_init();
            }
            Err(_) => {
                let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
            }
        }
    });
}

/// 서버를 시작한다. 성공하면 0, 이미 실행 중이면 1, 설정 오류면 -1.
///
/// # Safety
/// `config`와 그 안의 문자열 포인터는 호출 동안 유효해야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_start(config: *const MrdpConfig) -> i32 {
    if config.is_null() {
        return -1;
    }
    // SAFETY: 위에서 null 확인
    let c = unsafe { &*config };
    let mut guard = running();
    if guard.is_some() {
        return 1;
    }

    // SAFETY: MrdpConfig 문서 참고
    let (username, password, data_dir) = unsafe { (cstr(c.username), cstr(c.password), cstr(c.data_dir)) };
    if username.is_empty() || password.is_empty() || data_dir.is_empty() {
        return -1;
    }
    let data_dir = PathBuf::from(data_dir);
    let _ = std::fs::create_dir_all(&data_dir);
    init_logging(&data_dir);

    let callbacks = Callbacks { ctx: c.ctx, on_ui: c.on_ui, on_keys: c.on_keys, on_state: c.on_state };
    let keycfg = keymap::Config { right_alt_is_hangul: c.right_alt_is_hangul, ..keymap::Config::default() };
    let session = Arc::new(Session::new(callbacks, keycfg));
    let addr = SocketAddr::from(([0, 0, 0, 0], c.port));
    let send_cursor_shape = c.send_cursor_shape;
    clipboard_hub().set_enabled(c.clipboard_sync);
    let clip_sink: clipboard::TextSink = {
        let (ctx, cb) = (c.ctx as usize, c.on_clipboard);
        Arc::new(move |text: String, epoch| {
            if let (Some(f), Ok(cs)) = (cb, std::ffi::CString::new(text)) {
                f(ctx as *mut c_void, cs.as_ptr(), epoch);
            }
        })
    };
    let image_sink: clipboard::ImageSink = {
        let (ctx, cb) = (c.ctx as usize, c.on_clipboard_image);
        Arc::new(move |data: Vec<u8>, epoch| {
            if let Some(f) = cb {
                f(ctx as *mut c_void, data.as_ptr(), data.len(), epoch);
            }
        })
    };

    let (tx, rx) = std::sync::mpsc::channel();
    let thread_session = Arc::clone(&session);
    let stop = Arc::new(tokio::sync::Notify::new());
    let thread_stop = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("mrdp-server".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    error!("tokio runtime: {e}");
                    thread_session.state(STATE_ERROR);
                    return;
                }
            };
            let result = rt.block_on(async {
                let mut server = build_server(addr, &data_dir, Arc::clone(&thread_session), send_cursor_shape, clip_sink, image_sink)
                    .context("서버 구성 실패")?;
                server.set_credentials(Some(Credentials { username, password, domain: None }));
                let _ = tx.send((server.event_sender().clone(), server.credential_sender()));
                info!(%addr, "listening");
                thread_session.state(STATE_LISTENING);
                serve(&mut server, addr, thread_stop).await
            });
            if let Err(e) = result {
                error!("server stopped: {e:#}");
                thread_session.state(STATE_ERROR);
            }
        });
    let Ok(thread) = thread else { return -1 };

    match rx.recv() {
        Ok((events, credentials)) => {
            *guard = Some(Running { credentials, events, stop, thread, session });
            0
        }
        Err(_) => {
            // 시작 전에 실패함 (인증서 등). 로그 참고.
            let _ = thread.join();
            -1
        }
    }
}

fn build_server(
    addr: SocketAddr,
    data_dir: &std::path::Path,
    session: Arc<Session>,
    send_cursor_shape: bool,
    clip_sink: clipboard::TextSink,
    image_sink: clipboard::ImageSink,
) -> anyhow::Result<RdpServer> {
    let identity = tls::load_or_create_identity(data_dir)?;
    let acceptor = identity.make_acceptor()?;
    let display = Display { store: Arc::clone(frames()), session: Arc::clone(&session), send_cursor_shape };
    Ok(RdpServer::builder()
        .with_addr(addr)
        .with_hybrid(acceptor, identity.pub_key)
        .with_input_handler(InputHandler(session))
        .with_display_handler(display)
        .with_honor_client_desktop_size(true)
        .with_display_suppressed_handle(Arc::clone(&frames().suppressed))
        .with_cliprdr_factory(Some(Box::new(clipboard::Factory {
            hub: Arc::clone(clipboard_hub()),
            sink: clip_sink,
            image_sink: Some(image_sink),
        })))
        .with_bitmap_codecs(server_codecs())
        .build())
}

/// 서버가 지원한다고 알리는 화면 압축 방식: 기본(RemoteFX, QOI) + NSCodec.
/// 안드로이드 RDP 앱은 NSCodec만 지원해서, 이게 없으면 화면이 압축 없이 원본으로 간다.
pub fn server_codecs() -> ironrdp_pdu::rdp::capability_sets::BitmapCodecs {
    use ironrdp_pdu::rdp::capability_sets::{server_codecs_capabilities, Codec, CodecProperty, NsCodec};
    let mut codecs = server_codecs_capabilities(&[]).expect("기본 코덱 목록");
    codecs.0.push(Codec {
        id: 0,
        property: CodecProperty::NsCodec(NsCodec {
            is_dynamic_fidelity_allowed: true,
            is_subsampling_allowed: false,
            color_loss_level: 3,
        }),
    });
    codecs
}

/// 접속을 받는다. 새 접속이 NLA 인증을 통과한 뒤에만 기존 연결을 교체한다.
/// (ironrdp의 run()은 한 번에 하나만 처리해서, 휴대폰이 붙어 있으면 PC 접속이 검은 화면으로 기다렸다)
pub async fn serve(server: &mut RdpServer, addr: SocketAddr, stop: Arc<tokio::sync::Notify>) -> anyhow::Result<()> {
    let socket = if addr.is_ipv4() { tokio::net::TcpSocket::new_v4()? } else { tokio::net::TcpSocket::new_v6()? };
    socket.set_reuseaddr(true)?;
    // 보내기 대기열을 작게: 네트워크가 느릴 때 오래된 화면이 커널 버퍼에 쌓여
    // 화면이 몇 백 ms씩 늦게 보이는 것을 막는다 (접속 소켓이 이 값을 물려받음).
    // 대기열이 차면 서버는 쌓아 두지 않고 그 사이 화면을 건너뛰고 최신 화면을 보낸다.
    let _ = socket.set_send_buffer_size(256 * 1024);
    socket.bind(addr).context("포트 열기 실패")?;
    let listener = socket.listen(16)?;
    server.enable_autodetect();
    admission::run(server, listener, stop).await
}

/// 연결을 유지한 채 최신 화면을 다시 보낸다.
#[no_mangle]
pub extern "C" fn mrdp_refresh_screen() {
    if let Some(r) = running().as_ref() {
        let _ = r.events.send(ServerEvent::RefreshScreen);
    }
}

/// 서버를 멈춘다.
#[no_mangle]
pub extern "C" fn mrdp_stop() {
    let r = running().take();
    if let Some(r) = r {
        r.session.release_all();
        let _ = r.events.send(ServerEvent::Quit("stop".into()));
        r.stop.notify_one();
        let _ = r.thread.join();
    }
}

/// 접속 계정을 바꾼다 (다음 접속부터 적용).
///
/// # Safety
/// 문자열 포인터는 호출 동안 유효해야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_set_credentials(username: *const c_char, password: *const c_char) {
    // SAFETY: 위 문서 참고
    let (username, password) = unsafe { (cstr(username), cstr(password)) };
    if let Some(r) = running().as_ref() {
        r.credentials.send_replace(Some(Credentials { username, password, domain: None }));
    }
}

/// 최신 화면 프레임 (BGRA). 서버가 멈춰 있어도 호출해도 된다.
///
/// # Safety
/// `bgra`는 `stride * height` 바이트 이상 읽을 수 있어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_push_frame(bgra: *const u8, width: u32, height: u32, stride: u32) {
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else { return };
    if bgra.is_null() || w == 0 || h == 0 || (stride as usize) < usize::from(w) * 4 {
        return;
    }
    let len = stride as usize * usize::from(h);
    // SAFETY: 위 문서 참고
    let data = Bytes::copy_from_slice(unsafe { std::slice::from_raw_parts(bgra, len) });
    frames().push_frame(Frame { width: w, height: h, stride: stride as usize, data });
}

/// `mrdp_push_shared_frame`으로 받은 화면. 마지막 참조가 사라지면 주인에게 돌려준다.
struct SharedFrame {
    data: *const u8,
    len: usize,
    owner: *mut std::ffi::c_void,
    release: extern "C" fn(*mut std::ffi::c_void),
}

// SAFETY: 돌려줄 때까지 내용이 바뀌지 않고, release는 어느 스레드에서 불러도 된다 (아래 함수의 조건).
unsafe impl Send for SharedFrame {}

impl AsRef<[u8]> for SharedFrame {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: data..data+len은 release를 부를 때까지 읽을 수 있다.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }
}

impl Drop for SharedFrame {
    fn drop(&mut self) {
        (self.release)(self.owner);
    }
}

/// 새 화면을 복사하지 않고 넣는다. 어떤 경우든 `release(owner)`를 정확히 한 번 부른다.
///
/// # Safety
/// `bgra`는 `stride * height` 바이트를 읽을 수 있어야 하고, `release`가 불릴 때까지 내용이 바뀌면 안 된다.
/// `release`는 어느 스레드에서 불러도 되어야 한다.
/// `changed`는 NULL이거나 `changed_len`바이트를 읽을 수 있어야 한다. 부르는 동안에만 읽는다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_push_shared_frame(
    bgra: *const u8, width: u32, height: u32, stride: u32,
    owner: *mut std::ffi::c_void, release: extern "C" fn(*mut std::ffi::c_void),
    changed: *const u8, changed_len: usize,
) {
    let frame = SharedFrame { data: bgra, len: stride as usize * height as usize, owner, release };
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else { return };
    if bgra.is_null() || w == 0 || h == 0 || (stride as usize) < usize::from(w) * 4 {
        return;
    }
    // SAFETY: 위 문서 참고
    let changed = (!changed.is_null()).then(|| unsafe { std::slice::from_raw_parts(changed, changed_len) });
    frames().push_changed(Frame { width: w, height: h, stride: stride as usize, data: Bytes::from_owner(frame) }, changed);
}

/// Mac 화면 크기 (포인트). 캡처는 접속 중에만 돌기 때문에 접속 협상 때 쓸 크기를 미리 알려 준다.
#[no_mangle]
pub extern "C" fn mrdp_set_desktop_size(width: u32, height: u32) {
    if let (Ok(width), Ok(height)) = (u16::try_from(width), u16::try_from(height)) {
        if width > 0 && height > 0 {
            let before = frames().output();
            frames().set_size_hint(ironrdp_server::DesktopSize { width, height });
            // 접속 중에 Mac 해상도가 바뀌면 마우스 좌표 배율도 바로 맞춘다.
            // 크기가 그대로면 건드리지 않는다: 휴대폰에서 옆으로 옮겨 본 화면 위치(pan)가
            // 처음으로 돌아가 터치한 곳과 클릭되는 곳이 어긋난다 (화면이 깨어날 때 등 알림은 자주 온다).
            let after = frames().output();
            if let (Some(r), Some(l)) = (running().as_ref(), after) {
                if before != after {
                    r.session.set_pointer_map(l.map);
                }
            }
        }
    }
}

/// 화면 배율 (Retina = 2.0). 큰 클라이언트 창에는 이 배율까지 실제 픽셀로 보낸다.
#[no_mangle]
pub extern "C" fn mrdp_set_backing_scale(scale: f64) {
    if scale.is_finite() && scale >= 1.0 {
        frames().set_backing_scale(scale);
    }
}

/// Mac 주 화면이 지원하는 해상도들 (포인트, [w0,h0,w1,h1,...])
///
/// # Safety
/// `pairs`는 `count * 2`개의 u32를 읽을 수 있어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_set_display_modes(pairs: *const u32, count: usize) {
    if pairs.is_null() {
        return;
    }
    // SAFETY: 위 문서 참고
    let v = unsafe { std::slice::from_raw_parts(pairs, count * 2) };
    let modes = v
        .chunks(2)
        .filter_map(|c| Some(ironrdp_server::DesktopSize { width: u16::try_from(c[0]).ok()?, height: u16::try_from(c[1]).ok()? }))
        .collect();
    frames().set_modes(modes);
}

/// 크게 움직이는 화면을 H.264로 보낼지 (켜면 다음 접속부터)
#[no_mangle]
pub extern "C" fn mrdp_set_video(on: bool) {
    ironrdp_server::set_video_enabled(on);
}

#[no_mangle]
pub extern "C" fn mrdp_set_fill_height(on: bool) {
    frames().set_fill_height(on);
}

/// 접속하는 동안 Mac 해상도를 클라이언트 창에 맞출지
#[no_mangle]
pub extern "C" fn mrdp_set_match_display_mode(on: bool) {
    frames().set_match_mode(on);
}

/// 지금 접속에 맞춰 바꿔야 할 Mac 해상도 (포인트). 없으면 0.
///
/// # Safety
/// `width`, `height`는 쓸 수 있는 포인터여야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_wanted_mode(width: *mut u32, height: *mut u32) {
    let (w, h) = frames().wanted_mode().map(|s| (u32::from(s.width), u32::from(s.height))).unwrap_or((0, 0));
    // SAFETY: 위 문서 참고
    unsafe {
        if !width.is_null() { *width = w; }
        if !height.is_null() { *height = h; }
    }
}

/// 보낼 화면 안에서 Mac 화면이 놓일 자리 (x, y, w, h). 모르면 모두 0.
///
/// # Safety
/// 네 포인터 모두 쓸 수 있어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_content_rect(x: *mut u32, y: *mut u32, w: *mut u32, h: *mut u32) {
    let (a, b, c, d) = frames().output().map(|l| l.content).unwrap_or((0, 0, 0, 0));
    // SAFETY: 위 문서 참고
    unsafe {
        if !x.is_null() { *x = u32::from(a); }
        if !y.is_null() { *y = u32::from(b); }
        if !w.is_null() { *w = u32::from(c); }
        if !h.is_null() { *h = u32::from(d); }
    }
}

/// 지금 캡처해서 보내야 할 화면 크기 (클라이언트 창에 맞춘 크기). 모르면 0을 돌려준다.
///
/// # Safety
/// `width`, `height`는 쓸 수 있는 포인터여야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_output_size(width: *mut u32, height: *mut u32) {
    let (w, h) = frames().output().map(|l| (u32::from(l.capture.width), u32::from(l.capture.height))).unwrap_or((0, 0));
    // SAFETY: 위 문서 참고
    unsafe {
        if !width.is_null() { *width = w; }
        if !height.is_null() { *height = h; }
    }
}

/// 현재 마우스 커서 모양 (BGRA, 위→아래).
///
/// # Safety
/// `bgra`는 `width * height * 4` 바이트 이상 읽을 수 있어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_push_cursor(bgra: *const u8, width: u32, height: u32, hot_x: u32, hot_y: u32) {
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else { return };
    if bgra.is_null() || w == 0 || h == 0 {
        return;
    }
    let len = usize::from(w) * usize::from(h) * 4;
    // SAFETY: 위 문서 참고
    let bgra = unsafe { std::slice::from_raw_parts(bgra, len) }.to_vec();
    frames().push_cursor(Cursor {
        width: w,
        height: h,
        hot_x: u16::try_from(hot_x).unwrap_or(0).min(w - 1),
        hot_y: u16::try_from(hot_y).unwrap_or(0).min(h - 1),
        bgra,
    });
}

#[no_mangle]
pub extern "C" fn mrdp_set_guest_ctrl(enabled: bool) {
    if let Some(r) = running().as_ref() { r.session.set_guest_ctrl(enabled); }
}

/// 맨 앞 앱의 번들 ID (터미널 모드 판단용)
///
/// # Safety
/// `bundle_id`는 NUL로 끝나는 유효한 문자열이어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_set_frontmost_app(bundle_id: *const c_char) {
    // SAFETY: 위 문서 참고
    let id = unsafe { cstr(bundle_id) };
    if let Some(r) = running().as_ref() {
        r.session.set_frontmost_app(&id);
    }
}

/// 터미널 모드를 쓸 앱 목록 (쉼표로 구분한 번들 ID)
///
/// # Safety
/// `csv`는 NUL로 끝나는 유효한 문자열이어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_set_terminal_apps(csv: *const c_char) {
    // SAFETY: 위 문서 참고
    let csv = unsafe { cstr(csv) };
    let apps = csv.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
    if let Some(r) = running().as_ref() {
        r.session.set_terminal_apps(apps);
    }
}

/// TLS 인증서 SHA-256 지문 (첫 접속 때 mstsc 경고 창의 지문과 비교용). 버퍼에 쓰고 길이를 돌려준다.
///
/// # Safety
/// `data_dir`는 유효한 문자열, `out`은 `cap` 바이트 쓸 수 있어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_cert_fingerprint(data_dir: *const c_char, out: *mut c_char, cap: usize) -> usize {
    // SAFETY: 위 문서 참고
    let dir = PathBuf::from(unsafe { cstr(data_dir) });
    let Ok(fp) = tls::fingerprint(&dir) else { return 0 };
    let bytes = fp.as_bytes();
    if out.is_null() || cap <= bytes.len() {
        return 0;
    }
    // SAFETY: cap 확인 완료
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), bytes.len());
        *out.add(bytes.len()) = 0;
    }
    bytes.len()
}

/// 비밀번호 대신 저장할 NT 해시 문자열 (`$NTLM$:<32자리 hex>`).
/// sspi는 이 형식을 받으면 평문 비밀번호 없이 NLA 인증을 한다.
pub fn nt_hash_secret(password: &str) -> String {
    use md4::{Digest, Md4};
    let utf16: Vec<u8> = password.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let hash = Md4::digest(&utf16);
    let hex: String = hash.iter().map(|b| format!("{b:02X}")).collect();
    format!("$NTLM$:{hex}")
}

/// `nt_hash_secret`의 C 버전. 쓴 바이트 수를 돌려준다 (실패 시 0).
///
/// # Safety
/// `password`는 NUL로 끝나는 문자열, `out`은 `cap` 바이트 이상 쓸 수 있어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_nt_hash(password: *const c_char, out: *mut c_char, cap: usize) -> usize {
    // SAFETY: 위 문서 참고
    let secret = nt_hash_secret(&unsafe { cstr(password) });
    let bytes = secret.as_bytes();
    if out.is_null() || cap <= bytes.len() {
        return 0;
    }
    // SAFETY: cap 확인 완료
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), bytes.len());
        *out.add(bytes.len()) = 0;
    }
    bytes.len()
}

#[cfg(test)]
mod hash_tests {
    #[test]
    fn nt_hash_known_value() {
        // 잘 알려진 값: NT("password") = 8846F7EAEE8FB117AD06BDD830B7586C
        assert_eq!(super::nt_hash_secret("password"), "$NTLM$:8846F7EAEE8FB117AD06BDD830B7586C");
    }
}

/// Swift 쪽 메시지를 같은 로그 파일(mrdp.log)에 남긴다.
///
/// # Safety
/// `message`는 NUL로 끝나는 문자열이어야 한다.
#[no_mangle]
pub unsafe extern "C" fn mrdp_log(message: *const c_char) {
    // SAFETY: 위 문서 참고
    let m = unsafe { cstr(message) };
    tracing::info!(target: "app", "{m}");
}


#[cfg(test)]
mod log_tests {
    use std::io::Write as _;

    #[test]
    fn log_rotates_past_limit() {
        let dir = std::env::temp_dir().join(format!("mrdp-logtest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mrdp.log");
        let mut log = super::RotatingLog::open(path.clone()).unwrap();
        let line = vec![b'x'; 1024 * 1024];
        for _ in 0..7 {
            log.write_all(&line).unwrap();
        }
        let cur = std::fs::metadata(&path).unwrap().len();
        let old = std::fs::metadata(dir.join("mrdp.log.1")).unwrap().len();
        assert!(cur <= 5 * 1024 * 1024 && old >= 5 * 1024 * 1024, "cur={cur} old={old}");
        // 다시 열어도 크기를 이어서 센다
        drop(log);
        let reopened = super::RotatingLog::open(path).unwrap();
        assert_eq!(reopened.size, cur);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod shared_frame_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    extern "C" fn release(owner: *mut std::ffi::c_void) {
        // SAFETY: 아래 시험이 넘긴 카운터이며 시험이 끝날 때까지 살아 있다.
        unsafe { &*owner.cast::<AtomicUsize>() }.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn frame_is_released_once_and_never_written() {
        let count = AtomicUsize::new(0);
        let owner = std::ptr::from_ref(&count).cast_mut().cast();
        let pixels = vec![7u8; 8 * 4 * 4];
        // 잘못된 크기여도 돌려준다.
        // SAFETY: pixels는 시험 내내 살아 있고 바뀌지 않는다.
        unsafe { super::mrdp_push_shared_frame(pixels.as_ptr(), 8, 4, 8, owner, release, std::ptr::null(), 0) };
        assert_eq!(count.load(Ordering::SeqCst), 1);

        let data = bytes::Bytes::from_owner(super::SharedFrame {
            data: pixels.as_ptr(), len: pixels.len(), owner, release,
        });
        // 인코더가 이전 화면을 고쳐 쓸 때는 따로 복사한 것이어야 한다.
        let mut copy = bytes::BytesMut::from(data.clone());
        copy[0] = 1;
        assert_eq!(data[0], 7);
        let other = data.clone();
        drop(data);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        drop(other);
        drop(copy);
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}
