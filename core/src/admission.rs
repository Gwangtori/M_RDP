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
                    peers.retain(|_, a| {
                        a.expire(now);
                        a.pending != 0 || !a.failures.is_empty() || a.until.is_some()
                    });
                    if candidates.len() >= MAX_PENDING || (peers.len() >= 1024 && !peers.contains_key(&peer.ip())) {
                        continue;
                    }
                    let attempts = peers.entry(peer.ip()).or_default();
                    if attempts.until.is_some() || attempts.pending >= 3 { continue; }
                    attempts.pending += 1;
                    let _ = stream.set_nodelay(true);
                    let _ = socket2::SockRef::from(&stream).set_send_buffer_size(256 * 1024);
                    let gate = gate.clone();
                    candidates.push(async move {
                        let auth = tokio::time::timeout(Duration::from_secs(90), gate.authenticate(stream)).await;
                        (peer, auth)
                    });
                }
                Some((peer, result)) = candidates.next(), if !candidates.is_empty() => {
                    let a = peers.entry(peer.ip()).or_default();
                    a.pending -= 1;
                    let now = Instant::now();
                    a.expire(now);
                    match result {
                        Ok(Ok(c)) if a.until.is_none() => {
                            a.failures.clear();
                            info!(%peer, "NLA 인증 성공");
                            let ip = match peer.ip() {
                                IpAddr::V4(addr) => u32::from(addr),
                                IpAddr::V6(_) => 0,
                            };
                            break Some((c, ip));
                        }
                        Ok(Err(NlaFailure::Authentication)) if a.until.is_none() => {
                            a.failed(now);
                            warn!(%peer, retry_after = ?a.until.map(|t| t - now), "NLA 인증 실패");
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
}
