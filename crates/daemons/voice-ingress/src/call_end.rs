//! The end of a call: what happens when the last person has left a voice
//! room, whichever way they left.
//!
//! It ran only for a `participant_left` webhook. A seat cleared another way
//! (the reconcile pass, after LiveKit restarted or a webhook was lost; a room
//! LiveKit closed by itself) ended nothing: the other side was never told
//! the call had ended, the people being rung kept ringing, and the call's
//! message stayed "started" for good (owner, 2026-11-29).

use revolt_database::{
    events::client::{EventV1, RingEndReason},
    iso8601_timestamp::Timestamp,
    util::reference::Reference,
    voice::{
        announce_ring_end, remove_temporary_room_if_empty, take_call_answered,
        take_channel_call_started_system_message, take_ringing,
    },
    Channel, Database, PartialMessage, SystemMessage, AMQP,
};
use revolt_result::Result;

/// The room is empty: end the call. `user_id` is the last one who left.
pub async fn end_call(
    db: &Database,
    amqp: Option<&AMQP>,
    channel_id: &str,
    user_id: &str,
) -> Result<()> {
    let channel = Reference::from_unchecked(channel_id).as_channel(db).await?;

    // The call is over: nobody is rung any more. A call nobody
    // answered is a missed call (its message says so, and the
    // people still being rung get "missed call" instead of a
    // second "is calling you").
    let mut missed = false;
    if matches!(
        channel,
        Channel::DirectMessage { .. } | Channel::Group { .. }
    ) {
        EventV1::VoiceCallUpdate {
            initiator_id: user_id.to_string(),
            channel_id: channel_id.to_string(),
            started_at: None,
            ended: true,
        }
        .p(channel_id.to_string())
        .await;

        let answered = take_call_answered(channel_id).await.unwrap_or(true);
        missed = !answered;
        let still_ringing = take_ringing(channel_id).await.unwrap_or_default();
        announce_ring_end(
            amqp,
            channel_id,
            None,
            still_ringing,
            if answered {
                RingEndReason::Ended
            } else {
                RingEndReason::Missed
            },
        )
        .await;
    }

    if let Some(system_message_id) =
        take_channel_call_started_system_message(channel_id).await?
    {
        // Could have been deleted
        if let Ok(mut message) = Reference::from_unchecked(&system_message_id)
            .as_message(db)
            .await
        {
            if let Some(SystemMessage::CallStarted {
                finished_at,
                missed: message_missed,
                ..
            }) = &mut message.system
            {
                *finished_at = Some(Timestamp::now_utc());
                *message_missed = missed;

                message
                    .update(
                        db,
                        PartialMessage {
                            system: message.system.clone(),
                            ..Default::default()
                        },
                        Vec::new(),
                    )
                    .await?;
            } else {
                log::error!("Broken State: Call started message ID ({}) does not contain a CallStarted system message.", &message.id)
            }
        };
    };

    // a member's temporary room goes when the last person leaves
    // it. Best effort: a failure here must not hold back the
    // room's other webhooks; the next room request clears it.
    match remove_temporary_room_if_empty(db, &channel).await {
        Ok(true) => log::debug!("removed temporary room {channel_id}"),
        Ok(false) => {}
        Err(error) => {
            log::warn!("could not remove temporary room {channel_id}: {error:?}")
        }
    }

    Ok(())
}
