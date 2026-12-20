# Suyori Discord presence

This optional [Suyori](https://github.com/suyori-project) plugin shares playback from one opted-in profile with a Discord desktop account. It sends the title, episode or subtitle, playback state and progress. Profile IDs, media IDs and Watch Together room identifiers stay out of Discord activity.

The plugin is pre-alpha. Automated tests exercise the production image with a separate Unix socket peer. Visible activity on a signed-in desktop account still needs [owner verification](https://github.com/suyori-project/plugin-presence-discord/issues/3).

## Desktop setup

Use a [registered Discord application](https://discord.com/developers/applications) and a running desktop client on Linux or macOS. Enable sharing only with the account owner's consent. Discord documents [Rich Presence over desktop RPC](https://docs.discord.com/developers/discord-social-sdk/development-guides/setting-rich-presence#rich-presence-without-authentication). No Discord token is needed.

Configure the standalone binary with these settings.

| Setting | Value |
| --- | --- |
| `DISCORD_APPLICATION_ID` | Application ID as a decimal [Snowflake](https://docs.discord.com/developers/reference#snowflakes) |
| `DISCORD_USER_ID` | Expected Discord account ID as a decimal Snowflake |
| `DISCORD_PROFILE_ID` | One canonical lowercase Suyori profile UUID |
| `DISCORD_IPC_PATH` | Absolute path to the [desktop IPC socket](https://docs.discord.com/developers/topics/rpc#rpc-over-ipc), typically `$XDG_RUNTIME_DIR/discord-ipc-0` on Linux |
| `DISCORD_LARGE_IMAGE_KEY` | Optional application artwork key, default `suyori_logo`. The small icons use `playing` and `paused`. |
| `DISCORD_PRESENCE_TIMEOUT_MS` | Optional per-operation deadline from 1 to 30000 ms, default 3000 |
| `SUYORI_LISTEN_ADDR` | Internal ConnectRPC listener, default `127.0.0.1:8081` |

Run `cargo run --locked` as the desktop user. Give the plugin access only to the intended socket in a trusted directory. The plugin uses its own process ID, so use the same PID namespace as the desktop client. Keep the listener private to Core. The plugin relies on Core to authenticate the caller, verify profile ownership and enforce sharing preferences. Each endpoint independently rejects updates and clears for any other profile.

## Delivery and health

The [IPC handshake](https://docs.discord.com/developers/topics/rpc#handshake-payload) carries the application ID as `client_id`. The plugin checks the account in `READY` before sending a title. [SET_ACTIVITY](https://docs.discord.com/developers/topics/rpc#set_activity) uses `type: 3` for Watching. Pausing removes progress timestamps. Each command needs a matching acknowledgement. Progress heartbeats can reuse the acknowledged activity after a live socket check. After a disconnect, the next request starts a new handshake without replaying old activity.

Send `ClearPresence` on stop or revocation. It clears the process activity and closes the socket. Without a playback update for 120 seconds the plugin attempts the same cleanup automatically, with one retry for transient failures. Health checks do not renew activity.

The standalone process rejects missing or ambiguous configuration at startup. The embedded router reports invalid configuration as unhealthy. A missing socket, account mismatch or failed probe returns HTTP 503 from `/healthz`. A successful probe confirms desktop IPC reachability. Account privacy settings still determine visibility.

## Existing HTTP relay deployments

An operator-managed relay can use `DISCORD_PRESENCE_RELAY_URL` in place of the socket path and Discord user ID. The profile and application IDs remain required. Use HTTPS or loopback HTTP. An optional `DISCORD_PRESENCE_RELAY_TOKEN_FILE` must be an absolute `file://` URI. Redirects are disabled.

The relay must accept `HEAD`, `PUT` with a profile ID and activity, and `DELETE` with a `profile_id` query parameter. The activity now uses `type` and a decimal `application_id` string. The relay receives the profile ID as a routing key and must enforce its own account binding. Relay health is at most degraded because the plugin cannot verify the final Discord connection.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo-deny check
docker build -t localhost/suyori-presence-discord:conformance .
python3 tests/container.py
```

The Linux container check uses a temporary test socket and includes the two-minute expiry. For rootless Podman, build the same tag with `podman build` and run `python3 tests/container.py --engine podman`.
