# Suyori Discord Activity Presence Plugin

> **Status: Pre-alpha scaffold — paused pending Milestone 1.** Follow progress on the [Suyori Roadmap](https://github.com/orgs/suyori-project/projects/1).

Optional activity presence plugin for [Suyori](https://github.com/suyori-project), licensed under `AGPL-3.0-or-later`.

## Current Implementation Reality

- **Implemented:** ConnectRPC `PresencePluginService` handler formatting activity JSON payloads and optionally forwarding `PUT`/`DELETE` requests to a user-supplied HTTP relay (`DISCORD_PRESENCE_RELAY_URL`).
- **Not yet implemented:** Direct Discord IPC, Gateway WebSocket, or Discord Game/Social SDK integration (no official relay bridge exists yet). When `DISCORD_PRESENCE_RELAY_URL` is unset, `HealthCheck` reports `DEGRADED` because updates are retained only in process memory.

## Building and Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
```
