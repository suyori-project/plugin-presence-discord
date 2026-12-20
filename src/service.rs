//! ConnectRPC lifecycle and profile-scoped presence operations.

use std::sync::Arc;

use suyori_contracts::CONTRACT_VERSION;
use suyori_contracts::buffa::MessageField;
use suyori_contracts::buffa_types::google::protobuf::{Struct, Timestamp, value};
use suyori_contracts::connectrpc::{
    ConnectError, Encodable, RequestContext, Response, ServiceRequest, ServiceResult,
};
use suyori_contracts::suyori::common::v1::MediaDomain;
use suyori_contracts::suyori::plugin::v1::{
    ClearPresenceRequest, ClearPresenceResponse, GetPresenceCapabilitiesRequest,
    GetPresenceCapabilitiesResponse, PluginCategory, PluginManifest, PresenceCapabilities,
    PresencePluginService, RateLimitBucket, UpdatePresenceRequest, UpdatePresenceResponse,
};
use suyori_plugin_sdk::{ConfigValidation, HealthReport, PluginLifecycle};
use time::OffsetDateTime;

use crate::config::{DiscordPresenceConfig, relay_url, validate_file_uri};
use crate::presence::build_activity_payload;
use crate::transport::{Failure, Operation, Publisher};

/// Plugin manifest identifier.
pub const PLUGIN_ID: &str = "presence_discord";
/// Human-readable display name.
pub const PLUGIN_NAME: &str = "Discord Activity Presence";
/// SPDX license identifier.
pub const PLUGIN_LICENSE_SPDX: &str = "AGPL-3.0-or-later";

/// One configured destination. Clones share a single ordered provider session.
#[derive(Clone)]
pub struct DiscordPresencePlugin {
    manifest: Arc<PluginManifest>,
    inner: Arc<Publisher>,
}

impl DiscordPresencePlugin {
    /// Build the plugin. Invalid settings disable publication and report unhealthy.
    pub fn new(config: DiscordPresenceConfig) -> Self {
        let manifest = PluginManifest {
            id: PLUGIN_ID.into(),
            name: PLUGIN_NAME.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            contract_version: CONTRACT_VERSION.into(),
            license_spdx: PLUGIN_LICENSE_SPDX.into(),
            categories: vec![PluginCategory::PLUGIN_CATEGORY_PRESENCE.into()],
            supported_domains: vec![
                MediaDomain::MEDIA_DOMAIN_ANIME.into(),
                MediaDomain::MEDIA_DOMAIN_SHOW.into(),
                MediaDomain::MEDIA_DOMAIN_MOVIE.into(),
            ],
            egress_hosts_hint: config
                .relay_url
                .as_deref()
                .and_then(|raw| relay_url(raw).ok())
                .and_then(|url| url.host_str().map(str::to_owned))
                .into_iter()
                .collect(),
            ..Default::default()
        };
        Self {
            manifest: Arc::new(manifest),
            inner: Arc::new(Publisher::new(config)),
        }
    }

    fn authorize(&self, profile: &str) -> Result<(), ConnectError> {
        if profile.trim().is_empty() {
            return Err(ConnectError::invalid_argument("profile_id is required"));
        }
        if self.inner.transport.is_err() {
            return Err(ConnectError::failed_precondition(
                "presence is not configured",
            ));
        }
        if profile != self.inner.config.profile_id {
            return Err(ConnectError::permission_denied(
                "profile is not enabled for this destination",
            ));
        }
        Ok(())
    }
}

impl PluginLifecycle for DiscordPresencePlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    async fn health_check(&self) -> HealthReport {
        if self.inner.transport.is_err() {
            return HealthReport::unhealthy("invalid Discord presence configuration")
                .with_detail("mode", "disabled");
        }
        let ipc = self.inner.config.ipc_path.is_some();
        let report = match self.inner.call(Operation::Probe).await {
            Ok(()) if ipc => HealthReport::healthy("Discord desktop IPC ready"),
            Ok(()) => HealthReport::degraded("relay reachable, Discord delivery unverified"),
            Err(Failure::Limited(_)) => {
                HealthReport::unhealthy("presence destination rate limited")
            }
            Err(Failure::Denied | Failure::Unauthorized) => {
                HealthReport::unhealthy("presence destination access denied")
            }
            Err(Failure::Unavailable) => {
                HealthReport::unhealthy("presence destination unavailable")
            }
        };
        report.with_detail("mode", if ipc { "ipc" } else { "relay" })
    }

    async fn validate_config(&self, config: Option<&Struct>) -> ConfigValidation {
        let mut result = ConfigValidation::ok();
        if let Err(err) = &self.inner.transport {
            result = result.with_error(err.to_string());
        }
        if let Some(fields) = config
            && !matches_config(&self.inner.config, fields)
        {
            result = result.with_error("unsupported or mismatched Discord presence setting");
        }
        result
    }

    async fn rate_limits(&self) -> Vec<RateLimitBucket> {
        let Ok(lock) = &self.inner.transport else {
            return vec![];
        };
        let Some(delay) = lock.lock().await.remaining_delay() else {
            return vec![];
        };
        let reset = OffsetDateTime::now_utc() + delay;
        vec![RateLimitBucket {
            bucket_name: PLUGIN_ID.into(),
            reset_at: MessageField::some(Timestamp {
                seconds: reset.unix_timestamp(),
                nanos: reset.nanosecond() as i32,
                ..Default::default()
            }),
            ..Default::default()
        }]
    }
}

// Validation is read-only. No RPC-supplied path or credential is ever opened.
fn matches_config(cfg: &DiscordPresenceConfig, params: &Struct) -> bool {
    params
        .fields
        .iter()
        .all(|(name, field)| match (name.as_str(), field.kind.as_ref()) {
            ("application_id", Some(value::Kind::StringValue(v))) => *v == cfg.application_id,
            ("profile_id", Some(value::Kind::StringValue(v))) => *v == cfg.profile_id,
            ("user_id", Some(value::Kind::StringValue(v))) => cfg.user_id.as_ref() == Some(v),
            ("ipc_path", Some(value::Kind::StringValue(v))) => cfg.ipc_path.as_ref() == Some(v),
            ("large_image_key", Some(value::Kind::StringValue(v))) => *v == cfg.large_image_key,
            ("relay_url", Some(value::Kind::StringValue(v))) => cfg.relay_url.as_ref() == Some(v),
            ("relay_token_file", Some(value::Kind::StringValue(v))) => {
                cfg.relay_bearer_token.is_some() && validate_file_uri(v).is_ok()
            }
            ("timeout_ms", Some(value::Kind::NumberValue(v))) => {
                *v == cfg.request_timeout.as_millis() as f64
            }
            _ => false,
        })
}

impl PresencePluginService for DiscordPresencePlugin {
    async fn get_presence_capabilities<'a>(
        &'a self,
        _ctx: RequestContext,
        _request: ServiceRequest<'_, GetPresenceCapabilitiesRequest>,
    ) -> ServiceResult<impl Encodable<GetPresenceCapabilitiesResponse> + Send + use<'a>> {
        Ok(Response::new(GetPresenceCapabilitiesResponse {
            capabilities: MessageField::some(PresenceCapabilities {
                supports_playback_progress: self.inner.transport.is_ok(),
                supports_party_state: false,
                bound_profile_id: self
                    .inner
                    .transport
                    .is_ok()
                    .then(|| self.inner.config.profile_id.clone()),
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
        self.authorize(&req.profile_id)?;
        let payload = build_activity_payload(&self.inner.config, &req);
        if payload.activity.details.trim().is_empty() {
            return Err(ConnectError::invalid_argument("title is required"));
        }
        self.inner
            .call(Operation::Update(&payload))
            .await
            .map_err(map_error)?;
        Ok(Response::new(UpdatePresenceResponse::default()))
    }

    async fn clear_presence<'a>(
        &'a self,
        _ctx: RequestContext,
        request: ServiceRequest<'_, ClearPresenceRequest>,
    ) -> ServiceResult<impl Encodable<ClearPresenceResponse> + Send + use<'a>> {
        self.authorize(&request.to_owned_message().profile_id)?;
        self.inner.call(Operation::Clear).await.map_err(map_error)?;
        Ok(Response::new(ClearPresenceResponse::default()))
    }
}

fn map_error(err: Failure) -> ConnectError {
    match err {
        Failure::Unauthorized => ConnectError::unauthenticated("relay rejected its credentials"),
        Failure::Denied => ConnectError::permission_denied("presence destination access denied"),
        Failure::Limited(_) => {
            ConnectError::resource_exhausted("presence destination rate limited")
        }
        Failure::Unavailable => ConnectError::unavailable("presence destination unavailable"),
    }
}
