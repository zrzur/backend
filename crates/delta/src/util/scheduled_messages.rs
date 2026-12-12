//! Sends scheduled messages when their time comes. Runs inside delta (not
//! crond) so a scheduled message goes through the very same `send_inner`
//! as `POST /channels/{id}/messages`, with the author as they are now: every
//! rule of a send is checked again (permissions, blocks, paused DMs, age
//! gates, link safety, AutoMod, slowmode, verification level).
//!
//! Each due message is claimed with one conditional write, so several delta
//! processes never send it twice. Sent: removed. Refused: kept as failed with
//! the error code, for the author to see. A claim a stopped worker left
//! behind becomes failed ("Unknown") and is never sent again.

use std::time::Duration;

use revolt_database::util::idempotency::IdempotencyKey;
use revolt_database::util::reference::Reference;
use revolt_database::{AMQP, Database, SCHEDULED_STUCK_AFTER_MS, ScheduledMessage, now_ms};
use revolt_models::v0::UserFlags;
use revolt_result::{Error, Result};
use rocket::State;

use crate::routes::channels::message_send::send_inner;

/// How often due messages are looked for: a message goes out within this
/// of its time
const PASS_EVERY: Duration = Duration::from_secs(10);
/// Most messages one pass sends; the rest wait for the next pass
const PASS_LIMIT: i64 = 100;

/// What a pass did
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PassReport {
    pub sent: usize,
    pub failed: usize,
    pub stuck: u64,
}

/// The error's code (`MissingPermission`, `NotFound`…) for the author's list
pub fn error_code(error: &Error) -> String {
    serde_json::to_value(&error.error_type)
        .ok()
        .and_then(|value| {
            value
                .get("type")
                .and_then(|kind| kind.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "Unknown".to_string())
}

/// Start the loop
pub async fn run(db: Database, amqp: AMQP) {
    loop {
        if revolt_config::config()
            .await
            .features
            .scheduled_messages
            .enabled
        {
            match run_once(&db, &amqp, now_ms()).await {
                Ok(report) if report != PassReport::default() => {
                    log::info!("Scheduled messages: {report:?}")
                }
                Ok(_) => {}
                Err(error) => log::warn!("scheduled messages pass failed: {error:?}"),
            }
        }
        tokio::time::sleep(PASS_EVERY).await;
    }
}

/// One pass: send what is due at `now`
pub async fn run_once(db: &Database, amqp: &AMQP, now: i64) -> Result<PassReport> {
    let mut report = PassReport {
        stuck: db
            .fail_stuck_scheduled_messages(now - SCHEDULED_STUCK_AFTER_MS)
            .await?,
        ..Default::default()
    };
    for due in db.fetch_due_scheduled_messages(now, PASS_LIMIT).await? {
        // someone else took it, or the author changed or cancelled it
        let Some(message) = db.claim_scheduled_message(&due.id, now).await? else {
            continue;
        };
        if message.send_at > now {
            // moved later between the list and the claim: let it wait
            db.edit_scheduled_message(&message.author, &message.id, None, None, None)
                .await
                .ok();
            continue;
        }
        match send_one(db, amqp, &message).await {
            Ok(()) => {
                db.finish_scheduled_message(&message.id).await?;
                report.sent += 1;
            }
            Err(error) => {
                db.fail_scheduled_message(&message.id, &error_code(&error))
                    .await?;
                report.failed += 1;
            }
        }
    }
    Ok(report)
}

/// Send one claimed message as its author
async fn send_one(db: &Database, amqp: &AMQP, message: &ScheduledMessage) -> Result<()> {
    let author = db.fetch_user(&message.author).await?;
    let gone = UserFlags::SuspendedUntil as i32
        | UserFlags::Deleted as i32
        | UserFlags::Banned as i32
        | UserFlags::Spam as i32;
    if author.flags.unwrap_or_default() & gone != 0 {
        return Err(revolt_result::create_error!(UnknownUser));
    }
    // boxed: the send future is large, and a worker or test thread's stack
    // is small (debug builds overflow it on Windows)
    Box::pin(send_inner(
        <&State<Database>>::from(db),
        <&State<AMQP>>::from(amqp),
        author,
        Reference::from_unchecked(&message.channel),
        message.to_send(),
        // the scheduled message's id: one send per scheduled message
        IdempotencyKey::unchecked_from_string(message.id.clone()),
        false,
        None,
    ))
    .await
    .map(|_| ())
}
