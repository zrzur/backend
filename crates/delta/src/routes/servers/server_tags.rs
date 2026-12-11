//! Server tags and the perks bought with Wings (proposal 0025): turning a
//! perk on or off and ordering them, the tag in `PATCH /servers/<id>`, and
//! the server's public card that a tag opens.

use iso8601_timestamp::Timestamp;
use revolt_config::config;
use revolt_database::{
    server_active_perks, server_perks, server_tag_now,
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    Database, DiscoverRequestType, FieldsServer, PartialServer, Server, User,
};
use revolt_models::v0;
use revolt_permissions::{calculate_server_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use crate::routes::teams::validate::tag_is_reserved;

/// Symbols a server tag may hold besides letters and digits
const TAG_SYMBOLS: &[char] = &[
    '!', '?', '&', '+', '-', '_', '.', '#', '@', '$', '*', '^', '~', '=', ':',
];

fn invalid(field: &str, reason: &str) -> revolt_result::Error {
    create_error!(ServerTagInvalid {
        field: field.to_string(),
        reason: reason.to_string(),
    })
}

/// A server tag as stored: trimmed and upper-cased, 1 to 4 characters of
/// ASCII letters and digits, Arabic letters and digits (the sets of team
/// tags) and a few symbols. No spaces, no emoji.
pub fn clean_server_tag(tag: &str) -> Result<String> {
    let tag: String = tag.trim().to_uppercase();
    let count = tag.chars().count();
    if !(1..=4).contains(&count) {
        return Err(invalid("tag", "length"));
    }
    let allowed = |c: char| {
        c.is_ascii_uppercase()
            || c.is_ascii_digit()
            // Arabic letters
            || ('\u{0621}'..='\u{064A}').contains(&c)
            || ('\u{0671}'..='\u{06D3}').contains(&c)
            // Arabic-Indic digits
            || ('\u{0660}'..='\u{0669}').contains(&c)
            || TAG_SYMBOLS.contains(&c)
    };
    if !tag.chars().all(allowed) {
        return Err(invalid("tag", "characters"));
    }
    Ok(tag)
}

/// A colour: `#rrggbb`, stored in lower case
pub fn clean_colour(colour: &str) -> Result<String> {
    let colour = colour.trim();
    let ok = colour.len() == 7
        && colour.starts_with('#')
        && colour[1..].chars().all(|c| c.is_ascii_hexdigit());
    if !ok {
        return Err(invalid("colour", "characters"));
    }
    Ok(colour.to_lowercase())
}

/// A badge allowed with these perks active (`unknown`: no such badge;
/// `locked`: the tag is not active)
pub fn check_badge(badge: &str, active: &[String]) -> Result<String> {
    let badge = badge.trim();
    if v0::server_tag_badges(active).contains(&badge) {
        return Ok(badge.to_string());
    }
    let known = v0::server_tag_all_badges().contains(&badge);
    Err(invalid("badge", if known { "locked" } else { "unknown" }))
}

/// A tag cleaned and checked: the text (reserved words and the platform
/// word list, as team tags), the badge and the colour. `owner`: the
/// platform's owner, who may use the reserved tags.
pub async fn check_server_tag(
    db: &Database,
    data: &v0::DataServerTag,
    active: &[String],
    owner: bool,
) -> Result<v0::ServerTag> {
    let tag = clean_server_tag(&data.tag)?;
    if !owner && tag_is_reserved(&tag) {
        return Err(invalid("tag", "reserved"));
    }
    if revolt_database::check_platform_words(db, &tag)
        .await?
        .is_some()
    {
        return Err(invalid("tag", "filtered"));
    }
    Ok(v0::ServerTag {
        tag,
        badge: check_badge(&data.badge, active)?,
        colour: clean_colour(&data.colour)?,
        changed_at: None,
    })
}

/// The tag part of `PATCH /servers/<id>` (Manage Server is checked by the
/// caller): a new tag goes into `partial`, a removal stays in `remove`.
/// Returns whether the tag changed, so the caller clears the wearers after
/// saving. Setting the tag needs the `server_tag` perk; removing it does
/// not. A change waits `server_tag_cooldown_secs` after the last one (the
/// first setting is free; a removal never waits).
pub async fn edit_tag(
    db: &Database,
    user: &User,
    server: &Server,
    data: Option<v0::DataServerTag>,
    partial: &mut PartialServer,
    remove: &mut Vec<FieldsServer>,
) -> Result<bool> {
    let removing = remove.contains(&FieldsServer::Tag);
    if removing && data.is_some() {
        return Err(create_error!(InvalidOperation));
    }
    if removing {
        if server.tag.is_none() {
            remove.retain(|field| field != &FieldsServer::Tag);
            return Ok(false);
        }
        return Ok(true);
    }
    let Some(data) = data else {
        return Ok(false);
    };

    let active = server_active_perks(server).await;
    if !active.iter().any(|perk| perk == v0::PERK_SERVER_TAG) {
        return Err(create_error!(PerkRequired {
            perk: v0::PERK_SERVER_TAG.to_string()
        }));
    }
    let owner = revolt_database::is_platform_owner(db, &user.id).await;
    let mut tag = check_server_tag(db, &data, &active, owner).await?;

    if let Some(current) = &server.tag {
        if (&current.tag, &current.badge, &current.colour) == (&tag.tag, &tag.badge, &tag.colour) {
            // the same tag again: nothing changes, nobody loses it
            return Ok(false);
        }
        if let Some(changed_at) = current.changed_at {
            let cooldown = config().await.features.billing.server_tag_cooldown_secs;
            let since = Timestamp::now_utc()
                .duration_since(changed_at)
                .whole_seconds()
                .max(0) as u64;
            if since < cooldown {
                return Err(create_error!(ServerTagCooldown {
                    retry_after_secs: cooldown - since
                }));
            }
        }
    }

    tag.changed_at = Some(Timestamp::now_utc());
    partial.tag = Some(tag);
    Ok(true)
}

/// The server, when the user may manage it (Manage Server)
async fn managed_server(db: &Database, user: &User, target: Reference<'_>) -> Result<Server> {
    let server = target.as_server(db).await?;
    let mut query = DatabasePermissionQuery::new(db, user).server(&server);
    calculate_server_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::ManageServer)?;
    Ok(server)
}

/// A perk id the server can choose (`NotFound` otherwise)
async fn known_perk(perk: &str) -> Result<String> {
    if config().await.features.billing.perk_wings(perk).is_some() {
        Ok(perk.to_string())
    } else {
        Err(create_error!(NotFound))
    }
}

/// Write the chosen perks, recount the Wings (which brings the wearers in
/// step) and answer the server's perks as they are now
async fn save_perks(
    db: &Database,
    mut server: Server,
    chosen: Vec<String>,
) -> Result<v0::ServerPerks> {
    if chosen != server.perks {
        server
            .update(
                db,
                PartialServer {
                    perks: Some(chosen),
                    ..Default::default()
                },
                vec![],
            )
            .await?;
    }
    revolt_database::sync_server_supercharge(db, &server.id).await?;
    let server = db.fetch_server(&server.id).await?;
    // the choice changed before the recount saw it: the wearers follow here
    revolt_database::refresh_server_tag_wearers(db, &server).await?;
    Ok(server_perks(&server).await)
}

/// # Turn On a Perk
///
/// Choose a perk to buy with the server's Wings (proposal 0025): today only
/// `server_tag`, which brings every badge with it. The Wings it uses no
/// longer count for the level. Needs Manage Server. Errors:
/// `NotEnoughWings { needed, free }`, `NotFound` for an unknown perk,
/// `PerkRequired { perk: "server_tag" }` for another perk without the tag.
#[openapi(tag = "Server Information")]
#[put("/<target>/perks/<perk>")]
pub async fn perk_on(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    perk: &str,
) -> Result<Json<v0::ServerPerks>> {
    let server = managed_server(db, &user, target).await?;
    let perk = known_perk(perk).await?;
    if server.perks.contains(&perk) {
        return Ok(Json(server_perks(&server).await));
    }

    let active = server_active_perks(&server).await;
    if perk != v0::PERK_SERVER_TAG && !active.iter().any(|p| p == v0::PERK_SERVER_TAG) {
        return Err(create_error!(PerkRequired {
            perk: v0::PERK_SERVER_TAG.to_string()
        }));
    }

    let billing = config().await.features.billing;
    if billing.available() {
        let count = revolt_database::counted_supercharges(db, &server.id)
            .await?
            .len();
        let used: usize = active.iter().filter_map(|p| billing.perk_wings(p)).sum();
        let free = count.saturating_sub(used);
        let needed = billing.perk_wings(&perk).unwrap_or_default();
        if needed > free {
            return Err(create_error!(NotEnoughWings { needed, free }));
        }
    }

    let mut chosen = server.perks.clone();
    chosen.push(perk);
    Ok(Json(save_perks(db, server, chosen).await?))
}

/// # Turn Off a Perk
///
/// Stop buying a perk with the server's Wings; they count for the level
/// again. Turning off `server_tag` turns off every other perk too, and the
/// tag stops showing (it is kept for when it comes back). Needs Manage
/// Server.
#[openapi(tag = "Server Information")]
#[delete("/<target>/perks/<perk>")]
pub async fn perk_off(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    perk: &str,
) -> Result<Json<v0::ServerPerks>> {
    let server = managed_server(db, &user, target).await?;
    let perk = known_perk(perk).await?;
    let chosen: Vec<String> = if perk == v0::PERK_SERVER_TAG {
        vec![]
    } else {
        server
            .perks
            .iter()
            .filter(|p| **p != perk)
            .cloned()
            .collect()
    };
    Ok(Json(save_perks(db, server, chosen).await?))
}

/// # Order the Perks
///
/// Put the chosen perks in a new order (the same set): when the Wings
/// fall, the ones first in the list stay active. `server_tag` is paid
/// first wherever it stands, as every other perk needs it. Needs Manage
/// Server.
#[openapi(tag = "Server Information")]
#[put("/<target>/perks", data = "<data>")]
pub async fn perk_order(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataServerPerkOrder>,
) -> Result<Json<v0::ServerPerks>> {
    let server = managed_server(db, &user, target).await?;
    let order = data.into_inner().order;
    let mut given = order.clone();
    given.sort();
    given.dedup();
    let mut stored = server.perks.clone();
    stored.sort();
    if given.len() != order.len() || given != stored {
        return Err(create_error!(InvalidOperation));
    }
    Ok(Json(save_perks(db, server, order).await?))
}

/// # Fetch Server Profile
///
/// The server's public card, opened from its tag beside someone's name:
/// banner, icon, name, description, member count, who can join, and the
/// tag. For members, and for anyone while the server's tag is active;
/// otherwise `NotFound`.
#[openapi(tag = "Server Information")]
#[get("/<target>/profile")]
pub async fn profile(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::ServerProfile>> {
    let server = target.as_server(db).await?;
    let member = db.fetch_member(&server.id, &user.id).await.is_ok();
    let tag = server_tag_now(&server).await;
    if !member && tag.is_none() {
        return Err(create_error!(NotFound));
    }
    // the Discover keywords, only while the server is listed there
    let tags = if server.is_listed() {
        db.fetch_discover_request_by_item_id(DiscoverRequestType::Server, &server.id)
            .await
            .map(|request| request.tags)
            .unwrap_or_default()
    } else {
        vec![]
    };
    Ok(Json(v0::ServerProfile {
        member_count: server.get_approximate_member_count(db).await,
        online_count: server.get_approximate_online_count(db).await,
        link: server.vanity_invite.as_ref().map(|vanity| vanity.code.clone()),
        tags,
        id: server.id,
        name: server.name,
        icon: server.icon.map(Into::into),
        banner: server.banner.map(Into::into),
        description: server.description,
        access: server.access.unwrap_or_default(),
        tag,
        member,
    }))
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn tags_are_short_and_plain() {
        assert_eq!(clean_server_tag(" ab ").unwrap(), "AB");
        assert_eq!(clean_server_tag("x").unwrap(), "X");
        assert_eq!(clean_server_tag("a!?#").unwrap(), "A!?#");
        assert_eq!(clean_server_tag("زرز").unwrap(), "زرز");
        assert_eq!(clean_server_tag("١٢").unwrap(), "١٢");
        for bad in ["", "abcde", "a b", "😀", "ä", "a/b"] {
            assert!(clean_server_tag(bad).is_err(), "{bad}");
        }
        assert_eq!(clean_colour("#A0B1C2").unwrap(), "#a0b1c2");
        assert!(clean_colour("red").is_err());
        let active = vec!["server_tag".to_string()];
        assert_eq!(check_badge("shield", &active).unwrap(), "shield");
        // every badge comes with the tag; without it, none
        assert_eq!(check_badge("cat", &active).unwrap(), "cat");
        let locked = check_badge("cat", &[]).unwrap_err();
        assert!(matches!(
            locked.error_type,
            revolt_result::ErrorType::ServerTagInvalid { ref reason, .. } if reason == "locked"
        ));
        let unknown = check_badge("unicorn", &active).unwrap_err();
        assert!(matches!(
            unknown.error_type,
            revolt_result::ErrorType::ServerTagInvalid { ref reason, .. } if reason == "unknown"
        ));
    }
}
