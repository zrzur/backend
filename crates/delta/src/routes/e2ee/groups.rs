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

    match db.fetch_e2ee_device(&session.id).await? {
        Some(device) if device.user == session.user_id => {}
        _ => return Err(create_error!(InvalidOperation)),
    }

    check_blob(&data.commit, E2EE_MAX_BLOB_BYTES)?;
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

    let accepted = db
        .accept_e2ee_commit(&E2eeCommit {
            id: Ulid::new().to_string(),
            channel: channel.clone(),
            epoch: data.epoch,
            device: session.id.clone(),
            data: data.commit.clone(),
            created_at: now,
        })
        .await?;
    if !accepted {
        return Err(create_error!(E2eeConflict));
    }

    let stored: Vec<E2eeWelcome> = welcomes.iter().map(|(_, welcome)| welcome.clone()).collect();
    db.insert_e2ee_welcomes(&stored).await?;

    EventV1::E2eeCommit {
        channel: channel.clone(),
        epoch: data.epoch,
        device: session.id,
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
/// The Welcomes waiting for this session. They are handed out once.
#[openapi(tag = "End-to-end Encryption")]
#[get("/welcomes")]
pub async fn fetch_welcomes(
    db: &State<Database>,
    session: Session,
) -> Result<Json<Vec<v0::E2eeWelcomeOut>>> {
    assert_enabled().await?;
    Ok(Json(
        db.take_e2ee_welcomes(&session.id)
            .await?
            .into_iter()
            .map(|welcome| v0::E2eeWelcomeOut {
                channel: welcome.channel,
                data: welcome.data,
            })
            .collect(),
    ))
}
