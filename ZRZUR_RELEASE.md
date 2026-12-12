# Zrzur 26 — release 26.5.0

This repository is one component of Zrzur. The shared product version is **26.5.0**, the official release for everyone, on **main** (tag `v26.5.0`). The previous official release is 26.4.1 (tag `v26.4.1`). Original dependency, SDK and protocol versions remain compatibility identifiers.

| Component | Source |
|---|---|
| Backend | https://github.com/zrzur/backend |
| Web | https://github.com/zrzur/web |
| Desktop | https://github.com/zrzur/desktop |
| Self-hosted | https://github.com/zrzur/self-hosted |
| JavaScript SDK | https://github.com/zrzur/sdk-js (npm `@zrzur/sdk`) |
| Website | https://github.com/zrzur/website |

Upstream licences, copyright notices and attribution are retained (see NOTICE). Git history was not carried over: this repository starts with a single initial commit.

## Known limits of 26.5.0

- End-to-end encryption covers direct messages and groups, not server channels. Encrypted calls were tested in Chrome only. The safety code that two people can compare is computed but not shown yet. Files and stickers are not sent inside encrypted chats.
- Several 26.5 features are switched on per server in `Revolt.toml`: end-to-end encryption, polls, forwarding, saved messages and reminders, events, webhooks, the sensitive-media filter and spam folders, and activity (needed by invites to play). zrzur.com switches them on with this release.
- Desktop apps are not code-signed yet: Windows SmartScreen and macOS Gatekeeper ask before the first start. The game overlay runs on Windows only. The Linux app has no voice or video; use the browser there.
- In-app tabs and split view are off until switched on in Settings › Advanced.
- Zrzur Plus, Wings, gift links and local prices are built, but the store is closed: nothing can be bought.
- Voice clips and recorded rooms are built but switched off on zrzur.com.
- Do not publish development configuration or reuse demo credentials in production.
