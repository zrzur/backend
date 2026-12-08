use iso8601_timestamp::Timestamp;
use revolt_models::v0::{
    Tournament, TournamentLogEntry, TournamentMatch, TournamentMatchStatus, TournamentParticipant,
    TournamentParticipantStatus, TournamentStatus,
};
use revolt_result::Result;

use crate::{sort_matches, ReferenceDb};

use super::{AbstractTournaments, PublicTournamentQuery};

#[async_trait]
impl AbstractTournaments for ReferenceDb {
    async fn insert_tournament(&self, tournament: &Tournament) -> Result<()> {
        let mut all = self.tournaments.lock().await;
        if all.contains_key(&tournament.id) {
            return Err(create_database_error!("insert", "tournaments"));
        }
        all.insert(tournament.id.clone(), tournament.clone());
        Ok(())
    }

    async fn fetch_tournament(&self, id: &str) -> Result<Tournament> {
        self.tournaments
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn update_tournament(
        &self,
        tournament: &Tournament,
        previous: Timestamp,
    ) -> Result<bool> {
        let mut all = self.tournaments.lock().await;
        match all.get_mut(&tournament.id) {
            Some(stored) if stored.updated_at == previous => {
                *stored = tournament.clone();
                Ok(true)
            }
            Some(_) => Ok(false),
            None => Err(create_error!(NotFound)),
        }
    }

    async fn fetch_tournaments_of_server(
        &self,
        server: &str,
        status: Option<TournamentStatus>,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Tournament>> {
        let mut list: Vec<Tournament> = self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| t.server == server)
            .filter(|t| status.is_none_or(|status| t.status == status))
            .filter(|t| before.is_none_or(|before| t.id.as_str() < before))
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.truncate(limit as usize);
        Ok(list)
    }

    async fn count_open_tournaments(&self, server: &str) -> Result<usize> {
        Ok(self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| t.server == server && t.status.is_open())
            .count())
    }

    async fn fetch_tournaments_in(
        &self,
        statuses: &[TournamentStatus],
        until: Timestamp,
    ) -> Result<Vec<Tournament>> {
        let mut list: Vec<Tournament> = self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| statuses.contains(&t.status) && t.starts_at <= until)
            .cloned()
            .collect();
        list.sort_by(|a, b| (a.starts_at, &a.id).cmp(&(b.starts_at, &b.id)));
        Ok(list)
    }

    async fn fetch_tournaments_with_commentary_over(
        &self,
        before: Timestamp,
    ) -> Result<Vec<Tournament>> {
        Ok(self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| {
                !t.status.is_open()
                    && t.commentary_channel.is_some()
                    && t.ended_at.is_some_and(|at| at <= before)
            })
            .cloned()
            .collect())
    }

    async fn fetch_tournaments_to_repeat(
        &self,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Tournament>> {
        let mut list: Vec<Tournament> = self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| {
                t.status == TournamentStatus::Finished
                    && t.repeat_weekly
                    && t.next_edition.is_none()
                    && after.is_none_or(|after| t.id.as_str() > after)
            })
            .cloned()
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.truncate(limit as usize);
        Ok(list)
    }

    async fn fetch_tournaments_on_air(&self) -> Result<Vec<Tournament>> {
        Ok(self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| {
                t.commentary
                    .as_ref()
                    .is_some_and(|c| c.on_air_since.is_some())
            })
            .cloned()
            .collect())
    }

    async fn fetch_tournaments_to_archive(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Tournament>> {
        let mut found: Vec<Tournament> = self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| {
                !t.status.is_open()
                    && !t.archived
                    && t.ended_at.is_some_and(|at| at <= before)
                    && after.is_none_or(|after| t.id.as_str() > after)
            })
            .cloned()
            .collect();
        found.sort_by(|a, b| a.id.cmp(&b.id));
        found.truncate(limit.max(0) as usize);
        Ok(found)
    }

    async fn add_commentary_seconds(&self, server: &str, day: &str, seconds: u64) -> Result<()> {
        *self
            .tournament_air_time
            .lock()
            .await
            .entry(format!("{server}:{day}"))
            .or_default() += seconds;
        Ok(())
    }

    async fn fetch_commentary_seconds(&self, server: &str, day: &str) -> Result<u64> {
        Ok(self
            .tournament_air_time
            .lock()
            .await
            .get(&format!("{server}:{day}"))
            .copied()
            .unwrap_or(0))
    }

    async fn delete_tournament_history(&self, id: &str) -> Result<()> {
        self.tournament_matches
            .lock()
            .await
            .retain(|_, m| m.tournament != id);
        self.tournament_log
            .lock()
            .await
            .retain(|_, e| e.tournament != id);
        self.tournament_votes
            .lock()
            .await
            .retain(|_, v| v.tournament != id);
        Ok(())
    }

    async fn fetch_tournament_by_commentary_channel(
        &self,
        channel: &str,
    ) -> Result<Option<Tournament>> {
        Ok(self
            .tournaments
            .lock()
            .await
            .values()
            .find(|t| t.commentary_channel.as_deref() == Some(channel))
            .cloned())
    }

    async fn fetch_drafts_to_open(&self, now: Timestamp) -> Result<Vec<Tournament>> {
        let mut list: Vec<Tournament> = self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| t.status == TournamentStatus::Draft && t.registration_opens_at <= now)
            .cloned()
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(list)
    }

    async fn fetch_public_tournaments(
        &self,
        query: &PublicTournamentQuery,
    ) -> Result<Vec<Tournament>> {
        let game = query.game.as_ref().map(|game| game.to_lowercase());
        let mut list: Vec<Tournament> = self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| t.public && query.statuses.contains(&t.status))
            .filter(|t| {
                query
                    .region
                    .is_none_or(|region| region.covers().contains(&t.region))
            })
            .filter(|t| {
                game.as_ref()
                    .is_none_or(|game| &t.game.name.to_lowercase() == game)
            })
            .filter(|t| {
                query
                    .after
                    .as_ref()
                    .is_none_or(|(at, id)| (t.starts_at, &t.id) > (*at, id))
            })
            .cloned()
            .collect();
        list.sort_by(|a, b| (a.starts_at, &a.id).cmp(&(b.starts_at, &b.id)));
        list.truncate(query.limit as usize);
        Ok(list)
    }

    async fn count_public_tournaments(
        &self,
        statuses: &[TournamentStatus],
        between: Option<(Timestamp, Timestamp)>,
    ) -> Result<usize> {
        Ok(self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| t.public && statuses.contains(&t.status))
            .filter(|t| between.is_none_or(|(from, to)| t.starts_at >= from && t.starts_at < to))
            .count())
    }

    async fn fetch_tournament_ids_in_play(&self) -> Result<Vec<String>> {
        let mut ids: Vec<String> = self
            .tournament_matches
            .lock()
            .await
            .values()
            .filter(|m| m.status == TournamentMatchStatus::Running)
            .map(|m| m.tournament.clone())
            .collect();
        ids.sort();
        ids.dedup();
        Ok(ids)
    }

    async fn count_public_tournaments_in_play(&self) -> Result<usize> {
        let ids = self.fetch_tournament_ids_in_play().await?;
        Ok(self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| {
                t.public && t.status == TournamentStatus::Running && ids.contains(&t.id)
            })
            .count())
    }

    async fn count_open_registration(&self, now: Timestamp) -> Result<usize> {
        Ok(self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| {
                t.public
                    && matches!(t.status, TournamentStatus::Registration | TournamentStatus::CheckIn)
                    && t.registration_closes_at > now
            })
            .count())
    }

    async fn delete_tournament(&self, id: &str) -> Result<()> {
        self.tournaments.lock().await.remove(id);
        self.tournament_participants
            .lock()
            .await
            .retain(|_, p| p.tournament != id);
        self.tournament_matches
            .lock()
            .await
            .retain(|_, m| m.tournament != id);
        self.tournament_log
            .lock()
            .await
            .retain(|_, e| e.tournament != id);
        self.tournament_votes
            .lock()
            .await
            .retain(|_, v| v.tournament != id);
        Ok(())
    }

    async fn insert_tournament_participant(
        &self,
        participant: &TournamentParticipant,
    ) -> Result<()> {
        let mut all = self.tournament_participants.lock().await;
        // one entry per person per tournament (the unique index in MongoDB)
        if all.values().any(|p| {
            p.tournament == participant.tournament
                && p.members.iter().any(|m| participant.members.contains(m))
        }) || all.contains_key(&participant.id)
        {
            return Err(create_error!(TournamentConflict {
                reason: "already_registered".to_string()
            }));
        }
        all.insert(participant.id.clone(), participant.clone());
        Ok(())
    }

    async fn fetch_tournament_participant(&self, id: &str) -> Result<TournamentParticipant> {
        self.tournament_participants
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn update_tournament_participant(
        &self,
        participant: &TournamentParticipant,
    ) -> Result<()> {
        let mut all = self.tournament_participants.lock().await;
        if all.values().any(|p| {
            p.id != participant.id
                && p.tournament == participant.tournament
                && p.members.iter().any(|m| participant.members.contains(m))
        }) {
            return Err(create_error!(TournamentConflict {
                reason: "already_registered".to_string()
            }));
        }
        match all.get_mut(&participant.id) {
            Some(stored) if stored.revision != participant.revision => {
                Err(create_error!(TournamentConflict {
                    reason: "busy".to_string()
                }))
            }
            Some(stored) => {
                *stored = participant.clone();
                stored.revision = participant.revision.wrapping_add(1);
                Ok(())
            }
            None => Err(create_error!(NotFound)),
        }
    }

    async fn delete_tournament_participant(&self, id: &str) -> Result<()> {
        self.tournament_participants.lock().await.remove(id);
        Ok(())
    }

    async fn fetch_tournament_participants(
        &self,
        tournament: &str,
        statuses: &[TournamentParticipantStatus],
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentParticipant>> {
        let mut list: Vec<TournamentParticipant> = self
            .tournament_participants
            .lock()
            .await
            .values()
            .filter(|p| p.tournament == tournament)
            .filter(|p| statuses.is_empty() || statuses.contains(&p.status))
            .filter(|p| after.is_none_or(|after| p.id.as_str() > after))
            .cloned()
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.truncate(limit as usize);
        Ok(list)
    }

    async fn count_tournament_participants(
        &self,
        tournament: &str,
        statuses: &[TournamentParticipantStatus],
    ) -> Result<usize> {
        Ok(self
            .tournament_participants
            .lock()
            .await
            .values()
            .filter(|p| p.tournament == tournament && statuses.contains(&p.status))
            .count())
    }

    async fn fetch_tournament_entry_of(
        &self,
        tournament: &str,
        user: &str,
        invited_too: bool,
    ) -> Result<Option<TournamentParticipant>> {
        let all = self.tournament_participants.lock().await;
        let user = user.to_string();
        Ok(all
            .values()
            .find(|p| p.tournament == tournament && p.members.contains(&user))
            .or_else(|| {
                invited_too
                    .then(|| {
                        all.values()
                            .find(|p| p.tournament == tournament && p.invited.contains(&user))
                    })
                    .flatten()
            })
            .cloned())
    }

    async fn fetch_tournament_entries_of_user(
        &self,
        user: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentParticipant>> {
        let user = user.to_string();
        let mut list: Vec<TournamentParticipant> = self
            .tournament_participants
            .lock()
            .await
            .values()
            .filter(|p| p.members.contains(&user))
            .filter(|p| after.is_none_or(|after| p.id.as_str() < after))
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.truncate(limit as usize);
        Ok(list)
    }

    async fn insert_tournament_matches(&self, matches: &[TournamentMatch]) -> Result<()> {
        let mut all = self.tournament_matches.lock().await;
        for m in matches {
            all.insert(m.id.clone(), m.clone());
        }
        Ok(())
    }

    async fn fetch_tournament_match(&self, id: &str) -> Result<TournamentMatch> {
        self.tournament_matches
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn update_tournament_match(
        &self,
        m: &TournamentMatch,
        previous: Timestamp,
    ) -> Result<bool> {
        let mut all = self.tournament_matches.lock().await;
        match all.get_mut(&m.id) {
            Some(stored) if stored.updated_at == previous => {
                *stored = m.clone();
                Ok(true)
            }
            Some(_) => Ok(false),
            None => Err(create_error!(NotFound)),
        }
    }

    async fn fetch_tournament_matches(&self, tournament: &str) -> Result<Vec<TournamentMatch>> {
        let mut list: Vec<TournamentMatch> = self
            .tournament_matches
            .lock()
            .await
            .values()
            .filter(|m| m.tournament == tournament)
            .cloned()
            .collect();
        sort_matches(&mut list);
        Ok(list)
    }

    async fn fetch_ready_tournament_matches(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentMatch>> {
        let mut list: Vec<TournamentMatch> = self
            .tournament_matches
            .lock()
            .await
            .values()
            .filter(|m| {
                m.status == TournamentMatchStatus::Ready
                    && m.ready_at.is_some_and(|at| at <= before)
                    && after.is_none_or(|after| m.id.as_str() > after)
            })
            .cloned()
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.truncate(limit as usize);
        Ok(list)
    }

    async fn fetch_stale_running_tournament_matches(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentMatch>> {
        let mut list: Vec<TournamentMatch> = self
            .tournament_matches
            .lock()
            .await
            .values()
            .filter(|m| {
                m.status == TournamentMatchStatus::Running
                    && m.updated_at <= before
                    && after.is_none_or(|after| m.id.as_str() > after)
            })
            .cloned()
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.truncate(limit as usize);
        Ok(list)
    }

    async fn fetch_scheduled_tournament_matches(
        &self,
        before: Timestamp,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentMatch>> {
        let mut list: Vec<TournamentMatch> = self
            .tournament_matches
            .lock()
            .await
            .values()
            .filter(|m| {
                m.is_open()
                    && !m.schedule_reminded
                    && m.scheduled_at.is_some_and(|at| at <= before)
                    && after.is_none_or(|after| m.id.as_str() > after)
            })
            .cloned()
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.truncate(limit as usize);
        Ok(list)
    }

    async fn delete_tournament_matches(&self, tournament: &str) -> Result<()> {
        self.tournament_matches
            .lock()
            .await
            .retain(|_, m| m.tournament != tournament);
        Ok(())
    }

    async fn add_server_category(&self, server: &str, category: &crate::Category) -> Result<()> {
        let mut servers = self.servers.lock().await;
        let found = servers
            .get_mut(server)
            .ok_or_else(|| create_error!(NotFound))?;
        found
            .categories
            .get_or_insert_with(Vec::new)
            .push(category.clone());
        Ok(())
    }

    async fn add_server_channel(&self, server: &str, channel: &str, category: &str) -> Result<()> {
        let mut servers = self.servers.lock().await;
        let found = servers
            .get_mut(server)
            .ok_or_else(|| create_error!(NotFound))?;
        found.channels.push(channel.to_string());
        if let Some(entry) = found
            .categories
            .as_mut()
            .and_then(|c| c.iter_mut().find(|c| c.id == category))
        {
            entry.channels.push(channel.to_string());
        }
        Ok(())
    }

    async fn anonymise_tournament_votes_of(&self, user: &str) -> Result<()> {
        let mut votes = self.tournament_votes.lock().await;
        let theirs: Vec<String> = votes
            .values()
            .filter(|v| v.voter == user)
            .map(|v| v.id.clone())
            .collect();
        for id in theirs {
            if let Some(mut vote) = votes.remove(&id) {
                vote.id = ulid::Ulid::new().to_string();
                vote.voter = String::new();
                votes.insert(vote.id.clone(), vote);
            }
        }
        Ok(())
    }

    async fn fetch_tournaments_by_ids(&self, ids: &[String]) -> Result<Vec<Tournament>> {
        let all = self.tournaments.lock().await;
        Ok(ids.iter().filter_map(|id| all.get(id).cloned()).collect())
    }

    async fn count_tournament_places_of(&self, tournament: &str, user: &str) -> Result<usize> {
        let user = user.to_string();
        Ok(self
            .tournament_participants
            .lock()
            .await
            .values()
            .filter(|p| {
                p.tournament == tournament
                    && (p.members.contains(&user)
                        || p.substitutes.contains(&user)
                        || p.invited_substitutes.contains(&user))
            })
            .count())
    }

    async fn fetch_tournament_matches_with_rooms(
        &self,
        before: Timestamp,
    ) -> Result<Vec<TournamentMatch>> {
        Ok(self
            .tournament_matches
            .lock()
            .await
            .values()
            .filter(|m| {
                m.status == TournamentMatchStatus::Done
                    && (m.text_channel.is_some() || m.voice_channel.is_some())
                    && m.updated_at <= before
            })
            .cloned()
            .collect())
    }

    async fn fetch_tournaments_mvp_due(&self, before: Timestamp) -> Result<Vec<Tournament>> {
        Ok(self
            .tournaments
            .lock()
            .await
            .values()
            .filter(|t| {
                t.status == TournamentStatus::Finished
                    && !t.mvp_closed
                    && t.ended_at.is_some_and(|at| at <= before)
            })
            .cloned()
            .collect())
    }

    async fn insert_tournament_vote(&self, vote: &revolt_models::v0::TournamentVote) -> Result<()> {
        let mut votes = self.tournament_votes.lock().await;
        if votes.contains_key(&vote.id) {
            return Err(crate::conflict("already_voted"));
        }
        votes.insert(vote.id.clone(), vote.clone());
        Ok(())
    }

    async fn fetch_tournament_votes(
        &self,
        tournament: &str,
    ) -> Result<Vec<revolt_models::v0::TournamentVote>> {
        Ok(self
            .tournament_votes
            .lock()
            .await
            .values()
            .filter(|v| v.tournament == tournament)
            .cloned()
            .collect())
    }

    async fn insert_tournament_log(&self, entry: &TournamentLogEntry) -> Result<()> {
        self.tournament_log
            .lock()
            .await
            .insert(entry.id.clone(), entry.clone());
        Ok(())
    }

    async fn fetch_tournament_log(
        &self,
        tournament: &str,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<TournamentLogEntry>> {
        let mut list: Vec<TournamentLogEntry> = self
            .tournament_log
            .lock()
            .await
            .values()
            .filter(|e| e.tournament == tournament)
            .filter(|e| before.is_none_or(|before| e.id.as_str() < before))
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.truncate(limit as usize);
        Ok(list)
    }
}
