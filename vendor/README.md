# Kept copies of foreign crates

The server is built with these two crates in versions that crates.io does not
have. They came from repositories other people own; a deleted or closed
repository would have stopped every build of ours, so a copy is kept here.
The source is unchanged but for one line in each `src/lib.rs` that keeps
their old compiler warnings from failing our build. Benchmarks, examples,
tests (those inside the source files too) and what only they need are left out.

| Folder | From | Commit | Licence |
|---|---|---|---|
| `redis` | github.com/revoltchat/redis-rs (a fork of redis-rs 0.23.3) | `523b2937367e17bd0073722bf6e23d06042cb4e4` | BSD-3-Clause |
| `rocket_cors` | github.com/lawliet89/rocket_cors | `072d90359b23e9b291df6b672c07c93de9c46011` | MIT or Apache-2.0 |
