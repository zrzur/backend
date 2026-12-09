use bson::{Bson, Document};
use futures::StreamExt;
use iso8601_timestamp::Timestamp;
use mongodb::options::FindOptions;
use revolt_models::v0::{
    Tournament, TournamentLogEntry, TournamentMatch, TournamentMatchStatus, TournamentParticipant,
    TournamentParticipantStatus, TournamentStatus,
};
use revolt_result::Result;
use serde::de::DeserializeOwned;

use crate::{sort_matches, MongoDb};

use super::{AbstractTournaments, PublicTournamentQuery};

static TOURNAMENTS: &str = "tournaments";
static PARTICIPANTS: &str = "tournament_participants";
static MATCHES: &str = "tournament_matches";
static LOG: &str = "tournament_log";
static VOTES: &str = "tournament_votes";
static AIR_TIME: &str = "tournament_air_time";

/// A value as the driver stores it in a document. The driver writes
/// documents with a serializer that is not human-readable, so a Timestamp is
/// stored as a BSON date (whole milliseconds); `to_bson` is human-readable
/// and would give an ISO string that never equals it. Filters are built the
/// same way, and a time compared for equality (`updated_at` of the
/// optimistic writes) must be in whole milliseconds (see `next_stamp`).
#[allow(deprecated)]
fn bson_of<T: serde::Serialize>(value: &T, collection: &'static str) -> Result<Bson> {
    bson::to_bson_with_options(
        value,
        bson::SerializerOptions::builder()
            .human_readable(false)
            .build(),
    )
    .map_err(|_| create_database_error!("to_bson", collection))
}

fn list_of<T: serde::Serialize>(values: &[T], collection: &'static str) -> Result<Vec<Bson>> {
    values.iter().map(|v| bson_of(v, collection)).collect()
}

/// A duplicate key: the person already has an entry in this tournament
fn is_duplicate(error: &mongodb::error::Error) -> bool {
    match &*error.kind {
        mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(e)) => {
            e.code == 11000
        }
        _ => error.to_string().contains("E11000"),
    }
}

fn already_registered() -> revolt_result::Error {
    create_error!(TournamentConflict {
        reason: "already_registered".to_string()
    })
}

impl MongoDb {
    async fn find_tournament_docs<T: DeserializeOwned + Send + Sync + Unpin>(
        &self,
        collection: &'static str,
        filter: Document,
        sort: Option<Document>,
        limit: Option<i64>,
    ) -> Result<Vec<T>> {
        let options = FindOptions::builder().sort(sort).limit(limit).build();
        let mut cursor = self
            .col::<T>(collection)
            .find(filter)
            .with_options(options)
            .await
            .map_err(|_| create_database_error!("find", collection))?;
        let mut found = vec![];
        while let Some(item) = cursor.next().await {
            found.push(item.map_err(|_| create_database_error!("find", collection))?);
        }
        Ok(found)
    }
}

#[async_trait]
impl AbstractTournaments for MongoDb {
    async fn insert_tournament(&self, tournament: &Tournament) -> Result<()> {
        self.col::<Tournament>(TOURNAMENTS)
            .insert_one(tournament)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_one", TOURNAMENTS))
    }

    async fn fetch_tournament(&self, id: &str) -> Result<Tournament> {
        self.col::<Tournament>(TOURNAMENTS)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", TOURNAMENTS))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn update_tournament(
        &self,
        tournament: &Tournament,
        previous: Timestamp,
    ) -> Result<bool> {
        let result = self
            .col::<Tournament>(TOURNAMENTS)
            .replace_one(
                doc! { "_id": &tournament.id, "updated_at": bson_of(&previous, TOURNAMENTS)? },
                tournament,
            )
            .await
            .map_err(|_| create_database_error!("replace_one", TOURNAMENTS))?;
        Ok(result.matched_count > 0)
    }

    async fn fetch_tournaments_of_server(
        &self,
        server: &str,
        status: Option<TournamentStatus>,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Tournament>> {
        let mut filter = doc! { "server": server };
        if let Some(status) = status {
            filter.insert("status", bson_of(&status, TOURNAMENTS)?);
        }
        if let Some(before) = before {
            filter.insert("_id", doc! { "$lt": before });
        }
        self.find_tournament_docs(
            TOURNAMENTS,
            filter,
            Some(doc! { "_id": -1_i32 }),
            Some(limit),
        )
        .await
    }

    async fn count_open_tournaments(&self, server: &str) -> Result<usize> {
        let open = list_of(
            &[
                TournamentStatus::Draft,
                TournamentStatus::Registration,
                TournamentStatus::CheckIn,
                TournamentStatus::Running,
            ],
            TOURNAMENTS,
        )?;
        self.col::<Tournament>(TOURNAMENTS)
            .count_documents(doc! { "server": server, "status": { "$in": open } })
            .await
            .map(|n| n as usize)
            .map_err(|_| create_database_error!("count_documents", TOURNAMENTS))
    }

    async fn fetch_tournaments_in(
        &self,
        statuses: &[TournamentStatus],
        until: Timestamp,
    ) -> Result<Vec<Tournament>> {
        self.find_tournament_docs(
            TOURNAMENTS,
            doc! {
                "status": { "$in": list_of(statuses, TOURNAMENTS)? },
                "starts_at": { "$lte": bson_of(&until, TOURNAMENTS)? },
            },
            Some(doc! { "starts_at": 1_i32, "_id": 1_i32 }),
            None,
        )
        .await
    }

    async fn fetch_tournaments_with_commentary_over(
        &self,
        before: Timestamp,
    ) -> Result<Vec<Tournament>> {
        self.find_tournament_docs(
            TOURNAMENTS,
            doc! {
                "status": { "$in": ["Finished", "Cancelled"] },
                "commentary_channel": { "$exists": true },
                "ended_at": { "$lte": bson_of(&before, TOURNAMENTS)? },
            },
            None,
            Some(200),
        )
        .await
    }

    async fn fetch_tournaments_to_repeat(
        &self,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Tournament>> {
        let mut filter = doc! {
            "status": "Finished",
            "repeat_weekly": true,
            "next_edition": { "$exists": false },
        };
        if let Some(after) = after {
            filter.insert("_id", doc! { "$gt": after });
        }
        self.find_tournament_docs(TOURNAMENTS, filter, Some(doc! { "_id": 1_i32 }), Some(limit))
            .await
    }

    async fn fetch_tournaments_on_air(&self) -> Result<Vec<Tournament>> {
        self.find_tournament_docs(
            TOURNAMENTS,
            doc! { "commentary.on_air_since": { "$exists": true } },
            Some(doc! { "_id": 1_i32 }),
            Some(1000),
        )
        .await
    }

    async fn fetch_tournaments_to_archive(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Tournament>> {
        let mut filter = doc! {
            "status": { "$in": ["Finished", "Cancelled"] },
            "archived": { "$ne": true },
            "ended_at": { "$lte": bson_of(&before, TOURNAMENTS)? },
        };
        if let Some(after) = after {
            filter.insert("_id", doc! { "$gt": after });
        }
        self.find_tournament_docs(TOURNAMENTS, filter, Some(doc! { "_id": 1_i32 }), Some(limit))
            .await
    }

    async fn add_commentary_seconds(&self, server: &str, day: &str, seconds: u64) -> Result<()> {
        self.col::<Document>(AIR_TIME)
            .update_one(
                doc! { "_id": format!("{server}:{day}") },
                doc! {
                    "$inc": { "seconds": seconds as i64 },
                    "$setOnInsert": { "server": server, "day": day },
                },
            )
            .upsert(true)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", AIR_TIME))
    }

    async fn fetch_commentary_seconds(&self, server: &str, day: &str) -> Result<u64> {
        let found = self
            .col::<Document>(AIR_TIME)
            .find_one(doc! { "_id": format!("{server}:{day}") })
            .await
            .map_err(|_| create_database_error!("find_one", AIR_TIME))?;
        Ok(found
            .and_then(|doc| match doc.get("seconds") {
                Some(Bson::Int64(n)) => Some(*n),
                Some(Bson::Int32(n)) => Some(*n as i64),
                _ => None,
            })
            .unwrap_or(0)
            .max(0) as u64)
    }

    async fn delete_tournament_history(&self, id: &str) -> Result<()> {
        for collection in [MATCHES, LOG, VOTES] {
            self.col::<Document>(collection)
                .delete_many(doc! { "tournament": id })
                .await
                .map_err(|_| create_database_error!("delete_many", collection))?;
        }
        Ok(())
    }

    async fn fetch_tournament_by_commentary_channel(
        &self,
        channel: &str,
    ) -> Result<Option<Tournament>> {
        self.col::<Tournament>(TOURNAMENTS)
            .find_one(doc! { "commentary_channel": channel })
            .await
            .map_err(|_| create_database_error!("find_one", TOURNAMENTS))
    }

    async fn fetch_drafts_to_open(&self, now: Timestamp) -> Result<Vec<Tournament>> {
        self.find_tournament_docs(
            TOURNAMENTS,
            doc! {
                "status": "Draft",
                "registration_opens_at": { "$lte": bson_of(&now, TOURNAMENTS)? },
            },
            Some(doc! { "_id": 1_i32 }),
            None,
        )
        .await
    }

    async fn fetch_public_tournaments(
        &self,
        query: &PublicTournamentQuery,
    ) -> Result<Vec<Tournament>> {
        let mut filter = doc! {
            "public": true,
            "status": { "$in": list_of(&query.statuses, TOURNAMENTS)? },
        };
        if let Some(region) = &query.region {
            filter.insert(
                "region",
                doc! { "$in": list_of(region.covers(), TOURNAMENTS)? },
            );
        }
        if let Some(game) = &query.game {
            filter.insert(
                "game.name",
                doc! { "$regex": format!("^{}$", regex::escape(game)), "$options": "i" },
            );
        }
        if let Some((at, id)) = &query.after {
            let at = bson_of(at, TOURNAMENTS)?;
            filter.insert(
                "$or",
                vec![
                    doc! { "starts_at": { "$gt": at.clone() } },
                    doc! { "starts_at": at, "_id": { "$gt": id } },
                ],
            );
        }
        self.find_tournament_docs(
            TOURNAMENTS,
            filter,
            Some(doc! { "starts_at": 1_i32, "_id": 1_i32 }),
            Some(query.limit),
        )
        .await
    }

    async fn count_public_tournaments(
        &self,
        statuses: &[TournamentStatus],
        between: Option<(Timestamp, Timestamp)>,
    ) -> Result<usize> {
        let mut filter = doc! {
            "public": true,
            "status": { "$in": list_of(statuses, TOURNAMENTS)? },
        };
        if let Some((from, to)) = between {
            filter.insert(
                "starts_at",
                doc! { "$gte": bson_of(&from, TOURNAMENTS)?, "$lt": bson_of(&to, TOURNAMENTS)? },
            );
        }
        self.col::<Tournament>(TOURNAMENTS)
            .count_documents(filter)
            .await
            .map(|n| n as usize)
            .map_err(|_| create_database_error!("count_documents", TOURNAMENTS))
    }

    async fn fetch_tournament_ids_in_play(&self) -> Result<Vec<String>> {
        Ok(self
            .col::<Document>(MATCHES)
            .distinct(
                "tournament",
                doc! { "status": bson_of(&TournamentMatchStatus::Running, MATCHES)? },
            )
            .await
            .map_err(|_| create_database_error!("distinct", MATCHES))?
            .into_iter()
            .filter_map(|value| value.as_str().map(ToString::to_string))
            .collect())
    }

    async fn count_public_tournaments_in_play(&self) -> Result<usize> {
        let ids = self.fetch_tournament_ids_in_play().await?;
        if ids.is_empty() {
            return Ok(0);
        }
        self.col::<Tournament>(TOURNAMENTS)
            .count_documents(doc! {
                "_id": { "$in": ids },
                "public": true,
                "status": bson_of(&TournamentStatus::Running, TOURNAMENTS)?,
            })
            .await
            .map(|n| n as usize)
            .map_err(|_| create_database_error!("count_documents", TOURNAMENTS))
    }

    async fn count_open_registration(&self, now: Timestamp) -> Result<usize> {
        let filter = doc! {
            "public": true,
            "status": {
                "$in": list_of(&[TournamentStatus::Registration, TournamentStatus::CheckIn], TOURNAMENTS)?
            },
            "registration_closes_at": { "$gt": bson_of(&now, TOURNAMENTS)? },
        };
        self.col::<Tournament>(TOURNAMENTS)
            .count_documents(filter)
            .await
            .map(|n| n as usize)
            .map_err(|_| create_database_error!("count_documents", TOURNAMENTS))
    }

    async fn delete_tournament(&self, id: &str) -> Result<()> {
        for collection in [PARTICIPANTS, MATCHES, LOG, VOTES] {
            self.col::<Document>(collection)
                .delete_many(doc! { "tournament": id })
                .await
                .map_err(|_| create_database_error!("delete_many", collection))?;
        }
        self.col::<Document>(TOURNAMENTS)
            .delete_one(doc! { "_id": id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", TOURNAMENTS))
    }

    async fn insert_tournament_participant(
        &self,
        participant: &TournamentParticipant,
    ) -> Result<()> {
        self.col::<TournamentParticipant>(PARTICIPANTS)
            .insert_one(participant)
            .await
            .map(|_| ())
            .map_err(|error| {
                if is_duplicate(&error) {
                    already_registered()
                } else {
                    create_database_error!("insert_one", PARTICIPANTS)
                }
            })
    }

    async fn fetch_tournament_participant(&self, id: &str) -> Result<TournamentParticipant> {
        self.col::<TournamentParticipant>(PARTICIPANTS)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", PARTICIPANTS))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn update_tournament_participant(
        &self,
        participant: &TournamentParticipant,
    ) -> Result<()> {
        let mut next = participant.clone();
        next.revision = participant.revision.wrapping_add(1);
        let revision = bson_of(&participant.revision, PARTICIPANTS)?;
        // entries written before revisions had none: that is revision 0
        let filter = if participant.revision == 0 {
            doc! {
                "_id": &participant.id,
                "$or": [{ "revision": revision }, { "revision": { "$exists": false } }],
            }
        } else {
            doc! { "_id": &participant.id, "revision": revision }
        };
        let written = self
            .col::<TournamentParticipant>(PARTICIPANTS)
            .replace_one(filter, &next)
            .await
            .map_err(|error| {
                if is_duplicate(&error) {
                    already_registered()
                } else {
                    create_database_error!("replace_one", PARTICIPANTS)
                }
            })?;
        if written.matched_count == 0 {
            return Err(create_error!(TournamentConflict {
                reason: "busy".to_string()
            }));
        }
        Ok(())
    }

    async fn delete_tournament_participant(&self, id: &str) -> Result<()> {
        self.col::<Document>(PARTICIPANTS)
            .delete_one(doc! { "_id": id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", PARTICIPANTS))
    }

    async fn fetch_tournament_participants(
        &self,
        tournament: &str,
        statuses: &[TournamentParticipantStatus],
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentParticipant>> {
        let mut filter = doc! { "tournament": tournament };
        if !statuses.is_empty() {
            filter.insert("status", doc! { "$in": list_of(statuses, PARTICIPANTS)? });
        }
        if let Some(after) = after {
            filter.insert("_id", doc! { "$gt": after });
        }
        self.find_tournament_docs(
            PARTICIPANTS,
            filter,
            Some(doc! { "_id": 1_i32 }),
            Some(limit),
        )
        .await
    }

    async fn count_tournament_participants(
        &self,
        tournament: &str,
        statuses: &[TournamentParticipantStatus],
    ) -> Result<usize> {
        self.col::<Document>(PARTICIPANTS)
            .count_documents(doc! {
                "tournament": tournament,
                "status": { "$in": list_of(statuses, PARTICIPANTS)? },
            })
            .await
            .map(|n| n as usize)
            .map_err(|_| create_database_error!("count_documents", PARTICIPANTS))
    }

    async fn fetch_tournament_entry_of(
        &self,
        tournament: &str,
        user: &str,
        invited_too: bool,
    ) -> Result<Option<TournamentParticipant>> {
        let col = self.col::<TournamentParticipant>(PARTICIPANTS);
        let own = col
            .find_one(doc! { "tournament": tournament, "members": user })
            .await
            .map_err(|_| create_database_error!("find_one", PARTICIPANTS))?;
        if own.is_some() || !invited_too {
            return Ok(own);
        }
        col.find_one(doc! { "tournament": tournament, "invited": user })
            .await
            .map_err(|_| create_database_error!("find_one", PARTICIPANTS))
    }

    async fn fetch_tournament_entries_of_user(
        &self,
        user: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentParticipant>> {
        let mut filter = doc! { "members": user };
        if let Some(after) = after {
            filter.insert("_id", doc! { "$lt": after });
        }
        self.find_tournament_docs(
            PARTICIPANTS,
            filter,
            Some(doc! { "_id": -1_i32 }),
            Some(limit),
        )
        .await
    }

    async fn insert_tournament_matches(&self, matches: &[TournamentMatch]) -> Result<()> {
        if matches.is_empty() {
            return Ok(());
        }
        self.col::<TournamentMatch>(MATCHES)
            .insert_many(matches)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_many", MATCHES))
    }

    async fn fetch_tournament_match(&self, id: &str) -> Result<TournamentMatch> {
        self.col::<TournamentMatch>(MATCHES)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", MATCHES))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn update_tournament_match(
        &self,
        m: &TournamentMatch,
        previous: Timestamp,
    ) -> Result<bool> {
        let result = self
            .col::<TournamentMatch>(MATCHES)
            .replace_one(
                doc! { "_id": &m.id, "updated_at": bson_of(&previous, MATCHES)? },
                m,
            )
            .await
            .map_err(|_| create_database_error!("replace_one", MATCHES))?;
        Ok(result.matched_count > 0)
    }

    async fn fetch_tournament_matches(&self, tournament: &str) -> Result<Vec<TournamentMatch>> {
        let mut list: Vec<TournamentMatch> = self
            .find_tournament_docs(MATCHES, doc! { "tournament": tournament }, None, None)
            .await?;
        sort_matches(&mut list);
        Ok(list)
    }

    async fn fetch_ready_tournament_matches(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentMatch>> {
        let mut filter = doc! {
            "status": bson_of(&TournamentMatchStatus::Ready, MATCHES)?,
            "ready_at": { "$lte": bson_of(&before, MATCHES)? },
        };
        if let Some(after) = after {
            filter.insert("_id", doc! { "$gt": after });
        }
        self.find_tournament_docs(MATCHES, filter, Some(doc! { "_id": 1_i32 }), Some(limit))
            .await
    }

    async fn fetch_stale_running_tournament_matches(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentMatch>> {
        let mut filter = doc! {
            "status": bson_of(&TournamentMatchStatus::Running, MATCHES)?,
            "updated_at": { "$lte": bson_of(&before, MATCHES)? },
        };
        if let Some(after) = after {
            filter.insert("_id", doc! { "$gt": after });
        }
        self.find_tournament_docs(MATCHES, filter, Some(doc! { "_id": 1_i32 }), Some(limit))
            .await
    }

    async fn fetch_scheduled_tournament_matches(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentMatch>> {
        let mut filter = doc! {
            "status": { "$in": ["Pending", "Ready", "Running", "Disputed"] },
            "schedule_reminded": { "$ne": true },
            "scheduled_at": { "$lte": bson_of(&before, MATCHES)? },
        };
        if let Some(after) = after {
            filter.insert("_id", doc! { "$gt": after });
        }
        self.find_tournament_docs(MATCHES, filter, Some(doc! { "_id": 1_i32 }), Some(limit))
            .await
    }

    async fn delete_tournament_matches(&self, tournament: &str) -> Result<()> {
        self.col::<Document>(MATCHES)
            .delete_many(doc! { "tournament": tournament })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", MATCHES))
    }

    async fn add_server_category(&self, server: &str, category: &crate::Category) -> Result<()> {
        self.col::<Document>("servers")
            .update_one(
                doc! { "_id": server },
                doc! { "$push": { "categories": bson_of(category, "servers")? } },
            )
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("update_one", "servers"))
    }

    async fn add_server_channel(&self, server: &str, channel: &str, category: &str) -> Result<()> {
        let into_category = self
            .col::<Document>("servers")
            .update_one(
                doc! { "_id": server, "categories.id": category },
                doc! { "$push": { "channels": channel, "categories.$.channels": channel } },
            )
            .await
            .map_err(|_| create_database_error!("update_one", "servers"))?;
        if into_category.matched_count == 0 {
            // the category is gone: the channel is the server's all the same
            self.col::<Document>("servers")
                .update_one(doc! { "_id": server }, doc! { "$push": { "channels": channel } })
                .await
                .map_err(|_| create_database_error!("update_one", "servers"))?;
        }
        Ok(())
    }

    async fn anonymise_tournament_votes_of(&self, user: &str) -> Result<()> {
        let votes: Vec<revolt_models::v0::TournamentVote> = self
            .find_tournament_docs(VOTES, doc! { "voter": user }, None, None)
            .await?;
        for vote in votes {
            let mut kept = vote.clone();
            kept.id = ulid::Ulid::new().to_string();
            kept.voter = String::new();
            self.col::<revolt_models::v0::TournamentVote>(VOTES)
                .insert_one(&kept)
                .await
                .map_err(|_| create_database_error!("insert_one", VOTES))?;
            self.col::<Document>(VOTES)
                .delete_one(doc! { "_id": &vote.id })
                .await
                .map_err(|_| create_database_error!("delete_one", VOTES))?;
        }
        Ok(())
    }

    async fn fetch_tournaments_by_ids(&self, ids: &[String]) -> Result<Vec<Tournament>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        self.find_tournament_docs(TOURNAMENTS, doc! { "_id": { "$in": ids } }, None, None)
            .await
    }

    async fn count_tournament_places_of(&self, tournament: &str, user: &str) -> Result<usize> {
        self.col::<Document>(PARTICIPANTS)
            .count_documents(doc! {
                "tournament": tournament,
                "$or": [
                    { "members": user },
                    { "substitutes": user },
                    { "invited_substitutes": user },
                ],
            })
            .await
            .map(|n| n as usize)
            .map_err(|_| create_database_error!("count_documents", PARTICIPANTS))
    }

    async fn fetch_tournament_matches_with_rooms(
        &self,
        before: Timestamp,
    ) -> Result<Vec<TournamentMatch>> {
        self.find_tournament_docs(
            MATCHES,
            doc! {
                "status": "Done",
                "$or": [
                    { "text_channel": { "$exists": true } },
                    { "voice_channel": { "$exists": true } },
                ],
                "updated_at": { "$lte": bson_of(&before, MATCHES)? },
            },
            None,
            Some(500),
        )
        .await
    }

    async fn fetch_tournaments_mvp_due(&self, before: Timestamp) -> Result<Vec<Tournament>> {
        self.find_tournament_docs(
            TOURNAMENTS,
            doc! {
                "status": "Finished",
                "mvp_closed": { "$ne": true },
                "ended_at": { "$lte": bson_of(&before, TOURNAMENTS)? },
            },
            None,
            Some(100),
        )
        .await
    }

    async fn insert_tournament_vote(&self, vote: &revolt_models::v0::TournamentVote) -> Result<()> {
        match self
            .col::<revolt_models::v0::TournamentVote>(VOTES)
            .insert_one(vote)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) => {
                if is_duplicate(&error) {
                    Err(crate::conflict("already_voted"))
                } else {
                    Err(create_database_error!("insert_one", VOTES))
                }
            }
        }
    }

    async fn fetch_tournament_votes(
        &self,
        tournament: &str,
    ) -> Result<Vec<revolt_models::v0::TournamentVote>> {
        self.find_tournament_docs(VOTES, doc! { "tournament": tournament }, None, Some(20_000))
            .await
    }

    async fn insert_tournament_log(&self, entry: &TournamentLogEntry) -> Result<()> {
        self.col::<TournamentLogEntry>(LOG)
            .insert_one(entry)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_one", LOG))
    }

    async fn fetch_tournament_log(
        &self,
        tournament: &str,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentLogEntry>> {
        let mut filter = doc! { "tournament": tournament };
        if let Some(before) = before {
            filter.insert("_id", doc! { "$lt": before });
        }
        self.find_tournament_docs(LOG, filter, Some(doc! { "_id": -1_i32 }), Some(limit))
            .await
    }
}
