//! M_RDP patch: 클립보드 채널로 나가는 데이터를 조각내 보낸다.
//!
//! 그림 하나가 수십 MB일 수 있다. 한 번에 쓰면 그동안 서버 잠금과 쓰기 잠금을 모두 쥐고 있어
//! 화면과 입력이 몇 초씩 멈춘다. 조각 사이마다 잠금을 놓아 화면이 끼어들 수 있게 한다.
//! 정적 채널은 한 메시지의 조각 사이에 같은 채널의 다른 메시지가 끼면 깨지므로,
//! 클립보드 채널로 나가는 것은 모두 이 줄을 거친다.

use std::collections::VecDeque;
use std::sync::Mutex;

/// 한 번에 쓰는 최대 크기. PDU 경계에서만 자른다.
const PIECE: usize = 32 * 1024;

#[derive(Default)]
pub(crate) struct ClipQueue {
    /// (인코딩된 PDU들, 이미 보낸 바이트)
    items: Mutex<VecDeque<(Vec<u8>, usize)>>,
    ready: tokio::sync::Notify,
}

impl ClipQueue {
    pub(crate) fn push(&self, data: Vec<u8>) {
        if data.is_empty() { return; }
        self.lock().push_back((data, 0));
        self.ready.notify_one();
    }

    pub(crate) fn clear(&self) {
        self.lock().clear();
    }

    /// 다음에 보낼 조각. 다 쓴 뒤 `advance`를 불러야 넘어간다. 쓰기를 기다리다 취소돼도 잃지 않는다.
    pub(crate) async fn next(&self) -> Vec<u8> {
        loop {
            if let Some((data, sent)) = self.lock().front() {
                let rest = &data[*sent..];
                return rest[..piece_len(rest)].to_vec();
            }
            self.ready.notified().await;
        }
    }

    pub(crate) fn advance(&self, n: usize) {
        let mut items = self.lock();
        if let Some((data, sent)) = items.front_mut() {
            *sent += n;
            if *sent >= data.len() { items.pop_front(); }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<(Vec<u8>, usize)>> {
        self.items.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `PIECE`를 넘지 않는 PDU 경계 (TPKT 머리: 03 00 길이(2, 빅엔디언)). 적어도 PDU 하나는 담는다.
fn piece_len(data: &[u8]) -> usize {
    let mut end = 0;
    while let Some(head) = data.get(end..end + 4) {
        let len = usize::from(u16::from_be_bytes([head[2], head[3]]));
        if head[0] != 3 || len < 4 || end + len > data.len() { return data.len(); }
        if end > 0 && end + len > PIECE { return end; }
        end += len;
    }
    data.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pdu(len: u16, fill: u8) -> Vec<u8> {
        let mut v = vec![fill; usize::from(len)];
        v[0] = 3;
        v[1] = 0;
        v[2..4].copy_from_slice(&len.to_be_bytes());
        v
    }

    #[tokio::test]
    async fn pieces_end_on_pdu_boundaries_and_keep_order() {
        let q = ClipQueue::default();
        let big: Vec<u8> = (0..100).flat_map(|i| pdu(1615, i)).collect();
        let small = pdu(20, 200);
        q.push(big.clone());
        q.push(small.clone());
        let mut out = Vec::new();
        let mut pieces = 0;
        while out.len() < big.len() + small.len() {
            // 취소된 쓰기: advance 없이 다시 물으면 같은 조각이 나온다.
            let piece = q.next().await;
            assert_eq!(piece, q.next().await);
            assert!(piece.len() <= PIECE && (piece.len() % 1615 == 0 || piece == small));
            q.advance(piece.len());
            out.extend(piece);
            pieces += 1;
        }
        assert_eq!(out, [big, small].concat());
        assert!(pieces >= 6);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(20), q.next()).await.is_err());
    }

    #[tokio::test]
    async fn encoded_clipboard_image_is_split() {
        let msg = ironrdp_svc::SvcMessage::from(RawPdu(vec![7; 1_000_000]));
        let data = ironrdp_svc::server_encode_svc_messages(vec![msg], 1004, 1002).unwrap();
        let q = ClipQueue::default();
        q.push(data.clone());
        let mut out = Vec::new();
        while out.len() < data.len() {
            let piece = q.next().await;
            assert!(piece.len() <= PIECE, "실제 인코딩 결과가 조각나지 않음: {}", piece.len());
            q.advance(piece.len());
            out.extend(piece);
        }
        assert_eq!(out, data);
    }

    struct RawPdu(Vec<u8>);
    impl ironrdp_core::Encode for RawPdu {
        fn name(&self) -> &'static str { "Raw" }
        fn size(&self) -> usize { self.0.len() }
        fn encode(&self, dst: &mut ironrdp_core::WriteCursor<'_>) -> ironrdp_core::EncodeResult<()> {
            dst.write_slice(&self.0);
            Ok(())
        }
    }
    impl ironrdp_svc::SvcEncode for RawPdu {}
}
