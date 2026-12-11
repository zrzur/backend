# Modifications

This file records the changes Zrzur made to the upstream software, as required by
section 5(a) of the GNU Affero General Public License. Upstream: stoatchat/stoatchat at
`483c1779ee1cf6079b9ff294a8607fae4af633e8` (2026-10-19). Latest summary: 2026-11-07.

Size of the change against that commit, before publication cleaning: 671 files changed, 123114 insertions(+), 6080 deletions(-).

- Product identity changed to Zrzur; internal names (delta, bonfire, autumn, january, `revolt-*` crates, `Revolt.toml`) kept for compatibility.
- New: GIF service changes, Discover, Designs, paid features (Feather, Wings), trust and safety reports and retention, interactions and bot platform, OAuth, account data export, privacy settings, age rules, session limits, staff API routes.
- New: tournaments (`/servers/{id}/tournaments`, crond lifecycle, Discover, profiles) and feature limits by Wings level (`[features.billing.free]`, `GET /servers/{id}/perks`), 2026-12-07; review hardening the same day (result corrections, entry revisions, paged crond pass, crond indexes); game catalogue (`/games`, IGDB or Steam store, server-side, proxied pictures).
- Security: webhook and proxy request hardening, fail-closed configuration, no default upstream hosts.
- 2026-12-07: Teams of players (proposal 0008): teams, memberships and requests, team chat on group channels, `shown_team` on users, Discover, staff actions and team reports.
- 2026-12-07: server applications (forms, reviews, votes and notes, roles on accept) with their own collections, routes, gateway events and audit log entries; ticket form checks shared with them.
- 2026-12-07: Tournaments take Zrzur teams: team registration with a roster, `team` on entries, team records and trophies on finish.
- 2026-12-08: Tournament notices that push: check-in open and its reminder, a missed check-in, a place won or lost on the waitlist, a new time, a tournament called off, a report or a dispute, a match call in the announcement channel when there is no room (`called_at`: the no-show wait counts from the call), and a push to a person invited to a tournament team.
- 2026-12-07: Team Wings and tags (proposal 0008): supercharges can be placed on a team (`team_id`), team levels and limits by level (`[[features.teams.levels]]`), the tag badge and the `team_tag` pill on users.
- 2026-12-08: server applications hardened: their own rate-limit buckets apply, a daily cap on applying, closed forms told to reviewers only, answer files served to the applicant and reviewers only and deleted with the form, atomic votes, notes and pending limit.
- 2026-12-08: Team home server and crest (proposal 0008): `server`/`home` and `crest` on teams, `GET /servers/<id>/teams`.
- 2026-12-08: paid features review: Discover places re-check the listing at delivery and in line (refund in full when it left Discover), places of unlisted listings end (unused share refunded unless the owner withdrew their own) and stop counting, sandbox and live share the places, new orders never skip the line; live Wings keep counting while the store is closed; a member leaving moves their Wings with compare-and-swap.
- 2026-12-09: usernames are Latin letters, digits, `_` and `.` only (no two dots in a row); other scripts and look-alike letters are refused, not converted. Display names keep any script.
- 2026-12-10: Teams cost 2 Wings in total: one team level with every team feature (was 2 / 7 / 14). Only a server's owner creates a team, for a server they own, one per server; a team never moves. Deleting the server disbands its team; transferring it makes the new owner the captain. Joining a team closes the person's other open requests to it, and an accept that cannot join is not left accepted.
- 2026-12-10: end-to-end encryption for direct messages and groups (proposal 0023), off by default: encrypted messages (`e2ee` ciphertext, no content), the `/e2ee` delivery service (locked bundle, device state, KeyPackages, one MLS commit per epoch, Welcomes); signing out removes the session's device; account deletion sends a group leave for every group. The history archive (each person's read messages, locked for their own sessions), the GroupInfo each commit carries so a new session joins by itself, Welcomes kept until acknowledged, `E2eeRequired` once a chat is encrypted, and a rate-limit bucket of its own.
- 2026-12-10: encryption at rest, level 1 (proposal 0024): a `[crypto]` section; account e-mail addresses and TOTP secrets stored sealed (AES-256-GCM-SIV, bound to their place) with a keyed `email_index` for lookups; passwords peppered before Argon2id (older hashes replaced at sign-in); MFA tickets keep a keyed digest of the issued code; migration `seal_accounts`.
- 2026-12-11: end-to-end encrypted calls (proposal 0029), off by default (`features.e2ee.calls`): the join answer says `e2ee` for a DM or group with an MLS group, and the root features say `e2ee_calls`.

Individual files generally carry no upstream header, so this file is the record of changes.
Git history was not carried over; this repository starts with a single initial commit.
