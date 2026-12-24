# AGENTS.md

## Rust Monorepo Instructions

This repository is a Rust workspace.

### Do NOT run `cargo` directly.

Always use the Makefile targets instead. Cargo may fail in agent environments.

### Checks After Changes

- After making changes, run `make verify` from the repository root.

### Toolchain

The Makefile ensures a stable toolchain is used.  
Do not manually specify `rustup` or override toolchains unless explicitly instructed.

### Working Directory

Always run commands from the repository root.

### Using the CLI

When running `rune`, set `RUNE_NON_INTERACTIVE=1` so missing input fails instead of waiting on a prompt, unless you are testing the interactive prompts. Also set `RUNE_JSON=1` by default to get parseable output.

### Resource naming

Servers, channels, text channels, and messages are identified by their owning host together with an ID that is only unique on that host. Name fields, variables, parameters, and protocol fields by what they hold:

- `server`: the resource itself, such as a `Server`.
- `server_id`: a bare `ServerId`. Use it only where the host is implied, such as in requests sent to the owning host, or for a resource on the same host as the resource that holds it (`ServerChannel::server_id`).
- `server_ref`: a `ServerRef` (`ResourceRef<ServerId>`), the host and ID that name a resource on any host. Use it wherever the host isn't implied.

The same applies to each kind of resource (`channel`, `text_channel`, `message`). Users have no bare ID, so a `UserRef` is named `user_ref`, or for its role, such as `author` or `creator`.

### Hosts

Hosts are `Host` values, which only parsing creates and which are always canonical: lowercase, without the default port (`DEFAULT_PORT`). Compare and store them as `Host`s, and never add or strip ports by hand. Use `Host::api_url`, `Host::client_ws_url`, or `Host::federation_ws_url` to connect to a host, and `Host::authority` only where the port must always be spelled out. Parse hosts that people enter with `runelink_client::validation::validate_host`.

Connect to peers only at addresses that `PeerPolicy` allows: with `AppState::http_client`, whose resolver checks host names, after checking literal IPs with `PeerPolicy::allows_literal` (as `AppState::fetch_json` does), or at addresses from `PeerPolicy::allowed_addrs`. Unless this host is itself private, it refuses loopback, private, and link-local addresses.

### Presence

Presence data (presence statuses and typing indicators) is ephemeral, best effort, and eventually correct, unlike stored data. One task per host handles it in memory (`runelink-server/src/presence/`), outside the actors that order changes to stored data, so don't move it into actors or give it their delivery guarantees. Keep it possible to merge queued changes and send only each user's latest presence data in batched updates.

### Tests

Add unit tests where code defines a contract, such as parsing and canonicalization, wire shapes, ownership and security rules, or a public guarantee. Don't add tests that only restate a simple rule or helper, mirror constants, or cover one-off migrations of stored data.

End-to-end tests (`runelink-server/tests/e2e/`) run real hosts on new databases and drive them with the client SDK. Add one only for behavior that needs whole hosts, such as federation, live updates, or recovery after a crash.
