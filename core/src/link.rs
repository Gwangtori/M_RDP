//! 접속 회선의 상태를 1분에 한 번 적는다. 느릴 때 회선이 막힌 것인지, macOS가 스스로 줄여 보내는 것인지 구별한다.
//! 읽기만 하고 소켓을 붙잡지 않는다 (붙잡으면 접속이 끝나도 안 닫힌다).

use std::ffi::c_void;
use std::net::SocketAddr;
use std::os::fd::{BorrowedFd, RawFd};
use std::time::Duration;

const IPPROTO_TCP: i32 = 6;
/// netinet/tcp_private.h의 TCP_INFO와 struct tcp_info. 크기가 다르면 macOS가 바뀐 것이니 적지 않는다.
const TCP_INFO: i32 = 0x200;
const SIZE: usize = 424;

unsafe extern "C" {
    fn getsockopt(fd: i32, level: i32, name: i32, value: *mut c_void, len: *mut u32) -> i32;
}

#[derive(Clone, Copy, Default, Debug)]
struct Info { mss: u32, srtt: u32, best: u32, cwnd: u32, window: u32, queued: u32, resent: u64, ecn: bool, l4s: bool, marked: u64 }

fn read(fd: RawFd) -> Option<Info> {
    let mut raw = [0u8; 1024];
    let mut len = raw.len() as u32;
    // SAFETY: 버퍼의 크기를 함께 넘기고, 커널은 그 안에만 쓴다. fd가 닫혔으면 오류를 돌려준다.
    let status = unsafe { getsockopt(fd, IPPROTO_TCP, TCP_INFO, raw.as_mut_ptr().cast(), &mut len) };
    if status != 0 || len as usize != SIZE { return None; }
    let four = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().expect("4 bytes"));
    let eight = |at: usize| u64::from_le_bytes(raw[at..at + 8].try_into().expect("8 bytes"));
    Some(Info {
        mss: four(12), srtt: four(24), best: four(32), cwnd: four(40), window: four(48), queued: four(64),
        resent: eight(84), ecn: raw[246] & 4 != 0, l4s: raw[247] & 0x20 != 0, marked: eight(320),
    })
}

/// 이 번호의 소켓이 아직 그 접속인지. 닫힌 뒤 번호가 다른 소켓에 쓰일 수 있다.
fn same(fd: RawFd, peer: SocketAddr) -> bool {
    // SAFETY: 상대 주소만 묻는다. 닫혔거나 소켓이 아니면 오류가 돌아온다.
    let socket = unsafe { BorrowedFd::borrow_raw(fd) };
    socket2::SockRef::from(&socket).peer_addr().ok().and_then(|a| a.as_socket()) == Some(peer)
}

/// 접속이 끝날 때까지 본다.
pub(crate) async fn watch(fd: RawFd, peer: SocketAddr) {
    let mut before = Info::default();
    loop {
        let (mut last, mut least, mut most, mut full) = (None, u32::MAX, 0, 0);
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if !same(fd, peer) { return; }
            let Some(i) = read(fd) else { return; };
            least = least.min(i.cwnd);
            most = most.max(i.queued);
            full += u32::from(i.queued >= 128 * 1024);
            last = Some(i);
        }
        let Some(i) = last else { return; };
        tracing::info!(
            "회선 상태: 왕복 {}ms(최소 {}ms), 한 번에 보낼 양 {}KB(최소 {}KB), 받는 쪽 여유 {}KB, 대기열 최대 {}KB(많이 쌓임 {full}/12), 다시 보냄 {}KB, 혼잡 표시 {}개, ECN {}, L4S {}, MSS {}",
            i.srtt, i.best, i.cwnd / 1000, least / 1000, i.window / 1000, most / 1000,
            i.resent.saturating_sub(before.resent) / 1000, i.marked.saturating_sub(before.marked), i.ecn, i.l4s, i.mss,
        );
        before = i;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[test]
    fn reads_a_live_connection_and_notices_when_it_is_gone() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, peer) = listener.accept().unwrap();
        let fd = server.as_raw_fd();
        assert!(same(fd, peer));
        let info = read(fd).expect("tcp_info의 크기가 바뀜");
        println!("{info:?}");
        assert!((500..=65_535).contains(&info.mss) && info.cwnd >= info.mss && info.window > 0, "{info:?}");
        assert!(!same(fd, client.local_addr().map(|mut a| { a.set_port(1); a }).unwrap()));
        drop(server);
        assert!(!same(fd, peer));
    }
}
