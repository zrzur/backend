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
- 2026-12-11: Trust & Safety console: marking a case as a duplicate closes it and tells its reporter in one step; an appeal that overturns a message removal says the message stays removed and may be posted again.

Individual files generally carry no upstream header, so this file is the record of changes.
Git history was not carried over; this repository starts with a single initial commit.
- 2026-12-10: account security (proposal 0026): "Keep my account" at sign-in cancels the account's own scheduled deletion (`keep_account`; never for a deletion staff asked for or a closed account), and "This wasn't me" lets the old address undo an e-mail change for 48 hours (`POST /auth/account/revert_email/<id>/<token>`: old address back, every session ended, MFA off, password reset sent).
- 2026-12-10: sensitive media (proposal 0026, off unless `[features.media_safety]` is enabled): files of a message Trust & Safety removed are blocked from being uploaded again, by exact hash and a perceptual fingerprint, until the action is reversed; per-person and per-server choices for pictures a person's own device flags.
- 2026-12-10: DM spam (proposal 0026, off unless `[features.dm_spam]` is enabled): message and friend requests from likely mass senders go to a Spam folder without a push; past a soft limit a captcha is asked, past the hard daily limit new requests pause for 24 hours as an automatic, appealable Trust & Safety action (`LimitContact`) with a statement of reasons.
- 2026-12-11: passkeys (proposal 0026): WebAuthn ES256 passkeys (`/auth/passkey`: challenge, register, list, rename, remove; adding or removing needs an MFA ticket and sends a security e-mail) and passkey sign-in (`DataLogin::Passkey`); single-use challenges in Redis that reveal nothing about which accounts exist; an e-mail undo also removes the passkeys.
