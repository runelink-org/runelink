# RuneLink

RuneLink is an **experimental** federated messaging network with a Slack/Discord-style model: **servers** contain **channels**, and channels contain **messages**.

This repo contains:
- A Rust server implementation (`runelink-server`)
- A Rust CLI client (`runelink-cli`, binary name: `rune`)
- A Rust client library (`runelink-client`) and shared API types (`runelink-types`) for building additional clients

> Status: **WIP**. APIs and data model may change. Not security-audited.

Public instance and web client: [**runelink.chat**](https://runelink.chat).

## What is RuneLink?

- **Federated**: many independent hosts can interoperate.
- **Server structure**: like Discord/Slack; join servers, talk in channels.
- **Open client ecosystem**: today, we have a CLI and web client, but the intent is that the community can build their own clients against the HTTP/Websocket API or the various SDKs provided.

## Concepts

- **Host**: a RuneLink deployment reachable at a host (on port `7000` by default).
- **User**: an account on exactly one host (your **home host**).
- **Server**: a workspace/community that "lives on" some host.
- **Channel**: a room inside a server.
- **DM channel**: a one-to-one or group conversation outside of servers, which also lives on some host.

## Repository layout

This is a Rust workspace (see `Cargo.toml`) with these crates:

- `runelink-server`: Axum HTTP/Websocket server + Postgres persistence + federation management.
- `runelink-cli`: the `rune` CLI client (a TUI is planned, but not the primary interface yet).
- `runelink-client`: reusable Rust client library for talking to RuneLink hosts over HTTP and the client WebSocket (`runelink_client::ws`).
- `runelink-tools`: tools that let AI models act on RuneLink as a user, built on `runelink-client`. Hosts offer them over MCP.
- `runelink-types`: shared request/response and host types.

## Federation (high level)

RuneLink separates **user authentication** from **server-to-server federation**:

- **Clients authenticate only with their home host** (user sessions are local).
- When a home host needs to interact with a remote host, it uses **server-to-server requests** authenticated with **short-lived JWTs**.
- Remote hosts validate those JWTs by discovering public keys via **JWKS** published at `/.well-known/jwks.json`.
- A host refuses to connect to peers at loopback, private, or link-local addresses, unless its own `public_host` is itself one of those or resolves only to those, as in local development.
- Every server, channel, DM channel, and message is owned by one host, and is identified by that host together with an ID that is only unique on it. Resources and references to them include the host unless it's implied, such as in requests sent to the owning host itself, and hosts only accept updates and replies from a peer about that peer's own resources.
- Only the members of a DM channel can read its messages, not host admins. A one-to-one DM channel can only be owned by the home host of one of its two users.
- A name can be taken again once its account is deleted. Requests between hosts say when the account they act for was created, so a host that never heard of the deletion doesn't mistake the new account for the old one, and deletes what it held for the old one instead.
- Users join servers only through their own home host, which ignores a membership on another host that they didn't ask for. Anyone can join a public server, while a private one takes an invite from one of its admins. An invite for a specific user, who must already have an account, works without its code, but never for someone who takes their name later. Unused ones are revoked when they leave or are removed, and deleted along with their account.
- A user's presence status (online, do not disturb, or offline, which invisible users also appear as) is decided only by their home host, which sends it to the hosts of the servers and DM channels the user is in. Those hosts cache it in memory and send it on to the users who share one of their servers or DM channels, through those users' home hosts.
- Typing indicators take the same path, from a user's home host to the hosts of the channels they are typing in, which send them on to the members of their servers and DM channels.
- Read positions are kept by a user's home host and seen only by the user. In each text channel, a position is the latest message up to which the user has read every message, with marks for the messages after it that they read on their own. The hosts of text channels on other hosts are given them only to count unread messages there.

More detailed federation/authentication documentation is planned.

## API capabilities

RuneLink versions semantic operations independently. Capability versions use CalVer: `YYYY.MM.DD`, with an optional `.N` revision for additional versions on the same day (for example `2026.10.16.1`). Client and federation WebSockets begin with a `hello` envelope listing exact supported versions and receive a `welcome` envelope containing the highest common version for each capability. Operations and updates whose capabilities were not negotiated remain unavailable without disabling the rest of the connection.

HTTP capability support is advertised at `/.well-known/runelink`. Versioned HTTP requests send the selected operation and version in the `runelink-capability` header, for example `messages.read@2026.10.16`. OIDC discovery, JWKS, capability discovery, and `/ping` remain unversioned so clients can bootstrap a connection.

Capabilities describe protocol compatibility, not authorization. Permissions remain a separate many-to-many policy system: one permission may authorize several capabilities, and one capability may require different permissions depending on the actor and resource.

## Authentication (high level)

Authentication is local to your home host. The current server exposes OIDC-style discovery endpoints and a token endpoint supporting:

- `password` grant (username/password) to get an access token + refresh token
- `refresh_token` grant to mint a new access token + refresh token. The old refresh token keeps working for up to 2 minutes, for clients that refresh with it at the same time

This is intentionally *not* federated: your end-user credentials are never shared with remote hosts.

Apps can also log in as a user with OAuth 2.1 (authorization code with PKCE), after the user agrees on the host's login page. An app needs no registration, as its client ID is the URL of a [client ID metadata document](https://datatracker.ietf.org/doc/draft-ietf-oauth-client-id-metadata-document/). There are no scopes: apps and API tokens have full access to their account.

## Connecting AI apps (MCP)

Every host is an [MCP](https://modelcontextprotocol.io) server at `/mcp`, where AI apps such as Claude and ChatGPT can use Runelink as a user. Add the host's `public_url` followed by `/mcp`, such as `https://example.com/mcp` (see `public_url` below), to the app as a custom connector, and log in when it asks. Agents that can't log in can use an API token instead, as in `Authorization: Bearer rune_...`.

An app can do everything that its account can. To limit an agent, or to let others see which messages it wrote, connect it to an account of its own: create a linked account in the web client's account settings or with `rune account linked create`, and choose it on the login page.

## Getting started (local dev)

### Prerequisites

- Rust toolchain (this workspace uses **edition 2024**). If you don't have Rust installed yet, see [rustup](https://rustup.rs/).
- Postgres

### Build and use the CLI client (`rune`)

Install `rune` from source (recommended for now):

```bash
cargo install --path runelink-cli
```

Verify it's in your PATH:

```bash
rune --help
```

Typical flow:

```bash
# 1) Create an account on your home host and log in (signup policy may change)
rune account create

# 2) Create a server (workspace/community)
rune server create

# 3) Create a channel
rune channel create

# 4) Send a message
rune message send
```

To use an account you already have, run `rune login` instead of `rune account create`. `rune account status` shows the active account, and `rune account switch` changes it.

Most commands will prompt you for any missing values (host, IDs, message body, etc.) so you can get started quickly. For scripting, pass the values as `--...` flags (run `rune --help` and `rune <command> --help`) and use `rune --non-interactive` to fail instead of prompting when one is missing. `rune account create` and `rune login` take `--password-stdin`. Scripts and agents can also log in without a password: create an API token with `rune account token create`, and pass it to `rune login --account <NAME@HOST> --token-stdin`. A token gives full access to its account until it expires or is revoked. To give an agent its own account, create one with `rune account linked create`, which you can log in to from yours with `rune account linked login`. Add `--json` to print returned data as JSON on stdout; prompts and diagnostics go to stderr. `RUNE_NON_INTERACTIVE=1` and `RUNE_JSON=1` set these flags from the environment.

The CLI tries HTTPS first. If only HTTP is reachable, it asks before sending credentials and remembers your approval for that host and port in `config.json`. This includes local development hosts. Existing automatically saved HTTP preferences require confirmation once. Non-interactive commands fail until HTTP has been approved in a terminal or with `rune --dangerously-allow-http <HOST>`. Redirects cannot change the host, port, or protocol.

### Run the server

If you want to host your own RuneLink server, run `runelink-server` (Axum + Postgres).

`runelink-server` reads configuration from TOML.

Create your local config from the example:

```bash
cp runelink-server/config.example.toml runelink-server/config.toml
```

Single-host config syntax:

```toml
[[hosts]]
public_host = "localhost"
public_port = 7000
secure = false
database_url = "postgres://postgres:postgres@localhost/runelink"
key_dir = "/home/your-user/.local/share/runelink/keys/localhost/7000"
```

Optionally, `max_group_dm_members` (1024 by default) limits the members of group DM channels on the host. `max_message_page_limit` (100 by default) limits how many messages clients can fetch from a text channel at once.

Uploaded files are stored in `asset_dir`, which is `~/.local/share/runelink/assets/<public_port>` by default, so back it up along with the database. `max_asset_bytes` (100 MiB by default) limits the size of each file, and `max_daily_upload_bytes` (1 GiB by default) how much each user can upload per day, which starts at midnight UTC. Host admins can set other limits for a user with `rune user limits`, and limit how much the files of a channel can take up in total with `rune channel limits`. Uploads that would leave less than `min_free_disk_bytes` (2 GiB by default) free on the disk are refused.

To store files in a bucket of an S3-compatible service instead, such as Cloudflare R2, add it below the host's other settings:

```toml
[hosts.asset_storage]
type = "s3"
endpoint = "https://<account ID>.r2.cloudflarestorage.com"
bucket = "runelink"
region = "auto"
access_key_id = "..."
secret_access_key = "..."
```

Clients still upload files to the host, which removes their metadata and then stores them in the bucket. They download them from the bucket with signed URLs, so keep it private, and use an `endpoint` that clients can reach. The key needs to read, write, and delete objects, and on AWS also `s3:ListBucket`. If the bucket keeps old versions, deleted files stay in it. Most services refuse files over 5 GB. When the host starts, it first moves any files that are already in `asset_dir` to the bucket, and logs those that it couldn't move, which it tries again at the next start. It doesn't move them back, or to another bucket if you change this, so copy them yourself first.

To add another kind of storage, implement the `AssetStorage` trait, as [`asset_storage`](runelink-server/src/asset_storage/mod.rs) explains.

Anyone can sign up on a host, and users of any other host can use it. To limit it to some users, list them in `allowed_users`, such as `["alice@example.com"]`. Nobody else can sign up, log in, look up its users, or be added to its DM channels from another host, and it only connects to the home hosts of the listed users.

- The list has names rather than accounts. Whoever signs up with a listed name on the host first gets access, and so does whoever takes over a listed name on another host, so the listed users' home hosts are trusted.
- Anyone can still list the host's discoverable servers.
- Everyone on a listed user's home host can still look up the listed users, and add them to DM channels on their own host.
- Users of other hosts who already are in its servers and DM channels stay in them. They can't use them, but still receive messages and their attachments if a listed user has the same home host. Remove them from servers and groups first. One-to-one DM channels with them can't be ended, so don't write in those.
- Users of the host who aren't listed keep their accounts. They can't log in, and what they are still logged in with only tells them their own account. Listed users can still add them to DM channels, which they can't use.

Apps connect to the host at `public_url`, which defaults to its public host and port. Many apps only connect to the default HTTPS port, so set it to a URL such as `https://example.com` if the host is on another one, and have your reverse proxy send that to the host too (see [`deploy/Caddyfile.example`](deploy/Caddyfile.example)). `login_page` is the page of a web client where users log in to connect an app, by default the one at `app.runelink.chat`.

If you are running behind a TLS reverse proxy, keep the public host/port in
`public_host` + `public_port`, and bind the backend locally:

```toml
[[hosts]]
public_host = "example.com"
public_port = 7000
secure = true
bind_host = "127.0.0.1"
bind_port = 17000
database_url = "postgres://postgres:postgres@localhost/runelink"
key_dir = "/home/your-user/.local/share/runelink/keys/7000"
```

A sample Caddy config for this setup lives at `deploy/Caddyfile.example`.

Then update `database_url` and any other values for your environment, install `sqlx-cli`, and run migrations:

`runelink-server` runtime config comes from TOML, but `sqlx` tooling (CLI/query checking) reads `DATABASE_URL` from env/`.env`. Copy `runelink-server/.env.example` to `runelink-server/.env` for local tooling, or pass `--database-url` to `sqlx` commands.

If you edit SQL queries checked by `sqlx`, refresh the offline metadata afterward with `cargo sqlx prepare --workspace`.

```bash
cargo install sqlx-cli --no-default-features --features postgres,rustls
sqlx migrate run
```

Start the server:

```bash
cargo run
```

If your config contains multiple `[[hosts]]` entries, `runelink-server` will infer cluster mode and start multiple hosts in one process.

Only one `runelink-server` process may use a database at a time. When upgrading, stop the old process before starting the new one.

You can verify it's up with:

```bash
curl "http://localhost:7000/ping"
```

## Roadmap (high level)

- Message notifications.
- Calls: group audio + video calls with WebRTC.
- For more detailed and up-to-date plans, see the [project board](https://github.com/orgs/runelink-org/projects/1).

## Contributing

For useful workspace commands, refer to the [makefile](./Makefile).

## License

GPL-3.0. See [LICENSE](./LICENSE).
