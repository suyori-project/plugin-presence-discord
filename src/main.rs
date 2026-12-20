//! Standalone server for the Discord desktop presence plugin.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::env;
use std::net::SocketAddr;

use suyori_plugin_presence_discord::{DiscordPresenceConfig, DiscordPresencePlugin, server};
use suyori_plugin_sdk::bind_axum;
use tracing_subscriber::EnvFilter;

const DEFAULT_LISTEN_ADDR: &str = "127.0.0.1:8081";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .json()
        .init();

    let addr: SocketAddr = env::var("SUYORI_LISTEN_ADDR")
        .unwrap_or_else(|_| DEFAULT_LISTEN_ADDR.to_owned())
        .parse()?;
    let plugin = DiscordPresencePlugin::new(DiscordPresenceConfig::from_env()?);
    bind_axum(addr, server(plugin).into_axum_router())
        .await?
        .serve_until_signal()
        .await?;
    Ok(())
}
