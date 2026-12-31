# Zrzur 27 — release 27.1.0

This repository is one component of Zrzur. The shared product version is **27.1.0**, the official release for everyone, on **main** (tag `v27.1.0`). The previous official release is 27.0.2 (tag `v27.0.2`). Original dependency, SDK and protocol versions remain compatibility identifiers.

| Component | Source |
|---|---|
| Backend | https://github.com/zrzur/backend |
| Web | https://github.com/zrzur/web |
| Desktop | https://github.com/zrzur/native |
| Self-hosted | https://github.com/zrzur/self-hosted |
| JavaScript SDK | https://github.com/zrzur/sdk-js (npm `@zrzur/sdk`) |
| Website | https://github.com/zrzur/website |

Upstream licences, copyright notices and attribution are retained (see NOTICE). Git history was not carried over: this repository starts with a single initial commit.

## Known limits of 27.1.0

- The desktop app is now the native Zrzur app. The 26.x desktop app cannot update itself (it was built without an updater): inside it, the web app tells people about the new app and links to https://zrzur.com/download. The new installer replaces the old app and takes over its shortcuts, start with the system and `zrzur://` links; people sign in once more.
- The desktop installers are not code-signed yet. On Windows, SmartScreen shows "Windows protected your PC" before the first start: choose **More info**, then **Run anyway**. On macOS, the app comes from an "unidentified developer": open it the first time with Control-click (or right-click) › **Open**, or allow it in System Settings › Privacy & Security › **Open Anyway**. Each platform's `SHA256SUMS.txt` on the release page lets you check the download.
- The desktop app runs on Windows (64-bit), macOS (Apple silicon and Intel, from the same release) and Linux (x86_64: a `.deb` and a `.tar.gz`). Voice calls and screen sharing are built in on all three but were tested on Windows only; the camera, sharing the computer's sound, keys in games and the game overlay work on Windows only.
- End-to-end encryption covers direct messages, groups and their calls, not server channels. Encrypted calls were tested in Chrome only. The safety code that two people can compare is not shown yet. Files and stickers are not sent inside encrypted chats.
- Encrypted chats in the desktop app are new in 27.0.0. They are covered by automated tests; the full check with two accounts on two computers has not been run yet. The same chats can always be opened in the web app.
- The phone apps are not updated in 27.1.0: they stay on 26.4 without stickers, leagues, gift links, encrypted calls, forums or activities.
- The sensitive-media filter has no on-device classifier on zrzur.com yet: `client_model_url` is empty until the model is hosted, so nothing is blurred by it. Re-upload blocking of removed pictures works without it.
- Several features are switched on per server in `Revolt.toml` (all on at zrzur.com): end-to-end encryption, polls, forwarding, saved messages and reminders, events, webhooks, the sensitive-media filter and spam folders, and activity (needed by invites to play).
- Automatic backups and monitoring for the official server (proposal 0033) roll out separately; they are not part of this release.
- In the web app, tabs and split view are off until switched on in Settings › Advanced.
- Zrzur Plus, Wings, gift links and local prices are built, but the store is closed: nothing can be bought.
- Voice clips and recorded rooms are built but switched off on zrzur.com.
- Activities in voice rooms are off by default. The pages of bots' activities were tested on Windows on our own test stack, not yet behind a public domain, and not on macOS, Linux or phones.
- Some migrations of 27.1.0 change stored data (among them the unread state, which loses mentions of deleted messages). Back up the database before updating.
- Do not publish development configuration or reuse demo credentials in production.
