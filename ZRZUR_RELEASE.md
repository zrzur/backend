# Zrzur 26 — release 26.4.1

This repository is one component of Zrzur. The shared product version is **26.4.1**, the official release for everyone, on **main** (tag `v26.4.1`). The previous official release is 26.4.0 (tag `v26.4.0`). Original dependency, SDK and protocol versions remain compatibility identifiers.

| Component | Source |
|---|---|
| Backend | https://github.com/zrzur/backend |
| Web | https://github.com/zrzur/web |
| Desktop | https://github.com/zrzur/desktop |
| Self-hosted | https://github.com/zrzur/self-hosted |
| JavaScript SDK | https://github.com/zrzur/sdk-js (npm `@zrzur/sdk`) |
| Website | https://github.com/zrzur/website |

Upstream licences, copyright notices and attribution are retained (see NOTICE). Git history was not carried over: this repository starts with a single initial commit.

## Known limits of 26.4.1

- The first start runs database migrations 108 to 113 (Create polls, teams, server applications, tournaments, tournament lists, admin panel indexes). Deploy the backend before the web app, or Create poll is missing on existing servers.
- Teams, server applications and tournaments are new and can be switched off for the whole instance in the root config (`[features.teams]`, `features.applications`, `[features.tournaments]`); each server switches applications and tournaments on in its own settings.
- Desktop apps are not code-signed yet: Windows SmartScreen and macOS Gatekeeper ask before the first start. Downloads and checksums are on zrzur.com/download and GitHub Releases.
- Voice clips and recorded rooms are built but switched off on zrzur.com. Team applications and volunteer care run only where the server settings switch them on (`[features.team_applications]`, `[features.team_applications.volunteers]`).
- The Linux app needs the system NSS libraries (`libnss3`).
- Do not publish development configuration or reuse demo credentials in production.
