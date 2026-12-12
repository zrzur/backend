use std::collections::HashSet;

use revolt_database::{
    util::e2ee::{assert_enabled, check_blob, now_millis},
    util::permissions::DatabasePermissionQuery,
    util::validation::validation_failed,
    Channel, Database, E2eeKeyPackage, RelationshipStatus, Session, User, E2EE_MAX_BLOB_BYTES,
    E2EE_MAX_KEY_PACKAGES, E2EE_MAX_STATE_BYTES,
};
use revolt_models::v0;
use revolt_permissions::{calculate_user_permissions, UserPermission};
use revolt_result::{create_error, Result};
use rocket_empty::EmptyResponse;
use rocket::{serde::json::Json, State};
use ulid::Ulid;
use validator::Validate;

/// # Fetch Device State
///
/// This session's device id, locked MLS state and version (0, no id and
/// no state when it is not a device yet).
#[openapi(tag = "End-to-end Encryption")]
#[get("/devices/@me/state")]
pub async fn fetch_state(db: &State<Database>, session: Session) -> Result<Json<v0::E2eeState>> {
    assert_enabled().await?;
    Ok(Json(match db.fetch_e2ee_device_of_session(&session.user_id, &session.id).await? {
        Some(device) => v0::E2eeState {
            state: device.state,
            version: device.version,
            device: Some(device.id),
        },
        None => v0::E2eeState {
            state: None,
            version: 0,
            device: None,
        },
    }))
}

/// # Save Device State
///
/// Save this session's locked MLS state. `if_version` is the version the
/// save builds on (0 the first time); when another tab saved first the save
/// is refused with `E2eeConflict`: fetch, merge and try again. The first
/// save names the device's id (`device`: `D` and 26 characters of Crockford
/// base32, chosen at random by the device), so others never see the
/// session id; without one the session id is used, as before.
#[openapi(tag = "End-to-end Encryption")]
#[put("/devices/@me/state", data = "<data>")]
pub async fn save_state(
    db: &State<Database>,
    session: Session,
    data: Json<v0::DataE2eeState>,
) -> Result<Json<v0::E2eeState>> {
    assert_enabled().await?;
    let data = data.into_inner();
    check_blob(&data.state, E2EE_MAX_STATE_BYTES)?;

    let existing = db.fetch_e2ee_device_of_session(&session.user_id, &session.id).await?;
    let id = match (&existing, data.if_version) {
        (Some(device), _) => device.id.clone(),
        (None, 0) => match data.device {
            Some(chosen) if revolt_database::valid_e2ee_device_id(&chosen) => chosen,
            Some(_) => return Err(create_error!(InvalidOperation)),
            None => session.id.clone(),
        },
        (None, _) => return Err(create_error!(E2eeConflict)),
    };
    let version = db
        .save_e2ee_device_state(&id, &session.id, &session.user_id, &data.state, data.if_version, now_millis())
        .await?
        .ok_or_else(|| create_error!(E2eeConflict))?;

    Ok(Json(v0::E2eeState {
        state: None,
        version,
        device: Some(id),
    }))
}

/// # Delete Own Device
///
/// Remove this session's device: its locked state, its waiting KeyPackages
/// and Welcomes. Used after starting encryption again with new keys (the
/// old ones lost): the session then saves a first state again
/// (`if_version` 0) and joins its chats as a new device.
#[openapi(tag = "End-to-end Encryption")]
#[delete("/devices/@me")]
pub async fn delete_own_device(db: &State<Database>, session: Session) -> Result<EmptyResponse> {
    assert_enabled().await?;
    if let Some(device) = db.fetch_e2ee_device_of_session(&session.user_id, &session.id).await? {
        db.delete_e2ee_device(&device.id).await?;
    }
    Ok(EmptyResponse)
}

/// # Upload KeyPackages
///
/// Keep KeyPackages of this session on the server, so others can add it to
/// a chat. At most 100 wait at a time. The session must have saved its
/// state first. `last_resort`, if given, becomes the device's last-resort
/// KeyPackage (replacing the one before): handed out only when no other is
/// left, and kept, so the device can always be added. `key_packages` may
/// then be empty.
#[openapi(tag = "End-to-end Encryption")]
#[post("/devices/@me/key_packages", data = "<data>")]
pub async fn upload_key_packages(
    db: &State<Database>,
    session: Session,
    data: Json<v0::DataE2eeKeyPackages>,
) -> Result<Json<v0::E2eeKeyPackageCount>> {
    assert_enabled().await?;
    let data = data.into_inner();

    let Some(device) = db.fetch_e2ee_device_of_session(&session.user_id, &session.id).await? else {
        return Err(create_error!(InvalidOperation));
    };

    if data.key_packages.is_empty() && data.last_resort.is_none() {
        return Err(create_error!(InvalidOperation));
    }
    for package in data.key_packages.iter().chain(data.last_resort.iter()) {
        check_blob(package, E2EE_MAX_BLOB_BYTES)?;
    }

    let waiting = db.count_e2ee_key_packages(&device.id).await?;
    if waiting + data.key_packages.len() > E2EE_MAX_KEY_PACKAGES {
        return Err(create_error!(InvalidOperation));
    }

    let now = now_millis();
    let packages: Vec<E2eeKeyPackage> = data
        .key_packages
        .into_iter()
        .map(|data| E2eeKeyPackage {
            id: Ulid::new().to_string(),
            device: device.id.clone(),
            user: session.user_id.clone(),
            data,
            created_at: now,
            last_resort: false,
        })
        .collect();
    db.insert_e2ee_key_packages(&packages).await?;
    if let Some(data) = data.last_resort {
        db.save_e2ee_last_resort(&E2eeKeyPackage {
            id: Ulid::new().to_string(),
            device: device.id.clone(),
            user: session.user_id.clone(),
            data,
            created_at: now,
            last_resort: true,
        })
        .await?;
    }

    Ok(Json(v0::E2eeKeyPackageCount {
        count: waiting + packages.len(),
        last_resort: db.has_e2ee_last_resort(&device.id).await?,
    }))
}

/// Whether `user` may add `target`'s devices to an encrypted chat: the
/// same person, someone they may message (the rules of `open_dm`), or
/// someone they already share a direct message or group with
async fn may_claim(db: &Database, user: &User, target: &User) -> Result<bool> {
    if user.id == target.id {
        return Ok(true);
    }
    // a block on either side ends it, whatever chat they still share
    if matches!(
        user.relationship_with(&target.id),
        RelationshipStatus::Blocked | RelationshipStatus::BlockedOther
    ) {
        return Ok(false);
    }

    let mut query = DatabasePermissionQuery::new(db, user).user(target);
    if calculate_user_permissions(&mut query)
        .await
        .has_user_permission(UserPermission::SendMessage)
    {
        return Ok(true);
    }

    if db.find_direct_message_channel(&user.id, &target.id).await.is_ok() {
        return Ok(true);
    }

    let mut groups = db.find_group_message_channels(&user.id).await?;
    while let Some(chunk) = groups.next_n(100).await? {
        let shared = chunk.iter().any(|channel| {
            matches!(channel, Channel::Group { recipients, .. } if recipients.contains(&target.id))
        });
        if shared {
            return Ok(true);
        }
    }

    Ok(false)
}

/// KeyPackages one person may take from another's devices in an hour. A
/// device keeps about 20 waiting (the web app tops up to 20), so someone
/// allowed to message you can't empty your devices over and over; past the
/// limit the device is left out of the answer, as one with none left.
const CLAIMS_PER_TARGET_PER_HOUR: u32 = 20;

/// Count `wanted` claims from `claimer` on `target`'s devices; how many of
/// them may go ahead (all of them without Redis)
async fn claims_allowed(claimer: &str, target: &str, wanted: u32) -> u32 {
    if wanted == 0 || claimer == target {
        return wanted;
    }
    let Ok(conn) = redis_kiss::get_connection().await else {
        return wanted;
    };
    let mut conn = conn.into_inner();
    let key = format!("e2ee-claims:{claimer}:{target}");
    let Ok(count) = redis_kiss::redis::cmd("INCRBY")
        .arg(&key)
        .arg(wanted)
        .query_async::<_, u32>(&mut conn)
        .await
    else {
        return wanted;
    };
    // the hour starts with the first claim
    if count == wanted {
        let _: std::result::Result<(), _> = redis_kiss::redis::cmd("EXPIRE")
            .arg(&key)
            .arg(3600)
            .query_async(&mut conn)
            .await;
    }
    let before = count - wanted;
    CLAIMS_PER_TARGET_PER_HOUR.saturating_sub(before).min(wanted)
}

/// # Claim KeyPackages
///
/// Take one KeyPackage of every device of each person, to add them to an
/// encrypted chat. Each KeyPackage is handed out once. A device with none
/// left is missing from the answer. Your own session and the devices in
/// `have` are never claimed. `devices` lists every device these people have
/// now, so the caller can remove a member that was signed out. With
/// `dry_run` nothing is claimed: only `devices` is filled. Someone you
/// blocked, or who blocked you, can't claim. One person takes at most 20
/// KeyPackages of another's devices an hour; past that the devices are
/// left out, as ones with none left.
#[openapi(tag = "End-to-end Encryption")]
#[post("/key_packages/claim", data = "<data>")]
pub async fn claim_key_packages(
    db: &State<Database>,
    session: Session,
    data: Json<v0::DataE2eeClaim>,
) -> Result<Json<v0::E2eeClaimed>> {
    assert_enabled().await?;
    let data = data.into_inner();
    data.validate().map_err(|error| validation_failed(&error))?;

    let user = db.fetch_user(&session.user_id).await?;
    let have: HashSet<String> = data.have.into_iter().collect();
    let mut seen = HashSet::new();
    let mut key_packages = vec![];
    let mut devices = vec![];

    for id in data.users {
        if !seen.insert(id.clone()) {
            continue;
        }
        let target = db
            .fetch_user(&id)
            .await
            .map_err(|_| create_error!(NotFound))?;
        if !may_claim(db, &user, &target).await? {
            return Err(create_error!(NotFound));
        }

        let target_devices = db.fetch_e2ee_devices_of(&target.id).await?;
        let own = |device: &revolt_database::E2eeDevice| device.session_id() == session.id;
        let wanted = if data.dry_run {
            0
        } else {
            target_devices
                .iter()
                .filter(|device| !own(device) && !have.contains(&device.id))
                .count() as u32
        };
        let mut allowed = claims_allowed(&user.id, &target.id, wanted).await;
        for device in target_devices {
            devices.push(v0::E2eeDeviceRef {
                user: device.user.clone(),
                device: device.id.clone(),
            });
            if data.dry_run || own(&device) || have.contains(&device.id) {
                continue;
            }
            if allowed == 0 {
                continue;
            }
            allowed -= 1;
            if let Some(package) = db.claim_e2ee_key_package(&device.id).await? {
                key_packages.push(v0::E2eeClaimedKeyPackage {
                    user: package.user,
                    device: package.device,
                    data: package.data,
                });
            }
        }
    }

    Ok(Json(v0::E2eeClaimed { key_packages, devices }))
}
