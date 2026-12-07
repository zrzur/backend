use std::str::FromStr;

use iso8601_timestamp::{Duration, Timestamp};
use revolt_database::FieldsUser;
use revolt_database::{
    util::reference::Reference, CommunityItemKind, CommunityItemStatus, Database, Emoji,
    EmojiParent, File, PartialUser, Session, StaffPermission, User,
};
use ulid::Ulid;
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::serde::json::Json;
use rocket::State;
use validator::Validate;

/// Stop a text the platform word list matches
async fn refuse_listed_words(db: &Database, text: &str) -> Result<()> {
    match revolt_database::check_platform_words(db, text).await? {
        Some(category) => Err(create_error!(ProfileTextFiltered {
            category: format!("{category:?}"),
        })),
        None => Ok(()),
    }
}

/// Longest a status may stay up before the server clears it
const STATUS_EXPIRY_MAX_DAYS: i64 = 7;
/// A client clock a little behind still gets "7 days" through
const STATUS_EXPIRY_GRACE_MINUTES: i64 = 2;

/// A status emoji is one unicode emoji, or a custom emoji from a server the
/// user is in (the same rule as using it in a message there)
async fn check_status_emoji(db: &Database, user: &User, emoji: &str) -> Result<()> {
    let refuse = || {
        create_error!(FailedValidation {
            error: "status.emoji is not an emoji you can use".to_string(),
        })
    };

    if Ulid::from_str(emoji).is_ok() {
        let found = db.fetch_emoji(emoji).await.map_err(|_| refuse())?;
        let EmojiParent::Server { id: server } = found.parent else {
            return Err(refuse());
        };
        db.fetch_member(&server, &user.id).await.map_err(|_| refuse())?;
        Ok(())
    } else if Emoji::is_permissible_unicode(emoji) {
        Ok(())
    } else {
        Err(refuse())
    }
}

/// An expiry lies in the future and at most a week away
fn check_status_expiry(at: Timestamp) -> Result<()> {
    let now = Timestamp::now_utc();
    let latest = now
        + Duration::days(STATUS_EXPIRY_MAX_DAYS)
        + Duration::minutes(STATUS_EXPIRY_GRACE_MINUTES);
    if at <= now || at > latest {
        return Err(create_error!(FailedValidation {
            error: "status.expires_at must be within the next 7 days".to_string(),
        }));
    }
    Ok(())
}

/// Another person's profile, flags or badge bits: only a staff Owner whose
/// `privileged` flag is in effect, holding `platform.users.suspend`, with a
/// fresh step-up on the console session of this sign-in. The flag alone is
/// not enough (security review F11).
async fn staff_edit(db: &Database, user: &User, session: Option<&Session>) -> Result<()> {
    if !user.privileged {
        return Err(create_error!(NotPrivileged));
    }
    let fresh = match session {
        Some(session) => {
            revolt_database::privileged_step_up_in_effect(db, &user.id, &session.id, StaffPermission::UsersSuspend).await
        }
        None => false,
    };
    if fresh {
        Ok(())
    } else {
        Err(create_error!(NotElevated))
    }
}

/// # Edit User
///
/// Edit currently authenticated user.
#[openapi(tag = "User Information")]
#[patch("/<target>", data = "<data>")]
pub async fn edit(
    db: &State<Database>,
    mut user: User,
    session: Option<Session>,
    target: Reference<'_>,
    data: Json<v0::DataEditUser>,
) -> Result<Json<v0::User>> {
    let data = data.into_inner();
    data.validate().map_err(|error| revolt_database::util::validation::validation_failed(&error))?;

    // Profile look: only known fonts / decorations and #rrggbb colours
    if let Some(style) = &data.style {
        style.validate_style().map_err(|error| create_error!(FailedValidation { error: error.to_string() }))?;
    }

    // Filter out invalid edit fields
    if data.badges.is_some() || data.flags.is_some() {
        staff_edit(db, &user, session.as_ref()).await?;
    }

    // The platform word list reads what others see of a profile
    let public_text = [
        data.display_name.as_deref(),
        data.pronouns.as_deref(),
        data.status.as_ref().and_then(|status| status.text.as_deref()),
        data.profile.as_ref().and_then(|profile| profile.content.as_deref()),
    ];
    for text in public_text.into_iter().flatten() {
        refuse_listed_words(db, text).await?;
    }

    // If we want to edit a different user than self, ensure we have
    // permissions and subsequently replace the user in question
    if target.id != "@me" && target.id != user.id {
        let target_user = target.as_user(db).await?;
        let is_bot_owner = target_user
            .bot
            .as_ref()
            .map(|bot| bot.owner == user.id)
            .unwrap_or_default();

        if !is_bot_owner {
            staff_edit(db, &user, session.as_ref()).await?;
        }

        user = target_user;
    }

    // Badges are given and taken only through the one badge gate (admin
    // console, `/badge`, `zrzur-staff badge`; audited, no self-grant): the
    // raw bitfield can't change them
    if let Some(badges) = data.badges {
        let managed = revolt_database::managed_badge_bits();
        if badges as u32 & managed != user.badges.unwrap_or_default() as u32 & managed {
            return Err(create_error!(InvalidOperation));
        }
    }

    // nobody else may look like Zrzur; a name kept from before this rule
    // may be sent back unchanged
    if data.display_name.as_deref().is_some_and(|name| {
        revolt_database::passes_for_official(name)
            && !user.official
            && user.display_name.as_deref() != Some(name)
    }) {
        return Err(create_error!(InvalidUsername));
    }

    // Exit out early if nothing is changed
    if data.display_name.is_none()
        && data.pronouns.is_none()
        && data.status.is_none()
        && data.profile.is_none()
        && data.avatar.is_none()
        && data.badges.is_none()
        && data.flags.is_none()
        && data.style.is_none()
        && data.shown_team.is_none()
        && data.remove.is_empty()
    {
        return Ok(Json(user.into_self(false).await));
    }

    // 1. Remove fields from object
    if data.remove.contains(&v0::FieldsUser::Avatar) {
        if let Some(avatar) = &user.avatar {
            db.mark_attachment_as_deleted(&avatar.id).await?;
        }
    }

    if data.remove.contains(&v0::FieldsUser::ProfileBackground) {
        if let Some(profile) = &user.profile {
            if let Some(background) = &profile.background {
                db.mark_attachment_as_deleted(&background.id).await?;
            }
        }
    }

    for field in &data.remove {
        let field: FieldsUser = field.clone().into();
        user.remove_field(&field);
    }

    let mut partial: PartialUser = PartialUser {
        display_name: data.display_name,
        pronouns: data.pronouns,
        badges: data.badges,
        flags: data.flags,
        ..Default::default()
    };

    // The team tag beside the name: only a team the person is in, with
    // its tag copied here so nothing looks the team up per message
    // Wearing a team's tag: the choice, and the pill while the team's
    // level shows it (none below, clearing an older pill)
    let mut clear_pill = false;
    if let Some(team) = &data.shown_team {
        if data.remove.contains(&v0::FieldsUser::ShownTeam)
            || data.remove.contains(&v0::FieldsUser::TeamTag)
        {
            return Err(create_error!(InvalidOperation));
        }
        let (shown, pill) = revolt_database::wear_team(db, &user, team).await?;
        partial.shown_team = Some(shown);
        clear_pill = pill.is_none();
        partial.team_tag = pill;
    }

    // An empty style is the same as removing it
    let mut remove = data.remove;
    // taking the tag off removes the choice and the pill together
    if remove.contains(&v0::FieldsUser::ShownTeam) || remove.contains(&v0::FieldsUser::TeamTag) {
        remove.retain(|field| {
            !matches!(field, v0::FieldsUser::ShownTeam | v0::FieldsUser::TeamTag)
        });
        remove.push(v0::FieldsUser::ShownTeam);
        remove.push(v0::FieldsUser::TeamTag);
    }
    if clear_pill && user.team_tag.is_some() {
        remove.push(v0::FieldsUser::TeamTag);
    }
    if let Some(mut style) = data.style {
        // Image ids of community items are filled in here, never by clients
        style.decoration_file = None;
        style.nameplate_file = None;
        style.effect_file = None;
        style.profile_frame_file = None;
        for (value, file, kind) in [
            (
                style.decoration.clone(),
                &mut style.decoration_file,
                CommunityItemKind::Decoration,
            ),
            (
                style.nameplate.clone(),
                &mut style.nameplate_file,
                CommunityItemKind::Nameplate,
            ),
            (
                style.effect.clone(),
                &mut style.effect_file,
                CommunityItemKind::Effect,
            ),
            (
                style.profile_frame.clone(),
                &mut style.profile_frame_file,
                CommunityItemKind::Frame,
            ),
        ] {
            if let Some(id) = value.as_deref().and_then(v0::community_item_ref) {
                let item = db.fetch_community_item(id).await?;
                if item.kind != kind {
                    return Err(create_error!(InvalidOperation));
                }
                if !crate::routes::community::kind_open(
                    &kind,
                    &revolt_config::config().await.features.community,
                ) {
                    return Err(create_error!(InvalidOperation));
                }
                // what the user wears now, so saving other fields keeps it
                let (worn, worn_file) = match (&user.style, &kind) {
                    (Some(s), CommunityItemKind::Decoration) => {
                        (s.decoration.clone(), s.decoration_file.clone())
                    }
                    (Some(s), CommunityItemKind::Nameplate) => {
                        (s.nameplate.clone(), s.nameplate_file.clone())
                    }
                    (Some(s), CommunityItemKind::Effect) => {
                        (s.effect.clone(), s.effect_file.clone())
                    }
                    (Some(s), CommunityItemKind::Frame) => {
                        (s.profile_frame.clone(), s.profile_frame_file.clone())
                    }
                    (None, _) => (None, None),
                };
                if item.status == CommunityItemStatus::Published
                    && !revolt_database::creator_is_suspended(db, &item.creator_id).await?
                {
                    if worn != value {
                        if let Some(popularity) = db.record_community_item_use(id, &user.id).await? {
                            // open galleries sort and show by it
                            let event = revolt_database::events::client::EventV1::CommunityItemPopularity {
                                id: id.to_string(),
                                popularity,
                            };
                            event.p(revolt_database::DESIGNS_TOPIC.to_string()).await;
                        }
                    }
                    *file = Some(item.file.id);
                } else if worn == value && worn_file.is_some() {
                    // only published designs can be put on
                    *file = worn_file;
                } else {
                    return Err(create_error!(InvalidOperation));
                }
            }
        }

        if style.is_empty() {
            if !remove.contains(&v0::FieldsUser::Style) {
                user.remove_field(&FieldsUser::Style);
                remove.push(v0::FieldsUser::Style);
            }
        } else {
            partial.style = Some(style);
        }
    }

    // 2. Apply new avatar
    if let Some(avatar) = data.avatar {
        partial.avatar = Some(File::use_user_avatar(db, &avatar, &user.id, &user.id).await?);
    }

    // 3. Apply new status
    if let Some(status) = data.status {
        let mut new_status = user.status.take().unwrap_or_default();
        // a status that already ran out is gone, whatever crond has done
        if new_status.expires_at.is_some_and(|at| at <= Timestamp::now_utc()) {
            new_status.text = None;
            new_status.emoji = None;
            new_status.expires_at = None;
        }

        if let Some(emoji) = &status.emoji {
            check_status_emoji(db, &user, emoji).await?;
        }
        if let Some(at) = status.expires_at {
            check_status_expiry(at)?;
        }

        // the same text again with nothing else (an older client, or an
        // approved change request) keeps the emoji and expiry it has
        let same_text_only = status.emoji.is_none()
            && status.expires_at.is_none()
            && status.text.is_some()
            && status.text == new_status.text;
        if same_text_only {
            // nothing to change in text, emoji or expiry
        } else if let Some(text) = status.text {
            // a new text brings its own emoji and expiry; an older client
            // that only sends text never keeps a timer it cannot see
            new_status.text = Some(text);
            new_status.emoji = status.emoji;
            new_status.expires_at = status.expires_at;
        } else {
            if status.emoji.is_some() {
                new_status.emoji = status.emoji;
            }
            if status.expires_at.is_some() {
                new_status.expires_at = status.expires_at;
            }
        }

        let has_text = new_status
            .text
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty());
        if new_status.expires_at.is_some() && !has_text && new_status.emoji.is_none() {
            return Err(create_error!(FailedValidation {
                error: "status.expires_at needs a status text or emoji".to_string(),
            }));
        }

        if let Some(presence) = status.presence {
            new_status.presence = Some(presence.into());
        }

        partial.status = Some(new_status);
    }

    // 4. Apply new profile
    if let Some(profile) = data.profile {
        let mut new_profile = user.profile.take().unwrap_or_default();
        if let Some(content) = &profile.content {
            new_profile.content = Some(content.clone());
        }

        if let Some(background) = &profile.background {
            new_profile.background =
                Some(File::use_background(db, background, &user.id, &user.id).await?);
        }

        super::profile_fields::apply(&mut new_profile, &profile)?;
        if profile.links.is_some() {
            for link in &new_profile.links {
                refuse_listed_words(db, link).await?;
            }
        }

        partial.profile = Some(new_profile);
    }

    let invisible = |user: &User| {
        matches!(
            user.status,
            Some(revolt_database::UserStatus {
                presence: Some(revolt_database::Presence::Invisible),
                ..
            })
        )
    };
    let was_invisible = invisible(&user);
    let hid_member_since = user.hides_member_since();
    user.update(db, partial, remove.into_iter().map(Into::into).collect())
    .await?;

    // the account-age badges follow "Member since": tell everyone at once
    if hid_member_since != user.hides_member_since() {
        revolt_database::publish_badges(&user).await;
    }

    // going invisible hides what you are doing from others, coming back
    // shows it again (rich presence; nothing when there is none)
    if was_invisible != invisible(&user)
        && revolt_database::util::activity::enabled().await
        && !revolt_database::util::activity::list(&user.id).await.is_empty()
    {
        revolt_database::util::activity::publish(db, &user).await;
    }

    Ok(Json(user.into_self(false).await))
}
