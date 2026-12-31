use std::{collections::HashMap, net::IpAddr, sync::Arc, time::{Duration, Instant}};

use futures_util::{stream::FuturesUnordered, StreamExt};
use ironrdp_server::{NlaConnection, NlaFailure, RdpServer};
use tokio::{net::TcpListener, sync::Notify};
use tracing::{info, warn};

// The app serves one authenticated desktop at a time. Never identify a
// pending handshake as the current clipboard recipient.
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
static ACTIVE_IPV4: AtomicU32 = AtomicU32::new(0);

/// 외부(공인 IP) 주소에서 오는 접속도 받을지. 기본은 꺼짐: 사설망에서만 받는다.
static ALLOW_EXTERNAL: AtomicBool = AtomicBool::new(false);

#[no_mangle]
pub extern "C" fn mrdp_set_allow_external(on: bool) {
    ALLOW_EXTERNAL.store(on, Ordering::Release);
    info!(on, "외부 접속 허용 설정");
}

#[no_mangle]
pub extern "C" fn mrdp_active_ipv4() -> u32 {
    ACTIVE_IPV4.load(Ordering::Acquire)
}

struct ActivePeer;
impl Drop for ActivePeer {
    fn drop(&mut self) {
        ACTIVE_IPV4.store(0, Ordering::Release);
    }
}

const WINDOW: Duration = Duration::from_secs(60);
const BLOCK: Duration = Duration::from_secs(300);
const MAX_PENDING: usize = 16;
/// 외부 주소 전체에서 이 시간 안에 이만큼 틀리면, 외부 접속을 한동안 모두 막는다.
/// 주소마다 막는 것만으로는 여러 주소(봇넷, IPv6 주소 바꾸기)로 나눠 대입하는 것을 못 막는다.
/// 사설망 접속은 막지 않는다 (집 안에서는 계속 들어올 수 있게).
const GLOBAL_WINDOW: Duration = Duration::from_secs(600);
const GLOBAL_MAX_FAILURES: usize = 20;
const GLOBAL_BLOCK: Duration = Duration::from_secs(900);

/// 시도 횟수를 세는 단위. IPv6는 한 사람이 /64 안의 주소를 마음대로 바꿀 수 있으므로 /64로 묶는다.
fn peer_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(std::net::Ipv6Addr::from(u128::from(v6) & !((1u128 << 64) - 1))),
        },
    }
}

#[derive(Default)]
struct ExternalGuard {
    failures: Vec<Instant>,
    until: Option<Instant>,
}

impl ExternalGuard {
    fn blocked(&mut self, now: Instant) -> bool {
        if self.until.is_some_and(|t| t <= now) {
            self.until = None;
        }
        self.until.is_some()
    }

    /// 막기 시작했으면 true
    fn failed(&mut self, now: Instant) -> bool {
        self.failures.retain(|t| now.duration_since(*t) < GLOBAL_WINDOW);
        self.failures.push(now);
        if self.failures.len() >= GLOBAL_MAX_FAILURES {
            self.failures.clear();
            self.until = Some(now + GLOBAL_BLOCK);
            return true;
        }
        false
    }
}

// By default M_RDP only serves private networks. This is a source-address
// restriction, not a substitute for the host firewall or NLA. The user can
// opt in to public sources (port forwarding) with "외부 접속 허용".
fn allowed(ip: IpAddr, allow_external: bool) -> bool {
    allow_external || is_local(ip)
}

fn is_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

#[derive(Default)]
struct Attempts {
    pending: usize,
    failures: Vec<Instant>,
    until: Option<Instant>,
}

impl Attempts {
    fn expire(&mut self, now: Instant) {
        self.failures.retain(|t| now.duration_since(*t) < WINDOW);
        if self.until.is_some_and(|t| t <= now) {
            self.until = None;
        }
    }

    fn failed(&mut self, now: Instant) {
        self.expire(now);
        self.failures.push(now);
        if self.failures.len() >= 5 {
            self.until = Some(now + BLOCK);
            self.failures.clear();
        } else {
            self.until = Some(now + Duration::from_secs(1 << (self.failures.len() - 1)));
        }
    }
}

/// Keep the current display future alive while new clients negotiate TLS/NLA.
/// Handshakes have no access to the live session's channels or input handlers.
pub async fn run(server: &mut RdpServer, listener: TcpListener, stop: Arc<Notify>) -> anyhow::Result<()> {
    let gate = server.nla_gate().await?;
    let mut peers = HashMap::<IpAddr, Attempts>::new();
    let mut candidates = FuturesUnordered::new();
    let mut current: Option<(NlaConnection, u32)> = None;
    let mut last_reject_log: Option<Instant> = None;
    let mut external = ExternalGuard::default();
    let mut last_guard_log: Option<Instant> = None;
    loop {
        // Drop the old clipboard backend before the next connection can start.
        server.clear_session_channels();
        let connection = current.take();
        let active = async {
            match connection {
                Some((c, ip)) => {
                    let _peer = ActivePeer;
                    ACTIVE_IPV4.store(ip, Ordering::Release);
                    server.run_authenticated(c).await
                },
                None => std::future::pending().await,
            }
        };
        tokio::pin!(active);
        current = loop {
            tokio::select! {
                _ = stop.notified() => return Ok(()),
                result = &mut active => {
                    if let Err(error) = result { warn!(?error, "session ended"); }
                    break None;
                }
                result = listener.accept() => {
                    let (stream, peer) = result?;
                    if !allowed(peer.ip(), ALLOW_EXTERNAL.load(Ordering::Acquire)) {
                        // 조용히 버리면 포트포워딩이 왜 안 되는지 알 수 없다. 로그는 10초에 한 번만.
                        let now = Instant::now();
                        if last_reject_log.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(10)) {
                            last_reject_log = Some(now);
                            warn!(%peer, "외부 주소 접속을 막음 (설정에서 '외부 접속 허용'을 켜야 받음)");
                        }
                        continue;
                    }
                    let now = Instant::now();
                    if !is_local(peer.ip()) && external.blocked(now) {
                        if last_guard_log.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(60)) {
                            last_guard_log = Some(now);
                            warn!(%peer, "외부 접속을 잠시 막는 중 (암호를 여러 번 틀림)");
                        }
                        continue;
                    }
                    peers.retain(|_, a| {
                        a.expire(now);
                        a.pending != 0 || !a.failures.is_empty() || a.until.is_some()
                    });
                    let key = peer_key(peer.ip());
                    if candidates.len() >= MAX_PENDING || (peers.len() >= 1024 && !peers.contains_key(&key)) {
                        continue;
                    }
                    let attempts = peers.entry(key).or_default();
                    if attempts.until.is_some() || attempts.pending >= 3 { continue; }
                    attempts.pending += 1;
                    let _ = stream.set_nodelay(true);
                    let _ = socket2::SockRef::from(&stream).set_send_buffer_size(256 * 1024);
                    let fd = std::os::fd::AsRawFd::as_raw_fd(&stream);
                    let gate = gate.clone();
                    candidates.push(async move {
                        let auth = tokio::time::timeout(Duration::from_secs(90), gate.authenticate(stream)).await;
                        (peer, fd, auth)
                    });
                }
                Some((peer, fd, result)) = candidates.next(), if !candidates.is_empty() => {
                    let a = peers.entry(peer_key(peer.ip())).or_default();
                    a.pending -= 1;
                    let now = Instant::now();
                    a.expire(now);
                    match result {
                        Ok(Ok(c)) if a.until.is_none() => {
                            a.failures.clear();
                            info!(%peer, "NLA 인증 성공");
                            tokio::spawn(crate::link::watch(fd, peer));
                            let ip = match peer.ip() {
                                IpAddr::V4(addr) => u32::from(addr),
                                IpAddr::V6(_) => 0,
                            };
                            break Some((c, ip));
                        }
                        Ok(Err(NlaFailure::Authentication)) if a.until.is_none() => {
                            a.failed(now);
                            warn!(%peer, retry_after = ?a.until.map(|t| t - now), "NLA 인증 실패");
                            if !is_local(peer.ip()) && external.failed(now) {
                                warn!(minutes = GLOBAL_BLOCK.as_secs() / 60, "외부에서 암호를 너무 많이 틀림: 외부 접속을 잠시 모두 막음");
                            }
                        }
                        _ => {}
                    }
                }
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_sources_only() {
        for ip in ["127.0.0.1", "192.168.1.123", "172.16.0.2", "10.1.0.2", "169.254.1.2", "::1"] {
            assert!(allowed(ip.parse().unwrap(), false));
        }
        for ip in ["203.0.113.1", "172.32.0.2", "2001:db8::1"] {
            assert!(!allowed(ip.parse().unwrap(), false));
            assert!(allowed(ip.parse().unwrap(), true), "외부 허용을 켜면 받음");
        }
    }

    #[test]
    fn backoff_expires_and_stale_failures_do_not_accumulate() {
        let mut a = Attempts::default();
        let mut now = Instant::now();
        for seconds in [1, 2, 4, 8, 300] {
            a.failed(now);
            now += Duration::from_secs(seconds);
            assert_eq!(a.until, Some(now));
            a.expire(now);
            assert!(a.until.is_none());
        }
        a.failed(now);
        a.failed(now + WINDOW);
        assert_eq!(a.failures.len(), 1);
    }

    #[test]
    fn ipv6_counts_per_64_and_mapped_v4_as_v4() {
        let a = peer_key("2001:db8:1:2:aaaa::1".parse().unwrap());
        let b = peer_key("2001:db8:1:2:bbbb::9".parse().unwrap());
        let c = peer_key("2001:db8:1:3::1".parse().unwrap());
        assert_eq!(a, b, "같은 /64는 한 사람으로 셈");
        assert_ne!(a, c);
        assert_eq!(peer_key("::ffff:203.0.113.7".parse().unwrap()), "203.0.113.7".parse::<IpAddr>().unwrap());
        assert_eq!(peer_key("203.0.113.7".parse().unwrap()), "203.0.113.7".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn external_guard_blocks_after_many_failures_then_expires() {
        let mut g = ExternalGuard::default();
        let start = Instant::now();
        for i in 0..GLOBAL_MAX_FAILURES - 1 {
            assert!(!g.failed(start + Duration::from_secs(i as u64)));
        }
        assert!(!g.blocked(start + Duration::from_secs(30)));
        assert!(g.failed(start + Duration::from_secs(30)), "20번째에서 막기 시작");
        assert!(g.blocked(start + Duration::from_secs(31)));
        assert!(!g.blocked(start + Duration::from_secs(30) + GLOBAL_BLOCK), "15분 뒤 풀림");
        // 오래된 실패는 세지 않는다
        let later = start + Duration::from_secs(5000);
        for i in 0..GLOBAL_MAX_FAILURES - 1 {
            assert!(!g.failed(later + GLOBAL_WINDOW * i as u32));
        }
    }
}
