//! The generic desk: the command tree, one dispatcher, and confirmation of
//! changing commands through server-stored pending actions.
//!
//! - `GET /staff/desk/commands`: the `/desk` tree for the enabled areas.
//! - `POST /staff/desk/run`: a `/desk` press. Every Phase 0 check
//!   (`desk_actor`), then the command must be registered exactly as
//!   offered; group, sub-command, options and language come only from the
//!   stored interaction. A reading command answers at once; a changing one
//!   only stores a pending action and answers with its confirmation card.
//! - `POST /staff/desk/confirm`: a press on the card's Confirm button
//!   (`zd:confirm:<pending id>`). Nothing but the id is taken from the
//!   button; the action, target, options and language are the stored ones.
//!
//! The card check: the pending action names the command interaction whose
//! first private answer the card is (`card_interaction`, known to the
//! server when it answers `/run`). A confirmation counts only when the
//! button was pressed on that first answer (never a follow-up), by the same
//! person, and the answer's text is exactly the server's
//! `canonical_render` of the card, with one row holding only the Confirm
//! button (style Danger for an irreversible action). The first press binds
//! the message (`card_message`); a later press (after a step-up) must come
//! from the same message.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use futures::future::BoxFuture;
use revolt_config::FeaturesStaffDesk;
use revolt_database::{
    AuditOutcome, AuditRecord, Database, DeskPending, Interaction, InteractionSource, User,
    record_platform_audit, staff_now,
};
use revolt_models::v0::{ButtonStyle, Component, ComponentBlock, InteractionType};
use revolt_result::{ErrorType, Result, create_error};
use rocket::{State, serde::json::Json};
use ulid::Ulid;

use super::super::{StaffContext, audited::audited};
use super::actor::{DataDeskInteraction, Expect, desk_actor};
use super::lookup::PAGE_PREFIX;
use super::registry::{self, DeskCommand, DeskCommandTree, DeskInput, Lang, texts};
use super::view::{DeskButton, DeskButtonStyle, DeskView};
use crate::util::on_heap::on_heap;

const PATH_RUN: &str = "/staff/desk/run";
const PATH_CONFIRM: &str = "/staff/desk/confirm";
const PATH_ACT: &str = "/staff/desk/act";
/// Custom id prefix of the review room's buttons and forms
/// (`zd:act:<action>:<id>`)
pub const ACT_PREFIX: &str = "zd:act:";
/// The room's form that edits a bot's profile (`zd:act:bot-edit:<bot id>`)
const EDIT_PREFIX: &str = "zd:act:bot-edit:";
/// Longest description of a bot's profile, as for anyone's profile
const DESCRIPTION_MAX: usize = 2000;
/// Custom id prefix of a confirmation button
pub const CONFIRM_PREFIX: &str = "zd:confirm:";

/// # Desk: command tree
///
/// The `/desk` command the bot registers, exactly: the always-offered
/// sub-commands and those of the enabled areas. 404 when the desk is off
/// or the caller is not its bot.
#[get("/desk/commands")]
pub async fn commands(user: User) -> Result<Json<Vec<DeskCommandTree>>> {
    let settings = super::settings(&user).await?;
    Ok(Json(registry::desk_tree(
        &settings,
        registry::plugins_on().await,
    )))
}

/// The command a page press belongs to, and the page it asks for. The
/// press must name a `/desk` command of the same person and the desk bot
/// (checked before anything else is said about it), be made on an answer
/// of that command or of an earlier page press of it, and ask for a page
/// from 1 to 1000. A refusal gives the reason for the record.
async fn page_origin(
    db: &Database,
    settings: &FeaturesStaffDesk,
    pressed: &Interaction,
) -> std::result::Result<(Interaction, u32), (&'static str, revolt_result::Error)> {
    let refuse = |why: &'static str| (why, create_error!(InvalidOperation));
    let rest = pressed
        .custom_id
        .as_deref()
        .and_then(|custom| custom.strip_prefix(PAGE_PREFIX))
        .ok_or_else(|| refuse("not a page button"))?;
    let (origin_id, page) = rest
        .rsplit_once(':')
        .ok_or_else(|| refuse("not a page button"))?;
    // whose command it is comes first: a stranger learns nothing about it
    let origin = db
        .fetch_interaction(origin_id)
        .await
        .map_err(|_| refuse("not a command of the presser"))?;
    // a typed desk command, or a room button that opened a list
    let command = origin.kind == InteractionType::Command
        && origin
            .command_name
            .as_deref()
            .is_some_and(registry::is_desk_command);
    let room = matches!(
        origin.kind,
        InteractionType::Component | InteractionType::ModalSubmit
    ) && origin
        .custom_id
        .as_deref()
        .is_some_and(|custom| custom.starts_with(ACT_PREFIX));
    if !(command || room)
        || origin.application_id != settings.bot
        || origin.user_id != pressed.user_id
    {
        return Err(refuse("not a command of the presser"));
    }
    let Some(InteractionSource::Ephemeral { interaction_id, .. }) = &pressed.source else {
        return Err(refuse("not pressed on a private answer"));
    };
    if interaction_id != &origin.id {
        let parent = db
            .fetch_interaction(interaction_id)
            .await
            .map_err(|_| refuse("not pressed on an answer of that command"))?;
        let of_origin = format!("{PAGE_PREFIX}{}:", origin.id);
        let same = parent.user_id == pressed.user_id
            && parent.application_id == settings.bot
            && parent
                .custom_id
                .as_deref()
                .is_some_and(|custom| custom.starts_with(&of_origin));
        if !same {
            return Err(refuse("not pressed on an answer of that command"));
        }
    }
    let page: u32 = page
        .parse()
        .ok()
        .filter(|p| (1..=1000).contains(p))
        .ok_or_else(|| refuse("page out of range"))?;
    if origin.is_expired() {
        return Err(("command expired", create_error!(InteractionExpired)));
    }
    Ok((origin, page))
}

/// # Desk: run a command
///
/// From any `/desk` command of the registry, or a page button of a list it
/// answered (`zd:page:<command>:<page>`). Reading commands answer with
/// their view; changing ones with a confirmation card.
#[post("/desk/run", data = "<data>")]
pub async fn run(
    db: &State<Database>,
    user: User,
    data: Json<DataDeskInteraction>,
) -> Result<Json<DeskView>> {
    let (staff, pressed) = desk_actor(
        db,
        &user,
        &data,
        Expect::CommandOrButton(PAGE_PREFIX),
        PATH_RUN,
    )
    .await?;
    let settings = super::settings(&user).await?;
    // a page press stands for its command: every check below is on that
    let paging = pressed.kind == InteractionType::Component;
    let (interaction, page) = if paging {
        match page_origin(db, &settings, &pressed).await {
            Ok(found) => found,
            Err((why, error)) => {
                let mut record = staff.record("staff.desk.page", None);
                record.summary = Some(format!("desk: {why}"));
                record_platform_audit(db, record, AuditOutcome::Denied).await?;
                return Err(error);
            }
        }
    } else {
        (pressed, 1)
    };
    // the next page of a list a room button opened
    if paging && interaction.kind != InteractionType::Command {
        let db: &Database = db;
        // on the heap: a lookup is deep, and `/run` stays small (see on_heap)
        return on_heap(|| room_page(db, &staff, &settings, &interaction, page))
            .await
            .map(Json);
    }
    if !registry::registered_as_offered(db, &settings, &interaction).await {
        let mut record = staff.record("staff.desk.command", None);
        record.summary = Some("desk: command not as offered".to_string());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(InvalidOperation));
    }
    // `login`, `logout` and `stepup` have their own routes
    let (group, name, options) =
        registry::chosen(&interaction).ok_or_else(|| create_error!(InvalidOperation))?;
    let entry = registry::find(
        interaction.command_name.as_deref().unwrap_or_default(),
        group,
        name,
    )
    .ok_or_else(|| create_error!(InvalidOperation))?;
    if !entry.offered(&settings) {
        return Err(create_error!(NotFound));
    }
    // the presser may use this command at all: refused (and recorded)
    // before anyone is looked up
    if let Some(permission) = entry.permission {
        staff.require_protective(db, permission).await?;
    }
    // people are typed as an id or name#tag: found here, before the card
    let options = registry::resolve_people(db, entry, options).await?;
    let input = DeskInput {
        options,
        areas: settings.areas.clone(),
        lang: Lang::from_locale(interaction.locale.as_deref()),
        pending: None,
        page,
        origin: interaction.id.clone(),
    };
    if entry.changes {
        // a changing command has no pages: its card is made once, from
        // the command itself, never from a button
        if paging {
            let mut record = staff.record("staff.desk.page", None);
            record.summary = Some("desk: a changing command has no pages".to_string());
            record_platform_audit(db, record, AuditOutcome::Denied).await?;
            return Err(create_error!(InvalidOperation));
        }
        return propose(db, &staff, &settings, &interaction, entry, input)
            .await
            .map(Json);
    }
    registry::dispatch(db, &staff, entry, &input)
        .await
        .map(|view| Json(view.finish()))
}

/// A page of a list a room button opened: the button stands for its
/// command exactly as on the first page (the same action and id, and for a
/// form the options the server checked and kept then), with every check of
/// the first page again
async fn room_page(
    db: &Database,
    staff: &StaffContext,
    settings: &FeaturesStaffDesk,
    origin: &Interaction,
    page: u32,
) -> Result<DeskView> {
    let custom = origin.custom_id.as_deref().unwrap_or_default();
    // a form's values are gone: the options the server checked on the
    // first page were kept with it; a button had no form at all
    let found = if origin.kind == InteractionType::ModalSubmit {
        super::actions::room_entry(custom).map(|entry| (entry, origin.command_options.clone()))
    } else {
        super::actions::room_command(custom, &|_: &str| String::new())
    };
    let Some((entry, options)) = found.filter(|(entry, _)| !entry.changes) else {
        let mut record = staff.record("staff.desk.page", None);
        record.summary = Some("desk: not a list of a room button".to_string());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(InvalidOperation));
    };
    if !entry.offered(settings) {
        return Err(create_error!(NotFound));
    }
    if let Some(permission) = entry.permission {
        staff.require_protective(db, permission).await?;
    }
    let options = registry::resolve_people(db, entry, options).await?;
    let input = DeskInput {
        options,
        areas: settings.areas.clone(),
        lang: Lang::from_locale(origin.locale.as_deref()),
        pending: None,
        page,
        origin: origin.id.clone(),
    };
    registry::dispatch(db, staff, entry, &input)
        .await
        .map(|view| view.finish())
}

/// What the room's form may change besides the description and links: a
/// field the form did not have is `None` and stays as it is
#[derive(Default)]
struct BotEditExtras<'a> {
    /// The name people see (2 to 32 characters; empty keeps it)
    name: Option<&'a str>,
    /// https link to the bot's privacy policy (empty keeps it, `-` removes it)
    privacy: Option<&'a str>,
    /// https link to the bot's terms of service (empty keeps it, `-` removes it)
    terms: Option<&'a str>,
}

/// A reviewer fixes a bot's public description and links (one per line),
/// and, when the form has them, its shown name and its privacy and terms
/// links, before deciding or when someone misused them (an empty field keeps
/// what is there, `-` removes a link): the same checks as anyone's own
/// profile (clean links, the platform's word list, https),
/// for staff who may decide reviews. Recorded in the platform audit log
/// first, with what it was before.
async fn edit_bot_profile(
    db: &Database,
    staff: &StaffContext,
    bot_id: &str,
    description: &str,
    links: &str,
    extras: BotEditExtras<'_>,
) -> Result<DeskView> {
    staff
        .require_protective(db, revolt_database::StaffPermission::ReviewsBots)
        .await?;
    if bot_id.is_empty() || bot_id.len() > 64 || !bot_id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(create_error!(InvalidOperation));
    }
    let mut bot = db.fetch_bot(bot_id).await?;
    if bot.owner == staff.user.id {
        return Err(create_error!(NotPrivileged));
    }
    if description.chars().count() > DESCRIPTION_MAX {
        return Err(create_error!(FailedValidation {
            error: format!("the description is longer than {DESCRIPTION_MAX} characters")
        }));
    }
    let raw: Vec<String> = links
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    let links = crate::routes::users::profile_fields::clean_links(&raw)?;
    let name = extras.name.map(str::trim).filter(|n| !n.is_empty());
    if let Some(name) = name {
        let length = name.chars().count();
        if !(2..=32).contains(&length) || !revolt_models::v0::RE_DISPLAY_NAME.is_match(name) {
            return Err(create_error!(FailedValidation {
                error: "the name is 2 to 32 characters, on one line".to_string()
            }));
        }
    }
    let link_or_none = |value: Option<&str>, field: &str| -> Result<Option<String>> {
        match value.map(str::trim) {
            None | Some("") => Ok(None),
            Some("-") => Ok(Some(String::new())),
            Some(link) => crate::routes::bots::verification::required_link(link, field).map(Some),
        }
    };
    let privacy = link_or_none(extras.privacy, "privacy_policy_url")?;
    let terms = link_or_none(extras.terms, "terms_of_service_url")?;
    for text in std::iter::once(description.to_string())
        .chain(links.iter().cloned())
        .chain(name.map(str::to_string))
    {
        if let Some(category) = revolt_database::check_platform_words(db, &text).await? {
            return Err(create_error!(ProfileTextFiltered {
                category: format!("{category:?}")
            }));
        }
    }
    let mut user = db.fetch_user(&bot.id).await?;
    let mut profile = user.profile.clone().unwrap_or_default();
    let before = (profile.content.clone().unwrap_or_default(), profile.links.join(" "));
    profile.content = (!description.is_empty()).then(|| description.to_string());
    profile.links = links;
    let mut changed = Vec::new();
    if name.is_some_and(|n| user.display_name.as_deref() != Some(n)) {
        changed.push(format!("name (was {})", user.display_name.as_deref().unwrap_or(&user.username)));
    }
    if privacy.as_ref().is_some_and(|p| p != &bot.privacy_policy_url) {
        changed.push(format!("privacy link (was {})", if bot.privacy_policy_url.is_empty() { "none" } else { &bot.privacy_policy_url }));
    }
    if terms.as_ref().is_some_and(|t| t != &bot.terms_of_service_url) {
        changed.push(format!("terms link (was {})", if bot.terms_of_service_url.is_empty() { "none" } else { &bot.terms_of_service_url }));
    }
    let mut record = staff.record(
        "staff.bot.profile.edit",
        Some(revolt_database::StaffPermission::ReviewsBots),
    );
    record.target_kind = Some("bot".to_string());
    record.target_id = Some(bot.id.clone());
    record.summary = Some(format!(
        "desk: profile edited (before: {} chars, links {}){}",
        before.0.chars().count(),
        if before.1.is_empty() { "none" } else { before.1.as_str() },
        if changed.is_empty() { String::new() } else { format!("; also {}", changed.join(", ")) }
    ));
    record_platform_audit(db, record, AuditOutcome::Success).await?;
    user.update(
        db,
        revolt_database::PartialUser {
            profile: Some(profile),
            display_name: name.map(str::to_string),
            ..Default::default()
        },
        vec![],
    )
    .await?;
    if privacy.is_some() || terms.is_some() {
        bot.update(
            db,
            revolt_database::PartialBot {
                privacy_policy_url: privacy,
                terms_of_service_url: terms,
                ..Default::default()
            },
            vec![],
        )
        .await?;
    }
    Ok(DeskView::new("Bot profile updated")
        .line(format!(
            "The profile of <@{}> is saved{}.",
            bot.id,
            if changed.is_empty() { String::new() } else { format!(": {}", changed.join(", ")) }
        ))
        .finish())
}

/// # Desk: a press in the review room
///
/// A button (or the form of one) on a card the desk bot posted in its
/// review room: `zd:act:<action>:<id>`. Every check of `/run` applies (the
/// desk's place, the presser's staff grant and desk session), the press
/// stands for one desk command with fixed options, and the answer is that
/// command's confirmation card: nothing changes before Confirm.
#[post("/desk/act", data = "<data>")]
pub async fn act(
    db: &State<Database>,
    user: User,
    data: Json<DataDeskInteraction>,
) -> Result<Json<DeskView>> {
    let checked =
        super::actor::press(db, &user, &data, Expect::PressPrefix(ACT_PREFIX), PATH_ACT).await?;
    // a form with the person's code in it: signed in (if they weren't) and
    // confirmed in one go (owner, 2026-12-01: fill once, confirm once)
    let code = super::session::code_in_form(db, &checked).await?;
    let (staff, pressed) = super::actor::context(db, checked).await?;
    let settings = super::settings(&user).await?;
    // the bot's profile, edited from the room's form: done at once, recorded
    if let Some(bot_id) = pressed
        .custom_id
        .as_deref()
        .and_then(|custom| custom.strip_prefix(EDIT_PREFIX))
    {
        if pressed.kind != InteractionType::ModalSubmit {
            return Err(create_error!(InvalidOperation));
        }
        let present = |id: &str| pressed.modal_fields.iter().any(|f| f.custom_id == id);
        let extra = |id: &str| present(id).then(|| super::actor::field(&pressed, id));
        return edit_bot_profile(
            db,
            &staff,
            bot_id,
            super::actor::field(&pressed, "description"),
            super::actor::field(&pressed, "links"),
            BotEditExtras {
                name: extra("name"),
                privacy: extra("privacy"),
                terms: extra("terms"),
            },
        )
        .await
        .map(Json);
    }
    let form = |name: &str| super::actor::form_value(&pressed, name);
    let Some((entry, options)) = pressed
        .custom_id
        .as_deref()
        .and_then(|custom| super::actions::room_command(custom, &form))
    else {
        let mut record = staff.record("staff.desk.act", None);
        record.summary = Some("desk: not a room action".to_string());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(InvalidOperation));
    };
    if !entry.offered(&settings) {
        return Err(create_error!(NotFound));
    }
    if let Some(permission) = entry.permission {
        staff.require_protective(db, permission).await?;
    }
    // a list from a form: its next pages need what the form said, and the
    // form's own values are gone once read (see actor::press)
    if !entry.changes && pressed.kind == InteractionType::ModalSubmit {
        db.keep_interaction_options(&pressed.id, &options).await?;
    }
    let options = registry::resolve_people(db, entry, options).await?;
    // Give badge with a program badge its record doesn't back: the
    // leadership's "give now" in the same press, instead of a refusal and a
    // second form (owner, 2026-12-01). A typed `badge give` still refuses.
    let entry = match give_now_instead(db, &staff, entry, &options).await? {
        Some(direct) if direct.offered(&settings) => direct,
        _ => entry,
    };
    let input = DeskInput {
        options,
        areas: settings.areas.clone(),
        lang: Lang::from_locale(pressed.locale.as_deref()),
        pending: None,
        page: 1,
        origin: pressed.id.clone(),
    };
    // a changing command shows its confirmation card; a reading one answers
    if entry.changes {
        let view = propose(db, &staff, &settings, &pressed, entry, input).await?;
        // the code typed in the form is the card's fresh code: Confirm runs
        if code {
            super::session::step_up_after_card(db, &staff).await?;
        }
        return Ok(Json(view));
    }
    registry::dispatch(db, &staff, entry, &input)
        .await
        .map(|view| Json(view.finish()))
}

/// The leadership's "give now" for a Give badge press of a program badge
/// that its record doesn't back (the plain grant would refuse it as
/// ineligible). `None`: the press stays Give badge, refusals included.
async fn give_now_instead(
    db: &Database,
    staff: &StaffContext,
    entry: &DeskCommand,
    options: &[revolt_models::v0::InteractionDataOption],
) -> Result<Option<&'static DeskCommand>> {
    if entry.key() != "badge.give" {
        return Ok(None);
    }
    let text = |name: &str| {
        options.iter().find(|o| o.name == name).and_then(|o| match &o.value {
            Some(revolt_models::v0::InteractionOptionValue::String(v)) => Some(v.trim().to_string()),
            _ => None,
        })
    };
    let (Some(badge), Some(user)) = (text("badge"), text("user")) else {
        return Ok(None);
    };
    let Some(definition) = revolt_database::badge_definition(&badge) else {
        return Ok(None);
    };
    if !revolt_database::owner_grant_badge(definition) || user == staff.user.id {
        return Ok(None);
    }
    // backed by its record: the plain grant gives it
    if revolt_database::badge_eligibility(db, &user, definition.id)
        .await?
        .is_none()
    {
        return Ok(None);
    }
    if !super::super::ranks::leads(db, staff).await? {
        return Ok(None);
    }
    Ok(registry::find_key("badge.give_direct"))
}

/// The confirmation card of a pending action, as the bot must show it
fn card(pending: &DeskPending, irreversible: bool) -> DeskView {
    let lang = Lang::from_locale(pending.locale.as_deref());
    DeskView {
        content: String::new(),
        title: pending.title.clone(),
        fields: vec![],
        lines: pending.lines.clone(),
        page: None,
        pages: None,
        buttons: vec![DeskButton {
            label: texts::CONFIRM.get(lang).to_string(),
            action_id: format!("{CONFIRM_PREFIX}{}", pending.id),
            style: if irreversible {
                DeskButtonStyle::Danger
            } else {
                DeskButtonStyle::Primary
            },
        }],
    }
    .finish()
}

/// A changing command: checks the presser may do it, stores what was asked
/// and answers with the confirmation card. Nothing changes yet, and nothing
/// is recorded (the confirmation and refusals are).
async fn propose(
    db: &Database,
    staff: &StaffContext,
    settings: &FeaturesStaffDesk,
    interaction: &Interaction,
    entry: &DeskCommand,
    input: DeskInput,
) -> Result<DeskView> {
    if let Some(permission) = entry.permission {
        staff.require_protective(db, permission).await?;
    }
    let prepare = entry
        .prepare
        .ok_or_else(|| create_error!(InvalidOperation))?;
    let prepared = prepare(db, staff, &input).await?;
    let irreversible = entry.irreversible || prepared.irreversible;
    let mut lines = prepared.lines;
    if entry
        .options
        .iter()
        .any(|o| matches!(o.name, "reason" | "note" | "public_note"))
    {
        lines.push(texts::WORDS_KEPT.get(input.lang).to_string());
    }
    if prepared.permanent {
        lines.push(texts::PERMANENT.get(input.lang).to_string());
    }
    if irreversible {
        lines.push(texts::FRESH_CODE.get(input.lang).to_string());
    }
    lines.push(texts::WITHIN.get(input.lang).to_string());
    // a card is never cut: what the person confirms is all of it
    if !super::view::fits(&prepared.title, &lines) {
        return Err(create_error!(FailedValidation {
            error: texts::TOO_LONG.to_string()
        }));
    }
    let pending = DeskPending {
        id: Ulid::new().to_string(),
        actor: staff.user.id.clone(),
        session: staff.session.id.clone(),
        bot: settings.bot.clone(),
        action: entry.key(),
        target_kind: prepared.target_kind,
        target: prepared.target,
        options: input.options.into_iter().chain(prepared.stored).collect(),
        card_interaction: interaction.id.clone(),
        card_message: None,
        title: prepared.title,
        lines,
        locale: interaction.locale.clone(),
        created_at: staff_now(),
        expires_at: DeskPending::expiry_from_now(),
        used: false,
        irreversible,
    };
    db.insert_desk_pending(&pending).await?;
    Ok(card(&pending, pending.irreversible))
}

/// Whether the button was pressed on the card the server made for this
/// pending action (see the module notes); binds the card message at the
/// first press
async fn on_the_card(
    db: &Database,
    settings: &FeaturesStaffDesk,
    interaction: &Interaction,
    pending: &DeskPending,
    irreversible: bool,
) -> Result<bool> {
    let Some(InteractionSource::Ephemeral {
        interaction_id,
        message_id,
    }) = &interaction.source
    else {
        return Ok(false);
    };
    if interaction_id != &pending.card_interaction {
        return Ok(false);
    }
    let Ok(parent) = db.fetch_interaction(interaction_id).await else {
        return Ok(false);
    };
    if parent.application_id != settings.bot || parent.user_id != interaction.user_id {
        return Ok(false);
    }
    // only the first answer: a follow-up is never the card
    let Some(message) = parent
        .ephemeral_message
        .as_ref()
        .filter(|m| &m.id == message_id)
    else {
        return Ok(false);
    };
    let expected = card(pending, irreversible);
    if !message.embeds.is_empty() || message.content.as_deref() != Some(expected.content.as_str()) {
        return Ok(false);
    }
    let want = &expected.buttons[0];
    let only_confirm = match message.components.as_slice() {
        [ComponentBlock::ActionRow { components }] => matches!(
            components.as_slice(),
            [Component::Button { style, label: Some(label), custom_id: Some(custom_id), .. }]
                if label == &want.label
                    && custom_id == &want.action_id
                    && (!irreversible || *style == ButtonStyle::Danger)
        ),
        _ => false,
    };
    if !only_confirm {
        return Ok(false);
    }
    db.bind_desk_pending_card(&pending.id, message_id).await
}

/// Runs a claimed pending action's handler through `audit` (production:
/// [`audited`], Success first, Failed on error). When the action did not
/// run (the first record could not be written) or its core asked for a
/// step-up, the claim is given back: the same card works again.
pub(super) async fn execute<'a, A, AF>(
    db: &'a Database,
    staff: &'a StaffContext,
    entry: &'a DeskCommand,
    pending: &DeskPending,
    input: &'a DeskInput,
    record: AuditRecord,
    audit: A,
) -> Result<DeskView>
where
    A: FnOnce(AuditRecord, BoxFuture<'a, Result<DeskView>>) -> AF,
    AF: std::future::Future<Output = Result<DeskView>>,
{
    let ran = Arc::new(AtomicBool::new(false));
    let started = ran.clone();
    let change: BoxFuture<'a, Result<DeskView>> = Box::pin(async move {
        started.store(true, Ordering::SeqCst);
        (entry.handler)(db, staff, input).await
    });
    match audit(record, change).await {
        Ok(view) => Ok(view.finish()),
        Err(error) => {
            if !ran.load(Ordering::SeqCst) || matches!(error.error_type, ErrorType::NotElevated) {
                db.release_desk_pending(&pending.id).await?;
            }
            Err(error)
        }
    }
}

/// # Desk: confirm a changing command
///
/// From the Confirm button of a card `/run` made. Same person, same desk
/// session, within ten minutes, once, on that card; irreversible actions
/// need a step-up made after the card (else `NotElevated`, and the same
/// card works after it). Executes the stored action.
#[post("/desk/confirm", data = "<data>")]
pub async fn confirm(
    db: &State<Database>,
    user: User,
    data: Json<DataDeskInteraction>,
) -> Result<Json<DeskView>> {
    let (staff, interaction) = desk_actor(
        db,
        &user,
        &data,
        Expect::ButtonPrefix(CONFIRM_PREFIX),
        PATH_CONFIRM,
    )
    .await?;
    let settings = super::settings(&user).await?;
    let id = interaction
        .custom_id
        .as_deref()
        .and_then(|custom| custom.strip_prefix(CONFIRM_PREFIX))
        .unwrap_or_default()
        .to_string();

    // unknown and someone else's answer alike: nothing tells them apart
    let Some(pending) = db.fetch_desk_pending(&id).await? else {
        let mut record = staff.record("staff.desk.confirm", None);
        record.summary = Some("desk: no such pending action".to_string());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(InteractionExpired));
    };
    let entry = registry::find_key(&pending.action);
    let base = || {
        let mut record = staff.record(
            &format!("staff.desk.{}", pending.action),
            entry.and_then(|e| e.permission),
        );
        record.target_kind = pending.target_kind.clone();
        record.target_id = pending.target.clone();
        record
    };
    let deny = |why: &str| -> AuditRecord {
        let mut record = base();
        record.summary = Some(format!("desk: {why}"));
        record
    };

    if pending.actor != staff.user.id || pending.bot != settings.bot {
        record_platform_audit(db, deny("not the person who asked"), AuditOutcome::Denied).await?;
        return Err(create_error!(InteractionExpired));
    }
    if pending.session != staff.session.id {
        record_platform_audit(
            db,
            deny("asked on another desk session"),
            AuditOutcome::Denied,
        )
        .await?;
        return Err(create_error!(NotPrivileged));
    }
    if pending.is_expired() {
        record_platform_audit(db, deny("confirmation expired"), AuditOutcome::Denied).await?;
        return Err(create_error!(InteractionExpired));
    }
    if pending.used {
        record_platform_audit(db, deny("already confirmed"), AuditOutcome::Denied).await?;
        return Err(create_error!(InteractionExpired));
    }
    let Some(entry) = entry.filter(|e| e.changes && e.offered(&settings)) else {
        record_platform_audit(db, deny("action no longer offered"), AuditOutcome::Denied).await?;
        return Err(create_error!(InvalidOperation));
    };
    let irreversible = entry.irreversible || pending.irreversible;
    if !on_the_card(db, &settings, &interaction, &pending, irreversible).await? {
        record_platform_audit(
            db,
            deny("not pressed on the card the server made"),
            AuditOutcome::Denied,
        )
        .await?;
        return Err(create_error!(InvalidOperation));
    }
    // the console's full check, again, on this press (step-up list included)
    let permission = entry
        .permission
        .ok_or_else(|| create_error!(InvalidOperation))?;
    staff.require(db, permission).await?;
    // irreversible: a step-up made after the card was made; the pending
    // action stays usable
    if irreversible {
        let fresh = staff
            .session
            .step_up_until
            .is_some_and(|until| until > staff.now)
            && staff
                .session
                .step_up_at
                .is_some_and(|at| at > pending.created_at);
        if !fresh {
            let mut record = staff.record("staff.step_up.missing", Some(permission));
            record.summary = Some(staff.path.clone());
            record_platform_audit(db, record, AuditOutcome::Denied).await?;
            return Err(create_error!(NotElevated));
        }
    }
    // the entry's own last check, on the stored options
    if let Some(verify) = entry.verify {
        let check = DeskInput {
            options: pending.options.clone(),
            areas: settings.areas.clone(),
            lang: Lang::from_locale(pending.locale.as_deref()),
            pending: Some(pending.id.clone()),
            page: 1,
            origin: pending.card_interaction.clone(),
        };
        if let Some(why) = verify(db, &staff, &check).await? {
            record_platform_audit(db, deny(why), AuditOutcome::Denied).await?;
            return Err(create_error!(InvalidOperation));
        }
    }
    // a panel gate that asks a code for each change asks it here too: the
    // step-up is used up, so one code allows exactly one change (as in the
    // console guard)
    let gate = db
        .fetch_staff_panel_gate()
        .await?
        .unwrap_or_else(revolt_database::StaffPanelGate::closed);
    if gate.each_change_needs_code && !db.consume_staff_step_up(&staff.session.id, staff.now).await? {
        let mut record = staff.record("staff.step_up.missing", Some(permission));
        record.summary = Some(format!("{}: every change needs a code", staff.path));
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        return Err(create_error!(NotElevated));
    }
    // once, and only before it expires: a second press (or a race) finds it used
    if !db.claim_desk_pending(&pending.id, staff_now()).await? {
        record_platform_audit(db, deny("already confirmed"), AuditOutcome::Denied).await?;
        return Err(create_error!(InteractionExpired));
    }

    let input = DeskInput {
        options: pending.options.clone(),
        areas: settings.areas.clone(),
        lang: Lang::from_locale(pending.locale.as_deref()),
        pending: Some(pending.id.clone()),
        page: 1,
        origin: pending.card_interaction.clone(),
    };
    let mut record = base();
    record.summary = Some(format!("desk: confirmed {}", pending.action));
    let db: &Database = db;
    // on the heap: the change is the deepest call of the API (see on_heap)
    on_heap(|| {
        execute(
            db,
            &staff,
            entry,
            &pending,
            &input,
            record,
            |record, change| audited(db, record, change),
        )
    })
    .await
    .map(Json)
}
