use revolt_database::events::client::{EventV1, RingEndReason};
use revolt_database::util::reference::Reference;
use revolt_database::voice::{
    announce_ring_end, get_voice_channel_members, remove_user_from_voice_channel,
    revoke_voice_reentry, take_ringing, UserVoiceChannel, VoiceClient,
};
use revolt_database::{Channel, Database, User};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::serde::json::Json;
use rocket::State;

/// # Block User
///
/// Block another user by their id.
#[openapi(tag = "Relationships")]
#[put("/<target>/block")]
pub async fn block(
    db: &State<Database>,
    voice_client: &State<VoiceClient>,
    mut user: User,
    target: Reference<'_>,
) -> Result<Json<v0::User>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }

    let mut target = target.as_user(db).await?;

    user.block_user(db, &mut target).await?;
    if let Ok(channel) = db.find_direct_message_channel(&user.id, &target.id).await {
        // blocking a bot also stops it: after an unblock it waits for Start again
        if target.bot.is_some() {
            // the block stands either way; the bot still can't write
            if let Err(error) = db.set_bot_started(channel.id(), &user.id, false).await {
                log::warn!("bot dms: clearing Start of {} failed: {error:?}", channel.id());
            }
        }
        // what they do together there is over
        if let Err(error) = revolt_database::voice::end_all_in(&[channel.id().to_string()]).await {
            log::warn!("block: could not end the activity in {}: {error:?}", channel.id());
        }
        // the block stands either way; a call left going is logged
        if let Err(error) = end_call_with(voice_client, &channel, [&user.id, &target.id]).await {
            log::warn!("block: could not end the call in {}: {error:?}", channel.id());
        }
    }
    Ok(Json(target.into(db, &user).await))
}

/// A call going on in their conversation ends for both, and its ringing
/// stops. The block takes Connect away, but the voice server only checks it
/// when someone joins: the blocked person kept talking and showing their
/// camera to the one who blocked them (owner, 2026-11-29).
async fn end_call_with(
    voice_client: &VoiceClient,
    channel: &Channel,
    people: [&String; 2],
) -> Result<()> {
    let seat = UserVoiceChannel::from_channel(channel);
    let members = get_voice_channel_members(&seat).await?.unwrap_or_default();

    let ringing = take_ringing(channel.id()).await?;
    announce_ring_end(None, channel.id(), None, ringing, RingEndReason::Ended).await;

    for person in people {
        if !members.contains(person) {
            continue;
        }
        // nor may a device of theirs that was offline rejoin it
        revoke_voice_reentry(channel.id(), person).await?;
        remove_user_from_voice_channel(voice_client, &seat, person).await?;
        EventV1::VoiceChannelLeave {
            id: channel.id().to_string(),
            user: person.to_string(),
        }
        .p(channel.id().to_string())
        .await;
    }
    Ok(())
}
