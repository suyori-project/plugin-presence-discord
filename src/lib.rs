//! Official Suyori Discord activity presence plugin.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod config;
#[cfg(unix)]
mod ipc;
pub mod presence;
pub mod service;
mod transport;

use std::sync::Arc;

use suyori_contracts::connectrpc::Router;
use suyori_contracts::suyori::plugin::v1::PresencePluginServiceExt;
use suyori_plugin_sdk::PluginServer;

pub use config::{DiscordPresenceConfig, DiscordPresenceConfigError};
pub use presence::{
    DISCORD_ACTIVITY_TYPE_WATCHING, DiscordActivity, DiscordActivityPayload, DiscordAssets,
    DiscordTimestamps, RelayUpdateEnvelope, build_activity_payload,
};
pub use service::{DiscordPresencePlugin, PLUGIN_ID, PLUGIN_LICENSE_SPDX, PLUGIN_NAME};

/// Build both ConnectRPC services for embedding in the plugin runner.
pub fn build_router(config: DiscordPresenceConfig) -> Router {
    build_router_from_plugin(DiscordPresencePlugin::new(config))
}

/// Register both services on the same provider session.
pub fn build_router_from_plugin(plugin: DiscordPresencePlugin) -> Router {
    server(plugin).into_router()
}

/// Register lifecycle and presence services with a shared health probe.
pub fn server(plugin: DiscordPresencePlugin) -> PluginServer {
    let shared = Arc::new(plugin.clone());
    PluginServer::with_lifecycle(plugin)
        .register(|router| PresencePluginServiceExt::register(shared, router))
}
