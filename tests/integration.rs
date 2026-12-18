//! Integration tests for `suyori-plugin-presence-discord` against a loopback mock relay and local store.

use std::collections::HashMap;
use std::fs;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::head;
use axum::{Json, Router as AxumRouter};
use http::Uri;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::{
    Struct, Timestamp, Value as ProtoValue, value,
};
use suyori_contracts::connectrpc::client::{ClientConfig, ServiceTransport};
use suyori_contracts::connectrpc::{ConnectRpcService, Protocol};
use suyori_contracts::suyori::common::v1::{
    CanonicalRef, EpisodeKind, EpisodeRef, HealthState, MediaDomain,
};
use suyori_contracts::suyori::plugin::v1::{
    ClearPresenceRequest, GetManifestRequest, GetPresenceCapabilitiesRequest, HealthCheckRequest,
    PluginCategory, PluginServiceClient, PresencePluginServiceClient, UpdatePresenceRequest,
    ValidateConfigRequest,
};
use suyori_plugin_presence_discord::{
    DISCORD_ACTIVITY_TYPE_WATCHING, DiscordActivityPayload, DiscordPresenceConfig,
    DiscordPresencePlugin, PLUGIN_ID, RelayUpdateEnvelope, build_router, build_router_from_plugin,
};
use suyori_plugin_sdk::conformance::assert_plugin_conformance;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const TEST_RELAY_TOKEN: &str = "discord-relay-test-fixture";

#[derive(Clone)]
struct MockRelayState {
    relay_url: String,
    active: Arc<Mutex<HashMap<String, DiscordActivityPayload>>>,
    cleared: Arc<Mutex<Vec<String>>>,
}

async fn spawn_mock_relay() -> (MockRelayState, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback mock presence relay");
    let addr = listener.local_addr().expect("read local addr");

    let state = MockRelayState {
        relay_url: format!("http://{addr}/v1/presence"),
        active: Arc::new(Mutex::new(HashMap::new())),
        cleared: Arc::new(Mutex::new(Vec::new())),
    };

    let app = AxumRouter::new()
        .route(
            "/v1/presence",
            head(handle_head).put(handle_put).delete(handle_delete),
        )
        .with_state(state.clone());

    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    (state, handle)
}

fn check_bearer(headers: &HeaderMap) -> Result<(), StatusCode> {
    let expected = format!("Bearer {TEST_RELAY_TOKEN}");
    let actual = headers.get("authorization").and_then(|v| v.to_str().ok());
    if actual == Some(expected.as_str()) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn handle_head(headers: HeaderMap) -> StatusCode {
    match check_bearer(&headers) {
        Ok(()) => StatusCode::NO_CONTENT,
        Err(code) => code,
    }
}

async fn handle_put(
    State(state): State<MockRelayState>,
    headers: HeaderMap,
    Json(envelope): Json<RelayUpdateEnvelope>,
) -> StatusCode {
    if let Err(code) = check_bearer(&headers) {
        return code;
    }
    state
        .active
        .lock()
        .await
        .insert(envelope.profile_id, envelope.activity);
    StatusCode::NO_CONTENT
}

async fn handle_delete(
    State(state): State<MockRelayState>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> StatusCode {
    if let Err(code) = check_bearer(&headers) {
        return code;
    }
    if let Some(profile_id) = params.get("profile_id") {
        state.active.lock().await.remove(profile_id);
        state.cleared.lock().await.push(profile_id.clone());
    }
    StatusCode::NO_CONTENT
}

fn write_temp_secret(name: &str, value: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "suyori-presence-test-{}-{name}.secret",
        std::process::id()
    ));
    fs::write(&path, format!("{value}\n")).expect("write temp secret file");
    path
}

fn make_client_config() -> ClientConfig {
    let uri: Uri = "http://localhost".parse().expect("valid localhost URI");
    ClientConfig::new(uri).with_protocol(Protocol::Connect)
}

#[tokio::test]
async fn conformance_manifest_capabilities_and_relay_presence_lifecycle() {
    let (mock, handle) = spawn_mock_relay().await;
    let secret_path = write_temp_secret("relay", TEST_RELAY_TOKEN);
    let secret_uri = format!("file://{}", secret_path.display());

    let cfg = DiscordPresenceConfig::default()
        .with_relay_url(mock.relay_url.clone())
        .with_relay_bearer_token_file(&secret_uri)
        .expect("load relay token")
        .with_application_id("1234567890");

    assert_plugin_conformance(build_router(cfg.clone()))
        .await
        .expect("Discord presence plugin must satisfy base conformance");

    let transport = ServiceTransport::new(ConnectRpcService::new(build_router(cfg)));
    let plugin_client = PluginServiceClient::new(transport.clone(), make_client_config());
    let presence_client = PresencePluginServiceClient::new(transport, make_client_config());

    let manifest = plugin_client
        .get_manifest(GetManifestRequest::default())
        .await
        .expect("get_manifest")
        .into_view()
        .to_owned_message()
        .manifest
        .into_option()
        .expect("manifest present");
    assert_eq!(manifest.id, PLUGIN_ID);
    assert_eq!(manifest.license_spdx, "AGPL-3.0-or-later");
    assert_eq!(
        manifest.categories,
        vec![EnumValue::from(PluginCategory::PLUGIN_CATEGORY_PRESENCE)]
    );
    assert_eq!(
        manifest.supported_domains,
        vec![
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
        ]
    );

    let health = plugin_client
        .health_check(HealthCheckRequest::default())
        .await
        .expect("health_check")
        .into_view()
        .to_owned_message();
    assert_eq!(
        health.state,
        EnumValue::from(HealthState::HEALTH_STATE_HEALTHY)
    );
    assert_eq!(
        health.details.get("mode").map(String::as_str),
        Some("relay")
    );

    let caps = presence_client
        .get_presence_capabilities(GetPresenceCapabilitiesRequest::default())
        .await
        .expect("get_presence_capabilities")
        .into_view()
        .to_owned_message()
        .capabilities
        .into_option()
        .expect("capabilities present");
    assert!(caps.supports_playback_progress);
    assert!(caps.supports_party_state);

    // Inline relay token must be rejected by ValidateConfig.
    let mut fields = HashMap::new();
    fields.insert(
        "relay_bearer_token".to_owned(),
        ProtoValue {
            kind: Some(value::Kind::StringValue("inline-forbidden".into())),
            ..Default::default()
        },
    );
    let validation = plugin_client
        .validate_config(ValidateConfigRequest {
            config: MessageField::some(Struct {
                fields: fields.into_iter().collect(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("validate_config")
        .into_view()
        .to_owned_message();
    assert!(!validation.valid);

    // UpdatePresence with Watch Together room ID & playback progress.
    presence_client
        .update_presence(UpdatePresenceRequest {
            profile_id: "profile-alice".into(),
            media: MessageField::some(CanonicalRef {
                canonical_id: "01950000-0000-7000-8000-000000000200".into(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
                ..Default::default()
            }),
            episode: MessageField::some(EpisodeRef {
                canonical_episode_id: "01950000-0000-7000-8000-000000000201".into(),
                canonical_media_id: "01950000-0000-7000-8000-000000000200".into(),
                kind: EnumValue::from(EpisodeKind::EPISODE_KIND_REGULAR),
                episode_number: 4,
                ..Default::default()
            }),
            title: "Starlight Odyssey".into(),
            subtitle: "The Orbital Gate".into(),
            paused: false,
            position_seconds: 300.0,
            duration_seconds: 1440.0,
            watch_together_room_id: "room-wt-99".into(),
            updated_at: MessageField::some(Timestamp {
                seconds: 1_760_000_300,
                nanos: 0,
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .expect("update_presence");

    let stored = mock
        .active
        .lock()
        .await
        .get("profile-alice")
        .cloned()
        .expect("relay received profile-alice activity");
    assert_eq!(stored.application_id, "1234567890");
    assert_eq!(stored.activity_type, DISCORD_ACTIVITY_TYPE_WATCHING);
    assert_eq!(stored.details, "Starlight Odyssey");
    assert_eq!(
        stored.state,
        "Episode 4 — The Orbital Gate (Watch Together)"
    );
    assert!(!stored.paused);
    assert_eq!(stored.assets.large_text, "Watching Anime on Suyori");
    assert_eq!(stored.assets.small_image, "playing");
    assert_eq!(
        stored.party.as_ref().map(|p| p.id.as_str()),
        Some("room-wt-99")
    );

    let ts = stored.timestamps.expect("timestamps set while playing");
    assert_eq!(ts.start, 1_760_000_000);
    assert_eq!(ts.end, Some(1_760_001_440));

    // Paused update must omit live countdown timestamps and reflect paused state.
    presence_client
        .update_presence(UpdatePresenceRequest {
            profile_id: "profile-alice".into(),
            title: "Starlight Odyssey".into(),
            subtitle: "The Orbital Gate".into(),
            paused: true,
            position_seconds: 350.0,
            duration_seconds: 1440.0,
            ..Default::default()
        })
        .await
        .expect("update_presence paused");

    let paused = mock
        .active
        .lock()
        .await
        .get("profile-alice")
        .cloned()
        .expect("paused activity");
    assert!(paused.paused);
    assert!(paused.timestamps.is_none());
    assert_eq!(paused.assets.small_image, "paused");
    assert!(paused.state.starts_with("Paused — "));

    // ClearPresence must clear both relay and local state.
    presence_client
        .clear_presence(ClearPresenceRequest {
            profile_id: "profile-alice".into(),
            ..Default::default()
        })
        .await
        .expect("clear_presence");

    assert!(!mock.active.lock().await.contains_key("profile-alice"));
    assert_eq!(
        mock.cleared.lock().await.as_slice(),
        &["profile-alice".to_owned()]
    );

    let _ = fs::remove_file(&secret_path);
    handle.abort();
}

#[tokio::test]
async fn local_state_mode_tracks_and_clears_per_profile_presence() {
    let plugin = DiscordPresencePlugin::new(DiscordPresenceConfig::default());
    let router = build_router_from_plugin(plugin.clone());

    assert_plugin_conformance(build_router(DiscordPresenceConfig::default()))
        .await
        .expect("local mode passes conformance");

    let transport = ServiceTransport::new(ConnectRpcService::new(router));
    let plugin_client = PluginServiceClient::new(transport.clone(), make_client_config());
    let presence_client = PresencePluginServiceClient::new(transport, make_client_config());

    let health = plugin_client
        .health_check(HealthCheckRequest::default())
        .await
        .expect("health_check")
        .into_view()
        .to_owned_message();
    assert_eq!(
        health.state,
        EnumValue::from(HealthState::HEALTH_STATE_DEGRADED)
    );
    assert_eq!(
        health.details.get("mode").map(String::as_str),
        Some("local")
    );

    presence_client
        .update_presence(UpdatePresenceRequest {
            profile_id: "profile-bob".into(),
            media: MessageField::some(CanonicalRef {
                canonical_id: "01950000-0000-7000-8000-000000000300".into(),
                domain: EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
                ..Default::default()
            }),
            title: "Midnight Express".into(),
            position_seconds: 600.0,
            duration_seconds: 7200.0,
            ..Default::default()
        })
        .await
        .expect("update_presence local");

    let active = plugin
        .active_presence("profile-bob")
        .await
        .expect("local presence recorded");
    assert_eq!(active.details, "Midnight Express");
    assert_eq!(active.assets.large_text, "Watching Movie on Suyori");
    assert_eq!(plugin.active_profile_count().await, 1);

    presence_client
        .clear_presence(ClearPresenceRequest {
            profile_id: "profile-bob".into(),
            ..Default::default()
        })
        .await
        .expect("clear_presence local");

    assert!(plugin.active_presence("profile-bob").await.is_none());
    assert_eq!(plugin.active_profile_count().await, 0);
}
