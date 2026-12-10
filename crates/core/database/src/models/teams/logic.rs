//! What teams do: plans and limits, joining and leaving, the captaincy,
//! disbanding, the tag beside names, and the check tournaments call.

use std::collections::HashMap;

use iso8601_timestamp::Timestamp;
use revolt_config::{config, PerkLimits, PerkValue};
use revolt_models::v0::{self, MessageAuthor, TeamRole};
use revolt_result::{Error, Result};

use crate::{
    events::client::EventV1, Channel, Database, PartialChannel, PartialUser, SystemMessage, Team,
    TeamMembership, User,
};

// ----- level and limits ----------------------------------------------------

/// What a team may do right now: its Wings level, the Wings that count and
/// the limits of that level
#[derive(Debug, Clone, PartialEq)]
pub struct TeamPlan {
    pub level: usize,
    pub wings: u32,
    /// The home server's level the team follows (0: none)
    pub server_level: u32,
    pub limits: PerkLimits,
}

/// Limits as clients read them
fn limits_view(limits: &PerkLimits) -> std::collections::BTreeMap<String, v0::PerkValue> {
    limits
        .0
        .iter()
        .map(|(key, value)| {
            let value = match value {
                PerkValue::Flag(on) => v0::PerkValue::Flag(*on),
                PerkValue::Count(n) => v0::PerkValue::Count(*n),
                PerkValue::List(items) => v0::PerkValue::List(items.clone()),
            };
            (key.clone(), value)
        })
        .collect()
}

impl TeamPlan {
    /// The client form (without the level table)
    pub fn perks(&self) -> v0::TeamPerks {
        v0::TeamPerks {
            level: self.level as u32,
            wings: self.wings,
            server_level: (self.server_level > 0).then_some(self.server_level),
            limits: limits_view(&self.limits),
            levels: vec![],
        }
    }
}

/// Every team level with the Wings it needs and its limits, from level 0,
/// so clients never hard-code thresholds (levels nobody can reach are left
/// out)
pub async fn team_level_table() -> Vec<v0::TeamLevelInfo> {
    let config = config().await;
    let teams = &config.features.teams;
    let billing = &config.features.billing;
    (0..=teams.level_count(billing))
        .filter_map(|level| {
            let wings = if level == 0 {
                0
            } else {
                teams.threshold(billing, level)?
            };
            Some(v0::TeamLevelInfo {
                level: level as u32,
                wings: wings as u32,
                limits: limits_view(&teams.limits_at(level)),
            })
        })
        .collect()
}

/// The level and limits of a team, from the Wings given to it (counted on
/// the team by [`sync_team_wings`]). While the store is closed every team
/// has the top level (`features.teams.level_3_when_store_closed`), like
/// servers.
pub async fn team_plan(team: &Team) -> TeamPlan {
    let config = config().await;
    let billing = &config.features.billing;
    let teams = &config.features.teams;
    let wings = team.wings.clone().unwrap_or_default();
    // without any perks (store and grants off) Wings count for nothing.
    // A team follows its home server: it has the higher of its own level
    // and the level of the Wings on its home server (owner, 2026-12-09).
    // The own level comes from the count under today's thresholds, so a
    // level stored under older ones (2 / 7 / 14) never lingers.
    let (count, own, home) = if billing.perks_on() {
        let top = teams.top_level(billing) as u32;
        (
            wings.count,
            teams.level_for(billing, wings.count as usize) as u32,
            team.home_level.unwrap_or_default().min(top),
        )
    } else {
        (0, 0, 0)
    };
    let (level, limits) = config
        .features
        .teams
        .team_limits(billing, own.max(home) as usize);
    TeamPlan {
        level,
        wings: count,
        server_level: home,
        limits,
    }
}

/// The level of the Wings on a server as a team's home (0 for none, or a
/// server that is gone)
pub async fn home_level_of(db: &Database, server: &str) -> u32 {
    db.fetch_server(server)
        .await
        .ok()
        .and_then(|server| server.supercharge)
        .map(|supercharge| supercharge.level)
        .unwrap_or_default()
}

/// The limits of a team without a level (what every team has at least)
pub async fn team_free_limits() -> PerkLimits {
    config().await.features.teams.limits_at(0)
}

/// `LevelRequired` for a team limit: the lowest team level whose limits
/// pass `allowed` (the highest level when none does)
pub async fn team_level_required(feature: &str, allowed: impl Fn(&PerkLimits) -> bool) -> Error {
    let config = config().await;
    let teams = &config.features.teams;
    let level = teams
        .level_allowing(allowed)
        .unwrap_or_else(|| teams.top_level(&config.features.billing));
    create_error!(LevelRequired {
        level,
        feature: feature.to_string()
    })
}

/// The answer to an action the team's level does not allow:
/// `LevelRequired` when a higher level would allow it, otherwise `fallback`
pub async fn refuse_by_level(
    feature: &str,
    allowed: impl Fn(&PerkLimits) -> bool,
    fallback: Error,
) -> Error {
    match config().await.features.teams.level_allowing(&allowed) {
        Some(_) => team_level_required(feature, allowed).await,
        None => fallback,
    }
}

// ----- writing ---------------------------------------------------------------

/// Write what changed on a team since `before` (the copy it was read as),
/// field by field: an edit made from an older copy never puts back an old
/// Wings count, level or member count
pub async fn save_team_changes(db: &Database, before: &Team, after: &Team) -> Result<()> {
    let (set, remove) = after.changes_since(before);
    db.update_team(&after.id, &set, &remove).await
}

// ----- the client form -----------------------------------------------------

impl Team {
    /// The team as clients see it at its level. The badge, banner and tag
    /// colour pause (they are kept) while the level does not allow them;
    /// the chat id goes to members only.
    pub fn into_view(self, plan: &TeamPlan, member: bool) -> v0::Team {
        let limits = &plan.limits;
        let featured = self.recruiting.open && limits.flag("team_featured");
        v0::Team {
            tag_badge: self.tag_badge.filter(|_| limits.flag("team_tag")),
            banner: if limits.flag("team_banner") {
                self.banner.map(Into::into)
            } else {
                None
            },
            tag_colour: self.tag_colour.filter(|_| limits.flag("team_tag_colour")),
            chat: if member { self.chat } else { None },
            perks: plan.perks(),
            featured,
            id: self.id,
            name: self.name,
            tag: self.tag,
            logo: self.logo.map(Into::into),
            crest: self.crest,
            server: self.server,
            // filled from the servers by `with_homes`
            home: None,
            description: self.description,
            games: self.games,
            region: self.region,
            languages: self.languages,
            captain: self.captain,
            recruiting: self.recruiting,
            record: self.record,
            trophies: self.trophies,
            member_count: self.member_count,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }

    /// [`Team::into_view`] with the level and the home server looked up
    pub async fn view_for(self, db: &Database, viewer: Option<&str>) -> Result<v0::Team> {
        let plan = team_plan(&self).await;
        let member = match viewer {
            Some(user) => db.fetch_team_membership(&self.id, user).await.is_ok(),
            None => false,
        };
        Ok(with_home(db, self.into_view(&plan, member)).await)
    }
}

/// Most teams one server's deletion goes through
const HOME_TEAMS_MAX: i64 = 100_000;

/// A server was deleted: its team ends with it (owner, 2026-12-10: a team
/// belongs to its server). [`disband_team`] takes the tag from everyone,
/// puts the Wings on it back unplaced, removes the chat and tells members.
pub async fn home_server_gone(db: &Database, server: &str) -> Result<()> {
    for team in db.fetch_server_teams(server, HOME_TEAMS_MAX).await? {
        disband_team(db, &team).await?;
    }
    Ok(())
}

/// A team whose server was deleted before deletions ended their teams
/// (26.4 and earlier) is not disbanded after the fact: it only loses the
/// dead home and the level it took from it. The captain then picks a server
/// they own (`edit` answers `TeamConflict { reason: "home_required" }`
/// until then).
async fn clear_gone_home(db: &Database, server: &str) -> Result<()> {
    for team in db.fetch_server_teams(server, HOME_TEAMS_MAX).await? {
        db.clear_team_home(&team.id).await?;
        let team = db.fetch_team(&team.id).await?;
        refresh_team_tags(db, &team).await?;
        announce_team(db, &team).await?;
    }
    Ok(())
}

/// The captain of a server's team is always the server's owner (owner,
/// 2026-12-10): after a transfer the new owner takes the team. Not in it
/// yet, they are added without the team or member caps (nothing is taken
/// from anyone); the old captain stays as a co-captain.
pub async fn server_owner_changed(db: &Database, server: &str, owner: &str) -> Result<()> {
    let user = db.fetch_user(owner).await?;
    for mut team in db.fetch_server_teams(server, HOME_TEAMS_MAX).await? {
        if team.captain == owner {
            continue;
        }
        if db.fetch_team_membership(&team.id, owner).await.is_err() {
            let membership = TeamMembership::new(&team.id, owner, TeamRole::Member);
            db.save_team_membership(&membership).await?;
            db.refresh_team_member_count(&team.id).await?;
            close_requests_of_member(db, &team.id, owner).await?;
            let by = team.captain.clone();
            team_chat_add(db, &team, &user, &by).await?;
            team = db.fetch_team(&team.id).await?;
        }
        hand_over_captaincy(db, &mut team, owner).await?;
    }
    Ok(())
}

/// Teams read per page by [`forget_gone_homes`]
const SWEEP_PAGE: i64 = 500;

/// Teams whose home server was deleted before deletions told their teams
/// (26.4 and earlier) still point at it and keep its level: once per
/// process (the billing worker's first round) they lose that home (see
/// [`clear_gone_home`]), so no level comes from a server that is gone
pub async fn forget_gone_homes(db: &Database) -> Result<()> {
    let mut servers: Vec<String> = vec![];
    let mut after: Option<String> = None;
    loop {
        let page = db.search_teams(None, after.as_deref(), SWEEP_PAGE).await?;
        let full = page.len() as i64 == SWEEP_PAGE;
        after = page.last().map(|team| team.id.clone());
        servers.extend(page.into_iter().filter_map(|team| team.server));
        if !full {
            break;
        }
    }
    servers.sort();
    servers.dedup();
    // one by one: `fetch_servers` fails on a missing id in some drivers
    for server in &servers {
        match db.fetch_server(server).await {
            Ok(_) => {}
            Err(error) if matches!(error.error_type, revolt_result::ErrorType::NotFound) => {
                clear_gone_home(db, server).await?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Whether a team has a home server that still exists
pub async fn has_home(db: &Database, team: &Team) -> bool {
    match &team.server {
        Some(server) => db.fetch_server(server).await.is_ok(),
        None => false,
    }
}

/// Fill `home` (the home server's name and icon) on teams as clients see
/// them, with one fetch for all their servers. A server that is gone leaves
/// `home` out.
pub async fn with_homes(db: &Database, mut views: Vec<v0::Team>) -> Vec<v0::Team> {
    let mut ids: Vec<String> = views.iter().filter_map(|team| team.server.clone()).collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return views;
    }
    let servers: HashMap<String, v0::TeamHome> = db
        .fetch_servers(&ids)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|server| {
            (
                server.id.clone(),
                v0::TeamHome {
                    id: server.id,
                    name: server.name,
                    icon: server.icon.map(Into::into),
                },
            )
        })
        .collect();
    for view in &mut views {
        view.home = view.server.as_ref().and_then(|id| servers.get(id).cloned());
    }
    views
}

/// [`with_homes`] for one team
pub async fn with_home(db: &Database, view: v0::Team) -> v0::Team {
    with_homes(db, vec![view])
        .await
        .pop()
        .expect("one team in, one out")
}

/// Many teams as clients see them (the level is on each team; the home
/// servers come in one fetch). `member_of`: ids of the teams the viewer is
/// in.
pub async fn teams_view(
    db: &Database,
    teams: Vec<Team>,
    member_of: &[String],
) -> Result<Vec<v0::Team>> {
    let mut views = Vec::with_capacity(teams.len());
    for team in teams {
        let plan = team_plan(&team).await;
        let member = member_of.contains(&team.id);
        views.push(team.into_view(&plan, member));
    }
    Ok(with_homes(db, views).await)
}

// ----- Wings -------------------------------------------------------------------

/// Recount the Wings on a team. When the count or level changed the
/// members get `TeamUpdate` and the worn tags are rewritten.
pub async fn sync_team_wings(db: &Database, team_id: &str) -> Result<()> {
    let Ok(team) = db.fetch_team(team_id).await else {
        // a team that ended keeps nothing
        return Ok(());
    };
    let config = config().await;
    let count = crate::counted_at(db, &crate::WingsTarget::Team(team_id.to_string()))
        .await?
        .len();
    let next = v0::ServerSupercharge {
        count: count as u32,
        level: config.features.teams.level_for(&config.features.billing, count) as u32,
    };
    if team.wings.clone().unwrap_or_default() != next {
        db.set_team_wings(team_id, &next).await?;
        let team = db.fetch_team(team_id).await?;
        announce_team(db, &team).await?;
        refresh_team_tags(db, &team).await?;
    }
    Ok(())
}

// ----- events ----------------------------------------------------------------

/// Ids of everyone in a team
pub async fn team_member_ids(db: &Database, team: &str) -> Result<Vec<String>> {
    Ok(db
        .fetch_team_memberships(team)
        .await?
        .into_iter()
        .map(|m| m.id.user)
        .collect())
}

/// Ids of the captain and co-captains
pub async fn team_leader_ids(db: &Database, team: &str) -> Result<Vec<String>> {
    Ok(db
        .fetch_team_memberships(team)
        .await?
        .into_iter()
        .filter(|m| m.leads())
        .map(|m| m.id.user)
        .collect())
}

/// Tell every member how the team looks now (each sees it as a member)
pub async fn announce_team(db: &Database, team: &Team) -> Result<()> {
    let ids = team_member_ids(db, &team.id).await?;
    let plan = team_plan(team).await;
    EventV1::TeamUpdate(with_home(db, team.clone().into_view(&plan, true)).await)
        .private_broadcast(ids)
        .await;
    Ok(())
}

/// Tell the members (and `also`, e.g. someone who just left) about a change
/// of one person's place in the team. `member: None`: they left.
pub async fn announce_member(
    db: &Database,
    team: &str,
    user: &str,
    member: Option<v0::TeamMember>,
    also: &[String],
) -> Result<()> {
    let mut ids = team_member_ids(db, team).await?;
    ids.extend(also.iter().cloned());
    ids.sort();
    ids.dedup();
    EventV1::TeamMemberUpdate {
        team: team.to_string(),
        user: user.to_string(),
        member,
    }
    .private_broadcast(ids)
    .await;
    Ok(())
}

/// Tell the person a request names and the team's leaders about it
pub async fn announce_request(db: &Database, request: &crate::TeamRequest) -> Result<()> {
    let mut ids = team_leader_ids(db, &request.team).await?;
    ids.push(request.user.clone());
    ids.sort();
    ids.dedup();
    EventV1::TeamRequestUpdate(request.clone().into())
        .private_broadcast(ids)
        .await;
    Ok(())
}

// ----- the team chat ---------------------------------------------------------

/// Make the team's group chat with the captain in it. Not limited by
/// `limits.global.group_size`: a team chat holds the team's member cap.
pub async fn create_team_chat(db: &Database, team: &Team) -> Result<Channel> {
    let channel = Channel::Group {
        id: ulid::Ulid::new().to_string(),
        name: team.name.clone(),
        owner: team.captain.clone(),
        description: None,
        recipients: vec![team.captain.clone()],
        icon: None,
        last_message_id: None,
        permissions: None,
        nsfw: false,
    };
    db.insert_channel(&channel).await?;
    EventV1::ChannelCreate(channel.clone().into())
        .p(team.captain.clone())
        .await;
    Ok(channel)
}

/// Put a person into the team chat (nothing when they are in it already)
pub async fn team_chat_add(db: &Database, team: &Team, user: &User, by: &str) -> Result<()> {
    let Some(chat) = &team.chat else {
        return Ok(());
    };
    let Ok(mut channel) = db.fetch_channel(chat).await else {
        return Ok(());
    };
    if channel.contains_user(&user.id) {
        return Ok(());
    }
    db.add_user_to_group(chat, &user.id).await?;
    if let Channel::Group { recipients, .. } = &mut channel {
        recipients.push(user.id.clone());
    }
    EventV1::ChannelGroupJoin {
        id: chat.clone(),
        user: user.id.clone(),
    }
    .p(chat.clone())
    .await;
    SystemMessage::UserAdded {
        id: user.id.clone(),
        by: by.to_string(),
    }
    .into_message(chat.clone())
    .send(
        db,
        None,
        MessageAuthor::System {
            username: &user.username,
            avatar: user.avatar.as_ref().map(|file| file.id.as_ref()),
        },
        None,
        None,
        &channel,
        false,
    )
    .await
    .ok();
    EventV1::ChannelCreate(channel.into()).p(user.id.clone()).await;
    Ok(())
}

/// Take a person out of the team chat (nothing when they are not in it).
/// `by`: who removed them, `None` when they left.
pub async fn team_chat_remove(
    db: &Database,
    team: &Team,
    user: &User,
    by: Option<&str>,
) -> Result<()> {
    let Some(chat) = &team.chat else {
        return Ok(());
    };
    let Ok(channel) = db.fetch_channel(chat).await else {
        return Ok(());
    };
    if !channel.contains_user(&user.id) {
        return Ok(());
    }
    db.remove_user_from_group(chat, &user.id).await?;
    EventV1::ChannelGroupLeave {
        id: chat.clone(),
        user: user.id.clone(),
    }
    .p(chat.clone())
    .await;
    match by {
        Some(by) => SystemMessage::UserRemove {
            id: user.id.clone(),
            by: by.to_string(),
        },
        None => SystemMessage::UserLeft {
            id: user.id.clone(),
        },
    }
    .into_message(chat.clone())
    .send(
        db,
        None,
        MessageAuthor::System {
            username: &user.username,
            avatar: user.avatar.as_ref().map(|file| file.id.as_ref()),
        },
        None,
        None,
        &channel,
        false,
    )
    .await
    .ok();
    Ok(())
}

/// The new captain owns the team chat
async fn team_chat_owner(db: &Database, team: &Team, captain: &str) -> Result<()> {
    let Some(chat) = &team.chat else {
        return Ok(());
    };
    let Ok(mut channel) = db.fetch_channel(chat).await else {
        return Ok(());
    };
    channel
        .update(
            db,
            PartialChannel {
                owner: Some(captain.to_string()),
                ..Default::default()
            },
            vec![],
        )
        .await
}

/// Refuse a change to a team chat through the group routes: its people
/// follow the team's roster
pub async fn refuse_team_chat(db: &Database, channel: &Channel) -> Result<()> {
    if matches!(channel, Channel::Group { .. }) && db.fetch_team_by_chat(channel.id()).await?.is_some() {
        return Err(create_error!(TeamConflict {
            reason: "team_chat".to_string()
        }));
    }
    Ok(())
}

// ----- joining and leaving -----------------------------------------------------

/// How many teams a person may be in
pub async fn teams_per_user() -> usize {
    team_free_limits().await.size("teams_per_user").max(1)
}

/// Refuse when the person is already in as many teams as allowed
pub async fn check_team_slots(db: &Database, user: &str) -> Result<()> {
    team_slots(db, user, 0).await
}

/// [check_team_slots], not counting `joined` memberships just written (the
/// check again after the write: two joins at once)
pub async fn team_slots(db: &Database, user: &str, joined: usize) -> Result<()> {
    let max = teams_per_user().await;
    let count = db
        .fetch_user_team_memberships(user)
        .await?
        .len()
        .saturating_sub(joined);
    if count >= max {
        return Err(create_error!(TooManyTeams { max }));
    }
    Ok(())
}

/// Refuse when the team cannot take one more member at its level. A team
/// over the cap (it lost a level) keeps its people but adds nobody.
pub async fn check_team_room(db: &Database, team: &Team) -> Result<()> {
    team_room(db, team, 0).await
}

/// [check_team_room], not counting `joined` memberships just written
async fn team_room(db: &Database, team: &Team, joined: usize) -> Result<()> {
    let max = team_plan(team).await.limits.size("team_members");
    let count = db
        .fetch_team_memberships(&team.id)
        .await?
        .len()
        .saturating_sub(joined);
    if count >= max {
        let wanted = count + 1;
        return Err(refuse_by_level(
            "team_members",
            |l| l.size("team_members") >= wanted,
            create_error!(TeamFull { max }),
        )
        .await);
    }
    Ok(())
}

/// Add a person to a team as a member: the slots and room checks, the
/// membership, the chat and the events. `by`: who let them in.
pub async fn join_team(db: &Database, team: &Team, user: &User, by: &str) -> Result<TeamMembership> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    if db.fetch_team_membership(&team.id, &user.id).await.is_ok() {
        return Err(create_error!(TeamConflict {
            reason: "already_member".to_string()
        }));
    }
    check_team_slots(db, &user.id).await?;
    check_team_room(db, team).await?;

    let membership = TeamMembership::new(&team.id, &user.id, TeamRole::Member);
    db.save_team_membership(&membership).await?;
    // two joins at once may both have passed the checks: counted again with
    // this membership, the one over a limit is taken back
    let recheck = match team_slots(db, &user.id, 1).await {
        Ok(()) => team_room(db, team, 1).await,
        Err(error) => Err(error),
    };
    if let Err(error) = recheck {
        db.delete_team_membership(&team.id, &user.id).await?;
        db.refresh_team_member_count(&team.id).await?;
        return Err(error);
    }
    db.refresh_team_member_count(&team.id).await?;
    close_requests_of_member(db, &team.id, &user.id).await?;
    team_chat_add(db, team, user, by).await?;
    announce_member(
        db,
        &team.id,
        &user.id,
        Some(membership.clone().into()),
        &[],
    )
    .await?;
    // everyone sees the new count; the newcomer gets the team as a member
    let team = db.fetch_team(&team.id).await?;
    announce_team(db, &team).await?;
    Ok(membership)
}

/// Someone who just joined has nothing left to ask or answer: their other
/// open requests with this team (an invite while their application was
/// accepted, or the other way round) are withdrawn, and the people they
/// concern are told
async fn close_requests_of_member(db: &Database, team: &str, user: &str) -> Result<()> {
    let now = Timestamp::now_utc();
    for mut request in db
        .fetch_user_team_requests(user, v0::TeamRequestStatus::Pending)
        .await?
        .into_iter()
        .filter(|request| request.team == team)
    {
        if db
            .decide_team_request(&request.id, v0::TeamRequestStatus::Withdrawn, None, now)
            .await?
        {
            request.status = v0::TeamRequestStatus::Withdrawn;
            request.decided_at = Some(now);
            announce_request(db, &request).await?;
        }
    }
    Ok(())
}

/// Take a person out of a team: the membership, their tag, their Wings on
/// it (back to unplaced), the chat and the events. The captain cannot leave
/// this way (hand over or disband first). `by`: who removed them, `None`
/// when they left.
pub async fn leave_team(db: &Database, team: &Team, user: &User, by: Option<&str>) -> Result<()> {
    let membership = db.fetch_team_membership(&team.id, &user.id).await?;
    if membership.role == TeamRole::Captain {
        return Err(create_error!(TeamConflict {
            reason: "captain_must_hand_over".to_string()
        }));
    }
    db.delete_team_membership(&team.id, &user.id).await?;
    db.refresh_team_member_count(&team.id).await?;
    clear_shown_team(db, user, &team.id).await?;
    db.unplace_supercharges_from_team(&team.id, Some(&user.id))
        .await?;
    sync_team_wings(db, &team.id).await?;
    team_chat_remove(db, team, user, by).await?;
    announce_member(db, &team.id, &user.id, None, std::slice::from_ref(&user.id)).await?;
    let team = db.fetch_team(&team.id).await?;
    announce_team(db, &team).await?;
    Ok(())
}

/// Make `to` (a member) the captain; the old captain becomes a co-captain
/// (even past the co-captain cap: nothing is taken from anyone).
pub async fn hand_over_captaincy(db: &Database, team: &mut Team, to: &str) -> Result<()> {
    let target = db.fetch_team_membership(&team.id, to).await.map_err(|_| {
        create_error!(TeamConflict {
            reason: "not_member".to_string()
        })
    })?;
    if target.role == TeamRole::Captain {
        return Err(create_error!(TeamConflict {
            reason: "already_captain".to_string()
        }));
    }
    let new_captain = db.fetch_user(to).await?;
    if new_captain.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let old = team.captain.clone();
    let before = team.clone();
    db.set_team_role(&team.id, to, TeamRole::Captain).await?;
    db.set_team_role(&team.id, &old, TeamRole::CoCaptain).await?;
    team.captain = to.to_string();
    team.updated_at = Timestamp::now_utc();
    save_team_changes(db, &before, team).await?;
    team_chat_owner(db, team, to).await?;
    for (user, role) in [(to, TeamRole::Captain), (old.as_str(), TeamRole::CoCaptain)] {
        let membership = db.fetch_team_membership(&team.id, user).await?;
        debug_assert_eq!(membership.role, role);
        announce_member(db, &team.id, user, Some(membership.into()), &[]).await?;
    }
    announce_team(db, team).await?;
    Ok(())
}

/// End a team: its chat, everyone's tag, its pending requests, its files
/// and the team itself; the Wings on it go back to their owners, unplaced.
/// Members are told with `TeamDelete`.
pub async fn disband_team(db: &Database, team: &Team) -> Result<()> {
    let members = db.fetch_team_memberships(&team.id).await?;
    let ids: Vec<String> = members.iter().map(|m| m.id.user.clone()).collect();
    for user in db.fetch_users(&ids).await? {
        clear_shown_team(db, &user, &team.id).await?;
    }
    db.withdraw_team_requests(Some(&team.id), None).await?;
    db.unplace_supercharges_from_team(&team.id, None).await?;
    if let Some(chat) = &team.chat {
        if let Ok(channel) = db.fetch_channel(chat).await {
            channel.delete(db).await?;
        }
    }
    for file in team.logo.iter().chain(team.banner.iter()) {
        db.mark_attachment_as_deleted(&file.id).await.ok();
    }
    db.delete_team(&team.id).await?;
    EventV1::TeamDelete {
        id: team.id.clone(),
    }
    .private_broadcast(ids)
    .await;
    Ok(())
}

/// A closed account leaves every team. A team it captained goes to its
/// longest-standing co-captain, else its longest-standing member; with
/// nobody left the team ends.
pub async fn leave_all_teams(db: &Database, user: &User) -> Result<()> {
    db.withdraw_team_requests(None, Some(&user.id)).await?;
    for membership in db.fetch_user_team_memberships(&user.id).await? {
        let Ok(mut team) = db.fetch_team(&membership.id.team).await else {
            db.delete_team_membership(&membership.id.team, &user.id).await?;
            continue;
        };
        if membership.role == TeamRole::Captain {
            let others: Vec<TeamMembership> = db
                .fetch_team_memberships(&team.id)
                .await?
                .into_iter()
                .filter(|m| m.id.user != user.id)
                .collect();
            let next = others
                .iter()
                .find(|m| m.role == TeamRole::CoCaptain)
                .or_else(|| others.first())
                .map(|m| m.id.user.clone());
            match next {
                Some(next) => hand_over_captaincy(db, &mut team, &next).await?,
                None => {
                    disband_team(db, &team).await?;
                    continue;
                }
            }
        }
        leave_team(db, &team, user, None).await?;
    }
    Ok(())
}

// ----- the tag beside names -----------------------------------------------------

/// The pill beside a wearer's name at the team's level: none below
/// `team_tag`; the colour only with `team_tag_colour`
pub fn team_tag_of(team: &Team, plan: &TeamPlan) -> Option<v0::TeamTag> {
    if !plan.limits.flag("team_tag") {
        return None;
    }
    Some(v0::TeamTag {
        team: team.id.clone(),
        tag: team.tag.clone(),
        badge: team.tag_badge.clone(),
        colour: team
            .tag_colour
            .clone()
            .filter(|_| plan.limits.flag("team_tag_colour")),
    })
}

/// Wear a team's tag: the choice (`shown_team`) and the pill at the team's
/// level (`team_tag`, none below it). Only a team the person is in.
pub async fn wear_team(
    db: &Database,
    user: &User,
    team: &str,
) -> Result<(v0::ShownTeam, Option<v0::TeamTag>)> {
    if db.fetch_team_membership(team, &user.id).await.is_err() {
        return Err(create_error!(TeamConflict {
            reason: "not_member".to_string()
        }));
    }
    let team = db.fetch_team(team).await?;
    let plan = team_plan(&team).await;
    Ok((
        v0::ShownTeam {
            id: team.id.clone(),
            tag: team.tag.clone(),
        },
        team_tag_of(&team, &plan),
    ))
}

/// Stop wearing a team's tag (when it was the one worn)
pub async fn clear_shown_team(db: &Database, user: &User, team: &str) -> Result<()> {
    let user = db.fetch_user(&user.id).await?;
    let wears = user.shown_team.as_ref().is_some_and(|shown| shown.id == team)
        || user.team_tag.as_ref().is_some_and(|tag| tag.team == team);
    if wears {
        let mut user = user;
        user.update(
            db,
            PartialUser::default(),
            vec![crate::FieldsUser::ShownTeam, crate::FieldsUser::TeamTag],
        )
        .await?;
    }
    Ok(())
}

/// The team's tag, badge, colour or level changed: every member wearing it
/// gets the new copy (and loses the pill below `team_tag`). Notes the level
/// the copies are for, so the billing worker knows when to do it again.
pub async fn refresh_team_tags(db: &Database, team: &Team) -> Result<()> {
    let plan = team_plan(team).await;
    let shown = v0::ShownTeam {
        id: team.id.clone(),
        tag: team.tag.clone(),
    };
    let pill = team_tag_of(team, &plan);
    let ids = team_member_ids(db, &team.id).await?;
    for mut user in db.fetch_users(&ids).await? {
        if !user.shown_team.as_ref().is_some_and(|s| s.id == team.id) {
            continue;
        }
        let mut partial = PartialUser::default();
        let mut remove = vec![];
        if user.shown_team.as_ref() != Some(&shown) {
            partial.shown_team = Some(shown.clone());
        }
        if user.team_tag != pill {
            match &pill {
                Some(pill) => partial.team_tag = Some(pill.clone()),
                None => remove.push(crate::FieldsUser::TeamTag),
            }
        }
        if partial != PartialUser::default() || !remove.is_empty() {
            user.update(db, partial, remove).await?;
        }
    }
    if team.tag_level != Some(plan.level as u32) {
        db.set_team_tag_level(&team.id, plan.level as u32).await?;
    }
    Ok(())
}

/// Rewrite the worn tags of every team whose level changed since they were
/// written: a recount, or the store opening or closing (the billing worker
/// runs this every minute)
pub async fn reconcile_team_tags(db: &Database) -> Result<()> {
    static HOMES_CHECKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let swept = if HOMES_CHECKED.swap(true, std::sync::atomic::Ordering::SeqCst) {
        Ok(())
    } else {
        forget_gone_homes(db).await
    };
    if let Err(error) = swept {
        // tried again on the next start
        log::warn!("teams with a deleted home not checked: {:?}", error.error_type);
    }
    let config = config().await;
    let billing = &config.features.billing;
    let teams = &config.features.teams;
    let top = teams.top_level(billing) as u32;
    let all_at = if !billing.available() && teams.level_3_when_store_closed {
        Some(top)
    } else if !billing.perks_on() {
        Some(0)
    } else {
        None
    };
    for team in db.fetch_teams_to_retag(all_at, top).await? {
        // Wings counted under older thresholds: count again (which writes
        // the level and the tags), else only the tags
        let wings = team.wings.clone().unwrap_or_default();
        if all_at.is_none() && wings.level != teams.level_for(billing, wings.count as usize) as u32 {
            sync_team_wings(db, &team.id).await?;
        } else {
            refresh_team_tags(db, &team).await?;
        }
    }
    Ok(())
}

// ----- tournaments (proposal 0006) -----------------------------------------------

/// The check tournament registration calls before it takes a team's roster:
/// every player (roster and substitutes) is a member of the team, nobody is
/// named twice, and the one registering is its captain or a co-captain.
/// Tournament rules (team size, eligibility, server membership, account
/// age) are the tournament's own checks on top.
///
/// Errors: `NotFound` (no such team), `TeamRoleRequired { role: "CoCaptain" }`,
/// `TeamConflict { reason: "not_member" | "duplicate" | "empty" }`.
pub async fn check_team_roster(
    db: &Database,
    team: &str,
    registering: &str,
    roster: &[String],
    subs: &[String],
) -> Result<Team> {
    let team = db.fetch_team(team).await?;
    let by = db
        .fetch_team_membership(&team.id, registering)
        .await
        .map_err(|_| create_error!(NotFound))?;
    if !by.leads() {
        return Err(create_error!(TeamRoleRequired {
            role: "CoCaptain".to_string()
        }));
    }
    if roster.is_empty() {
        return Err(create_error!(TeamConflict {
            reason: "empty".to_string()
        }));
    }
    let members: Vec<String> = team_member_ids(db, &team.id).await?;
    let mut seen: Vec<&String> = Vec::new();
    for player in roster.iter().chain(subs.iter()) {
        if seen.contains(&player) {
            return Err(create_error!(TeamConflict {
                reason: "duplicate".to_string()
            }));
        }
        if !members.contains(player) {
            return Err(create_error!(TeamConflict {
                reason: "not_member".to_string()
            }));
        }
        seen.push(player);
    }
    Ok(team)
}

/// What tournaments write when a team finishes one: the record, and a
/// trophy for a podium place (`trophy` with the tournament's and server's
/// names as they are now). Members are told with `TeamUpdate`. A team that
/// no longer exists is skipped.
pub async fn record_team_result(
    db: &Database,
    team: &str,
    matches_won: u32,
    matches_lost: u32,
    trophy: Option<v0::TeamTrophy>,
) -> Result<()> {
    let Ok(mut team) = db.fetch_team(team).await else {
        return Ok(());
    };
    let before = team.clone();
    team.record.tournaments += 1;
    team.record.matches_won += matches_won;
    team.record.matches_lost += matches_lost;
    if let Some(trophy) = trophy {
        if trophy.placed == 1 {
            team.record.wins += 1;
        }
        team.trophies.push(trophy);
    }
    team.updated_at = Timestamp::now_utc();
    save_team_changes(db, &before, &team).await?;
    announce_team(db, &db.fetch_team(&team.id).await?).await
}

// ----- push notifications ----------------------------------------------------------

/// Which push a team request sends
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamPush {
    /// To the person invited
    Invited,
    /// To the applicant
    Accepted,
    /// To the applicant
    Refused,
}

/// Title and text of a team push in the person's language (`ar`, `de`,
/// else English)
pub fn team_push_text(kind: TeamPush, locale: Option<&str>, team: &str, tag: &str) -> (String, String) {
    let lang = locale
        .and_then(|l| l.split(['-', '_']).next())
        .unwrap_or("en")
        .to_ascii_lowercase();
    let title = format!("{team} [{tag}]");
    let body = match (kind, lang.as_str()) {
        (TeamPush::Invited, "ar") => "دعاك الفريق للانضمام إليه.",
        (TeamPush::Invited, "de") => "Das Team hat dich eingeladen.",
        (TeamPush::Invited, _) => "The team invited you to join.",
        (TeamPush::Accepted, "ar") => "قُبل طلب انضمامك. أنت الآن في الفريق.",
        (TeamPush::Accepted, "de") => "Deine Bewerbung wurde angenommen. Du bist jetzt im Team.",
        (TeamPush::Accepted, _) => "Your application was accepted. You are in the team now.",
        (TeamPush::Refused, "ar") => "لم يُقبل طلب انضمامك هذه المرة.",
        (TeamPush::Refused, "de") => "Deine Bewerbung wurde diesmal nicht angenommen.",
        (TeamPush::Refused, _) => "Your application was not accepted this time.",
    };
    (title, body.to_string())
}

/// Send a team push to `user` (best effort: a push that fails to queue is
/// dropped, the request itself stands). A click opens `/team/<id>`.
pub async fn push_team_request(amqp: &crate::AMQP, user: &User, team: &Team, kind: TeamPush) {
    if user.bot.is_some() {
        return;
    }
    let (title, body) = team_push_text(kind, user.locale.as_deref(), &team.name, &team.tag);
    let autumn = config().await.hosts.autumn.trim_end_matches('/').to_string();
    let icon = team
        .logo
        .as_ref()
        .map(|logo| format!("{autumn}/icons/{}", logo.id));
    let _ = amqp
        .generic_message(user, title, body, icon, None, Some(format!("/team/{}", team.id)))
        .await;
}

/// The message an invited person gets from the Zrzur account, in their
/// language (the seven languages of the app, else English)
pub fn team_invite_text(locale: Option<&str>, by: &str, team: &str, tag: &str, link: &str) -> String {
    let lang = locale
        .and_then(|l| l.split(['-', '_']).next())
        .unwrap_or("en")
        .to_ascii_lowercase();
    match lang.as_str() {
        "ar" => format!("دعاك {by} للانضمام إلى الفريق {team} [{tag}].\nافتح الدعوة لتقبلها أو ترفضها: {link}"),
        "de" => format!(
            "{by} hat dich in das Team {team} [{tag}] eingeladen.\nÖffne die Einladung, um sie anzunehmen oder abzulehnen: {link}"
        ),
        "fr" => format!(
            "{by} t’a invité à rejoindre l’équipe {team} [{tag}].\nOuvre l’invitation pour l’accepter ou la refuser : {link}"
        ),
        "es" => format!(
            "{by} te ha invitado al equipo {team} [{tag}].\nAbre la invitación para aceptarla o rechazarla: {link}"
        ),
        "ru" => format!(
            "{by} приглашает вас в команду {team} [{tag}].\nОткройте приглашение, чтобы принять или отклонить его: {link}"
        ),
        "zh" => format!("{by} 邀请你加入战队 {team} [{tag}]。\n打开邀请即可接受或拒绝：{link}"),
        _ => format!("{by} invited you to the team {team} [{tag}].\nOpen the invite to accept or decline it: {link}"),
    }
}

/// Tell the person invited in their private messages, from the Zrzur
/// account, so the invite waits there until they answer (owner,
/// 2026-12-09: a notice alone was easy to miss). The message arrives like
/// any message, with its push notification; only when it cannot be sent
/// does the team push go out instead. Best effort: the invite stands.
pub async fn send_team_invite(db: &Database, amqp: &crate::AMQP, invited: &User, team: &Team, by: &User) {
    if invited.bot.is_some() {
        return;
    }
    let app = config().await.hosts.app.trim_end_matches('/').to_string();
    let link = format!("{app}/team/{}", team.id);
    let name = by.display_name.clone().unwrap_or_else(|| by.username.clone());
    let content = team_invite_text(invited.locale.as_deref(), &name, &team.name, &team.tag, &link);
    if let Err(error) =
        crate::send_official_message(db, Some(amqp), crate::OfficialAccount::Zrzur, &invited.id, content)
            .await
    {
        log::warn!("team invite message not sent: {:?}", error.error_type);
        push_team_request(amqp, invited, team, TeamPush::Invited).await;
    }
}

#[cfg(test)]
mod push_tests {
    use super::{team_push_text, TeamPush};

    #[test]
    fn team_pushes_speak_the_persons_language() {
        let (title, body) = team_push_text(TeamPush::Invited, Some("ar"), "Desert Falcons", "FAL");
        assert_eq!(title, "Desert Falcons [FAL]");
        assert!(body.contains("الفريق"));
        let (_, body) = team_push_text(TeamPush::Accepted, Some("de-AT"), "X", "XX");
        assert!(body.contains("angenommen"));
        let (_, body) = team_push_text(TeamPush::Refused, None, "X", "XX");
        assert_eq!(body, "Your application was not accepted this time.");
        let (_, body) = team_push_text(TeamPush::Refused, Some("fr"), "X", "XX");
        assert!(body.starts_with("Your application"));
    }

    #[test]
    fn team_invites_speak_the_persons_language() {
        use super::team_invite_text;
        let link = "https://app.example/team/T";
        for (locale, word) in [
            (Some("ar"), "الفريق"),
            (Some("de-AT"), "eingeladen"),
            (Some("fr"), "équipe"),
            (Some("es"), "equipo"),
            (Some("ru"), "команду"),
            (Some("zh-Hans"), "战队"),
            (None, "invited you"),
        ] {
            let text = team_invite_text(locale, "Maher", "Desert Falcons", "FAL", link);
            assert!(text.contains(word), "{locale:?}: {text}");
            assert!(text.contains("Desert Falcons [FAL]"), "{locale:?}");
            assert!(text.ends_with(link), "{locale:?}");
        }
    }
}
