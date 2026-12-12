use revolt_database::{
    events::client::EventV1,
    util::e2ee::{assert_enabled, chat_recipients, check_blob, now_millis},
    util::reference::Reference,
    Database, E2eeCommit, E2eeWelcome, Session, E2EE_MAX_BLOB_BYTES, E2EE_MAX_COMMITS_FETCH,
    E2EE_MAX_WELCOMES,
};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use ulid::Ulid;

/// The people of an encrypted chat the session's user belongs to
async fn chat_of(db: &Database, session: &Session, target: Reference<'_>) -> Result<(String, Vec<String>)> {
    let channel = target.as_channel(db).await?;
    let recipients = chat_recipients(&channel)?.clone();
    if !recipients.contains(&session.user_id) {
        return Err(create_error!(NotFound));
    }
    Ok((channel.id().to_string(), recipients))
}

/// # Send Commit
///
/// Move a chat's MLS group from `epoch` to the next. Accepted only when
/// `epoch` is the group's current epoch: of two commits for one epoch,
/// exactly one is accepted and the other gets `E2eeConflict` (catch up with
/// the commits and try again).
///
/// The commit goes to the chat as `E2eeCommit`; each Welcome waits for its
/// device, which is told with `E2eeWelcome`. Only devices of the chat's
/// people can be welcomed.
#[openapi(tag = "End-to-end Encryption")]
#[post("/<target>/e2ee/commit", data = "<data>")]
pub async fn send_commit(
    db: &State<Database>,
    session: Session,
    target: Reference<'_>,
    data: Json<v0::DataE2eeCommit>,
) -> Result<EmptyResponse> {
    assert_enabled().await?;
    let data = data.into_inner();
    let (channel, recipients) = chat_of(db, &session, target).await?;

    let Some(own) = db.fetch_e2ee_device_of_session(&session.user_id, &session.id).await? else {
        return Err(create_error!(InvalidOperation));
    };

    check_blob(&data.commit, E2EE_MAX_BLOB_BYTES)?;
    if let Some(info) = &data.group_info {
        check_blob(info, E2EE_MAX_BLOB_BYTES)?;
    }
    if data.welcomes.len() > E2EE_MAX_WELCOMES {
        return Err(create_error!(InvalidOperation));
    }

    // every welcomed device belongs to someone in the chat
    let now = now_millis();
    let mut welcomes = Vec::with_capacity(data.welcomes.len());
    for welcome in data.welcomes {
        check_blob(&welcome.data, E2EE_MAX_BLOB_BYTES)?;
        let device = db
            .fetch_e2ee_device(&welcome.device)
            .await?
            .ok_or_else(|| create_error!(InvalidOperation))?;
        if !recipients.contains(&device.user) {
            return Err(create_error!(InvalidOperation));
        }
        welcomes.push((
            device.user,
            E2eeWelcome {
                id: Ulid::new().to_string(),
                device: device.id,
                channel: channel.clone(),
                data: welcome.data,
                created_at: now,
            },
        ));
    }

    // the Welcomes first: once the new epoch is visible, a welcomed device
    // that looks finds its Welcome, and never joins from outside instead
    // (which would leave it unable to read what was sent in this epoch)
    let stored: Vec<E2eeWelcome> = welcomes.iter().map(|(_, welcome)| welcome.clone()).collect();
    db.insert_e2ee_welcomes(&stored).await?;

    let accepted = db
        .accept_e2ee_commit(
            &E2eeCommit {
                id: Ulid::new().to_string(),
                channel: channel.clone(),
                epoch: data.epoch,
                device: own.id.clone(),
                data: data.commit.clone(),
                created_at: now,
            },
            data.group_info.as_deref(),
        )
        .await?;
    if !accepted {
        // someone else's commit came first: these Welcomes are for nothing
        for welcome in &stored {
            let _ = db.delete_e2ee_welcome(&welcome.device, &welcome.id).await;
        }
        return Err(create_error!(E2eeConflict));
    }

    EventV1::E2eeCommit {
        channel: channel.clone(),
        epoch: data.epoch,
        device: own.id,
        data: data.commit,
    }
    .p(channel.clone())
    .await;

    for (user, welcome) in welcomes {
        EventV1::E2eeWelcome {
            channel: channel.clone(),
            device: welcome.device,
        }
        .private(user)
        .await;
    }

    Ok(EmptyResponse)
}

/// # Fetch Commits
///
/// The chat group's current epoch and the commits from epoch `from` on
/// (oldest first, at most 100): what a device at `from` needs to catch up.
#[openapi(tag = "End-to-end Encryption")]
#[get("/<target>/e2ee/commits?<options..>")]
pub async fn fetch_commits(
    db: &State<Database>,
    session: Session,
    target: Reference<'_>,
    options: v0::OptionsE2eeCommits,
) -> Result<Json<v0::E2eeGroupCommits>> {
    assert_enabled().await?;
    let (channel, _) = chat_of(db, &session, target).await?;

    let epoch = db.fetch_e2ee_epoch(&channel).await?;
    let commits = db
        .fetch_e2ee_commits_after(&channel, options.from.unwrap_or(0), E2EE_MAX_COMMITS_FETCH)
        .await?
        .into_iter()
        .map(|commit| v0::E2eeCommit {
            epoch: commit.epoch,
            device: commit.device,
            data: commit.data,
        })
        .collect();

    Ok(Json(v0::E2eeGroupCommits { epoch, commits }))
}

/// # Fetch Welcomes
///
/// The Welcomes waiting for this session (oldest first, at most 100). Each
/// stays until it is acknowledged, so a tab that closes before joining
/// finds it again.
#[openapi(tag = "End-to-end Encryption")]
#[get("/welcomes")]
pub async fn fetch_welcomes(
    db: &State<Database>,
    session: Session,
) -> Result<Json<Vec<v0::E2eeWelcomeOut>>> {
    assert_enabled().await?;
    let Some(own) = db.fetch_e2ee_device_of_session(&session.user_id, &session.id).await? else {
        return Ok(Json(vec![]));
    };
    Ok(Json(
        db.fetch_e2ee_welcomes(&own.id)
            .await?
            .into_iter()
            .map(|welcome| v0::E2eeWelcomeOut {
                id: welcome.id,
                channel: welcome.channel,
                data: welcome.data,
            })
            .collect(),
    ))
}

/// # Acknowledge Welcome
///
/// This session joined from the Welcome (or cannot use it): remove it.
#[openapi(tag = "End-to-end Encryption")]
#[delete("/welcomes/<id>")]
pub async fn ack_welcome(db: &State<Database>, session: Session, id: String) -> Result<EmptyResponse> {
    assert_enabled().await?;
    let own = db.fetch_e2ee_device_of_session(&session.user_id, &session.id).await?;
    if let Some(own) = own
        && db.delete_e2ee_welcome(&own.id, &id).await?
    {
        Ok(EmptyResponse)
    } else {
        Err(create_error!(NotFound))
    }
}

/// # Fetch Group Info
///
/// A chat group's epoch and its latest signed GroupInfo: a new session of
/// someone in the chat joins by itself from it (an external commit, sent
/// with Send Commit at that epoch).
#[openapi(tag = "End-to-end Encryption")]
#[get("/<target>/e2ee/group_info")]
pub async fn fetch_group_info(
    db: &State<Database>,
    session: Session,
    target: Reference<'_>,
) -> Result<Json<v0::E2eeGroupInfo>> {
    assert_enabled().await?;
    let (channel, _) = chat_of(db, &session, target).await?;
    let group = db.fetch_e2ee_group(&channel).await?;
    Ok(Json(v0::E2eeGroupInfo {
        epoch: group.as_ref().map(|group| group.epoch).unwrap_or(0),
        group_info: group.and_then(|group| group.group_info),
    }))
}
