# Third-party notices

`suyori-project/plugin-presence-discord` is licensed under `AGPL-3.0-or-later`.

Direct dependencies audited by `cargo-deny` include the following.

- `suyori-contracts`, `suyori-plugin-sdk` (MIT OR Apache-2.0) provide the generated Suyori v1 contracts and ConnectRPC runtime.
- `reqwest`, `url`, `httpdate` (MIT OR Apache-2.0) support the optional HTTP relay and its retry hints.
- `tokio`, `tracing-subscriber` (MIT) provide asynchronous sockets, timers and logging.
- `serde`, `serde_json`, `time`, `thiserror`, `uuid` (MIT OR Apache-2.0) handle serialization, timestamps, errors and profile identifiers.
- The tests use `axum` (MIT) and `tempfile` (MIT OR Apache-2.0) for loopback HTTP and isolated temporary files.

The plugin implements [Discord's documented RPC protocol](https://docs.discord.com/developers/topics/rpc) directly.
