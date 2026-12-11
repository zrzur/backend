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
- 2026-12-10: Server tags (proposal 0025): a server turns on a tag of up to 4 characters with a badge and a colour, bought with Wings as a perk apart from its level (`server_tag`, badge packs; `features.billing.perks`), and its members wear it beside their names (`server_tag` on users). New routes `PUT`/`DELETE /servers/{id}/perks/{perk}`, `PUT /servers/{id}/perks`, `GET /servers/{id}/profile`, `GET /users/@me/server_tags`; joining by server id also for servers with an active tag. Teams no longer put a tag beside names (`shown_team` and `team_tag` removed from users by migration).
- 2026-12-11: copying a server setup from a Discord server template is on in the shipped configuration (`[features.server_import]`); Discord's events, soundboard and poll permissions map to Zrzur's.
- 2026-12-10: Scheduled messages: stored per author, sent by a worker inside delta through the normal send path, so permissions, slowmode and limits are checked again at send time; a message that cannot be sent stays as Failed with the reason. Limits: 20 waiting, 30 days ahead, 100 a day. The `pins` synced setting is validated (at most 20 distinct ids).
- 2026-12-11: server stickers (proposal 0030, P7-07): `/servers/<id>/stickers` routes, Manage Stickers permission (bit 5), `sticker` on messages, Autumn `stickers` tag (PNG/APNG/GIF/WebP, 512 KB, 320 px, 10 s / 240 frames, flash check, no re-encode). Slots per Wings level 5/15/30/60 are placeholders.
- 2026-12-11: Leagues (proposal 0030): seasons of one game in one region; Zrzur teams earn ranking points from their places in finished public tournaments (best results count, a per-server cap, half points for small tournaments). League table, season close with a frozen table, placeholder prize lines (nothing is paid), team league badges, staff routes to open, change, close and delete seasons (`platform.operations.manage`, audited). Migration 114 adds the league indexes.

Individual files generally carry no upstream header, so this file is the record of changes.
Git history was not carried over; this repository starts with a single initial commit.
- 2026-12-11: Discover listings carry `public_page` (off by default, owner-only, servers only): it lets the public page of a listed server be indexed by search engines (proposal 0032).
