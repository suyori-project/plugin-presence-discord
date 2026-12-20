//! Explicit, one-profile configuration for Discord activity publishing.

use std::{env, path::Path, time::Duration};

use suyori_plugin_sdk::{SecretString, read_secret_file};
use thiserror::Error;
use url::{Host, Url};
use uuid::Uuid;

/// Default asset registered for the application.
pub const DEFAULT_LARGE_IMAGE_KEY: &str = "suyori_logo";
/// Default end-to-end request deadline.
pub const DEFAULT_TIMEOUT_MS: u64 = 3_000;

/// Invalid configuration. Diagnostics never echo paths, IDs, URLs or secret contents.
#[derive(Debug, Error)]
#[error("Discord presence configuration: {0}")]
pub struct DiscordPresenceConfigError(pub(crate) &'static str);

use DiscordPresenceConfigError as Invalid;

/// Settings for a single user-approved Suyori profile and Discord destination.
#[derive(Clone)]
pub struct DiscordPresenceConfig {
    /// Discord developer application ID (decimal Snowflake).
    pub application_id: String,
    /// One Suyori profile UUID per mount.
    pub profile_id: String,
    /// Absolute Unix socket path. Never discovered automatically.
    pub ipc_path: Option<String>,
    /// Expected Discord account ID from the READY dispatch, required for IPC.
    pub user_id: Option<String>,
    /// Alternative operator-managed HTTP relay.
    pub relay_url: Option<String>,
    /// Asset key registered with the application.
    pub large_image_key: String,
    /// Maximum duration of one operation, including queueing.
    pub request_timeout: Duration,
    pub(crate) relay_bearer_token: Option<SecretString>,
}

impl Default for DiscordPresenceConfig {
    fn default() -> Self {
        Self {
            application_id: String::new(),
            profile_id: String::new(),
            ipc_path: None,
            user_id: None,
            relay_url: None,
            relay_bearer_token: None,
            large_image_key: DEFAULT_LARGE_IMAGE_KEY.into(),
            request_timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
        }
    }
}

impl DiscordPresenceConfig {
    /// Set the Discord application ID.
    pub fn with_application_id(mut self, id: impl Into<String>) -> Self {
        self.application_id = id.into();
        self
    }

    /// Restrict updates and clears to this canonical profile UUID.
    pub fn with_profile_id(mut self, id: impl Into<String>) -> Self {
        self.profile_id = id.into();
        self
    }

    /// Configure a Unix socket for the Discord desktop client.
    pub fn with_ipc_path(mut self, path: impl Into<String>) -> Self {
        self.ipc_path = Some(path.into());
        self
    }

    /// Pin the Discord account allowed to receive the profile's activity.
    pub fn with_user_id(mut self, id: impl Into<String>) -> Self {
        self.user_id = Some(id.into());
        self
    }

    /// Select the operator-managed HTTP relay instead of Discord IPC.
    pub fn with_relay_url(mut self, url: impl Into<String>) -> Self {
        self.relay_url = Some(url.into());
        self
    }

    /// Read the optional relay credential strictly from an absolute file URI.
    pub fn with_relay_bearer_token_file(
        mut self,
        uri: &str,
    ) -> Result<Self, DiscordPresenceConfigError> {
        validate_file_uri(uri)?;
        self.relay_bearer_token =
            Some(read_secret_file(uri).map_err(|_| Invalid("could not load relay credential"))?);
        Ok(self)
    }

    /// Set the large image key.
    pub fn with_large_image_key(mut self, key: impl Into<String>) -> Self {
        self.large_image_key = key.into();
        self
    }

    /// Override the operation deadline.
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Load standalone settings. Empty or ambiguous destinations fail validation.
    pub fn from_env() -> Result<Self, DiscordPresenceConfigError> {
        let mut cfg = Self {
            application_id: setting("DISCORD_APPLICATION_ID")?.unwrap_or_default(),
            profile_id: setting("DISCORD_PROFILE_ID")?.unwrap_or_default(),
            ipc_path: setting("DISCORD_IPC_PATH")?,
            user_id: setting("DISCORD_USER_ID")?,
            relay_url: setting("DISCORD_PRESENCE_RELAY_URL")?,
            ..Self::default()
        };
        if let Some(value) = setting("DISCORD_LARGE_IMAGE_KEY")? {
            cfg.large_image_key = value;
        }
        if let Some(value) = setting("DISCORD_PRESENCE_TIMEOUT_MS")? {
            cfg.request_timeout =
                Duration::from_millis(value.parse().map_err(|_| Invalid("invalid timeout"))?);
        }
        if let Some(uri) = setting("DISCORD_PRESENCE_RELAY_TOKEN_FILE")? {
            cfg = cfg.with_relay_bearer_token_file(&uri)?;
        }
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate both identities, transport selection, asset key and timeout.
    ///
    /// A successful validation does not imply a connected Discord desktop client.
    pub fn validate(&self) -> Result<(), DiscordPresenceConfigError> {
        if !snowflake(&self.application_id) {
            return Err(Invalid("application_id must be a decimal Snowflake"));
        }
        if !Uuid::parse_str(&self.profile_id)
            .is_ok_and(|id| !id.is_nil() && id.to_string() == self.profile_id)
        {
            return Err(Invalid("profile_id must be a canonical UUID"));
        }
        if !(Duration::from_millis(1)..=Duration::from_secs(30)).contains(&self.request_timeout) {
            return Err(Invalid("timeout must be between 1 and 30000 ms"));
        }
        if !(1..=128).contains(&self.large_image_key.len())
            || !self
                .large_image_key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err(Invalid("invalid large image asset key"));
        }
        match (&self.ipc_path, &self.user_id, &self.relay_url) {
            (Some(path), Some(user_id), None) if self.relay_bearer_token.is_none() => {
                if !cfg!(unix) {
                    return Err(Invalid("Discord IPC requires a Unix socket"));
                }
                if !Path::new(path).is_absolute() || path.contains('\0') {
                    return Err(Invalid("ipc_path must be an absolute Unix socket path"));
                }
                if !snowflake(user_id) {
                    return Err(Invalid("user_id must be a decimal Snowflake"));
                }
            }
            (None, None, Some(raw)) => {
                relay_url(raw)?;
            }
            _ => {
                return Err(Invalid(
                    "set ipc_path with user_id or an exclusive relay_url",
                ));
            }
        }
        Ok(())
    }
}

fn setting(key: &str) -> Result<Option<String>, Invalid> {
    match env::var(key) {
        Ok(value) => Ok(Some(value)),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(Invalid("configuration values must be UTF-8")),
    }
}

pub(crate) fn validate_file_uri(uri: &str) -> Result<(), Invalid> {
    if uri
        .strip_prefix("file://")
        .is_some_and(|path| Path::new(path).is_absolute())
    {
        Ok(())
    } else {
        Err(Invalid("relay_token_file requires an absolute file URI"))
    }
}

fn snowflake(value: &str) -> bool {
    !value.starts_with('0')
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<u64>().is_ok()
}

pub(crate) fn relay_url(raw: &str) -> Result<Url, Invalid> {
    let url = Url::parse(raw).map_err(|_| Invalid("invalid relay URL"))?;
    let loopback = match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if !(url.scheme() == "https" || (loopback && url.scheme() == "http"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Invalid(
            "use a credential-free HTTPS or loopback HTTP relay URL",
        ));
    }
    Ok(url)
}
