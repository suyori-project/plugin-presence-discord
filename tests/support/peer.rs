//! Discord desktop peer with its own framing, separate from the plugin.

use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;

pub(super) fn endpoint() -> (tempfile::TempDir, DiscordPresenceConfig) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("discord-ipc-0");
    let cfg = config()
        .with_ipc_path(path.to_str().unwrap())
        .with_user_id(USER);
    (dir, cfg)
}

pub(super) struct Peer(pub(super) UnixStream);

impl Peer {
    pub(super) async fn accept(listener: &UnixListener) -> Self {
        let (stream, _) = timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut peer = Peer(stream);
        assert_eq!(peer.recv(0).await, json!({"v":1, "client_id":APP}));
        peer
    }

    pub(super) async fn ready(&mut self, id: &str) {
        self.send(
            1,
            json!({
                "cmd":"DISPATCH", "evt":"READY", "data":{
                    "v":1, "config":{"environment":"production"},
                    "user":{"id":id, "username":"Test User"}
                }
            }),
        )
        .await;
    }

    pub(super) async fn recv(&mut self, expected: u32) -> Value {
        timeout(Duration::from_secs(5), async {
            let mut header = [0u8; 8];
            self.0.read_exact(&mut header).await.unwrap();
            assert_eq!(
                u32::from_le_bytes(header[..4].try_into().unwrap()),
                expected
            );
            let len = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
            assert!(len <= 4096);
            let mut buf = vec![0; len];
            self.0.read_exact(&mut buf).await.unwrap();
            serde_json::from_slice(&buf).unwrap()
        })
        .await
        .unwrap()
    }

    pub(super) async fn send(&mut self, op: u32, body: Value) {
        let bytes = serde_json::to_vec(&body).unwrap();
        self.0.write_all(&op.to_le_bytes()).await.unwrap();
        self.0
            .write_all(&(bytes.len() as u32).to_le_bytes())
            .await
            .unwrap();
        for chunk in bytes.chunks(7) {
            self.0.write_all(chunk).await.unwrap();
            tokio::task::yield_now().await;
        }
    }

    pub(super) async fn pong(&mut self) {
        let probe = self.recv(3).await;
        assert!(probe["nonce"].is_string());
        self.send(4, probe).await;
    }

    pub(super) async fn ack(&mut self, request: &Value) {
        assert_eq!(request["cmd"], "SET_ACTIVITY");
        assert!(request["nonce"].is_string());
        self.send(
            1,
            json!({
                "cmd":"SET_ACTIVITY", "evt":null, "nonce":request["nonce"],
                "data":request["args"]["activity"]
            }),
        )
        .await;
    }

    pub(super) async fn eof(&mut self) {
        let mut b = [0u8; 1];
        assert_eq!(
            timeout(Duration::from_secs(4), self.0.read(&mut b))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }
}
