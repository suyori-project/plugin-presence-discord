//! Provider conformance tests against the plugin's TCP and upstream sockets.

use std::net::SocketAddr;
use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};
use suyori_plugin_presence_discord::{DiscordPresenceConfig, DiscordPresencePlugin, server};
use suyori_plugin_sdk::{bind_axum, conformance::assert_plugin_conformance_tcp};
use tokio::task::JoinHandle;

#[cfg(unix)]
#[path = "support/ipc.rs"]
mod ipc;
#[path = "support/relay.rs"]
mod relay;

const PROFILE: &str = "01950000-0000-7000-8000-000000000200";
const OTHER: &str = "01950000-0000-7000-8000-000000000201";
const APP: &str = "123456789012345678";
const USER: &str = "123456789012345679";

fn config() -> DiscordPresenceConfig {
    DiscordPresenceConfig::default()
        .with_profile_id(PROFILE)
        .with_application_id(APP)
}

fn update() -> Value {
    json!({
        "profileId": PROFILE,
        "media": { "domain": "MEDIA_DOMAIN_ANIME", "canonicalId": "internal-media" },
        "episode": { "episodeNumber": 4, "canonicalEpisodeId": "internal-episode" },
        "title": "Starlight Odyssey", "subtitle": "The Orbital Gate",
        "positionSeconds": 300.0, "durationSeconds": 1440.0,
        "watchTogetherRoomId": "internal-room",
        "updatedAt": "2025-01-01T00:05:00Z"
    })
}

struct App {
    addr: SocketAddr,
    http: Client,
    task: JoinHandle<()>,
}

impl Drop for App {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl App {
    async fn start(config: DiscordPresenceConfig) -> Self {
        let router = server(DiscordPresencePlugin::new(config)).into_axum_router();
        let bound = bind_axum("127.0.0.1:0".parse().unwrap(), router)
            .await
            .unwrap();
        let addr = bound.local_addr();
        let task = tokio::spawn(async move {
            bound.serve_until(std::future::pending()).await.unwrap();
        });
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        Self { addr, http, task }
    }

    async fn rpc(&self, method: &str, body: Value, expected: u16) -> Value {
        let service = match method {
            "GetPresenceCapabilities" | "UpdatePresence" | "ClearPresence" => {
                "PresencePluginService"
            }
            _ => "PluginService",
        };
        let url = format!("http://{}/suyori.plugin.v1.{service}/{method}", self.addr);
        let response = self
            .http
            .post(url)
            .header("connect-protocol-version", "1")
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body: Value = response.json().await.unwrap();
        assert_eq!(status.as_u16(), expected, "{method} {body}");
        body
    }

    async fn health(&self, status: u16) -> Value {
        let response = self
            .http
            .get(format!("http://{}/healthz", self.addr))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status);
        response.json().await.unwrap()
    }
}

#[tokio::test]
async fn no_endpoint_cannot_acknowledge_publication() {
    let app = App::start(DiscordPresenceConfig::default()).await;
    assert_plugin_conformance_tcp(app.addr).await.unwrap();
    assert_eq!(app.health(503).await["state"], "unhealthy");
    let health = app.rpc("HealthCheck", json!({}), 200).await;
    assert_eq!(health["state"], "HEALTH_STATE_UNHEALTHY");
    assert_eq!(health["details"]["mode"], "disabled");
    let caps = app.rpc("GetPresenceCapabilities", json!({}), 200).await;
    assert!(caps["capabilities"].get("boundProfileId").is_none());
    assert_eq!(
        app.rpc("UpdatePresence", update(), 400).await["code"],
        "failed_precondition"
    );
    assert_eq!(
        app.rpc("ClearPresence", json!({"profileId": PROFILE}), 400)
            .await["code"],
        "failed_precondition"
    );
    let validation = app.rpc("ValidateConfig", json!({}), 200).await;
    assert!(
        validation["errors"]
            .as_array()
            .is_some_and(|v| !v.is_empty())
    );
}

#[test]
fn destination_and_identity_are_explicit() {
    let relay = config().with_relay_url("https://example.org/activity");
    assert!(relay.validate().is_ok());
    for invalid in ["", "suyori", "0", "01", "+1", "-2", "18446744073709551616"] {
        assert!(
            relay
                .clone()
                .with_application_id(invalid)
                .validate()
                .is_err()
        );
        assert!(
            config()
                .with_ipc_path("/run/discord-ipc-0")
                .with_user_id(invalid)
                .validate()
                .is_err()
        );
    }
    for invalid in ["", "default", "00000000-0000-0000-0000-000000000000"] {
        assert!(relay.clone().with_profile_id(invalid).validate().is_err());
    }
    for invalid in [
        "http://example.org/activity",
        "https://user@example.org/",
        "https://example.org/?query",
        "https://example.org/#fragment",
    ] {
        assert!(relay.clone().with_relay_url(invalid).validate().is_err());
    }
    for invalid in [Duration::ZERO, Duration::from_secs(31)] {
        assert!(
            relay
                .clone()
                .with_request_timeout(invalid)
                .validate()
                .is_err()
        );
    }
    assert!(config().validate().is_err());
    assert!(
        config()
            .with_ipc_path("relative")
            .with_user_id(USER)
            .validate()
            .is_err()
    );
    assert!(config().with_ipc_path("/tmp/example").validate().is_err());
    assert!(
        relay
            .with_ipc_path("/tmp/example")
            .with_user_id(USER)
            .validate()
            .is_err()
    );
}

#[tokio::test]
async fn rejects_invalid_and_cross_profile_requests_before_network_io() {
    let app = App::start(config().with_relay_url("http://127.0.0.1:1")).await;
    for method in ["UpdatePresence", "ClearPresence"] {
        let mut request = if method == "UpdatePresence" {
            update()
        } else {
            json!({})
        };
        request["profileId"] = json!(OTHER);
        assert_eq!(
            app.rpc(method, request.clone(), 403).await["code"],
            "permission_denied"
        );
        request["profileId"] = json!("");
        assert_eq!(
            app.rpc(method, request, 400).await["code"],
            "invalid_argument"
        );
    }
    let mut req = update();
    req["title"] = json!(" \n\t");
    assert_eq!(
        app.rpc("UpdatePresence", req, 400).await["code"],
        "invalid_argument"
    );
    for invalid in [
        json!({"profile_id": OTHER}),
        json!({"relay_token": "disallowed"}),
        json!({"relay_bearer_token": "disallowed"}),
        json!({"relay_token_file": "relative"}),
        json!({"application_id": 123}),
    ] {
        let response = app
            .rpc("ValidateConfig", json!({"config": invalid}), 200)
            .await;
        assert!(response["errors"].as_array().is_some_and(|v| !v.is_empty()));
    }
}

#[test]
fn episodic_and_movie_fields_stay_within_the_discord_schema() {
    use suyori_contracts::buffa::MessageField;
    use suyori_contracts::suyori::common::v1::{CanonicalRef, EpisodeRef, MediaDomain};
    use suyori_contracts::suyori::plugin::v1::UpdatePresenceRequest;
    use suyori_plugin_presence_discord::build_activity_payload;

    let mut req = UpdatePresenceRequest {
        profile_id: PROFILE.into(),
        title: "A\nTitle".into(),
        subtitle: "Season finale".into(),
        episode: MessageField::some(EpisodeRef {
            season_number: Some(2),
            episode_number: Some(10),
            ..Default::default()
        }),
        media: MessageField::some(CanonicalRef {
            domain: MediaDomain::MEDIA_DOMAIN_SHOW.into(),
            ..Default::default()
        }),
        position_seconds: f64::INFINITY,
        duration_seconds: f64::NAN,
        ..Default::default()
    };
    let show = build_activity_payload(&config(), &req).activity;
    assert_eq!(show.details, "ATitle");
    assert_eq!(show.state, "S02E10 — Season finale");
    assert_eq!(show.assets.large_text, "Watching Show on Suyori");
    assert!(show.timestamps.unwrap().end.is_none());
    req.media = MessageField::some(CanonicalRef {
        domain: MediaDomain::MEDIA_DOMAIN_MOVIE.into(),
        ..Default::default()
    });
    req.episode = MessageField::default();
    req.subtitle.clear();
    req.paused = true;
    let movie = build_activity_payload(&config(), &req).activity;
    assert_eq!(movie.state, "Paused");
    assert_eq!(movie.assets.large_text, "Watching Movie on Suyori");
    assert!(movie.timestamps.is_none());
}
