<!-- zrzur-publication -->
<p align="center">
  <a href="https://zrzur.com"><img src="https://zrzur.com/brand/favicon.svg" alt="Zrzur" width="96"></a>
</p>

<h1 align="center">Zrzur Backend</h1>

<p align="center">The server behind Zrzur: REST API, real-time events, files and media services, written in Rust.</p>

<p align="center">
  <a href="https://github.com/zrzur/backend/releases/latest"><img src="https://img.shields.io/github/v/release/zrzur/backend?label=release" alt="Latest release"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/github/license/zrzur/backend" alt="License: AGPL-3.0"></a>
  <a href="https://github.com/zrzur/backend/actions/workflows/ci.yml"><img src="https://github.com/zrzur/backend/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI"></a>
  <a href="https://github.com/zrzur/backend/actions/workflows/source-check.yml"><img src="https://github.com/zrzur/backend/actions/workflows/source-check.yml/badge.svg?branch=main" alt="Source integrity"></a>
</p>

<p align="center">
  <a href="https://zrzur.com">Website</a> ·
  <a href="https://app.zrzur.com">Open the app</a> ·
  <a href="https://developers.zrzur.com">Developers</a> ·
  <a href="https://github.com/zrzur/backend/releases">Every release</a> ·
  <a href="https://zrzur.cc/zrzur">Official server</a> ·
  <a href="https://github.com/zrzur/zrzur">Zrzur on GitHub</a>
</p>

## What is this

This repository is the server side of [Zrzur](https://zrzur.com), an open-source chat platform for friends and communities. Every Zrzur app talks to it: [web](https://github.com/zrzur/web), [native](https://github.com/zrzur/native), [mobile](https://github.com/zrzur/mobile), and bots built with [sdk-js](https://github.com/zrzur/sdk-js). To run your own instance, use [self-hosted](https://github.com/zrzur/self-hosted), which starts the container images built from this repository.

Clients talk to **Delta** over HTTP and to **Bonfire** over WebSocket. **Autumn** serves files. MongoDB, Redis or Valkey, and RabbitMQ sit behind them.

## Features

- REST API for accounts, servers, channels, messages, roles and permissions
- Real-time events over WebSocket, with session resume
- Voice and video through LiveKit, with ringing calls in direct messages and groups
- File uploads, link previews, an image proxy and a GIF proxy
- Bots and apps: slash commands, buttons, forms and interactions over HTTP
- Discover, server insights, scheduled events, tickets and temporary voice rooms
- Safety tools: reports, AutoMod, privacy settings and age rules
- Push notifications and timed cleanup daemons

## What is where

| Folder or file | What it is |
| --- | --- |
| [`crates/`](./crates) | The server itself, in Rust; the table below lists its parts |
| [`vendor/`](./vendor) | Our own copies of two foreign crates the server is built with |
| [`docs/`](./docs) | The developer documentation site, and the documents about licences, changes and releases |
| [`scripts/`](./scripts) | Image builds, the version check, the check of published files, and a Nix shell |
| [`.github/`](./.github) | Checks that run on GitHub, how to contribute, and how to report a security problem |
| [`compose.yml`](./compose.yml) | Databases and other services for your own machine |
| [`livekit.example.yml`](./livekit.example.yml), [`Revolt.docker.toml.example`](./Revolt.docker.toml.example) | Example settings to copy |
| [`Dockerfile`](./Dockerfile) | Builds the container images |
| [`.mise/`](./.mise), [`.config/`](./.config) | Short commands for development, and the test runner's settings |
| [`Cargo.toml`](./Cargo.toml), [`Cargo.lock`](./Cargo.lock), [`rust-toolchain.toml`](./rust-toolchain.toml), [`clippy.toml`](./clippy.toml), [`deny.toml`](./deny.toml) | Settings of the Rust tools |
| [`ZRZUR_VERSION`](./ZRZUR_VERSION), [`RELEASE.json`](./RELEASE.json) | The version of this source |
| [`PUBLIC_SOURCE_MANIFEST.json`](./PUBLIC_SOURCE_MANIFEST.json) | The list of reviewed files; `scripts/publication_guard.py` checks it |
| [`CHANGELOG.md`](./CHANGELOG.md) | What changed in every version |
| [`LICENSE`](./LICENSE), [`NOTICE`](./NOTICE) | The licence, and where the code comes from |

### The parts of the server

| Crate | Role | Local port |
| --- | --- | :---: |
| [`delta`](crates/delta) | REST API | 14702 |
| [`bonfire`](crates/bonfire) | WebSocket events | 14703 |
| [`services/autumn`](crates/services/autumn) | File server | 14704 |
| [`services/january`](crates/services/january) | Link metadata and image proxy | 14705 |
| [`services/gifbox`](crates/services/gifbox) | Tenor proxy | 14706 |
| [`daemons/crond`](crates/daemons/crond) | Timed cleanup | |
| [`daemons/pushd`](crates/daemons/pushd) | Push notifications | |
| [`daemons/voice-ingress`](crates/daemons/voice-ingress) | LiveKit events and voice state | |
| [`core/config`](crates/core/config) | Configuration (`Revolt.toml`) | |
| [`core/database`](crates/core/database) | Database | |
| [`core/models`](crates/core/models) | API models | |
| [`core/permissions`](crates/core/permissions) | Permissions | |
| [`core/presence`](crates/core/presence) | Presence | |
| [`core/files`](crates/core/files) | S3 and encryption helpers | |
| [`core/parser`](crates/core/parser) | Message parser | |
| [`core/ratelimits`](crates/core/ratelimits) | Rate limits | |
| [`core/result`](crates/core/result) | Errors | |
| [`core/coalesced`](crates/core/coalesced) | Request coalescing | |
| [`common/otel`](crates/common/otel) | OpenTelemetry setup | |

The file name `Revolt.toml` and crate names such as `revolt-*` are kept so the existing protocol and tools keep working.

## Getting started

Needs Git, Docker, Rust 1.92 (`rust-toolchain.toml` selects it) and `cargo-nextest`, on Linux or WSL 2.

```bash
git clone https://github.com/zrzur/backend.git
cd backend
docker compose up -d                              # Redis, RabbitMQ, MinIO, MongoDB, maildev, LiveKit on 127.0.0.1
cargo check --workspace --tests
TEST_DB=REFERENCE cargo nextest run --workspace   # in-memory database
```

### Run the services

The repository's tasks run with [mise](https://mise.jdx.dev/), which also installs the pinned tools.

```bash
mise install
mise build
cp livekit.example.yml livekit.yml
mise start
```

Stop with Ctrl+C, then `mise docker:stop`.

- Sign-up emails of the local stack: http://localhost:14080
- A client to talk to it: [Zrzur Web](https://github.com/zrzur/web)
- Nix users: `nix develop ./scripts/nix`
- Faster linking with [mold](https://github.com/rui314/mold) (optional), in `.env`: `BUILDER = "mold --run cargo"`

Ports of the data services from `compose.yml`:

| Service | Port |
| --- | :---: |
| MongoDB | 27017 |
| Redis | 6379 |
| RabbitMQ | 5672 / 15672 |
| MinIO | 14009 |
| Maildev | 14025 / 14080 |
| Grafana LGTM (OTLP) | 13000 / 4318 |
| Web client (usual) | 14701 |

### Testing

```bash
docker compose up -d
TEST_DB=REFERENCE cargo nextest run   # in-memory database
TEST_DB=MONGODB cargo nextest run     # database-test from compose.yml (in memory, port 27018)
```

## Configuration

Defaults are in [`crates/core/config/Revolt.toml`](crates/core/config/Revolt.toml). Your own values go in `Revolt.overrides.toml`, which Git ignores. For Docker, start from [`Revolt.docker.toml.example`](Revolt.docker.toml.example).

### The default values are examples

`crates/core/config/Revolt.toml`, `Revolt.docker.toml.example`, `livekit.example.yml` and `compose.yml` hold public example values so a local stack starts with no setup. None of them belongs to a real server; the keys are published with the upstream project: **never use them outside your own machine.**

| Setting | Generate with |
| --- | --- |
| `files.encryption_key` | `openssl rand -base64 32` |
| `pushd.vapid.private_key`, `public_key` | `openssl ecparam -name prime256v1 -genkey -noout -out vapid_private.pem`, then base64 the key pair (see `generate_config.sh` in [zrzur/self-hosted](https://github.com/zrzur/self-hosted)) |
| LiveKit `secret`, `key` | `openssl rand -hex 24`, `openssl rand -hex 6` |
| RabbitMQ, MinIO/S3 and SMTP passwords | `openssl rand -base64 32` |

The default MongoDB and Redis addresses have no password and listen on 127.0.0.1 only. Set a password if they are reachable from anywhere else. There is no JWT or session secret to set: session tokens are random and stored per session.

### Environment

| Variable | Default | Purpose |
| --- | --- | --- |
| `RUST_LOG` | `info` | Log filter |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | `http://localhost:4318` | Collector base URL |
| `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` | | OTLP logs |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | | OTLP traces |
| `OTEL_EXPORTER_OTLP_METRICS_ENDPOINT` | | OTLP metrics |
| `OTEL_RESOURCE_ATTRIBUTES` | | Extra resource attributes |
| `OTEL_TRACES_SAMPLER` | `parentbased_always_on` | Trace sampler |
| `OTEL_TRACES_SAMPLER_ARG` | `1.0` | Sampling ratio |

Sentry is optional: `[sentry]` in `Revolt.overrides.toml`.

### When a port is taken

Move the data services to other ports in three files:

```yaml
# compose.override.yml
services:
  redis:
    ports: !override
      - "14079:6379"
  database:
    ports: !override
      - "14017:27017"
  rabbit:
    ports: !override
      - "14072:5672"
      - "14672:15672"
  otel-lgtm:
    ports: !override
      - "13000:3000"
      - "14318:4318"
```

```toml
# Revolt.overrides.toml
[database]
mongodb = "mongodb://127.0.0.1:14017/?directConnection=true"
redis = "redis://127.0.0.1:14079/"

[rabbit]
port = 14072
```

```bash
# .env
OTEL_EXPORTER_OTLP_ENDPOINT = "http://localhost:14318"
```

## Releases and changelog

- What changed: [CHANGELOG.md](./CHANGELOG.md). Downloads and release notes: [GitHub Releases](https://github.com/zrzur/backend/releases).
- Zrzur products share one version in the form **YY.M.N**: the year (`26` is 2026), the release line within that year, and the release in that line. For example `26.4.0`. Pre-releases add `-beta.N`. Tags are `v` plus the version, such as `v26.4.0`.
- The current version is in [`ZRZUR_VERSION`](./ZRZUR_VERSION) and [`RELEASE.json`](./RELEASE.json). [ZRZUR_RELEASE.md](./docs/ZRZUR_RELEASE.md) lists the components of the release and its known limits.
- `main` is the released version; `beta` is what comes next. Container images are published to `ghcr.io/zrzur` from `main`.

## Contributing

Read [CONTRIBUTING.md](./.github/CONTRIBUTING.md) first. Open pull requests into `beta`, keep changes focused and keep the attribution. This project follows the [Code of Conduct](https://github.com/zrzur/.github/blob/main/CODE_OF_CONDUCT.md).

## Security

Do not open a public issue for a security problem. Follow [SECURITY.md](./.github/SECURITY.md).

## License

Zrzur is an independent chat platform based on the open-source Stoat software (formerly Revolt), licensed under AGPL-3.0 or later. Zrzur is not affiliated with Stoat, stoat.chat or Revolt Platforms Ltd. Please do not report Zrzur issues to the Stoat team.

- Licence: AGPL-3.0-or-later, see [LICENSE](./LICENSE). Individual crates may supply their own licences.
- Upstream: [stoatchat/stoatchat](https://github.com/stoatchat/stoatchat), basis tag `v0.16.2`.
- Notices and changes: [NOTICE](./NOTICE), [MODIFICATIONS.md](./docs/MODIFICATIONS.md), [THIRD-PARTY-LICENSES.md](./docs/THIRD-PARTY-LICENSES.md).

## Links

- Website: https://zrzur.com
- Web app: https://app.zrzur.com
- Developers: https://developers.zrzur.com
- Official server: https://zrzur.cc/zrzur
- Other repositories: [web](https://github.com/zrzur/web) · [native](https://github.com/zrzur/native) · [mobile](https://github.com/zrzur/mobile) · [voice](https://github.com/zrzur/voice) · [sdk-js](https://github.com/zrzur/sdk-js) · [self-hosted](https://github.com/zrzur/self-hosted) · [website](https://github.com/zrzur/website)
