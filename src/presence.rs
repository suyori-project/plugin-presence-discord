//! Structured Discord activity payload construction and HTTP relay forwarding.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use suyori_contracts::buffa::EnumValue;
use suyori_contracts::suyori::common::v1::MediaDomain;
use suyori_contracts::suyori::plugin::v1::UpdatePresenceRequest;
use suyori_plugin_sdk::SecretString;
use thiserror::Error;
use time::OffsetDateTime;
use url::Url;

use crate::config::DiscordPresenceConfig;

/// Discord Activity Type 3 (`Watching`).
pub const DISCORD_ACTIVITY_TYPE_WATCHING: u8 = 3;
/// Maximum character length permitted by Discord Rich Presence for `details` and `state`.
pub const DISCORD_MAX_TEXT_LEN: usize = 128;

/// Errors raised while forwarding presence changes to an HTTP relay/bridge.
#[derive(Debug, Error)]
pub enum PresenceRelayError {
    /// Relay rejected credentials or authorization.
    #[error("presence relay authentication error (HTTP {status})")]
    Auth {
        /// HTTP status code returned by the relay.
        status: u16,
    },

    /// Relay rate-limited updates.
    #[error("presence relay rate limit exceeded")]
    RateLimited,

    /// Relay could not be reached or returned an unexpected status.
    #[error("presence relay error: {0}")]
    Upstream(String),
}

/// Discord activity timestamps (UTC Unix epoch seconds).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordTimestamps {
    /// Estimated playback start timestamp (Unix epoch seconds).
    pub start: i64,
    /// Estimated playback end timestamp (Unix epoch seconds), set when duration is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<i64>,
}

/// Discord Rich Presence party correlation for Watch Together sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordParty {
    /// Watch Together room identifier mapped to Discord `party.id`.
    pub id: String,
}

/// Discord Rich Presence visual assets metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordAssets {
    /// Large artwork asset key.
    pub large_image: String,
    /// Hover text for the large image.
    pub large_text: String,
    /// Small playback state icon key (`playing` or `paused`).
    pub small_image: String,
    /// Hover text for the small icon.
    pub small_text: String,
}

/// Optional Suyori media context attached alongside Discord activity fields for relay bridges.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresenceMediaContext {
    /// Canonical media UUIDv7 when supplied.
    pub canonical_id: String,
    /// Canonical domain label (`anime`, `show`, `movie`, or `unknown`).
    pub domain: String,
    /// Optional season number for episodic media.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub season_number: Option<u32>,
    /// Optional episode number for episodic media.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_number: Option<u32>,
    /// Reported playback position in seconds.
    pub position_seconds: f64,
    /// Reported total duration in seconds.
    pub duration_seconds: f64,
}

/// Structured Discord Rich Presence activity payload built from a Suyori `UpdatePresenceRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscordActivityPayload {
    /// Profile identifier owning this presence state.
    pub profile_id: String,
    /// Configured Discord application identifier.
    pub application_id: String,
    /// Discord activity type (`3` = Watching).
    pub activity_type: u8,
    /// Top-level activity name (`Suyori`).
    pub name: String,
    /// Primary activity line (media title).
    pub details: String,
    /// Secondary activity line (episode/subtitle and paused indicator).
    pub state: String,
    /// Whether playback is currently paused.
    pub paused: bool,
    /// Playback start/end timestamps (omitted while paused).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamps: Option<DiscordTimestamps>,
    /// Watch Together party metadata when watching in a shared room.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub party: Option<DiscordParty>,
    /// Rich Presence image asset hints.
    pub assets: DiscordAssets,
    /// Optional canonical media reference and numeric playback metrics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<PresenceMediaContext>,
    /// Unix epoch timestamp (seconds) of this presence snapshot.
    pub updated_at_unix: i64,
}

/// Envelope sent to the HTTP presence relay on `PUT`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayUpdateEnvelope {
    /// Profile identifier whose presence is updated.
    pub profile_id: String,
    /// Structured Discord activity payload.
    pub activity: DiscordActivityPayload,
}

/// Construct a [`DiscordActivityPayload`] from a Suyori [`UpdatePresenceRequest`].
pub fn build_activity_payload(
    config: &DiscordPresenceConfig,
    req: &UpdatePresenceRequest,
) -> DiscordActivityPayload {
    let now_unix = req
        .updated_at
        .as_option()
        .map(|ts| ts.seconds)
        .filter(|&secs| secs > 0)
        .unwrap_or_else(|| OffsetDateTime::now_utc().unix_timestamp());

    let position = sanitize_non_negative(req.position_seconds);
    let duration = sanitize_non_negative(req.duration_seconds);

    let domain = req
        .media
        .as_option()
        .map(|m| m.domain)
        .unwrap_or_else(|| EnumValue::from(MediaDomain::MEDIA_DOMAIN_UNSPECIFIED));

    let details = truncate_discord_text(req.title.trim());
    let state = truncate_discord_text(&format_activity_state(req));

    let timestamps = if req.paused {
        None
    } else {
        let pos_secs = position.round() as i64;
        let start = now_unix.saturating_sub(pos_secs).max(0);
        let end = if duration > 0.0 {
            let dur_secs = duration.round() as i64;
            Some(start.saturating_add(dur_secs))
        } else {
            None
        };
        Some(DiscordTimestamps { start, end })
    };

    let room_id = req.watch_together_room_id.trim();
    let party = if room_id.is_empty() {
        None
    } else {
        Some(DiscordParty {
            id: truncate_discord_text(room_id),
        })
    };

    let assets = DiscordAssets {
        large_image: config.large_image_key.clone(),
        large_text: domain_large_text(domain).to_owned(),
        small_image: if req.paused {
            "paused".to_owned()
        } else {
            "playing".to_owned()
        },
        small_text: if req.paused {
            "Paused".to_owned()
        } else {
            "Playing".to_owned()
        },
    };

    let media = req.media.as_option().map(|m| {
        let (season_number, episode_number) = req
            .episode
            .as_option()
            .map(|ep| {
                (
                    ep.season_number,
                    if ep.episode_number > 0 {
                        Some(ep.episode_number)
                    } else {
                        None
                    },
                )
            })
            .unwrap_or((None, None));
        PresenceMediaContext {
            canonical_id: m.canonical_id.clone(),
            domain: domain_label(m.domain).to_owned(),
            season_number,
            episode_number,
            position_seconds: position,
            duration_seconds: duration,
        }
    });

    DiscordActivityPayload {
        profile_id: req.profile_id.trim().to_owned(),
        application_id: config.application_id.clone(),
        activity_type: DISCORD_ACTIVITY_TYPE_WATCHING,
        name: "Suyori".to_owned(),
        details,
        state,
        paused: req.paused,
        timestamps,
        party,
        assets,
        media,
        updated_at_unix: now_unix,
    }
}

/// Forward a presence update to the configured HTTP relay via `PUT`.
pub async fn send_relay_update(
    http: &Client,
    relay_url: &Url,
    bearer_token: Option<&SecretString>,
    activity: &DiscordActivityPayload,
) -> Result<(), PresenceRelayError> {
    let envelope = RelayUpdateEnvelope {
        profile_id: activity.profile_id.clone(),
        activity: activity.clone(),
    };

    let mut req = http
        .put(relay_url.clone())
        .header(CONTENT_TYPE, "application/json")
        .header(
            USER_AGENT,
            concat!("suyori-plugin-presence-discord/", env!("CARGO_PKG_VERSION")),
        )
        .json(&envelope);

    if let Some(token) = bearer_token {
        req = req.header(AUTHORIZATION, format!("Bearer {}", token.expose()));
    }

    let resp = req
        .send()
        .await
        .map_err(|err| PresenceRelayError::Upstream(format!("relay PUT failed: {err}")))?;

    map_relay_status(resp.status(), false)
}

/// Forward a presence clear request to the configured HTTP relay via `DELETE ?profile_id=...`.
pub async fn send_relay_clear(
    http: &Client,
    relay_url: &Url,
    bearer_token: Option<&SecretString>,
    profile_id: &str,
) -> Result<(), PresenceRelayError> {
    let mut url = relay_url.clone();
    url.query_pairs_mut().append_pair("profile_id", profile_id);

    let mut req = http.delete(url).header(
        USER_AGENT,
        concat!("suyori-plugin-presence-discord/", env!("CARGO_PKG_VERSION")),
    );

    if let Some(token) = bearer_token {
        req = req.header(AUTHORIZATION, format!("Bearer {}", token.expose()));
    }

    let resp = req
        .send()
        .await
        .map_err(|err| PresenceRelayError::Upstream(format!("relay DELETE failed: {err}")))?;

    map_relay_status(resp.status(), true)
}

/// Probe reachability of the configured HTTP presence relay.
pub async fn probe_relay(
    http: &Client,
    relay_url: &Url,
    bearer_token: Option<&SecretString>,
) -> Result<(), PresenceRelayError> {
    let mut req = http.head(relay_url.clone()).header(
        USER_AGENT,
        concat!("suyori-plugin-presence-discord/", env!("CARGO_PKG_VERSION")),
    );

    if let Some(token) = bearer_token {
        req = req.header(AUTHORIZATION, format!("Bearer {}", token.expose()));
    }

    let resp = req
        .send()
        .await
        .map_err(|err| PresenceRelayError::Upstream(format!("relay probe failed: {err}")))?;

    match resp.status() {
        status
            if status.is_success()
                || status == StatusCode::METHOD_NOT_ALLOWED
                || status == StatusCode::NOT_FOUND =>
        {
            Ok(())
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(PresenceRelayError::Auth {
            status: resp.status().as_u16(),
        }),
        StatusCode::TOO_MANY_REQUESTS => Err(PresenceRelayError::RateLimited),
        other => Err(PresenceRelayError::Upstream(format!(
            "relay probe returned HTTP {}",
            other.as_u16()
        ))),
    }
}

fn map_relay_status(status: StatusCode, allow_not_found: bool) -> Result<(), PresenceRelayError> {
    if status.is_success() || (allow_not_found && status == StatusCode::NOT_FOUND) {
        return Ok(());
    }
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(PresenceRelayError::Auth {
            status: status.as_u16(),
        }),
        StatusCode::TOO_MANY_REQUESTS => Err(PresenceRelayError::RateLimited),
        other => Err(PresenceRelayError::Upstream(format!(
            "relay returned HTTP {}",
            other.as_u16()
        ))),
    }
}

fn format_activity_state(req: &UpdatePresenceRequest) -> String {
    let subtitle = req.subtitle.trim();
    let ep_tag = req.episode.as_option().and_then(|ep| {
        if ep.episode_number == 0 {
            return None;
        }
        match ep.season_number {
            Some(season) => Some(format!("S{season:02}E{:02}", ep.episode_number)),
            None => Some(format!("Episode {}", ep.episode_number)),
        }
    });

    let base = match (ep_tag, !subtitle.is_empty()) {
        (Some(tag), true) if !subtitle.contains(&tag) => format!("{tag} — {subtitle}"),
        (_, true) => subtitle.to_owned(),
        (Some(tag), false) => tag,
        (None, false) => "Watching".to_owned(),
    };

    if req.paused {
        format!("Paused — {base}")
    } else if !req.watch_together_room_id.trim().is_empty() {
        format!("{base} (Watch Together)")
    } else {
        base
    }
}

fn sanitize_non_negative(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn truncate_discord_text(input: &str) -> String {
    let char_count = input.chars().count();
    if char_count <= DISCORD_MAX_TEXT_LEN {
        return input.to_owned();
    }
    let mut out: String = input.chars().take(DISCORD_MAX_TEXT_LEN - 1).collect();
    out.push('…');
    out
}

fn domain_label(domain: EnumValue<MediaDomain>) -> &'static str {
    if domain == EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME) {
        "anime"
    } else if domain == EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW) {
        "show"
    } else if domain == EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE) {
        "movie"
    } else {
        "unknown"
    }
}

fn domain_large_text(domain: EnumValue<MediaDomain>) -> &'static str {
    if domain == EnumValue::from(MediaDomain::MEDIA_DOMAIN_ANIME) {
        "Watching Anime on Suyori"
    } else if domain == EnumValue::from(MediaDomain::MEDIA_DOMAIN_SHOW) {
        "Watching Show on Suyori"
    } else if domain == EnumValue::from(MediaDomain::MEDIA_DOMAIN_MOVIE) {
        "Watching Movie on Suyori"
    } else {
        "Watching on Suyori"
    }
}
