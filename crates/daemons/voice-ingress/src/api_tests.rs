//! Joins with a token that was given out before something changed, and people
//! who have to go while the voice server does not answer.
use std::sync::{Arc, Mutex};

use livekit_protocol::{ParticipantInfo, Room};
use redis_kiss::{redis::cmd, AsyncCommands};
use revolt_database::{
    voice::{
        clear_voice_reentry, delete_voice_channel, delete_voice_state, finish_closing,
        get_channel_voice_state, get_user_voice_channels, is_voice_removal_waiting,
        note_moved_in, remove_user_from_server_voice, run_voice_removals, set_channel_node,
        sync_user_voice_permissions, update_voice_state,
    },
    DatabaseInfo, Member, PartialMember, RemovalIntention, Server as Community, User,
};
use revolt_models::v0::PartialUserVoiceState;
use revolt_permissions::{ChannelPermission, OverrideField};

use super::*;
use crate::test_support::{bot_of, community, join, person, voice_room, voice_server, Server};

struct World {
    voice: Arc<Mutex<Server>>,
    node: String,
    client: VoiceClient,
    db: Database,
    amqp: AMQP,
    owner: User,
    community: Community,
}

async fn world() -> World {
    // before anything that says something to the clients
    let amqp = AMQP::new_auto().await;
    let db = DatabaseInfo::Test("voice_joins".into()).connect().await.unwrap();
    let (voice, node, client) = voice_server().await;
    let owner = person(&db, None).await;
    let community = community(&db, &owner).await;
    World { voice, node, client, db, amqp, owner, community }
}

impl World {
    async fn room(&self, max_users: Option<usize>) -> Channel {
        let channel = voice_room(&self.db, &self.community, max_users).await;
        set_channel_node(channel.id(), &self.node).await.unwrap();
        channel
    }

    async fn member(&self) -> (User, Member) {
        let user = person(&self.db, None).await;
        let member = join(&self.db, &self.community, &user).await;
        (user, member)
    }

    /// They connect, and the voice server says so
    async fn connects(&self, user: &User, room: &Channel) {
        let sid = self.voice.lock().unwrap().enter_at(room.id(), &user.id, now_millis());
        let event = WebhookEvent {
            event: "participant_joined".to_string(),
            room: Some(Room { name: room.id().to_string(), ..Default::default() }),
            participant: Some(ParticipantInfo {
                sid,
                identity: user.id.clone(),
                ..Default::default()
            }),
            created_at: now_millis() / 1000,
            ..Default::default()
        };
        handle(&self.db, &self.client, &self.amqp, &self.node, event).await.unwrap();
    }

    fn inside(&self, user: &User, room: &Channel) -> bool {
        self.voice.lock().unwrap().inside(room.id(), &user.id)
    }

    /// In the room and listed, or neither
    async fn sits(&self, user: &User, room: &Channel) -> bool {
        let listed = get_voice_state(&UserVoiceChannel::from_channel(room), &user.id).await.unwrap().is_some();
        assert_eq!(listed, self.inside(user, room), "seen exactly when there");
        listed
    }

    /// voice-ingress goes on until nobody is waiting (other tests share the list)
    async fn removals(&self, user: &User, rooms: &[&Channel]) {
        for _ in 0..200 {
            run_voice_removals(&self.client).await.unwrap();
            let mut waiting = false;
            for room in rooms {
                waiting |= is_voice_removal_waiting(room.id(), &user.id).await.unwrap();
            }
            if !waiting {
                return;
            }
            rocket::tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        panic!("still waiting");
    }
}

#[rocket::async_test]
async fn a_bot_in_two_rooms_is_banned_out_of_both() {
    let w = world().await;
    let (_, bot) = bot_of(&w.db, &w.owner, &w.community).await;
    let (one, two) = (w.room(None).await, w.room(None).await);
    w.connects(&bot, &one).await;
    w.connects(&bot, &two).await;
    assert!(w.sits(&bot, &one).await && w.sits(&bot, &two).await);

    let member = w.db.fetch_member(&w.community.id, &bot.id).await.unwrap();
    member.remove(&w.db, &w.community, RemovalIntention::Ban, true).await.unwrap();
    remove_user_from_server_voice(&w.client, &w.community.id, &bot.id).await.unwrap();
    assert!(!w.sits(&bot, &one).await && !w.sits(&bot, &two).await);
    assert!(!is_voice_removal_waiting(one.id(), &bot.id).await.unwrap(), "done, nothing left to do");

    // the tokens it still holds
    w.connects(&bot, &one).await;
    w.connects(&bot, &two).await;
    assert!(!w.sits(&bot, &one).await && !w.sits(&bot, &two).await);
}

#[rocket::async_test]
async fn a_member_removed_from_anywhere_leaves_every_call() {
    let w = world().await;
    let (_, bot) = bot_of(&w.db, &w.owner, &w.community).await;
    let (one, two) = (w.room(None).await, w.room(None).await);
    w.connects(&bot, &one).await;
    w.connects(&bot, &two).await;
    // no voice client here: an app uninstalled, a team left
    let member = w.db.fetch_member(&w.community.id, &bot.id).await.unwrap();
    member.remove(&w.db, &w.community, RemovalIntention::Kick, true).await.unwrap();
    w.removals(&bot, &[&one, &two]).await;
    assert!(!w.inside(&bot, &one) && !w.inside(&bot, &two));
}

#[rocket::async_test]
async fn the_seat_in_one_room_does_not_hang_on_the_other() {
    let w = world().await;
    let (_, bot) = bot_of(&w.db, &w.owner, &w.community).await;
    let (one, two) = (w.room(None).await, w.room(None).await);
    w.connects(&bot, &one).await;
    w.connects(&bot, &two).await;
    let (first, second) = (UserVoiceChannel::from_channel(&one), UserVoiceChannel::from_channel(&two));

    let camera = PartialUserVoiceState { camera: Some(true), ..Default::default() };
    update_voice_state(&first, &bot.id, &camera).await.unwrap();
    assert!(get_voice_state(&first, &bot.id).await.unwrap().unwrap().camera);
    assert!(!get_voice_state(&second, &bot.id).await.unwrap().unwrap().camera);

    delete_voice_state(&second, &bot.id).await.unwrap();
    let listed = get_channel_voice_state(&first).await.unwrap().unwrap();
    assert!(listed.participants.iter().any(|state| state.id == bot.id && state.camera));
    assert_eq!(get_user_voice_channels(&bot.id).await.unwrap(), [first]);

    // a right taken away reaches it there
    let member = w.db.fetch_member(&w.community.id, &bot.id).await.unwrap();
    let mut room = one.clone();
    let hidden = OverrideField { a: 0, d: ChannelPermission::ViewChannel as i64 };
    room.set_member_permission(&w.db, &member.id.user, hidden).await.unwrap();
    sync_user_voice_permissions(&w.db, &w.client, &w.node, &bot, &room, Some(&w.community), None)
        .await
        .unwrap();
    assert!(!w.inside(&bot, &one));
}

#[rocket::async_test]
async fn a_removal_that_fails_is_tried_until_it_works() {
    let w = world().await;
    let (user, member) = w.member().await;
    let room = w.room(None).await;
    w.connects(&user, &room).await;
    assert!(w.sits(&user, &room).await);

    member.remove(&w.db, &w.community, RemovalIntention::Kick, true).await.unwrap();
    w.voice.lock().unwrap().failing = 2;
    // whoever kicks sees no error
    remove_user_from_server_voice(&w.client, &w.community.id, &user.id).await.unwrap();
    assert!(w.inside(&user, &room) && is_voice_removal_waiting(room.id(), &user.id).await.unwrap());

    w.removals(&user, &[&room]).await;
    assert!(!w.inside(&user, &room));
    assert_eq!(w.voice.lock().unwrap().tries, 3);
}

#[rocket::async_test]
async fn a_refused_join_is_tried_until_they_are_out() {
    let w = world().await;
    let user = person(&w.db, None).await; // no member
    let room = w.room(None).await;
    w.voice.lock().unwrap().failing = 2;
    w.connects(&user, &room).await;
    assert!(w.inside(&user, &room), "the voice server did not listen");
    w.removals(&user, &[&room]).await;
    assert!(!w.sits(&user, &room).await);
}

/// Taken out while the voice server does not listen, then let in again by
/// `join_call`; the removal still waits
async fn let_in_again() -> (World, User, Channel) {
    let w = world().await;
    let (user, _) = w.member().await;
    let room = w.room(None).await;
    w.connects(&user, &room).await;
    w.voice.lock().unwrap().failing = 1;
    remove_user_from_server_voice(&w.client, &w.community.id, &user.id).await.unwrap();
    clear_voice_reentry(room.id(), &user.id).await.unwrap();
    assert!(w.inside(&user, &room));
    assert!(is_voice_removal_waiting(room.id(), &user.id).await.unwrap(), "still to be done");
    rocket::tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    (w, user, room)
}

#[rocket::async_test]
async fn the_old_session_goes_although_they_may_come_back() {
    let (w, user, room) = let_in_again().await;
    w.removals(&user, &[&room]).await;
    assert!(!w.inside(&user, &room));
}

#[rocket::async_test]
async fn who_came_back_is_not_thrown_out_by_an_old_removal() {
    let (w, user, room) = let_in_again().await;
    w.connects(&user, &room).await;
    w.removals(&user, &[&room]).await;
    assert!(w.sits(&user, &room).await);
}

#[rocket::async_test]
async fn a_room_that_has_to_close_does_so_before_anybody_new() {
    let w = world().await;
    let ((old, _), (new, _)) = (w.member().await, w.member().await);
    let room = w.room(None).await;
    w.connects(&old, &room).await;
    w.voice.lock().unwrap().failing = 2;
    delete_voice_channel(&w.client, &UserVoiceChannel::from_channel(&room)).await.unwrap();
    assert!(w.inside(&old, &room));

    // one person being let in calls nothing off
    clear_voice_reentry(room.id(), &new.id).await.unwrap();
    assert!(is_voice_removal_waiting(room.id(), "").await.unwrap());
    // it cannot be closed: nobody comes in
    assert!(finish_closing(&w.client, room.id()).await.is_err());
    assert!(w.inside(&old, &room) && is_voice_removal_waiting(room.id(), "").await.unwrap());
    // (another test's list worker may be at it for a moment)
    for _ in 0..100 {
        if finish_closing(&w.client, room.id()).await.is_ok() {
            break;
        }
        rocket::tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!w.inside(&old, &room) && !is_voice_removal_waiting(room.id(), "").await.unwrap());

    // and the one opened after it stays
    set_channel_node(room.id(), &w.node).await.unwrap();
    w.connects(&new, &room).await;
    finish_closing(&w.client, room.id()).await.unwrap();
    assert!(w.sits(&new, &room).await);
}

#[rocket::async_test]
async fn a_move_opens_no_room_that_is_closed_to_them() {
    let w = world().await;
    let (minor, _) = w.member().await;
    let room = w.room(None).await;
    // no account here that says how old they are
    let mature = revolt_database::PartialChannel { nsfw: Some(true), ..Default::default() };
    let mut closed = room.clone();
    closed.update(&w.db, mature, vec![]).await.unwrap();
    note_moved_in(room.id(), &minor.id).await.unwrap();
    w.connects(&minor, &room).await;
    assert!(!w.sits(&minor, &room).await);
}

#[rocket::async_test]
async fn a_token_from_before_the_kick_opens_nothing() {
    let w = world().await;
    let (user, member) = w.member().await;
    let room = w.room(None).await;
    w.connects(&user, &room).await;
    member.remove(&w.db, &w.community, RemovalIntention::Kick, true).await.unwrap();
    remove_user_from_server_voice(&w.client, &w.community.id, &user.id).await.unwrap();
    w.connects(&user, &room).await;
    assert!(!w.sits(&user, &room).await);

    // a member again: the old token still does not, only a new join_call
    join(&w.db, &w.community, &user).await;
    w.connects(&user, &room).await;
    assert!(!w.sits(&user, &room).await);
    clear_voice_reentry(room.id(), &user.id).await.unwrap();
    w.connects(&user, &room).await;
    assert!(w.sits(&user, &room).await);
}

#[rocket::async_test]
async fn a_token_does_not_outlast_a_timeout() {
    let w = world().await;
    let (user, mut member) = w.member().await;
    let room = w.room(None).await;
    let timeout = Some(Timestamp::now_utc() + Duration::minutes(5));
    member.update(&w.db, PartialMember { timeout, ..Default::default() }, vec![]).await.unwrap();
    w.connects(&user, &room).await;
    assert!(!w.sits(&user, &room).await);
}

#[rocket::async_test]
async fn a_full_room_takes_only_who_was_moved_there() {
    let w = world().await;
    let room = w.room(Some(1)).await;
    let ((first, _), (second, _)) = (w.member().await, w.member().await);
    w.connects(&first, &room).await;
    w.connects(&second, &room).await;
    assert!(w.sits(&first, &room).await && !w.sits(&second, &room).await);
    note_moved_in(room.id(), &second.id).await.unwrap();
    w.connects(&second, &room).await;
    assert!(w.sits(&second, &room).await);
}

#[rocket::async_test]
async fn a_deleted_room_lets_nobody_in() {
    let w = world().await;
    let (user, _) = w.member().await;
    let room = w.room(None).await;
    w.db.delete_channel(&room).await.unwrap();
    w.connects(&user, &room).await;
    assert!(!w.sits(&user, &room).await);
}

#[rocket::async_test]
async fn a_suspended_owner_and_their_bot_leave_and_stay_out() {
    let w = world().await;
    let (mut user, _) = w.member().await;
    let (_, bot) = bot_of(&w.db, &user, &w.community).await;
    let (one, two) = (w.room(None).await, w.room(None).await);
    w.connects(&user, &one).await;
    w.connects(&bot, &one).await;
    w.connects(&bot, &two).await;
    assert!(w.sits(&user, &one).await && w.sits(&bot, &one).await && w.sits(&bot, &two).await);

    let suspended = revolt_database::PartialUser {
        flags: Some(v0::UserFlags::SuspendedUntil as i32),
        ..Default::default()
    };
    user.update(&w.db, suspended, vec![]).await.unwrap();
    w.removals(&user, &[&one]).await;
    w.removals(&bot, &[&one, &two]).await;
    assert!(!w.inside(&user, &one) && !w.inside(&bot, &one) && !w.inside(&bot, &two));

    // not only because of the note that their tokens are used up
    for (who, room) in [(&user, &one), (&bot, &one), (&bot, &two)] {
        clear_voice_reentry(room.id(), &who.id).await.unwrap();
        w.connects(who, room).await;
        assert!(!w.inside(who, room));
    }
}

/// What the version before wrote: one state for all rooms of a server
async fn sits_the_old_way(user: &User, room: &UserVoiceChannel, camera: bool) {
    let mut redis = redis_kiss::get_connection().await.unwrap().into_inner();
    let shared = format!("{}:{}", user.id, room.server_id.as_ref().unwrap());
    let _: () = redis.sadd(format!("vc_members:{}", room.id), &user.id).await.unwrap();
    let _: () = redis.sadd(format!("vc:{}", user.id), room).await.unwrap();
    let mut set = cmd("MSET");
    set.arg(&shared).arg(&room.id).arg(format!("joined_at:{shared}")).arg(now_millis() - 60_000);
    for (field, value) in [("is_publishing", true), ("is_receiving", true), ("screensharing", false), ("camera", camera)] {
        set.arg(format!("{field}:{shared}")).arg(value);
    }
    let _: () = set.query_async(&mut redis).await.unwrap();
}

#[rocket::async_test]
async fn seats_of_the_version_before_are_read_and_left() {
    let w = world().await;
    let (_, bot) = bot_of(&w.db, &w.owner, &w.community).await;
    let (one, two) = (w.room(None).await, w.room(None).await);
    let (first, second) = (UserVoiceChannel::from_channel(&one), UserVoiceChannel::from_channel(&two));
    sits_the_old_way(&bot, &first, false).await;
    sits_the_old_way(&bot, &second, true).await;
    for room in [&one, &two] {
        w.voice.lock().unwrap().enter(room.id(), &bot.id);
    }

    // the shared state speaks of the second room; the first is a seat all the same
    let state = get_voice_state(&second, &bot.id).await.unwrap().unwrap();
    assert!(state.camera && state.is_publishing);
    assert!(!get_voice_state(&first, &bot.id).await.unwrap().unwrap().camera);
    assert_eq!(get_channel_voice_state(&first).await.unwrap().unwrap().participants.len(), 1);

    // changed by this version, the rest still comes from the old state
    let camera = PartialUserVoiceState { camera: Some(false), ..Default::default() };
    update_voice_state(&second, &bot.id, &camera).await.unwrap();
    let state = get_voice_state(&second, &bot.id).await.unwrap().unwrap();
    assert!(!state.camera && state.is_publishing);

    remove_user_from_server_voice(&w.client, &w.community.id, &bot.id).await.unwrap();
    assert!(!w.sits(&bot, &one).await && !w.sits(&bot, &two).await);
    let mut redis = redis_kiss::get_connection().await.unwrap().into_inner();
    let left: Vec<String> = redis.keys(format!("*{}:*", bot.id)).await.unwrap();
    let state: Vec<&String> = left.iter().filter(|key| !key.starts_with("vc_revoked:")).collect();
    assert!(state.is_empty(), "nothing of the seats stays: {state:?}");
}

#[rocket::async_test]
async fn this_version_writes_what_the_one_before_reads() {
    let w = world().await;
    let (user, _) = w.member().await;
    let room = w.room(None).await;
    w.connects(&user, &room).await;
    let mut redis = redis_kiss::get_connection().await.unwrap().into_inner();
    let shared = format!("{}:{}", user.id, w.community.id);
    let at: Option<String> = redis.get(&shared).await.unwrap();
    assert_eq!(at.as_deref(), Some(room.id()));
    for field in ["joined_at", "is_publishing", "is_receiving", "screensharing", "camera"] {
        let value: Option<String> = redis.get(format!("{field}:{shared}")).await.unwrap();
        assert!(value.is_some(), "{field}");
    }
}
