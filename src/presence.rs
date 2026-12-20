//! Render the user-visible portion of Discord Rich Presence.

use serde::{Deserialize, Serialize};
use suyori_contracts::suyori::common::v1::MediaDomain;
use suyori_contracts::suyori::plugin::v1::UpdatePresenceRequest;
use time::OffsetDateTime;

use crate::config::DiscordPresenceConfig;

/// Discord Activity Type 3 (Watching).
pub const DISCORD_ACTIVITY_TYPE_WATCHING: u8 = 3;
/// Local byte limit for Discord text fields, including any ellipsis.
pub const DISCORD_MAX_TEXT_LEN: usize = 128;

/// Desktop RPC activity timestamps in UTC Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordTimestamps {
    /// Estimated start of playback.
    pub start: i64,
    /// Estimated end when the duration is known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<i64>,
}

/// Image asset keys registered to the configured Discord application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordAssets {
    /// Large image asset key.
    pub large_image: String,
    /// Large image tooltip.
    pub large_text: String,
    /// Playback state icon key.
    pub small_image: String,
    /// Playback state tooltip.
    pub small_text: String,
}

/// The partial activity accepted by Discord's SET_ACTIVITY command.
/// The application ID is negotiated separately in the IPC handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordActivity {
    /// Numeric activity type, serialized as `type`.
    #[serde(rename = "type")]
    pub activity_type: u8,
    /// Primary line with the title.
    pub details: String,
    /// Episode, subtitle and playback state.
    pub state: String,
    /// Playback progress, omitted while paused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamps: Option<DiscordTimestamps>,
    /// Registered application artwork.
    pub assets: DiscordAssets,
}

#[cfg(unix)]
impl DiscordActivity {
    // Discord advances the displayed clock automatically. Tiny clock drift
    // between normal progress reports need not produce another SET_ACTIVITY.
    pub(crate) fn same_playback(&self, next: &Self) -> bool {
        self.details == next.details
            && self.state == next.state
            && self.assets == next.assets
            && match (&self.timestamps, &next.timestamps) {
                (Some(a), Some(b)) => {
                    a.start.abs_diff(b.start) <= 3
                        && match (a.end, b.end) {
                            (Some(a), Some(b)) => a.abs_diff(b) <= 3,
                            (None, None) => true,
                            _ => false,
                        }
                }
                (None, None) => true,
                _ => false,
            }
    }
}

/// Activity with application identity for an operator-managed relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordActivityPayload {
    /// Application identifier as a decimal Snowflake string.
    pub application_id: String,
    /// Discord activity fields.
    #[serde(flatten)]
    pub activity: DiscordActivity,
}

/// Request sent to the optional HTTP relay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayUpdateEnvelope {
    /// The configured routing key. Never sent to Discord IPC.
    pub profile_id: String,
    /// Discord payload for this profile.
    pub activity: DiscordActivityPayload,
}

/// Translate a validated playback update, excluding internal IDs and room details.
pub fn build_activity_payload(
    config: &DiscordPresenceConfig,
    req: &UpdatePresenceRequest,
) -> DiscordActivityPayload {
    let large_text = match req.media.as_option().map(|m| m.domain) {
        Some(domain) if domain == MediaDomain::MEDIA_DOMAIN_ANIME => "Watching Anime on Suyori",
        Some(domain) if domain == MediaDomain::MEDIA_DOMAIN_SHOW => "Watching Show on Suyori",
        Some(domain) if domain == MediaDomain::MEDIA_DOMAIN_MOVIE => "Watching Movie on Suyori",
        _ => "Watching on Suyori",
    };
    let (small_image, small_text) = if req.paused {
        ("paused", "Paused")
    } else {
        ("playing", "Playing")
    };

    DiscordActivityPayload {
        application_id: config.application_id.clone(),
        activity: DiscordActivity {
            activity_type: DISCORD_ACTIVITY_TYPE_WATCHING,
            details: text(&req.title),
            state: text(&format_activity_state(req)),
            timestamps: (!req.paused).then(|| timestamps(req)),
            assets: DiscordAssets {
                large_image: config.large_image_key.clone(),
                large_text: large_text.into(),
                small_image: small_image.into(),
                small_text: small_text.into(),
            },
        },
    }
}

fn timestamps(req: &UpdatePresenceRequest) -> DiscordTimestamps {
    let at = req
        .updated_at
        .as_option()
        .map(|ts| ts.seconds)
        .filter(|&secs| (1..=253_402_300_799).contains(&secs))
        .unwrap_or_else(|| OffsetDateTime::now_utc().unix_timestamp());
    let seconds = |value: f64| {
        if (0.0..=u32::MAX as f64).contains(&value) {
            value.round() as i64
        } else {
            0
        }
    };
    let position = seconds(req.position_seconds);
    let duration = seconds(req.duration_seconds);
    let start = (at - position).max(0);
    let end = (duration > position).then_some(start + duration);
    DiscordTimestamps { start, end }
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
        (None, false) if req.paused => return "Paused".into(),
        (None, false) => "Watching".to_owned(),
    };
    if req.paused {
        format!("Paused — {base}")
    } else {
        base
    }
}

fn text(input: &str) -> String {
    let mut out = String::new();
    for c in input.trim().chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > DISCORD_MAX_TEXT_LEN {
            while out.len() + '…'.len_utf8() > DISCORD_MAX_TEXT_LEN {
                out.pop();
            }
            out.push('…');
            break;
        }
        out.push(c);
    }
    out
}
