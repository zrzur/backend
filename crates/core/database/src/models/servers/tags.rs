//! Server tags (proposal 0025): a short label a server turns on with Wings
//! (the `server_tag` perk) and any member wears beside their name. A
//! wearer holds a copy of the tag (`User.server_tag`), so no message or
//! member list looks the server up; this module keeps the copies in step.

use revolt_config::config;
use revolt_models::v0;
use revolt_result::{create_error, Result};

use crate::{Database, FieldsUser, PartialUser, Server, User};

/// The perks active on a server right now, in their chosen order: the ones
/// its Wings pay for, as the last recount found them. The tag costs its
/// Wing even with the store closed while Wings count (staff grants, Maher
/// 2026-12-12); only where no Wings count at all is every perk free once
/// the server chose `server_tag`.
pub async fn server_active_perks(server: &Server) -> Vec<String> {
    let billing = config().await.features.billing;
    if !billing.perks_on() {
        return billing.perks_store_closed(&server.perks);
    }
    server
        .supercharge
        .as_ref()
        .map(|state| state.perks.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|perk| server.perks.contains(perk))
        .collect()
}

/// The perks a server's Wings pay for and the Wings they use: the store
/// closed, every perk with no Wings (see [`server_active_perks`])
pub async fn split_server_wings(server: &Server, wings: usize) -> (Vec<String>, usize) {
    let billing = config().await.features.billing;
    if billing.perks_on() {
        billing.split_perks(&server.perks, wings)
    } else {
        (billing.perks_store_closed(&server.perks), 0)
    }
}

/// The tag as it shows with these perks active: none without a stored tag
/// or while `server_tag` is off; the badge falls back to `shield` when the
/// code no longer knows it
pub fn shown_server_tag(server: &Server, active: &[String]) -> Option<v0::WornServerTag> {
    let tag = server.tag.as_ref()?;
    if !active.iter().any(|perk| perk == v0::PERK_SERVER_TAG) {
        return None;
    }
    Some(v0::WornServerTag {
        server: server.id.clone(),
        tag: tag.tag.clone(),
        badge: v0::server_tag_shown_badge(&tag.badge, active),
        colour: tag.colour.clone(),
    })
}

/// The tag as it shows right now (see [`shown_server_tag`])
pub async fn server_tag_now(server: &Server) -> Option<v0::WornServerTag> {
    shown_server_tag(server, &server_active_perks(server).await)
}

/// Wear a server's tag: only a member, only while the tag is active.
/// Errors: `ServerTagInvalid { field: "server_tag", reason: "not_member" | "no_tag" }`.
pub async fn wear_server_tag(
    db: &Database,
    user: &User,
    server: &str,
) -> Result<v0::WornServerTag> {
    let invalid = |reason: &str| {
        create_error!(ServerTagInvalid {
            field: "server_tag".to_string(),
            reason: reason.to_string(),
        })
    };
    if db.fetch_member(server, &user.id).await.is_err() {
        return Err(invalid("not_member"));
    }
    let server = db
        .fetch_server(server)
        .await
        .map_err(|_| invalid("not_member"))?;
    server_tag_now(&server)
        .await
        .ok_or_else(|| invalid("no_tag"))
}

/// Take a server's tag off everyone wearing it: the tag was changed or
/// removed, or the server is gone. They choose it again to show the new one.
pub async fn clear_server_tag_wearers(db: &Database, server: &str) -> Result<()> {
    for mut user in db.fetch_users_wearing_server_tag(server).await? {
        user.update(db, PartialUser::default(), vec![FieldsUser::ServerTag])
            .await?;
    }
    Ok(())
}

/// Take a server's tag off one person (they left, or were kicked or
/// banned), when it is the one they wear
pub async fn clear_server_tag_of(db: &Database, user: &str, server: &str) -> Result<()> {
    let Ok(mut user) = db.fetch_user(user).await else {
        return Ok(());
    };
    if user
        .server_tag
        .as_ref()
        .is_some_and(|worn| worn.server == server)
    {
        user.update(db, PartialUser::default(), vec![FieldsUser::ServerTag])
            .await?;
    }
    Ok(())
}

/// The server's perks changed (a recount, a perk turned on or off, the
/// store opening): every wearer's copy follows. The tag off, they lose it;
/// back, the badge in their copy is rewritten in place, and they need not
/// choose again.
pub async fn refresh_server_tag_wearers(db: &Database, server: &Server) -> Result<()> {
    let shown = server_tag_now(server).await;
    for mut user in db.fetch_users_wearing_server_tag(&server.id).await? {
        let worn = user.server_tag.clone();
        if worn == shown {
            continue;
        }
        match (&shown, &worn) {
            // the same tag, only the shown badge moved
            (Some(shown), Some(worn)) if shown.tag == worn.tag && shown.colour == worn.colour => {
                user.update(
                    db,
                    PartialUser {
                        server_tag: Some(shown.clone()),
                        ..Default::default()
                    },
                    vec![],
                )
                .await?;
            }
            _ => {
                user.update(db, PartialUser::default(), vec![FieldsUser::ServerTag])
                    .await?;
            }
        }
    }
    Ok(())
}

/// The tags a person can wear: every server they are in whose tag is
/// active
pub async fn wearable_server_tags(db: &Database, user: &str) -> Result<Vec<v0::WearableServerTag>> {
    let mut tags = vec![];
    for member in db.fetch_all_memberships(user).await? {
        // one by one: a server deleted meanwhile is skipped, not an error
        let Ok(server) = db.fetch_server(&member.id.server).await else {
            continue;
        };
        if let Some(shown) = server_tag_now(&server).await {
            tags.push(v0::WearableServerTag {
                server: server.id.clone(),
                server_name: server.name.clone(),
                server_icon: server.icon.clone().map(Into::into),
                tag: shown.tag,
                badge: shown.badge,
                colour: shown.colour,
            });
        }
    }
    Ok(tags)
}
