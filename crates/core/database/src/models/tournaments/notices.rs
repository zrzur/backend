//! Tournament notices that reach a person's phone: check-in, the start,
//! a place won or lost, a call for a match, a dispute, a changed time, a
//! tournament called off, a team invitation.
//!
//! A notice is a system message that mentions the people concerned (a
//! mention is what pushes), posted in the match room or the tournament's
//! announcement channel. Who is mentioned: members of the server (who left
//! or was banned is not; a timed-out member still is, they keep their
//! entry) who can see that channel; never the whole server (no
//! `@everyone`, no role). One message mentions at most
//! `MAX_NOTICE_MENTIONS` people; the others concerned (up to
//! `MAX_NOTICE_PUSHES`) get the same push without being mentioned. A
//! tournament without an announcement channel gives each of them a push of
//! its own instead, the way a team invitation reaches a person.

use std::collections::HashSet;

use revolt_models::v0::{self, MessageAuthor, Tournament, TournamentParticipant};

use crate::util::bulk_permissions::BulkDatabasePermissionQuery;
use crate::{Channel, Database, SystemMessage, User};

/// People one notice message mentions at most
pub const MAX_NOTICE_MENTIONS: usize = 100;
/// People one notice reaches at most (mentioned or pushed)
pub const MAX_NOTICE_PUSHES: usize = 2000;

/// The people of these entries, each once, in order
pub fn members_of<'a>(entries: impl IntoIterator<Item = &'a TournamentParticipant>) -> Vec<String> {
    unique(
        entries
            .into_iter()
            .flat_map(|p| p.members.iter().cloned())
            .collect(),
    )
}

fn unique(people: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    people
        .into_iter()
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

/// Where a tournament's page opens (the web client's route)
pub fn tournament_url(t: &Tournament) -> String {
    format!("/server/{}/tournaments/{}", t.server, t.id)
}

/// The tournament's announcement channel, while it is a channel of its
/// server
pub async fn announce_room(db: &Database, t: &Tournament) -> Option<Channel> {
    let id = t.announce_channel.as_ref()?;
    let channel = db.fetch_channel(id).await.ok()?;
    (channel.server() == Some(t.server.as_str())).then_some(channel)
}

/// Who of `people` may be mentioned in `channel`: members of the server who
/// can see it
async fn who_can_see(
    db: &Database,
    server: &str,
    channel: &Channel,
    people: Vec<String>,
) -> Vec<String> {
    let people = unique(people);
    if people.is_empty() {
        return vec![];
    }
    let Ok(found) = db.fetch_server(server).await else {
        return vec![];
    };
    let mut out = vec![];
    for chunk in people.chunks(500) {
        let Ok(members) = db.fetch_members(server, chunk).await else {
            continue;
        };
        if members.is_empty() {
            continue;
        }
        let seeing = BulkDatabasePermissionQuery::new(db, found.clone())
            .channel(channel)
            .members(&members)
            .members_can_see_channel()
            .await;
        out.extend(
            chunk
                .iter()
                .filter(|user| seeing.get(*user).copied().unwrap_or(false))
                .cloned(),
        );
        if out.len() >= MAX_NOTICE_PUSHES {
            break;
        }
    }
    out.truncate(MAX_NOTICE_PUSHES);
    out
}

fn zrzur() -> MessageAuthor<'static> {
    MessageAuthor::System {
        username: "Zrzur",
        avatar: None,
    }
}

/// Post a notice in `channel`, mentioning those of `people` who may be
/// mentioned there (see the module). False when nothing was posted.
pub async fn post_notice(
    db: &Database,
    t: &Tournament,
    channel: &Channel,
    notice: SystemMessage,
    people: Vec<String>,
) -> bool {
    let mut mentioned = who_can_see(db, &t.server, channel, people).await;
    let rest = if mentioned.len() > MAX_NOTICE_MENTIONS {
        mentioned.split_off(MAX_NOTICE_MENTIONS)
    } else {
        vec![]
    };
    let mut message = notice.into_message(channel.id().to_string());
    if !mentioned.is_empty() {
        message.mentions = Some(mentioned.clone());
    }
    if let Err(error) = message
        .send(db, None, zrzur(), None, None, channel, false)
        .await
    {
        log::warn!("tournament notice {}: {error:?}", t.id);
        return false;
    }
    sent_tournament_notices::note(&t.id, &message, &mentioned, &rest);
    if !rest.is_empty() {
        if let Some(amqp) = crate::amqp::try_get_amqp() {
            let push = v0::PushNotification::from(
                message.into_model(None, None),
                Some(zrzur()),
                channel.clone().into(),
            )
            .await;
            if let Err(error) = amqp.message_sent(rest, push).await {
                log::warn!("tournament notice pushes {}: {error:?}", t.id);
            }
        }
    }
    true
}

/// Tell people about their tournament: in its announcement channel,
/// mentioning them; without one, a push each
pub async fn tell(db: &Database, t: &Tournament, notice: SystemMessage, people: Vec<String>) {
    let people = unique(people);
    if people.is_empty() {
        return;
    }
    if let Some(channel) = announce_room(db, t).await {
        post_notice(db, t, &channel, notice, people).await;
        return;
    }
    let body = String::from(v0::SystemMessage::from(notice));
    let mut told = 0;
    for chunk in people.chunks(500) {
        // who left the server or was banned is not told
        let Ok(members) = db.fetch_members(&t.server, chunk).await else {
            continue;
        };
        for member in members {
            if told >= MAX_NOTICE_PUSHES {
                return;
            }
            if let Ok(user) = db.fetch_user(&member.id.user).await {
                push_to(&user, t, t.name.clone(), body.clone()).await;
                told += 1;
            }
        }
    }
}

/// A push of its own to one person; a click opens the tournament
pub async fn push_to(user: &User, t: &Tournament, title: String, body: String) {
    if user.bot.is_some() {
        return;
    }
    sent_tournament_notices::note_push(&t.id, &user.id, &body);
    let Some(amqp) = crate::amqp::try_get_amqp() else {
        return;
    };
    if let Err(error) = amqp
        .generic_message(user, title, body, None, None, Some(tournament_url(t)))
        .await
    {
        log::warn!("tournament push {} to {}: {error:?}", t.id, user.id);
    }
}

/// Seconds a person is not pushed again about invitations to teams of the
/// same tournament (90 days)
const INVITE_PUSH_WINDOW: usize = 90 * 24 * 60 * 60;

/// Whether this is the first invitation push for this person in this
/// tournament (it counts as sent). When Redis is unreachable: yes.
pub async fn first_invite_push(tournament: &str, user: &str) -> bool {
    use redis_kiss::redis::{ExistenceCheck, SetExpiry, SetOptions};
    let Ok(redis) = redis_kiss::get_connection().await else {
        return true;
    };
    let mut redis = redis.into_inner();
    let first: std::result::Result<Option<String>, _> = redis_kiss::AsyncCommands::set_options(
        &mut redis,
        format!("tournament:invite_push:{tournament}:{user}"),
        1,
        SetOptions::default()
            .conditional_set(ExistenceCheck::NX)
            .with_expiration(SetExpiry::EX(INVITE_PUSH_WINDOW)),
    )
    .await;
    !matches!(first, Ok(None))
}

/// The push a person invited to a tournament team gets, in their language
pub fn invite_push_text(locale: Option<&str>, team: &str) -> String {
    let lang = locale
        .and_then(|l| l.split(['-', '_']).next())
        .unwrap_or("en")
        .to_ascii_lowercase();
    match lang.as_str() {
        "ar" => format!("دعاك فريق {team} للعب معه في هذه البطولة."),
        "de" => format!("{team} hat dich eingeladen, in diesem Turnier mitzuspielen."),
        "fr" => format!("{team} t'invite à jouer dans ce tournoi."),
        "es" => format!("{team} te invitó a jugar en este torneo."),
        "ru" => format!("Команда {team} приглашает тебя сыграть в этом турнире."),
        "zh" => format!("{team} 邀请你参加这场锦标赛。"),
        _ => format!("{team} invited you to play in this tournament."),
    }
}

/// The notices that went out, kept for tests (a push leaves the process
/// through the queue and cannot be read back)
pub mod sent_tournament_notices {
    use crate::Message;

    /// A notice: the tournament, the push text, who was mentioned, who got
    /// the push without a mention (or a push of their own)
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SentNotice {
        pub tournament: String,
        pub body: String,
        pub mentioned: Vec<String>,
        pub pushed: Vec<String>,
    }

    #[cfg(any(test, feature = "test-utils"))]
    static SENT: std::sync::Mutex<Vec<SentNotice>> = std::sync::Mutex::new(Vec::new());

    #[allow(unused_variables)]
    pub(super) fn note(tournament: &str, message: &Message, mentioned: &[String], rest: &[String]) {
        #[cfg(any(test, feature = "test-utils"))]
        if let Some(system) = &message.system {
            SENT.lock().expect("notices").push(SentNotice {
                tournament: tournament.to_string(),
                body: String::from(revolt_models::v0::SystemMessage::from(system.clone())),
                mentioned: mentioned.to_vec(),
                pushed: rest.to_vec(),
            });
        }
    }

    #[allow(unused_variables)]
    pub(super) fn note_push(tournament: &str, user: &str, body: &str) {
        #[cfg(any(test, feature = "test-utils"))]
        SENT.lock().expect("notices").push(SentNotice {
            tournament: tournament.to_string(),
            body: body.to_string(),
            mentioned: vec![],
            pushed: vec![user.to_string()],
        });
    }

    /// The notices of one tournament so far, oldest first
    #[cfg(any(test, feature = "test-utils"))]
    pub fn of(tournament: &str) -> Vec<SentNotice> {
        SENT.lock()
            .expect("notices")
            .iter()
            .filter(|n| n.tournament == tournament)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::invite_push_text;

    #[test]
    fn the_invitation_speaks_the_persons_language() {
        assert!(invite_push_text(Some("ar"), "X").contains("البطولة"));
        assert!(invite_push_text(Some("de-AT"), "X").contains("Turnier"));
        assert!(invite_push_text(Some("zh-Hans"), "X").contains("锦标赛"));
        assert_eq!(
            invite_push_text(None, "Falcons"),
            "Falcons invited you to play in this tournament."
        );
        assert!(invite_push_text(Some("pt"), "X").starts_with("X invited"));
    }
}
