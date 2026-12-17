//! Official Suyori Discord activity presence plugin.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod config;
pub mod presence;
pub mod service;

use std::sync::Arc;

use suyori_contracts::connectrpc::Router;
use suyori_contracts::suyori::plugin::v1::PresencePluginServiceExt;
use suyori_plugin_sdk::PluginServer;

pub use config::{DiscordPresenceConfig, DiscordPresenceConfigError};
pub use presence::{
    DISCORD_ACTIVITY_TYPE_WATCHING, DiscordActivityPayload, DiscordAssets, DiscordParty,
    DiscordTimestamps, PresenceMediaContext, RelayUpdateEnvelope, build_activity_payload,
};
pub use service::{DiscordPresencePlugin, PLUGIN_ID, PLUGIN_LICENSE_SPDX, PLUGIN_NAME};

/// Assemble a ConnectRPC [`Router`] exposing `PluginService` and `PresencePluginService`.
///
/// Suitable for mounting in-process inside `plugin-runner` or testing in memory.
pub fn build_router(config: DiscordPresenceConfig) -> Router {
    let plugin = DiscordPresencePlugin::new(config);
    build_router_from_plugin(plugin)
}

/// Assemble a ConnectRPC [`Router`] from an existing [`DiscordPresencePlugin`] instance.
///
/// Useful when embedding the plugin alongside local state inspection in tests or bridges.
pub fn build_router_from_plugin(plugin: DiscordPresencePlugin) -> Router {
    let shared = Arc::new(plugin.clone());
    PluginServer::with_lifecycle(plugin)
        .register(|router| PresencePluginServiceExt::register(shared, router))
        .into_router()
}
