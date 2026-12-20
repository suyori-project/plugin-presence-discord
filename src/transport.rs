//! One serial, deadline-bound provider connection per configured mount.

use std::sync::{Arc, Weak};
use std::time::{Duration, SystemTime};

use reqwest::{Client, StatusCode, header::RETRY_AFTER, redirect::Policy};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use url::Url;

use crate::config::{DiscordPresenceConfig, DiscordPresenceConfigError, relay_url};
use crate::presence::{DiscordActivityPayload, RelayUpdateEnvelope};

#[derive(Clone, Copy)]
pub(crate) enum Operation<'a> {
    Probe,
    Update(&'a DiscordActivityPayload),
    Clear,
}

/// Provider failures are deliberately small and contain no remote strings.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Failure {
    Unavailable,
    Unauthorized,
    Denied,
    Limited(Duration),
}

impl Failure {
    pub(crate) fn limited(hint: Option<Duration>) -> Self {
        let delay = hint.unwrap_or(Duration::from_secs(15));
        Self::Limited(delay.clamp(Duration::from_secs(1), Duration::from_secs(86_400)))
    }
}

impl From<std::io::Error> for Failure {
    fn from(_: std::io::Error) -> Self {
        Self::Unavailable
    }
}

impl From<serde_json::Error> for Failure {
    fn from(_: serde_json::Error) -> Self {
        Self::Unavailable
    }
}

// Ten-second progress heartbeats leave room for brief client and Core outages.
const ACTIVITY_TTL: Duration = Duration::from_secs(120);

pub(crate) struct Publisher {
    pub(crate) config: DiscordPresenceConfig,
    pub(crate) transport: Result<Mutex<Transport>, DiscordPresenceConfigError>,
}

impl Publisher {
    pub(crate) fn new(config: DiscordPresenceConfig) -> Self {
        let transport = Transport::new(&config).map(Mutex::new);
        Self { config, transport }
    }

    pub(crate) async fn call(self: &Arc<Self>, op: Operation<'_>) -> Result<(), Failure> {
        let lock = self.transport.as_ref().map_err(|_| Failure::Unavailable)?;
        let deadline = Instant::now() + self.config.request_timeout;
        let mut transport = timeout_at(deadline, lock.lock())
            .await
            .map_err(|_| Failure::Unavailable)?;
        let result = timeout_at(deadline, transport.call(&self.config, op))
            .await
            .unwrap_or(Err(Failure::Unavailable));
        match (op, result) {
            (Operation::Update(_), Ok(())) => {
                transport.schedule_clear(Arc::downgrade(self), ACTIVITY_TTL, 1)
            }
            (Operation::Clear, Ok(())) => transport.cancel_clear(),
            (Operation::Clear, Err(error)) => {
                if let Some(delay) = retry_delay(error) {
                    transport.schedule_clear(Arc::downgrade(self), delay, 0);
                }
            }
            _ => {}
        }
        result
    }
}

fn retry_delay(err: Failure) -> Option<Duration> {
    match err {
        Failure::Limited(delay) => Some(delay),
        Failure::Unavailable => Some(Duration::from_secs(1)),
        _ => None,
    }
}

pub(crate) struct Transport {
    destination: Destination,
    blocked_until: Option<Instant>,
    expiry: Option<JoinHandle<()>>,
}

enum Destination {
    #[cfg(unix)]
    Discord(Option<crate::ipc::Session>),
    Relay(Client, Url),
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.cancel_clear();
    }
}

impl Transport {
    pub(crate) fn new(config: &DiscordPresenceConfig) -> Result<Self, DiscordPresenceConfigError> {
        config.validate()?;
        let destination = match &config.relay_url {
            Some(raw) => {
                let http = Client::builder()
                    .user_agent(concat!(
                        "suyori-plugin-presence-discord/",
                        env!("CARGO_PKG_VERSION")
                    ))
                    .no_proxy()
                    .redirect(Policy::none())
                    .timeout(config.request_timeout)
                    .build()
                    .map_err(|_| DiscordPresenceConfigError("could not initialize relay client"))?;
                Destination::Relay(http, relay_url(raw)?)
            }
            #[cfg(unix)]
            None => Destination::Discord(None),
            #[cfg(not(unix))]
            None => return Err(DiscordPresenceConfigError("Discord IPC requires Unix")),
        };
        Ok(Self {
            destination,
            blocked_until: None,
            expiry: None,
        })
    }

    pub(crate) fn remaining_delay(&self) -> Option<Duration> {
        self.blocked_until?.checked_duration_since(Instant::now())
    }

    fn cancel_clear(&mut self) {
        if let Some(timer) = self.expiry.take() {
            timer.abort();
        }
    }

    // Playback alone renews the lease. A health probe must never keep activity
    // visible if the publishing client vanishes. New playback supersedes retries.
    fn schedule_clear(&mut self, owner: Weak<Publisher>, delay: Duration, mut retries: u8) {
        self.cancel_clear();
        let mut deadline = Instant::now() + delay;
        self.expiry = Some(tokio::spawn(async move {
            loop {
                sleep_until(deadline).await;
                let Some(publisher) = owner.upgrade() else {
                    return;
                };
                let Ok(lock) = &publisher.transport else {
                    return;
                };
                let mut state = lock.lock().await;
                if state
                    .expiry
                    .as_ref()
                    .is_none_or(|job| job.id() != tokio::task::id())
                {
                    return;
                }
                let cfg = &publisher.config;
                let result = timeout(cfg.request_timeout, state.call(cfg, Operation::Clear))
                    .await
                    .unwrap_or(Err(Failure::Unavailable));
                if retries > 0
                    && let Err(error) = result
                    && let Some(wait) = retry_delay(error)
                {
                    retries -= 1;
                    deadline = Instant::now() + wait;
                    continue;
                }
                state.expiry.take();
                return;
            }
        }));
    }

    async fn call(
        &mut self,
        config: &DiscordPresenceConfig,
        op: Operation<'_>,
    ) -> Result<(), Failure> {
        if let Some(delay) = self.remaining_delay() {
            return Err(Failure::Limited(delay));
        }
        let result = match &mut self.destination {
            #[cfg(unix)]
            Destination::Discord(slot) => crate::ipc::exchange(slot, config, op).await,
            Destination::Relay(http, url) => relay(http, url, config, op).await,
        };
        if let Err(Failure::Limited(delay)) = result {
            self.blocked_until = Some(Instant::now() + delay);
        }
        result
    }
}

async fn relay(
    http: &Client,
    url: &Url,
    cfg: &DiscordPresenceConfig,
    op: Operation<'_>,
) -> Result<(), Failure> {
    let mut req = match op {
        Operation::Probe => http.head(url.clone()),
        Operation::Update(activity) => http.put(url.clone()).json(&RelayUpdateEnvelope {
            profile_id: cfg.profile_id.clone(),
            activity: activity.clone(),
        }),
        Operation::Clear => http
            .delete(url.clone())
            .query(&[("profile_id", &cfg.profile_id)]),
    };
    if let Some(token) = &cfg.relay_bearer_token {
        req = req.bearer_auth(token.expose());
    }
    let resp = req.send().await.map_err(|_| Failure::Unavailable)?;
    match resp.status() {
        status if status.is_success() => Ok(()),
        StatusCode::UNAUTHORIZED => Err(Failure::Unauthorized),
        StatusCode::FORBIDDEN => Err(Failure::Denied),
        StatusCode::TOO_MANY_REQUESTS => {
            let retry = resp
                .headers()
                .get(RETRY_AFTER)
                .and_then(|header| header.to_str().ok())
                .and_then(retry_after);
            Err(Failure::limited(retry))
        }
        _ => Err(Failure::Unavailable),
    }
}

fn retry_after(raw: &str) -> Option<Duration> {
    raw.parse().ok().map(Duration::from_secs).or_else(|| {
        httpdate::parse_http_date(raw)
            .ok()?
            .duration_since(SystemTime::now())
            .ok()
    })
}
