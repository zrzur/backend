use std::collections::HashMap;

use revolt_database::{
    util::e2ee::{assert_enabled, chat_recipients, check_blob, now_millis},
    util::validation::validation_failed,
    Database, E2eeArchiveEntry, Session, E2EE_MAX_ARCHIVE_BYTES,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use validator::Validate;

/// # Save To Archive
///
/// Keep messages in this account's history archive, each locked under a key
/// only the account's unlocked sessions hold. A new session reads old
/// messages from it. Only encrypted messages of chats the account is in.
#[openapi(tag = "End-to-end Encryption")]
#[put("/archive", data = "<data>")]
pub async fn save_archive(
    db: &State<Database>,
    session: Session,
    data: Json<v0::DataE2eeArchive>,
) -> Result<EmptyResponse> {
    assert_enabled().await?;
    let data = data.into_inner();
    data.validate().map_err(|error| validation_failed(&error))?;
    for entry in &data.entries {
        check_blob(&entry.data, E2EE_MAX_ARCHIVE_BYTES)?;
    }

    // every message exists, is encrypted and is in a chat of this account
    let ids: Vec<String> = data.entries.iter().map(|entry| entry.message.clone()).collect();
    let messages: HashMap<String, String> = db
        .fetch_messages_by_id(&ids)
        .await?
        .into_iter()
        .filter(|message| message.e2ee.is_some())
        .map(|message| (message.id, message.channel))
        .collect();
    let mut chats: HashMap<String, bool> = HashMap::new();
    let now = now_millis();
    let mut entries = Vec::with_capacity(data.entries.len());
    for entry in data.entries {
        let channel = messages.get(&entry.message).ok_or_else(|| create_error!(NotFound))?;
        let member = match chats.get(channel) {
            Some(member) => *member,
            None => {
                let member = match db.fetch_channel(channel).await {
                    Ok(chat) => chat_recipients(&chat).is_ok_and(|people| people.contains(&session.user_id)),
                    Err(_) => false,
                };
                chats.insert(channel.clone(), member);
                member
            }
        };
        if !member {
            return Err(create_error!(NotFound));
        }
        entries.push(E2eeArchiveEntry {
            id: format!("{}:{}", session.user_id, entry.message),
            user: session.user_id.clone(),
            channel: channel.clone(),
            message: entry.message,
            data: entry.data,
            created_at: now,
        });
    }
    db.save_e2ee_archive(&entries).await?;
    Ok(EmptyResponse)
}

/// # Fetch From Archive
///
/// This account's archive entries for these messages (those that exist).
#[openapi(tag = "End-to-end Encryption")]
#[post("/archive/fetch", data = "<data>")]
pub async fn fetch_archive(
    db: &State<Database>,
    session: Session,
    data: Json<v0::DataE2eeArchiveFetch>,
) -> Result<Json<v0::E2eeArchive>> {
    assert_enabled().await?;
    let data = data.into_inner();
    data.validate().map_err(|error| validation_failed(&error))?;
    let entries = db
        .fetch_e2ee_archive(&session.user_id, &data.messages)
        .await?
        .into_iter()
        .map(|entry| v0::E2eeArchiveEntry {
            message: entry.message,
            data: entry.data,
        })
        .collect();
    Ok(Json(v0::E2eeArchive { entries }))
}
