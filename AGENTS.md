# Repository Instructions (`plugin-presence-discord`)

## Scope
Official Suyori activity presence plugin (`AGPL-3.0-or-later`) implementing `suyori.plugin.v1.PluginService` and `suyori.plugin.v1.PresencePluginService` over ConnectRPC for Discord Rich Presence relays and local state tracking.

## Architectural Rules
- Keep this plugin a thin protocol mediator translating Suyori playback presence updates into structured Discord activity payloads; Watch Together room authority and playback tracking remain in `suyori-core`.
- Load optional relay Bearer tokens strictly via `file://` secret files (`suyori_plugin_sdk::read_secret_file`) wrapped in `SecretString`; never log secret values.
- Enforce `#![forbid(unsafe_code)]`, `#![warn(missing_docs)]`, and zero `.unwrap()` / `.expect()` in production library and binary code.
- Use `reqwest` with `rustls-tls` and `time`; avoid OpenSSL and banned crates (`serde_yml`, `chrono`).
- Expose both `pub fn build_router(config: DiscordPresenceConfig) -> Router` in `src/lib.rs` and a standalone binary in `src/main.rs`.

## Validation
Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace --locked`, and `cargo-deny check`, and sign commits (`git commit -S`).
