//! Configuration loading for `suyori-plugin-presence-discord`.

use std::env;
use std::time::Duration;

use suyori_plugin_sdk::{SecretString, read_secret_file};
use thiserror::Error;
use url::Url;

/// Default Discord application identifier included in emitted activity payloads.
pub const DEFAULT_APPLICATION_ID: &str = "suyori";
/// Default Discord large image asset key.
pub const DEFAULT_LARGE_IMAGE_KEY: &str = "suyori_logo";
/// Default outbound HTTP relay timeout in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 5_000;

/// Environment variable specifying an optional HTTP presence relay/bridge endpoint URL.
pub const ENV_DISCORD_PRESENCE_RELAY_URL: &str = "DISCORD_PRESENCE_RELAY_URL";
/// Environment variable pointing to an optional `file://` relay Bearer token secret.
pub const ENV_DISCORD_PRESENCE_RELAY_TOKEN_FILE: &str = "DISCORD_PRESENCE_RELAY_TOKEN_FILE";
/// Environment variable overriding the Discord application ID metadata field.
pub const ENV_DISCORD_APPLICATION_ID: &str = "DISCORD_APPLICATION_ID";
/// Environment variable overriding the large asset key.
pub const ENV_DISCORD_LARGE_IMAGE_KEY: &str = "DISCORD_LARGE_IMAGE_KEY";
/// Environment variable overriding the outbound relay HTTP timeout in milliseconds.
pub const ENV_DISCORD_PRESENCE_TIMEOUT_MS: &str = "DISCORD_PRESENCE_TIMEOUT_MS";

/// Errors raised while loading or validating [`DiscordPresenceConfig`].
#[derive(Debug, Error)]
pub enum DiscordPresenceConfigError {
    /// Configured relay URL is invalid or uses an unsupported scheme.
    #[error("invalid URL for `{field}`: {reason}")]
    InvalidUrl {
        /// Configuration field name.
        field: &'static str,
        /// Safe diagnostic description.
        reason: String,
    },

    /// Failed to read a secret file via `suyori_plugin_sdk::read_secret_file`.
    #[error("secret load failure for `{field}`: {source}")]
    SecretRead {
        /// Configuration field name.
        field: &'static str,
        /// Underlying redacted SDK error.
        #[source]
        source: suyori_plugin_sdk::SdkError,
    },

    /// Integer configuration field could not be parsed or was zero.
    #[error("invalid integer for `{field}`: {reason}")]
    InvalidInteger {
        /// Configuration field name.
        field: &'static str,
        /// Parse or range failure description.
        reason: String,
    },

    /// String configuration value is invalid.
    #[error("invalid value for `{field}`: {reason}")]
    InvalidValue {
        /// Configuration field name.
        field: &'static str,
        /// Validation failure description.
        reason: String,
    },
}

/// Runtime configuration for `suyori-plugin-presence-discord`.
#[derive(Debug, Clone)]
pub struct DiscordPresenceConfig {
    /// Optional HTTP presence relay/bridge URL. When `None`, presence is stored locally per profile.
    pub relay_url: Option<String>,
    /// Optional Bearer token loaded strictly via `file://` for authenticating relay requests.
    pub relay_bearer_token: Option<SecretString>,
    /// Discord application identifier included in activity payloads.
    pub application_id: String,
    /// Asset key for the large activity image.
    pub large_image_key: String,
    /// Outbound HTTP timeout for relay calls.
    pub request_timeout: Duration,
}

impl Default for DiscordPresenceConfig {
    fn default() -> Self {
        Self {
            relay_url: None,
            relay_bearer_token: None,
            application_id: DEFAULT_APPLICATION_ID.to_owned(),
            large_image_key: DEFAULT_LARGE_IMAGE_KEY.to_owned(),
            request_timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
        }
    }
}

impl DiscordPresenceConfig {
    /// Configure an HTTP presence relay/bridge endpoint URL.
    pub fn with_relay_url(mut self, url: impl Into<String>) -> Self {
        self.relay_url = Some(url.into());
        self
    }

    /// Load an optional Bearer token from a `file://` URI or local path.
    pub fn with_relay_bearer_token_file(
        mut self,
        uri_or_path: &str,
    ) -> Result<Self, DiscordPresenceConfigError> {
        let token = read_secret_file(uri_or_path).map_err(|source| {
            DiscordPresenceConfigError::SecretRead {
                field: ENV_DISCORD_PRESENCE_RELAY_TOKEN_FILE,
                source,
            }
        })?;
        self.relay_bearer_token = Some(token);
        Ok(self)
    }

    /// Override the Discord application identifier included in emitted activities.
    pub fn with_application_id(mut self, application_id: impl Into<String>) -> Self {
        self.application_id = application_id.into();
        self
    }

    /// Override the large image asset key.
    pub fn with_large_image_key(mut self, key: impl Into<String>) -> Self {
        self.large_image_key = key.into();
        self
    }

    /// Override the outbound HTTP timeout for relay calls.
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Load configuration from process environment variables and `file://` secret paths.
    pub fn from_env() -> Result<Self, DiscordPresenceConfigError> {
        let mut cfg = Self::default();

        if let Some(url) = non_empty_env(ENV_DISCORD_PRESENCE_RELAY_URL) {
            cfg.relay_url = Some(url);
        }
        if let Some(token_path) = non_empty_env(ENV_DISCORD_PRESENCE_RELAY_TOKEN_FILE) {
            cfg = cfg.with_relay_bearer_token_file(&token_path)?;
        }
        if let Some(app_id) = non_empty_env(ENV_DISCORD_APPLICATION_ID) {
            cfg.application_id = app_id;
        }
        if let Some(img_key) = non_empty_env(ENV_DISCORD_LARGE_IMAGE_KEY) {
            cfg.large_image_key = img_key;
        }
        if let Some(raw_timeout) = non_empty_env(ENV_DISCORD_PRESENCE_TIMEOUT_MS) {
            let ms = raw_timeout.parse::<u64>().map_err(|err| {
                DiscordPresenceConfigError::InvalidInteger {
                    field: ENV_DISCORD_PRESENCE_TIMEOUT_MS,
                    reason: err.to_string(),
                }
            })?;
            if ms == 0 {
                return Err(DiscordPresenceConfigError::InvalidInteger {
                    field: ENV_DISCORD_PRESENCE_TIMEOUT_MS,
                    reason: "must be greater than zero".into(),
                });
            }
            cfg.request_timeout = Duration::from_millis(ms);
        }

        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate relay URL (if configured) and required metadata fields.
    pub fn validate(&self) -> Result<Option<Url>, DiscordPresenceConfigError> {
        if self.application_id.trim().is_empty() {
            return Err(DiscordPresenceConfigError::InvalidValue {
                field: ENV_DISCORD_APPLICATION_ID,
                reason: "application_id must not be empty".into(),
            });
        }
        if let Some(raw) = &self.relay_url {
            let parsed = validate_http_url(raw, ENV_DISCORD_PRESENCE_RELAY_URL)?;
            Ok(Some(parsed))
        } else {
            Ok(None)
        }
    }

    /// Extract the egress host hint for the plugin manifest when relay mode is configured.
    pub fn egress_host_hint(&self) -> Option<String> {
        self.relay_url
            .as_deref()
            .and_then(|raw| Url::parse(raw).ok())
            .and_then(|u| u.host_str().map(ToOwned::to_owned))
    }
}

/// Validate that a URL uses `http` or `https` and includes a host.
pub(crate) fn validate_http_url(
    raw: &str,
    field: &'static str,
) -> Result<Url, DiscordPresenceConfigError> {
    let parsed = Url::parse(raw).map_err(|err| DiscordPresenceConfigError::InvalidUrl {
        field,
        reason: err.to_string(),
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(DiscordPresenceConfigError::InvalidUrl {
                field,
                reason: format!("unsupported scheme `{other}`"),
            });
        }
    }
    if parsed.host_str().is_none() {
        return Err(DiscordPresenceConfigError::InvalidUrl {
            field,
            reason: "URL must contain a host".into(),
        });
    }
    Ok(parsed)
}

fn non_empty_env(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}
