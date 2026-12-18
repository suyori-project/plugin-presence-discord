//! ConnectRPC `PluginLifecycle` and `PresencePluginService` implementations for Discord presence.

use std::collections::HashMap;
use std::sync::Arc;

use suyori_contracts::CONTRACT_VERSION;
use suyori_contracts::buffa::{EnumValue, MessageField};
use suyori_contracts::buffa_types::google::protobuf::{Struct, value};
use suyori_contracts::connectrpc::{
    ConnectError, Encodable, RequestContext, Response, ServiceRequest, ServiceResult,
};
use suyori_contracts::suyori::common::v1::MediaDomain;
use suyori_contracts::suyori::plugin::v1::{
    ClearPresenceRequest, ClearPresenceResponse, GetPresenceCapabilitiesRequest,
    GetPresenceCapabilitiesResponse, PluginCategory, PluginManifest, PresenceCapabilities,
    PresencePluginService, UpdatePresenceRequest, UpdatePresenceResponse,
};
use suyori_plugin_sdk::{ConfigValidation, HealthReport, ManifestBuilder, PluginLifecycle};
use tokio::sync::RwLock;

use crate::config::{DiscordPresenceConfig, validate_http_url};
use crate::presence::{self, DiscordActivityPayload, PresenceRelayError};

/// Plugin manifest identifier registered with Suyori Core.
pub const PLUGIN_ID: &str = "presence_discord";
/// Human-readable display name.
pub const PLUGIN_NAME: &str = "Discord Activity Presence";
/// SPDX license identifier matching the repository `LICENSE`.
pub const PLUGIN_LICENSE_SPDX: &str = "AGPL-3.0-or-later";

/// Suyori presence plugin building Discord Rich Presence activities with optional relay forwarding.
#[derive(Clone)]
pub struct DiscordPresencePlugin {
    inner: Arc<DiscordPresenceInner>,
}

struct DiscordPresenceInner {
    manifest: PluginManifest,
    config: DiscordPresenceConfig,
    http: Result<reqwest::Client, String>,
    active_by_profile: RwLock<HashMap<String, DiscordActivityPayload>>,
}

impl DiscordPresencePlugin {
    /// Construct a new [`DiscordPresencePlugin`] from declarative configuration.
    pub fn new(config: DiscordPresenceConfig) -> Self {
        let manifest = build_manifest(&config);
        let http = reqwest::Client::builder()
            .timeout(config.request_timeout)
            .build()
            .map_err(|err| format!("failed to construct HTTP client: {err}"));

        Self {
            inner: Arc::new(DiscordPresenceInner {
                manifest,
                config,
                http,
                active_by_profile: RwLock::new(HashMap::new()),
            }),
        }
    }

    /// Inspect the currently tracked Discord activity for a profile (used in local mode and tests).
    pub async fn active_presence(&self, profile_id: &str) -> Option<DiscordActivityPayload> {
        self.inner
            .active_by_profile
            .read()
            .await
            .get(profile_id)
            .cloned()
    }

    /// Return the number of profiles with currently active presence state.
    pub async fn active_profile_count(&self) -> usize {
        self.inner.active_by_profile.read().await.len()
    }

    fn http_client(&self) -> Result<&reqwest::Client, ConnectError> {
        self.inner
            .http
            .as_ref()
            .map_err(|msg| ConnectError::internal(msg.clone()))
    }
}

impl PluginLifecycle for DiscordPresencePlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.inner.manifest
    }

    async fn health_check(&self) -> HealthReport {
        let Ok(http) = self.http_client() else {
            return HealthReport::unhealthy("HTTP client initialization failed");
        };

        let active_profiles = self.active_profile_count().await;

        let relay_url = match self.inner.config.validate() {
            Ok(url) => url,
            Err(err) => {
                return HealthReport::unhealthy(format!("invalid presence configuration: {err}"));
            }
        };

        let Some(url) = relay_url else {
            return HealthReport::degraded(
                "no Discord presence relay configured; updates are held in process memory only",
            )
            .with_detail("mode", "local")
            .with_detail("active_profiles", active_profiles.to_string());
        };

        match presence::probe_relay(http, &url, self.inner.config.relay_bearer_token.as_ref()).await
        {
            Ok(()) => HealthReport::healthy("Discord presence relay reachable")
                .with_detail("mode", "relay")
                .with_detail("relay_url", url.as_str())
                .with_detail("active_profiles", active_profiles.to_string()),
            Err(PresenceRelayError::RateLimited) => {
                HealthReport::degraded("Discord presence relay rate limited")
                    .with_detail("mode", "relay")
                    .with_detail("relay_url", url.as_str())
            }
            Err(err) => {
                HealthReport::unhealthy(format!("Discord presence relay unreachable: {err}"))
                    .with_detail("mode", "relay")
                    .with_detail("relay_url", url.as_str())
            }
        }
    }

    async fn validate_config(&self, config: Option<&Struct>) -> ConfigValidation {
        let mut validation = ConfigValidation::ok();

        if let Err(err) = self.inner.config.validate() {
            validation = validation.with_error(err.to_string());
        }

        if let Some(cfg) = config {
            if cfg.fields.contains_key("relay_bearer_token")
                || cfg.fields.contains_key("relay_token")
            {
                validation = validation.with_error(
                    "inline relay tokens are forbidden; configure `relay_token_file` with a file:// secret path",
                );
            }
            if let Some(raw_url) = string_field(cfg, "relay_url")
                && let Err(err) = validate_http_url(raw_url, "relay_url")
            {
                validation = validation.with_error(err.to_string());
            }
            if let Some(token_file) = string_field(cfg, "relay_token_file")
                && !token_file.starts_with("file://")
            {
                validation = validation
                    .with_warning("`relay_token_file` should use an explicit file:// secret URI");
            }
        }

        validation
    }
}

impl PresencePluginService for DiscordPresencePlugin {
    async fn get_presence_capabilities<'a>(
        &'a self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetPresenceCapabilitiesRequest>,
    ) -> ServiceResult<impl Encodable<GetPresenceCapabilitiesResponse> + Send + use<'a>> {
        Ok(Response::new(GetPresenceCapabilitiesResponse {
            capabilities: MessageField::some(PresenceCapabilities {
                supports_playback_progress: true,
                supports_party_state: true,
                ..Default::default()
            }),
            ..Default::default()
        }))
    }

    async fn update_presence<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, UpdatePresenceRequest>,
    ) -> ServiceResult<impl Encodable<UpdatePresenceResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let profile_id = req.profile_id.trim();
        if profile_id.is_empty() {
            return Err(ConnectError::invalid_argument(
                "profile_id must not be empty",
            ));
        }
        if req.title.trim().is_empty() {
            return Err(ConnectError::invalid_argument("title must not be empty"));
        }

        let activity = presence::build_activity_payload(&self.inner.config, &req);

        if let Some(relay_url) = self
            .inner
            .config
            .validate()
            .map_err(|err| ConnectError::failed_precondition(err.to_string()))?
        {
            let http = self.http_client()?;
            presence::send_relay_update(
                http,
                &relay_url,
                self.inner.config.relay_bearer_token.as_ref(),
                &activity,
            )
            .await
            .map_err(map_error)?;
        }

        self.inner
            .active_by_profile
            .write()
            .await
            .insert(profile_id.to_owned(), activity);

        Ok(Response::new(UpdatePresenceResponse::default()))
    }

    async fn clear_presence<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ClearPresenceRequest>,
    ) -> ServiceResult<impl Encodable<ClearPresenceResponse> + Send + use<'a>> {
        let req = request.to_owned_message();
        let profile_id = req.profile_id.trim();
        if profile_id.is_empty() {
            return Err(ConnectError::invalid_argument(
                "profile_id must not be empty",
            ));
        }

        if let Some(relay_url) = self
            .inner
            .config
            .validate()
            .map_err(|err| ConnectError::failed_precondition(err.to_string()))?
        {
            let http = self.http_client()?;
            presence::send_relay_clear(
                http,
                &relay_url,
                self.inner.config.relay_bearer_token.as_ref(),
                profile_id,
            )
            .await
            .map_err(map_error)?;
        }

        self.inner
            .active_by_profile
            .write()
            .await
            .remove(profile_id);

        Ok(Response::new(ClearPresenceResponse::default()))
    }
}

fn build_manifest(config: &DiscordPresenceConfig) -> PluginManifest {
    let mut builder = ManifestBuilder::new(
        PLUGIN_ID,
        PLUGIN_NAME,
        env!("CARGO_PKG_VERSION"),
        PLUGIN_LICENSE_SPDX,
    )
    .category(PluginCategory::PLUGIN_CATEGORY_PRESENCE)
    .domain(MediaDomain::MEDIA_DOMAIN_ANIME)
    .domain(MediaDomain::MEDIA_DOMAIN_SHOW)
    .domain(MediaDomain::MEDIA_DOMAIN_MOVIE)
    .supports_batching(false);

    if let Some(host) = config.egress_host_hint() {
        builder = builder.egress_host(host);
    }

    builder.build().unwrap_or_else(|_| PluginManifest {
        id: PLUGIN_ID.to_owned(),
        name: PLUGIN_NAME.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        contract_version: CONTRACT_VERSION.to_owned(),
        license_spdx: PLUGIN_LICENSE_SPDX.to_owned(),
        categories: vec![EnumValue::from(PluginCategory::PLUGIN_CATEGORY_PRESENCE)],
        supported_domains: vec![
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME),
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW),
            EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE),
        ],
        egress_hosts_hint: config.egress_host_hint().into_iter().collect(),
        supports_batching: false,
        ..Default::default()
    })
}

fn map_error(err: PresenceRelayError) -> ConnectError {
    match err {
        PresenceRelayError::Auth { status } => {
            if status == 401 {
                ConnectError::unauthenticated("presence relay rejected credentials")
            } else {
                ConnectError::permission_denied("presence relay denied access")
            }
        }
        PresenceRelayError::RateLimited => {
            ConnectError::resource_exhausted("presence relay rate limit exceeded")
        }
        PresenceRelayError::Upstream(msg) => ConnectError::unavailable(msg),
    }
}

fn string_field<'a>(cfg: &'a Struct, key: &str) -> Option<&'a str> {
    match cfg.fields.get(key).and_then(|v| v.kind.as_ref()) {
        Some(value::Kind::StringValue(s)) => Some(s.as_str()),
        _ => None,
    }
}
