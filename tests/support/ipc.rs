//! Isolated IPC exchanges with a live ConnectRPC server.

use super::*;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixListener;
use tokio::time::timeout;

#[path = "peer.rs"]
mod peer;
use peer::{Peer, endpoint};

#[tokio::test]
async fn tcp_to_ipc_watching_paused_clear_and_idle_heartbeats() {
    let (_dir, cfg) = endpoint();
    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let app = App::start(cfg).await;
    let peer = tokio::spawn(async move {
        let mut peer = Peer::accept(&listener).await;
        peer.send(3, json!({"hello":1})).await;
        assert_eq!(peer.recv(4).await, json!({"hello":1}));
        peer.ready(USER).await;
        peer.pong().await;
        peer.pong().await;

        peer.pong().await;
        let watching = peer.recv(1).await;
        let pid = std::process::id();
        assert_eq!(watching["args"]["pid"], pid);
        assert_eq!(
            watching["args"]["activity"],
            json!({
                "type":3, "details":"Starlight Odyssey",
                "state":"Episode 4 — The Orbital Gate",
                "timestamps":{"start":1735689600,"end":1735691040},
                "assets": {
                    "large_image":"suyori_logo", "large_text":"Watching Anime on Suyori",
                    "small_image":"playing", "small_text":"Playing"
                }
            })
        );
        assert!(!watching.to_string().contains(PROFILE));
        assert!(!watching.to_string().contains("internal-"));
        peer.send(3, json!({"hello":2})).await;
        assert_eq!(peer.recv(4).await, json!({"hello":2}));
        peer.ack(&watching).await;
        peer.send(3, json!({"idle":true})).await;
        assert_eq!(peer.recv(4).await, json!({"idle":true}));

        peer.pong().await;
        let paused = peer.recv(1).await;
        assert_ne!(paused["nonce"], watching["nonce"]);
        let activity = &paused["args"]["activity"];
        assert_eq!(activity["state"], "Paused — Episode 4 — The Orbital Gate");
        assert_eq!(activity["assets"]["small_image"], "paused");
        assert!(activity.get("timestamps").is_none());
        assert!(activity["details"].as_str().unwrap().len() <= 128);
        assert!(activity["details"].as_str().unwrap().ends_with('…'));
        peer.ack(&paused).await;

        peer.pong().await;
        let clear = peer.recv(1).await;
        assert_eq!(clear["args"], json!({"pid":pid}));
        peer.ack(&clear).await;
        peer.eof().await;
    });

    assert_plugin_conformance_tcp(app.addr).await.unwrap();
    assert_eq!(app.health(200).await["state"], "healthy");
    let caps = app.rpc("GetPresenceCapabilities", json!({}), 200).await;
    assert_eq!(caps["capabilities"]["supportsPlaybackProgress"], true);
    assert_eq!(caps["capabilities"]["boundProfileId"], PROFILE);
    assert_ne!(caps["capabilities"]["supportsPartyState"], true);
    assert!(!caps.to_string().contains(USER));
    app.rpc("UpdatePresence", update(), 200).await;
    app.rpc("ClearPresence", json!({"profileId":OTHER}), 403)
        .await;
    let mut pause = update();
    pause["paused"] = json!(true);
    pause["title"] = json!("青空".repeat(32));
    app.rpc("UpdatePresence", pause, 200).await;
    app.rpc("ClearPresence", json!({"profileId":PROFILE}), 200)
        .await;
    peer.await.unwrap();
}

#[tokio::test]
async fn refuses_account_switch_without_exposing_activity() {
    let (_dir, cfg) = endpoint();
    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let app = App::start(cfg).await;
    let peer = tokio::spawn(async move {
        for _ in 0..2 {
            let mut peer = Peer::accept(&listener).await;
            peer.ready("123456789012345677").await;
            peer.eof().await;
        }
    });
    let health = app.health(503).await;
    assert!(!health.to_string().contains("123456789012345677"));
    assert!(!health.to_string().contains(USER));
    assert_eq!(
        app.rpc("UpdatePresence", update(), 403).await["code"],
        "permission_denied"
    );
    peer.await.unwrap();
}

#[tokio::test]
async fn outage_close_malformed_ack_and_fresh_connection_recovery() {
    let (_dir, cfg) = endpoint();
    let app = App::start(cfg.clone()).await;
    assert_eq!(app.health(503).await["state"], "unhealthy");
    assert_eq!(
        app.rpc("UpdatePresence", update(), 503).await["code"],
        "unavailable"
    );

    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let peer = tokio::spawn(async move {
        for i in 0..6 {
            let mut peer = Peer::accept(&listener).await;
            peer.ready(USER).await;
            let request = peer.recv(1).await;
            match i {
                0 => peer.send(2, json!({"code":4000,"message":"unsafe diagnostic"})).await,
                1 => peer.send(1, json!({"cmd":"SET_ACTIVITY","nonce":"wrong"})).await,
                2 => peer.send(1, json!({"cmd":"SET_ACTIVITY","evt":"ERROR","nonce":request["nonce"],"data":{"code":4007,"message":"unsafe diagnostic"}})).await,
                3 => {
                    peer.0.write_u32_le(1).await.unwrap();
                    peer.0.write_u32_le(u32::MAX).await.unwrap();
                }
                4 => peer.send(1, json!({"cmd":"OTHER","nonce":request["nonce"]})).await,
                _ => {
                    assert_eq!(request["args"]["activity"]["details"], "Fresh title");
                    peer.ack(&request).await;
                    peer.pong().await;
                    let clear = peer.recv(1).await;
                    assert!(clear["args"].get("activity").is_none());
                    peer.ack(&clear).await;
                }
            }
            peer.eof().await;
        }
    });
    for _ in 0..5 {
        let response = app.rpc("UpdatePresence", update(), 503).await;
        assert!(!response.to_string().contains("unsafe diagnostic"));
    }
    let mut fresh = update();
    fresh["title"] = json!("Fresh title");
    app.rpc("UpdatePresence", fresh, 200).await;
    app.rpc("ClearPresence", json!({"profileId":PROFILE}), 200)
        .await;
    peer.await.unwrap();
}

#[tokio::test]
async fn timeout_drops_unacknowledged_writes_including_partial_frames() {
    let (_dir, cfg) = endpoint();
    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let app = App::start(cfg.with_request_timeout(Duration::from_millis(300))).await;
    let peer = tokio::spawn(async move {
        let mut peer = Peer::accept(&listener).await;
        peer.ready(USER).await;
        peer.recv(1).await;
        peer.0.write_all(&[1, 0, 0]).await.unwrap();
        peer.eof().await;
        let mut peer = Peer::accept(&listener).await;
        peer.ready(USER).await;
        let clear = peer.recv(1).await;
        assert!(clear["args"].get("activity").is_none());
        peer.ack(&clear).await;
        peer.eof().await;
    });
    app.rpc("UpdatePresence", update(), 503).await;
    app.rpc("ClearPresence", json!({"profileId":PROFILE}), 200)
        .await;
    peer.await.unwrap();
}

#[tokio::test]
async fn rate_limit_ack_disables_further_sends_and_health() {
    let (_dir, cfg) = endpoint();
    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let app = App::start(cfg).await;
    let peer = tokio::spawn(async move {
        let mut peer = Peer::accept(&listener).await;
        peer.ready(USER).await;
        let command = peer.recv(1).await;
        peer.send(
            1,
            json!({"cmd":"SET_ACTIVITY","nonce":command["nonce"],"evt":"ERROR",
            "data":{"code":429,"retry_after":60}}),
        )
        .await;
        peer.eof().await;
    });
    for _ in 0..2 {
        app.rpc("UpdatePresence", update(), 429).await;
    }
    assert_eq!(app.health(503).await["state"], "unhealthy");
    peer.await.unwrap();
}

async fn advance(seconds: u64) {
    // Advance only the plugin's deadline. Keep TCP/socket I/O on the real clock.
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

async fn publish(app: &App, listener: &UnixListener) -> Peer {
    let (_, peer) = tokio::join!(app.rpc("UpdatePresence", update(), 200), async {
        let mut peer = Peer::accept(listener).await;
        peer.ready(USER).await;
        let request = peer.recv(1).await;
        peer.ack(&request).await;
        peer
    });
    peer
}

#[tokio::test]
async fn only_playback_renews_the_lease_and_normal_progress_needs_no_repost() {
    let (_dir, cfg) = endpoint();
    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let app = App::start(cfg).await;
    let mut peer = publish(&app, &listener).await;
    advance(90).await;
    let mut progress = update();
    progress["updatedAt"] = json!("2025-01-01T00:06:30Z");
    progress["positionSeconds"] = json!(389);
    tokio::join!(app.rpc("UpdatePresence", progress, 200), peer.pong());
    advance(90).await;
    tokio::join!(app.health(200), peer.pong());
    advance(31).await;
    peer.pong().await;
    let clear = peer.recv(1).await;
    assert!(clear["args"].get("activity").is_none());
    peer.ack(&clear).await;
    peer.eof().await;
}

#[tokio::test]
async fn failed_clear_is_retried_once_with_a_fresh_handshake() {
    let (_dir, cfg) = endpoint();
    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let app = App::start(cfg).await;
    let mut peer = publish(&app, &listener).await;
    tokio::join!(
        app.rpc("ClearPresence", json!({"profileId":PROFILE}), 503),
        async {
            peer.pong().await;
            let clear = peer.recv(1).await;
            assert!(clear["args"].get("activity").is_none());
            peer.send(2, json!({"code":4000})).await;
            peer.eof().await;
        }
    );
    advance(2).await;
    let mut peer = Peer::accept(&listener).await;
    peer.ready(USER).await;
    let retry = peer.recv(1).await;
    assert!(retry["args"].get("activity").is_none());
    peer.send(2, json!({"code":4000})).await;
    peer.eof().await;
    advance(121).await;
    assert!(
        timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn switched_account_cannot_receive_the_next_title() {
    let (_dir, cfg) = endpoint();
    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let app = App::start(cfg).await;
    let mut peer = publish(&app, &listener).await;
    let mut next = update();
    next["title"] = json!("New title");
    tokio::join!(app.rpc("UpdatePresence", next, 503), async {
        peer.recv(3).await;
        peer.ready("123456789012345677").await;
        peer.eof().await;
    });
}

#[tokio::test]
async fn malformed_ready_and_wrong_pong_cannot_establish_health() {
    let (_dir, cfg) = endpoint();
    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let app = App::start(cfg).await;
    let peer = tokio::spawn(async move {
        for i in 0..5 {
            let mut peer = Peer::accept(&listener).await;
            match i {
                0 => {
                    peer.send(
                        1,
                        json!({"cmd":"DISPATCH","evt":"READY","data":{"v":2,"user":{"id":USER}}}),
                    )
                    .await
                }
                1 => {
                    peer.send(1, json!({"cmd":"DISPATCH","evt":"READY","data":{"v":1}}))
                        .await
                }
                2 => {
                    peer.send(
                        1,
                        json!({"cmd":"DISPATCH","evt":"OTHER","data":{"v":1,"user":{"id":USER}}}),
                    )
                    .await
                }
                3 => {
                    peer.0.write_u32_le(1).await.unwrap();
                    peer.0.write_u32_le(1).await.unwrap();
                    peer.0.write_all(b"{").await.unwrap();
                }
                _ => {
                    peer.ready(USER).await;
                    peer.recv(3).await;
                    peer.send(4, json!({"nonce":"mismatch"})).await;
                }
            }
            peer.eof().await;
        }
    });
    for _ in 0..5 {
        let health = app.health(503).await;
        assert_eq!(health["state"], "unhealthy");
        assert!(!health.to_string().contains(USER));
    }
    peer.await.unwrap();
}

#[tokio::test]
async fn renewed_playback_supersedes_an_older_clear_retry() {
    let (_dir, cfg) = endpoint();
    let listener = UnixListener::bind(cfg.ipc_path.as_ref().unwrap()).unwrap();
    let app = App::start(cfg).await;
    let mut peer = publish(&app, &listener).await;
    tokio::join!(
        app.rpc("ClearPresence", json!({"profileId":PROFILE}), 503),
        async {
            peer.pong().await;
            peer.recv(1).await;
            peer.send(2, json!({"code":4000})).await;
            peer.eof().await;
        }
    );
    let mut peer = publish(&app, &listener).await;
    advance(2).await;
    tokio::join!(app.health(200), peer.pong());
    tokio::join!(
        app.rpc("ClearPresence", json!({"profileId":PROFILE}), 200),
        async {
            peer.pong().await;
            let clear = peer.recv(1).await;
            assert!(clear["args"].get("activity").is_none());
            peer.ack(&clear).await;
            peer.eof().await;
        }
    );
}
