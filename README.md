# Suyori Discord Activity Presence Plugin

Official Discord activity presence plugin for [Suyori](https://github.com/suyori-project), licensed under `AGPL-3.0-or-later`.

`suyori-plugin-presence-discord` translates Suyori's `PresencePluginService` updates into structured Discord activity payloads across `Anime`, `Show`, and `Movie` playback sessions, forwarding them to an optional HTTP presence relay or tracking per-profile activity locally when no relay is configured.

## Capabilities

- **Rich Activity Payloads**: Formats Discord Watching activities (`details`, `state`, domain-aware assets, start/end playback timestamps, and paused indicators).
- **Watch Together Party State**: Maps `watch_together_room_id` into Discord party metadata so co-watching sessions carry room correlation.
- **Relay or Local State Mode**: Forwards `PUT` updates and `DELETE` clears (with optional `file://` Bearer token authentication) to `DISCORD_PRESENCE_RELAY_URL`, or maintains clean per-profile active state in memory when unconfigured.
- **Clean Lifecycle Clearing**: Tracks active presence per profile so `ClearPresence` removes stale activity state cleanly.

## Configuration

| Environment Variable | Required | Description |
| --- | --- | --- |
| `SUYORI_LISTEN_ADDR` | No | Listen address (default `0.0.0.0:8081`) |
| `DISCORD_PRESENCE_RELAY_URL` | No | Optional HTTP/HTTPS endpoint for a Discord presence relay or local IPC bridge |
| `DISCORD_PRESENCE_RELAY_TOKEN_FILE` | No | Optional `file://` path to a Bearer token sent to the relay endpoint |
| `DISCORD_APPLICATION_ID` | No | Discord application identifier included in activity payloads (default `suyori`) |
| `DISCORD_LARGE_IMAGE_KEY` | No | Asset key for the large activity image (default `suyori_logo`) |
| `DISCORD_PRESENCE_TIMEOUT_MS` | No | Outbound HTTP relay timeout in milliseconds (default `5000`) |

## Documentation & Contracts

- Operator setup and deployment guides: [`suyori-project/docs`](https://github.com/suyori-project/docs)
- Wire contracts (`PluginService`, `PresencePluginService`): [`suyori-project/contracts`](https://github.com/suyori-project/contracts)

## Building and Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
```
