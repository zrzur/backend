use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use revolt_config::{config, PerkLimits};
use revolt_database::{
    events::client::EventV1,
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    level_required, server_limits, Channel, Database, Masquerade, Message, PartialChannel, PartialMessage, PartialServer, Server,
    SystemMessage, TicketInformation, User, AMQP,
};
use revolt_models::v0::{self, ButtonStyle, Component, ComponentBlock};
use revolt_permissions::{
    calculate_channel_permissions, calculate_server_permissions, ChannelPermission, OverrideField,
};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use rocket_empty::EmptyResponse;
use ulid::Ulid;
use validator::Validate;

/// Author id of messages the server itself posts
const SYSTEM_AUTHOR: &str = "00000000000000000000000000";

/// A panel's buttons and menu open tickets: `zt:open`, or `zt:open:<kind>`
const OPEN: &str = "zt:open";
/// What the buttons of a ticket's first message and of a reminder do
const TICKET_ACTIONS: [&str; 4] = ["zt:close", "zt:claim", "zt:transcript", "zt:remind"];
/// What the buttons of the message in a closed ticket do
const CLOSED_ACTIONS: [&str; 3] = ["zt:reopen", "zt:transcript", "zt:delete"];
/// A ticket's menu of actions
const ACTIONS_MENU: &str = "zt:actions";
/// The custom id of a ticket's form
const FORM: &str = "zt:form";

/// A server has at most this many panels
const MAX_PANELS: usize = 10;
/// and this many kinds of ticket (one menu holds 25)
const MAX_TYPES: usize = 25;

/// Where a design is shown, which decides what its buttons may do
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    /// A panel in a channel: buttons open tickets
    Panel,
    /// The first message in a ticket, or a reminder: buttons close, claim,
    /// save the talk, remind
    Ticket,
    /// The message in a closed ticket: buttons reopen, save, delete it
    Closed,
    /// The card with what the member filled in: links and the bot's only
    Answers,
}

fn refuse<T>(error: &str) -> Result<T> {
    Err(create_error!(FailedValidation {
        error: error.to_string()
    }))
}

/// How long one change to a server's tickets holds the server's lock at most
const LOCK_SECONDS: u64 = 15;

/// Take the lock of a server's tickets: one change at a time to the count
/// of opened tickets, the panels and the server's channel list, which are
/// read and then written whole
pub async fn lock(server: &str) -> Result<crate::util::redis_lock::Held> {
    crate::util::redis_lock::take(format!("tickets:{server}"), LOCK_SECONDS).await
}

/// Give the lock of a server's tickets back
pub async fn unlock(held: crate::util::redis_lock::Held) {
    crate::util::redis_lock::release(held).await
}

/// What a member wrote, shown as written inside the server's messages: no
/// links, mentions or formatting of their own
pub(crate) fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' | '*' | '_' | '~' | '`' | '|' | '[' | ']' | '(' | ')' | '#' | '>' => {
                out.push('\\');
                out.push(c);
            }
            // a mention needs `<@`, `<%`, `<#`; `@everyone` stays plain text
            '<' | '@' => {
                out.push(c);
                out.push('\u{200B}');
            }
            _ => out.push(c),
        }
    }
    out
}

/// What a design may hold besides its place's actions: links, and controls
/// of the server's ticket bot (ids not starting with `zt:`)
struct Rules<'a> {
    kinds: &'a [v0::TicketType],
    /// The server has a ticket bot, which answers its own controls
    bot: bool,
}

impl Rules<'_> {
    fn known(&self, id: &str) -> bool {
        self.kinds.iter().any(|kind| kind.id == id)
    }

    /// A control of the bot's own: refused when there is no bot to answer it
    fn for_bot(&self, id: &str) -> Result<()> {
        if id.starts_with("zt:") {
            refuse("this ticket action does not belong here")
        } else if self.bot {
            Ok(())
        } else {
            refuse("connect a ticket bot to use buttons and menus of your own")
        }
    }

    /// The ticket actions a button or menu may do in this place
    fn actions(place: Place) -> &'static [&'static str] {
        match place {
            Place::Panel | Place::Answers => &[],
            Place::Ticket => &TICKET_ACTIONS,
            Place::Closed => &CLOSED_ACTIONS,
        }
    }
}

/// Whether a component may be used where the design is shown
fn check_action(component: &Component, place: Place, rules: &Rules) -> Result<()> {
    match component {
        Component::Button {
            style: ButtonStyle::Link,
            ..
        } => Ok(()),
        Component::Button {
            custom_id: Some(id),
            ..
        } => {
            let ok = match place {
                Place::Panel => id == OPEN || id.strip_prefix("zt:open:").is_some_and(|kind| rules.known(kind)),
                _ => Rules::actions(place).contains(&id.as_str()),
            };
            if ok {
                Ok(())
            } else {
                rules.for_bot(id)
            }
        }
        Component::StringSelect {
            custom_id, options, ..
        } => {
            if place == Place::Panel && custom_id == OPEN {
                if !rules.kinds.is_empty() && options.iter().all(|option| rules.known(&option.value)) {
                    Ok(())
                } else {
                    refuse("a panel's menu lists the server's kinds of ticket")
                }
            } else if custom_id == ACTIONS_MENU && !Rules::actions(place).is_empty() {
                if options
                    .iter()
                    .all(|option| Rules::actions(place).contains(&option.value.as_str()))
                {
                    Ok(())
                } else {
                    refuse("a ticket's menu lists ticket actions")
                }
            } else {
                rules.for_bot(custom_id)
            }
        }
        // pickers of members, roles and channels: the bot's
        Component::UserSelect { custom_id, .. }
        | Component::RoleSelect { custom_id, .. }
        | Component::MentionableSelect { custom_id, .. }
        | Component::ChannelSelect { custom_id, .. } => rules.for_bot(custom_id),
        _ => refuse("a message holds buttons and menus; text inputs and choices belong in a form"),
    }
}

fn check_actions(blocks: &[ComponentBlock], place: Place, rules: &Rules) -> Result<()> {
    for block in blocks {
        match block {
            ComponentBlock::ActionRow { components } => {
                for component in components {
                    check_action(component, place, rules)?;
                }
            }
            ComponentBlock::Section {
                button: Some(button),
                ..
            } => check_action(button, place, rules)?,
            ComponentBlock::Container { components, .. } => check_actions(components, place, rules)?,
            ComponentBlock::Field { .. } | ComponentBlock::File { .. } => {
                return refuse("a ticket message has no form fields and no attached files")
            }
            _ => {}
        }
    }
    Ok(())
}

/// A design for a panel or a ticket: within the limits of every message,
/// and with buttons that do what the place allows
fn check_design(blocks: &[ComponentBlock], place: Place, rules: &Rules) -> Result<()> {
    if blocks.is_empty() {
        return refuse("a design needs at least one block");
    }
    v0::validate_message_components(blocks, &[])
        .map_err(|error| create_error!(FailedValidation { error }))?;
    check_actions(blocks, place, rules)
}

/// A ticket form: a form like a bot's (at most 5 fields), without file
/// uploads, under the custom id `zt:form`
fn check_form(form: &mut v0::Modal) -> Result<()> {
    form.custom_id = FORM.to_string();
    form.title = form.title.trim().to_string();
    form.validate_modal()
        .map_err(|error| create_error!(FailedValidation { error }))?;
    if form
        .fields()
        .any(|field| matches!(field, Component::FileUpload { .. }))
    {
        return refuse("a ticket form has no file uploads: members attach files in the ticket");
    }
    Ok(())
}

fn fill(text: &str, values: &[(&str, String)]) -> String {
    let mut out = text.to_string();
    for (key, value) in values {
        out = out.replace(&format!("{{{key}}}"), value);
    }
    out
}

fn fill_component(component: &Component, values: &[(&str, String)]) -> Component {
    let mut component = component.clone();
    match &mut component {
        Component::Button {
            label: Some(label), ..
        } => *label = fill(label, values),
        Component::StringSelect {
            options,
            placeholder,
            ..
        } => {
            for option in options.iter_mut() {
                option.label = fill(&option.label, values);
                if let Some(description) = &mut option.description {
                    *description = fill(description, values);
                }
            }
            if let Some(placeholder) = placeholder {
                *placeholder = fill(placeholder, values);
            }
        }
        _ => {}
    }
    component
}

fn fill_blocks(blocks: &[ComponentBlock], values: &[(&str, String)]) -> Vec<ComponentBlock> {
    blocks
        .iter()
        .map(|block| match block {
            ComponentBlock::Text { content } => ComponentBlock::Text {
                content: fill(content, values),
            },
            ComponentBlock::Section {
                text,
                button,
                thumbnail,
            } => ComponentBlock::Section {
                text: text.iter().map(|text| fill(text, values)).collect(),
                button: button.as_ref().map(|button| fill_component(button, values)),
                thumbnail: thumbnail.clone(),
            },
            ComponentBlock::ActionRow { components } => ComponentBlock::ActionRow {
                components: components
                    .iter()
                    .map(|component| fill_component(component, values))
                    .collect(),
            },
            ComponentBlock::Container {
                components,
                accent,
                spoiler,
            } => ComponentBlock::Container {
                components: fill_blocks(components, values),
                accent: accent.clone(),
                spoiler: *spoiler,
            },
            other => other.clone(),
        })
        .collect()
}

/// The design with its `{placeholders}` filled in. Should the filled text no
/// longer fit a message, the design is shown as it was written.
fn rendered(blocks: &[ComponentBlock], values: &[(&str, String)]) -> Vec<ComponentBlock> {
    let filled = fill_blocks(blocks, values);
    if v0::validate_message_components(&filled, &[]).is_ok() {
        filled
    } else {
        blocks.to_vec()
    }
}

/// The server's name and picture, shown on what the server posts
async fn server_face(server: &Server) -> Masquerade {
    let base = config().await.hosts.autumn.clone();
    Masquerade {
        name: Some(server.name.clone()),
        avatar: server
            .icon
            .as_ref()
            .map(|file| format!("{}/icons/{}", base.trim_end_matches('/'), file.id)),
        colour: None,
    }
}

/// Post a message by the server: its name and picture, the design, no pings
pub(crate) async fn post_as_server(
    db: &Database,
    amqp: &AMQP,
    server: &Server,
    channel: &Channel,
    content: Option<String>,
    components: Vec<ComponentBlock>,
) -> Result<Message> {
    post_pinging(db, amqp, server, channel, content, components, vec![]).await
}

/// Post a message by the server that notifies these users
async fn post_pinging(
    db: &Database,
    amqp: &AMQP,
    server: &Server,
    channel: &Channel,
    content: Option<String>,
    components: Vec<ComponentBlock>,
    ping: Vec<String>,
) -> Result<Message> {
    let mut message = Message {
        mentions: Some(ping).filter(|ping| !ping.is_empty()),
        id: Ulid::new().to_string(),
        channel: channel.id().to_string(),
        author: SYSTEM_AUTHOR.to_string(),
        content: content.filter(|content| !content.trim().is_empty()),
        components: Some(components).filter(|components| !components.is_empty()),
        masquerade: Some(server_face(server).await),
        ..Default::default()
    };
    message
        .send(
            db,
            Some(amqp),
            v0::MessageAuthor::System {
                username: &server.name,
                avatar: server.icon.as_ref().map(|file| file.id.as_ref()),
            },
            None,
            None,
            channel,
            false,
        )
        .await?;
    Ok(message)
}

/// What the opener and the ticket staff may do in a ticket
const TALK: i64 = ChannelPermission::ViewChannel as i64
    | ChannelPermission::ReadMessageHistory as i64
    | ChannelPermission::SendMessage as i64
    | ChannelPermission::SendEmbeds as i64
    | ChannelPermission::UploadFiles as i64
    | ChannelPermission::React as i64;

/// A member opens at most this many tickets an hour in one server, unless
/// the server says otherwise
const TICKETS_AN_HOUR: usize = 3;
/// A server has at most this many ticket rooms
const MAX_ROOMS: usize = 10;

fn ticket_name(number: u32, closed: bool) -> String {
    format!("{}-{number:04}", if closed { "closed" } else { "ticket" })
}

/// Ticket settings as a manager sends them: the category and the roles are
/// this server's, the first message is at most 500 characters, and the count
/// of opened tickets keeps its stored value
pub fn check_settings(tickets: &mut v0::ServerTickets, server: &Server) -> Result<()> {
    if let Some(category) = &tickets.category {
        let known = server
            .categories
            .as_ref()
            .is_some_and(|categories| categories.iter().any(|c| &c.id == category));
        if !known {
            return Err(create_error!(NotFound));
        }
    }

    let mut seen = HashSet::new();
    tickets.staff_roles.retain(|role| seen.insert(role.clone()));
    if tickets.staff_roles.len() > 10 {
        return Err(create_error!(FailedValidation {
            error: "tickets have at most 10 staff roles".to_string()
        }));
    }
    if tickets
        .staff_roles
        .iter()
        .any(|role| !server.roles.contains_key(role))
    {
        return Err(create_error!(InvalidRole));
    }

    tickets.message = tickets
        .message
        .take()
        .map(|message| message.trim().to_string())
        .filter(|message| !message.is_empty());
    if tickets
        .message
        .as_ref()
        .is_some_and(|message| message.chars().count() > 500)
    {
        return Err(create_error!(FailedValidation {
            error: "the first message of a ticket is at most 500 characters".to_string()
        }));
    }

    tickets.label = tickets
        .label
        .take()
        .map(|label| label.trim().to_string())
        .filter(|label| !label.is_empty());
    if tickets
        .label
        .as_ref()
        .is_some_and(|label| label.chars().count() > 32)
    {
        return Err(create_error!(FailedValidation {
            error: "the name of the ticket entry is at most 32 characters".to_string()
        }));
    }

    if tickets.types.len() > MAX_TYPES {
        return Err(create_error!(FailedValidation {
            error: format!("a server has at most {MAX_TYPES} ticket types")
        }));
    }
    let mut ids = HashSet::new();
    for kind in &mut tickets.types {
        kind.id = kind.id.trim().to_string();
        kind.name = kind.name.trim().to_string();
        let fits = |text: &str| (1..=32).contains(&text.chars().count());
        if !fits(&kind.id) || !fits(&kind.name) || !ids.insert(kind.id.clone()) {
            return Err(create_error!(FailedValidation {
                error: "a ticket type needs an id of its own and a name, 1 to 32 characters each"
                    .to_string()
            }));
        }
        let mut seen = HashSet::new();
        kind.staff_roles.retain(|role| seen.insert(role.clone()));
        if kind.staff_roles.len() > 10 {
            return Err(create_error!(FailedValidation {
                error: "a ticket type has at most 10 staff roles".to_string()
            }));
        }
        if kind.staff_roles.iter().any(|role| !server.roles.contains_key(role)) {
            return Err(create_error!(InvalidRole));
        }
        kind.emoji = kind
            .emoji
            .take()
            .map(|emoji| emoji.trim().to_string())
            .filter(|emoji| !emoji.is_empty());
        kind.description = kind
            .description
            .take()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());
        if kind.emoji.as_ref().is_some_and(|emoji| emoji.chars().count() > 32)
            || kind
                .description
                .as_ref()
                .is_some_and(|text| text.chars().count() > 100)
        {
            return refuse("a ticket type's emoji is at most 32 characters, its line at most 100");
        }
    }

    // a kind's own category and its form
    for kind in &mut tickets.types {
        if let Some(category) = &kind.category {
            if !known_category(server, category) {
                return Err(create_error!(NotFound));
            }
        }
        if let Some(form) = &mut kind.form {
            check_form(form)?;
        }
    }
    if let Some(form) = &mut tickets.form {
        check_form(form)?;
    }

    // ticket rooms: this server's channels; gone ones drop out
    let mut seen = HashSet::new();
    tickets
        .rooms
        .retain(|room| server.channels.contains(room) && seen.insert(room.clone()));
    if tickets.rooms.len() > MAX_ROOMS {
        return refuse("a server has at most 10 ticket rooms");
    }

    tickets.name_format = tickets
        .name_format
        .take()
        .map(|format| format.trim().to_string())
        .filter(|format| !format.is_empty());
    if tickets
        .name_format
        .as_ref()
        .is_some_and(|format| format.chars().count() > 32)
    {
        return refuse("the name of a ticket's channel is at most 32 characters");
    }
    if tickets.max_open > 5 || tickets.per_hour > 10 {
        return refuse("a member has at most 5 tickets open and opens at most 10 an hour");
    }

    let mut seen = HashSet::new();
    tickets.open_roles.retain(|role| seen.insert(role.clone()));
    if tickets.open_roles.len() > 10 {
        return refuse("at most 10 roles may open tickets");
    }
    if tickets
        .open_roles
        .iter()
        .any(|role| !server.roles.contains_key(role))
    {
        return Err(create_error!(InvalidRole));
    }

    if let Some(category) = &tickets.closed_category {
        if !known_category(server, category) {
            return Err(create_error!(NotFound));
        }
    }
    if let Some(log) = &tickets.log_channel {
        if !server.channels.contains(log) {
            return Err(create_error!(NotFound));
        }
    }

    tickets.bot = tickets
        .bot
        .take()
        .map(|bot| bot.trim().to_string())
        .filter(|bot| !bot.is_empty());

    // the designed messages: what their buttons may do where they are shown
    let rules = Rules {
        kinds: &tickets.types,
        bot: tickets.bot.is_some(),
    };
    for (design, place) in [
        (&tickets.welcome, Place::Ticket),
        (&tickets.reminder, Place::Ticket),
        (&tickets.closed, Place::Closed),
        (&tickets.answers, Place::Answers),
        (&tickets.reopened, Place::Ticket),
        (&tickets.claimed, Place::Ticket),
        // written in the log channel: links and the bot's controls only
        (&tickets.deleted, Place::Answers),
    ] {
        if let Some(design) = design {
            check_design(design, place, &rules)?;
        }
    }
    for kind in &tickets.types {
        if let Some(welcome) = &kind.welcome {
            check_design(welcome, Place::Ticket, &rules)?;
        }
    }
    // a posted panel keeps working: its kinds and the bot's controls stay
    for panel in server.tickets.iter().flat_map(|stored| &stored.panels) {
        if check_design(&panel.components, Place::Panel, &rules).is_err() {
            return refuse(&format!(
                "the panel “{}” uses a kind or a button of the bot that would be gone: change the panel first",
                panel.name
            ));
        }
    }

    keep_stored(tickets, server.tickets.as_ref());
    Ok(())
}

/// The ticket settings as the server's Wings level lets them work
/// (proposal 0007): kinds past `ticket_types`, forms, own message designs,
/// the server's own bot and the archive category stay stored but are not
/// used until the level is back. Nothing is deleted.
pub fn in_force(mut tickets: v0::ServerTickets, limits: &PerkLimits) -> v0::ServerTickets {
    tickets.types.truncate(limits.size("ticket_types"));
    if !limits.flag("ticket_forms") {
        tickets.form = None;
        for kind in &mut tickets.types {
            kind.form = None;
        }
    }
    if !limits.flag("ticket_custom_messages") {
        for design in [
            &mut tickets.welcome,
            &mut tickets.reminder,
            &mut tickets.closed,
            &mut tickets.answers,
            &mut tickets.reopened,
            &mut tickets.claimed,
            &mut tickets.deleted,
        ] {
            *design = None;
        }
        for kind in &mut tickets.types {
            kind.welcome = None;
        }
    }
    if !limits.flag("ticket_bot") {
        tickets.bot = None;
    }
    if !limits.flag("ticket_archive") {
        tickets.closed_category = None;
    }
    tickets
}

/// The server's ticket settings, as its level lets them work
async fn settings_of(server: &Server) -> Option<v0::ServerTickets> {
    let stored = server.tickets.clone()?;
    let (_, limits) = server_limits(server).await;
    Some(in_force(stored, &limits))
}

/// A manager's save asks only for what the server's level has. What is
/// stored already may stay (a level lost keeps its data); only more of it,
/// or something new, needs the level.
pub async fn check_level(
    tickets: &v0::ServerTickets,
    stored: Option<&v0::ServerTickets>,
    server: &Server,
) -> Result<()> {
    let (_, limits) = server_limits(server).await;
    let empty = v0::ServerTickets::default();
    let stored = stored.unwrap_or(&empty);

    let types = tickets.types.len();
    if types > limits.size("ticket_types") && types > stored.types.len() {
        return Err(level_required("ticket_types", |l| l.size("ticket_types") >= types).await);
    }
    // a switch is asked for when it is used and was not before
    let forms = |t: &v0::ServerTickets| t.form.is_some() || t.types.iter().any(|k| k.form.is_some());
    let designs = |t: &v0::ServerTickets| {
        [&t.welcome, &t.reminder, &t.closed, &t.answers, &t.reopened, &t.claimed, &t.deleted]
            .iter()
            .any(|d| d.is_some())
            || t.types.iter().any(|k| k.welcome.is_some())
    };
    for (key, now, before) in [
        ("ticket_forms", forms(tickets), forms(stored)),
        ("ticket_custom_messages", designs(tickets), designs(stored)),
        ("ticket_bot", tickets.bot.is_some() && tickets.bot != stored.bot, false),
        (
            "ticket_archive",
            tickets.closed_category.is_some() && tickets.closed_category != stored.closed_category,
            false,
        ),
    ] {
        if now && !before && !limits.flag(key) {
            return Err(level_required(key, |l| l.flag(key)).await);
        }
    }
    // a form or a design changed counts as new
    if !limits.flag("ticket_forms") && forms(tickets) && form_parts(tickets) != form_parts(stored) {
        return Err(level_required("ticket_forms", |l| l.flag("ticket_forms")).await);
    }
    if !limits.flag("ticket_custom_messages") && designs(tickets) && design_parts(tickets) != design_parts(stored) {
        return Err(level_required("ticket_custom_messages", |l| l.flag("ticket_custom_messages")).await);
    }
    Ok(())
}

fn form_parts(t: &v0::ServerTickets) -> Vec<Option<v0::Modal>> {
    std::iter::once(t.form.clone())
        .chain(t.types.iter().map(|k| k.form.clone()))
        .collect()
}

fn design_parts(t: &v0::ServerTickets) -> Vec<Option<Vec<ComponentBlock>>> {
    [&t.welcome, &t.reminder, &t.closed, &t.answers, &t.reopened, &t.claimed, &t.deleted]
        .into_iter()
        .cloned()
        .chain(t.types.iter().map(|k| k.welcome.clone()))
        .collect()
}

/// The count of opened tickets and the posted panels are the server's to
/// keep: a manager's save never changes them
pub fn keep_stored(tickets: &mut v0::ServerTickets, stored: Option<&v0::ServerTickets>) {
    tickets.opened = stored.map_or(0, |stored| stored.opened);
    tickets.panels = stored.map(|stored| stored.panels.clone()).unwrap_or_default();
}

/// When the ticket bot changes, the old one leaves every ticket and the new
/// one joins them. Best effort, one ticket at a time.
pub async fn rebind_bot(db: &Database, server: &Server, old: Option<&str>, new: Option<&str>) {
    if old == new {
        return;
    }
    let Ok(channels) = db.fetch_channels(&server.channels).await else {
        return;
    };
    for mut channel in channels {
        if !matches!(&channel, Channel::TextChannel { ticket: Some(_), .. }) {
            continue;
        }
        if let Some(old) = old {
            if let Err(error) = channel
                .set_member_permission(db, old, OverrideField { a: 0, d: 0 })
                .await
            {
                log::warn!("old ticket bot out of {}: {error:?}", channel.id());
            }
        }
        if let Some(new) = new {
            if let Err(error) = channel
                .set_member_permission(db, new, OverrideField { a: TALK, d: 0 })
                .await
            {
                log::warn!("ticket bot into {}: {error:?}", channel.id());
            }
        }
    }
}

/// The ticket bot is a bot of this server: one of its members
pub async fn check_bot(db: &Database, tickets: &v0::ServerTickets, server: &Server) -> Result<()> {
    let Some(bot) = &tickets.bot else {
        return Ok(());
    };
    let is_bot = db.fetch_user(bot).await.is_ok_and(|user| user.bot.is_some());
    if !is_bot || db.fetch_member(&server.id, bot).await.is_err() {
        return refuse("the ticket bot is a bot that is in this server");
    }
    Ok(())
}

fn known_category(server: &Server, id: &str) -> bool {
    server
        .categories
        .as_ref()
        .is_some_and(|categories| categories.iter().any(|c| c.id == id))
}

/// A ticket channel's name from the server's pattern: lower case, words
/// joined by dashes, at most 32 characters
fn format_name(format: Option<&str>, number: u32, user: &User, kind: Option<&v0::TicketType>) -> String {
    let Some(format) = format else {
        return ticket_name(number, false);
    };
    let filled = format
        .replace("{number}", &format!("{number:04}"))
        .replace("{user}", &user.username)
        .replace("{kind}", kind.map(|kind| kind.name.as_str()).unwrap_or(""));
    let mut name = String::new();
    for part in filled.split_whitespace() {
        if !name.is_empty() {
            name.push('-');
        }
        name.push_str(&part.to_lowercase());
    }
    let name: String = name.chars().take(32).collect();
    if name.trim_matches('-').is_empty() {
        ticket_name(number, false)
    } else {
        name
    }
}

/// Move a channel to a category (none: outside them all), out of the one it
/// is in now
async fn move_to_category(db: &Database, server: &mut Server, channel: &str, to: Option<&str>) -> Result<()> {
    let Some(mut categories) = server.categories.clone() else {
        return Ok(());
    };
    for category in categories.iter_mut() {
        category.channels.retain(|id| id != channel);
    }
    if let Some(to) = to {
        if let Some(category) = categories.iter_mut().find(|c| c.id == to) {
            category.channels.push(channel.to_string());
        }
    }
    server
        .update(
            db,
            PartialServer {
                categories: Some(categories),
                ..Default::default()
            },
            vec![],
        )
        .await
}

/// A line in the server's ticket log, when it keeps one. Best effort.
async fn log_line(db: &Database, amqp: &AMQP, server: &Server, text: String) {
    let Some(log) = server.tickets.as_ref().and_then(|t| t.log_channel.clone()) else {
        return;
    };
    let Ok(channel) = db.fetch_channel(&log).await else {
        return;
    };
    if let Err(error) = post_as_server(db, amqp, server, &channel, Some(text), vec![]).await {
        log::warn!("ticket log of server {}: {error:?}", server.id);
    }
}

/// A designed message in the server's ticket log, when it keeps one
async fn log_design(db: &Database, amqp: &AMQP, server: &Server, design: Vec<ComponentBlock>) {
    let Some(log) = server.tickets.as_ref().and_then(|t| t.log_channel.clone()) else {
        return;
    };
    let Ok(channel) = db.fetch_channel(&log).await else {
        return;
    };
    if let Err(error) = post_as_server(db, amqp, server, &channel, None, design).await {
        log::warn!("ticket log of server {}: {error:?}", server.id);
    }
}

/// One filled-in field of a ticket's form: its label and the answer as shown
pub(crate) struct Answer {
    /// Custom id of the field
    pub(crate) question: String,
    pub(crate) label: String,
    pub(crate) shown: String,
}

/// What a member filled in on a ticket's form, checked against it: values
/// from the field's choices, the server's roles and channels, lengths kept.
/// With `strict`, required fields must be filled (a manager or the ticket
/// bot opening a ticket for someone may leave them empty).
pub(crate) async fn form_answers(
    db: &Database,
    server: &Server,
    form: &v0::Modal,
    fields: &[v0::ModalFieldValue],
    strict: bool,
) -> Result<Vec<Answer>> {
    let mut out = Vec::new();
    let labelled: Vec<(String, &Component)> = form
        .components
        .iter()
        .filter_map(|block| match block {
            ComponentBlock::Field {
                label, component, ..
            } => Some((label.clone(), component)),
            ComponentBlock::ActionRow { components } => components.first().map(|component| {
                let label = match component {
                    Component::TextInput { label, .. } => label.clone(),
                    _ => String::new(),
                };
                (label, component)
            }),
            _ => None,
        })
        .collect();

    for (label, component) in labelled {
        let Some(id) = component.custom_id() else {
            continue;
        };
        let given = fields.iter().find(|field| field.custom_id == id);
        let value = given
            .and_then(|field| field.value.clone())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        let mut values: Vec<String> = given
            .and_then(|field| field.values.clone())
            .unwrap_or_default();
        if values.is_empty() {
            values.extend(value.clone());
        }
        // each choice once
        let mut seen = HashSet::new();
        if !values.iter().all(|value| seen.insert(value.clone())) {
            return refuse(&format!("“{label}” has a choice twice"));
        }
        let missing = |required: bool| -> Result<()> {
            if required && strict {
                refuse(&format!("“{label}” needs an answer"))
            } else {
                Ok(())
            }
        };
        let count = |values: &[String], min: u8, max: u8| -> Result<()> {
            if values.len() > max as usize || (strict && values.len() < min as usize && !values.is_empty()) {
                refuse(&format!("“{label}” takes {min} to {max} choices"))
            } else {
                Ok(())
            }
        };

        let shown = match component {
            Component::TextInput {
                required,
                min_length,
                max_length,
                ..
            } => match value {
                None => {
                    missing(*required)?;
                    continue;
                }
                Some(text) => {
                    let length = text.chars().count();
                    let max = max_length.unwrap_or(v0::component_limits::TEXT_INPUT_LENGTH) as usize;
                    if length > max || length < min_length.unwrap_or(0) as usize {
                        return refuse(&format!("the answer to “{label}” is too short or too long"));
                    }
                    // as written: no links, mentions or formatting of the member's own
                    plain(&text)
                }
            },
            Component::StringSelect {
                options,
                min_values,
                max_values,
                ..
            }
            | Component::CheckboxGroup {
                options,
                min_values,
                max_values,
                ..
            } => {
                let required = match component {
                    Component::CheckboxGroup { required, .. } => *required,
                    _ => min_values.unwrap_or(1) > 0,
                };
                if values.is_empty() {
                    missing(required)?;
                    continue;
                }
                let max = max_values.unwrap_or(match component {
                    Component::CheckboxGroup { .. } => options.len() as u8,
                    _ => 1,
                });
                count(&values[..], min_values.unwrap_or(1), max)?;
                let mut labels = Vec::new();
                for value in &values {
                    let Some(option) = options.iter().find(|option| &option.value == value) else {
                        return refuse(&format!("“{label}” has no such choice"));
                    };
                    labels.push(match &option.emoji {
                        Some(emoji) => format!("{emoji} {}", option.label),
                        None => option.label.clone(),
                    });
                }
                labels.join(", ")
            }
            Component::RadioGroup {
                options, required, ..
            } => {
                let Some(value) = values.first() else {
                    missing(*required)?;
                    continue;
                };
                let Some(option) = options.iter().find(|option| &option.value == value) else {
                    return refuse(&format!("“{label}” has no such choice"));
                };
                option.label.clone()
            }
            Component::Checkbox { .. } => {
                let checked = given.and_then(|field| field.checked).unwrap_or(false);
                (if checked { "✅" } else { "✖️" }).to_string()
            }
            Component::UserSelect {
                min_values,
                max_values,
                ..
            }
            | Component::RoleSelect {
                min_values,
                max_values,
                ..
            }
            | Component::ChannelSelect {
                min_values,
                max_values,
                ..
            }
            | Component::MentionableSelect {
                min_values,
                max_values,
                ..
            } => {
                if values.is_empty() {
                    missing(min_values.unwrap_or(1) > 0)?;
                    continue;
                }
                count(&values[..], min_values.unwrap_or(1), max_values.unwrap_or(1))?;
                let mut mentions = Vec::new();
                for value in &values {
                    let is_role = server.roles.contains_key(value);
                    let is_channel = server.channels.contains(value);
                    let is_member = !is_role
                        && !is_channel
                        && Ulid::from_string(value).is_ok()
                        && db.fetch_member(&server.id, value).await.is_ok();
                    let fits = match component {
                        Component::RoleSelect { .. } => is_role,
                        Component::ChannelSelect { .. } => is_channel,
                        Component::UserSelect { .. } => is_member,
                        _ => is_role || is_member,
                    };
                    if !fits {
                        return refuse(&format!("“{label}” has no such choice"));
                    }
                    mentions.push(if is_role {
                        format!("<%{value}>")
                    } else if is_channel {
                        format!("<#{value}>")
                    } else {
                        format!("<@{value}>")
                    });
                }
                mentions.join(" ")
            }
            _ => continue,
        };
        out.push(Answer {
            question: id.to_string(),
            label,
            shown,
        });
    }
    Ok(out)
}

/// The card with what the member filled in: the server's design with
/// `{answers}` filled in, else a plain card. Long answers are cut short.
pub(crate) fn answers_card(
    design: Option<&[ComponentBlock]>,
    title: &str,
    answers: &[Answer],
    values: &[(&'static str, String)],
) -> Vec<ComponentBlock> {
    let lines: Vec<String> = answers
        .iter()
        .map(|answer| {
            let mut text: String = answer.shown.chars().take(1000).collect();
            if text.chars().count() < answer.shown.chars().count() {
                text.push('…');
            }
            let quoted: Vec<String> = text.lines().map(|line| format!("> {line}")).collect();
            format!("**{}**\n{}", answer.label, quoted.join("\n"))
        })
        .collect();
    let filled = lines.join("\n\n");

    if let Some(design) = design {
        let mut values = values.to_vec();
        values.push(("answers", filled.clone()));
        values.push(("form.title", title.to_string()));
        let card = fill_blocks(design, &values);
        if v0::validate_message_components(&card, &[]).is_ok() {
            return card;
        }
    }

    let mut blocks = Vec::new();
    if !title.is_empty() {
        blocks.push(ComponentBlock::Text {
            content: format!("### 📝 {title}"),
        });
        blocks.push(ComponentBlock::Separator {
            divider: true,
            spacing: v0::SeparatorSpacing::Small,
        });
    }
    // one block per answer: each block keeps within its own limit
    for line in lines {
        blocks.push(ComponentBlock::Text { content: line });
    }
    let card = vec![ComponentBlock::Container {
        components: blocks,
        accent: None,
        spoiler: false,
    }];
    if v0::validate_message_components(&card, &[]).is_ok() {
        card
    } else {
        vec![ComponentBlock::Text {
            content: filled.chars().take(2000).collect(),
        }]
    }
}

/// Fill a ticket's first message: who opened it, its number and kind
fn ticket_values(
    server: &Server,
    user: &User,
    number: u32,
    kind: Option<&v0::TicketType>,
) -> Vec<(&'static str, String)> {
    let name = user
        .display_name
        .clone()
        .unwrap_or_else(|| user.username.clone());
    vec![
        ("user", format!("<@{}>", user.id)),
        // a name of the member's own choosing: shown as written
        ("user.name", plain(&name)),
        ("server", server.name.clone()),
        ("server.name", server.name.clone()),
        ("ticket.number", format!("{number:04}")),
        (
            "ticket.kind",
            kind.map(|kind| kind.name.clone()).unwrap_or_default(),
        ),
    ]
}

/// The values of a ticket's designed messages when the staff act on it:
/// the opener's, the ticket's and `{staff}`, who acted
async fn acted_values(
    db: &Database,
    server: &Server,
    ticket: &TicketInformation,
    staff: &User,
) -> Vec<(&'static str, String)> {
    let settings = settings_of(server).await.unwrap_or_default();
    let kind = settings
        .types
        .iter()
        .find(|kind| ticket.kind.as_ref().is_some_and(|name| name == &kind.name || name == &kind.id));
    let mut values = match db.fetch_user(&ticket.opener).await {
        Ok(opener) => ticket_values(server, &opener, ticket.number, kind),
        Err(_) => vec![("ticket.number", format!("{:04}", ticket.number))],
    };
    values.push(("staff", format!("<@{}>", staff.id)));
    values.push(("closer", format!("<@{}>", staff.id)));
    values
}

/// A line of text by the server as a design
fn text_design(content: String) -> Vec<ComponentBlock> {
    vec![ComponentBlock::Text { content }]
}

/// # Open a Ticket
///
/// Opens a private channel between you and the server's ticket staff, when
/// the server has tickets switched on. Only you, the ticket staff roles and
/// the people who see every channel can see it.
///
/// The member fills in the server's form for the kind (`fields`, by field
/// id) when it has one; the server posts what they filled in as a card. A
/// member has as many open tickets as the server allows (one by default:
/// asking again returns it) and opens at most 3 an hour unless the server
/// says otherwise.
///
/// With `user`, a manager of the server or the server's ticket bot opens a
/// ticket for that member: the members' limits do not apply and required
/// fields may stay empty. Bots open tickets only this way. The ticket bot
/// sees and writes in every ticket, and the buttons and menus of its own on
/// the server's ticket messages (ids not starting with `zt:`) reach it as
/// component interactions.
#[openapi(tag = "Server Information")]
#[post("/<target>/tickets", data = "<data>")]
pub async fn open(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataOpenServerTicket>,
) -> Result<Json<v0::Channel>> {
    let data = data.into_inner();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    if user.bot.is_some() && data.user.is_none() {
        return Err(create_error!(IsBot));
    }

    let server = target.as_server(db).await?;
    // only members (and its owner); to anyone else the server does not exist
    if server.owner != user.id && db.fetch_member(&server.id, &user.id).await.is_err() {
        return Err(create_error!(NotFound));
    }
    let Some(settings) = settings_of(&server).await.filter(|tickets| tickets.enabled) else {
        return refuse("tickets are off in this server");
    };

    // a manager or the ticket bot opens a ticket for a member: the members'
    // limits are not theirs
    let by_staff = data.user.is_some();
    let opener_by = user.clone();
    let user = match &data.user {
        Some(id) => {
            let is_ticket_bot = settings.bot.as_deref() == Some(user.id.as_str());
            if !is_ticket_bot {
                let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
                calculate_server_permissions(&mut query)
                    .await
                    .throw_if_lacking_channel_permission(ChannelPermission::ManageServer)?;
            }
            let opener = db.fetch_user(id).await?;
            if opener.bot.is_some() {
                return Err(create_error!(IsBot));
            }
            opener
        }
        None => user,
    };
    // the opener is a member (the owner always counts as one)
    let member = db.fetch_member(&server.id, &user.id).await.ok();
    if member.is_none() && server.owner != user.id {
        return Err(create_error!(NotFound));
    }
    // only some roles may open tickets, when the server says so
    if !by_staff
        && !settings.open_roles.is_empty()
        && server.owner != user.id
        && !member.as_ref().is_some_and(|member| {
            member
                .roles
                .iter()
                .any(|role| settings.open_roles.contains(role))
        })
    {
        return refuse("only some roles open tickets in this server");
    }

    // the kind of ticket, when the server has kinds: its own roles answer.
    // A member picks one; a manager or the bot may leave it out.
    let kind = match &data.kind {
        Some(id) => Some(
            settings
                .types
                .iter()
                .find(|kind| &kind.id == id)
                .cloned()
                .ok_or_else(|| create_error!(FailedValidation {
                    error: "this kind of ticket is not in this server".to_string()
                }))?,
        ),
        None if !by_staff && settings.types.len() == 1 => settings.types.first().cloned(),
        None if !by_staff && !settings.types.is_empty() => {
            return refuse("choose what the ticket is about")
        }
        None => None,
    };
    let staff_roles = kind
        .as_ref()
        .map(|kind| kind.staff_roles.clone())
        .filter(|roles| !roles.is_empty())
        .unwrap_or_else(|| settings.staff_roles.clone());

    // the kind's form, or the server's
    let form = kind
        .as_ref()
        .and_then(|kind| kind.form.clone())
        .or_else(|| settings.form.clone());
    let category = kind
        .as_ref()
        .and_then(|kind| kind.category.clone())
        .or_else(|| settings.category.clone());
    let subject = data
        .subject
        .clone()
        .map(|subject| subject.trim().to_string())
        .filter(|subject| !subject.is_empty());

    // the limits, the number and the server's channel list are read and
    // written under the server's lock: two at once never share a number
    let server_id = server.id.clone();
    let held = lock(&server_id).await?;
    let made: Result<std::result::Result<(Server, Channel, u32, Vec<Answer>), Channel>> = async {
            let mut server = db.fetch_server(&server_id).await?;
            let Some(settings) = settings_of(&server).await.filter(|tickets| tickets.enabled) else {
                return refuse("tickets are off in this server");
            };

            // with one ticket allowed, the one they have open is handed back
            let max_open = settings.max_open.max(1) as usize;
            let mut recent = Vec::new();
            let mut open_now: Vec<Channel> = Vec::new();
            for channel in db.fetch_channels(&server.channels).await? {
                let (id, closed) = match &channel {
                    Channel::TextChannel {
                        id,
                        ticket: Some(ticket),
                        ..
                    } if ticket.opener == user.id => (id.clone(), ticket.closed),
                    _ => continue,
                };
                if let Ok(id) = Ulid::from_string(&id) {
                    recent.push(id.datetime());
                }
                if !closed {
                    open_now.push(channel);
                }
            }
            if open_now.len() >= max_open && !by_staff {
                if max_open == 1 {
                    return Ok(Err(open_now.remove(0)));
                }
                return refuse("you have as many tickets open as this server allows");
            }
            let per_hour = match settings.per_hour {
                0 => TICKETS_AN_HOUR,
                n => n as usize,
            };
            let age = |opened: &SystemTime| SystemTime::now().duration_since(*opened).ok();
            let hour = Duration::from_secs(3600);
            let day = Duration::from_secs(24 * 3600);
            // a day holds at most as many as four hours: closing and opening
            // again does not fill the server with channels
            let today = recent
                .iter()
                .filter(|opened| age(*opened).is_some_and(|age| age < day))
                .count();
            if today >= per_hour * 4 && !by_staff {
                return Err(create_error!(RateLimited {
                    retry_after: hour.as_millis() as u64,
                    global: false,
                }));
            }
            recent.retain(|opened| age(opened).is_some_and(|age| age < hour));
            if recent.len() >= per_hour && !by_staff {
                recent.sort();
                let wait = recent
                    .first()
                    .and_then(|oldest| (*oldest + hour).duration_since(SystemTime::now()).ok())
                    .unwrap_or(hour);
                return Err(create_error!(RateLimited {
                    retry_after: wait.as_millis() as u64,
                    global: false,
                }));
            }

            let limit = config().await.features.limits.global.server_channels;
            if server.channels.len() >= limit {
                return Err(create_error!(TooManyChannels { max: limit }));
            }

            // what the member filled in on the kind's form, or the server's
            let answers = match &form {
                Some(form) => form_answers(db, &server, form, &data.fields, !by_staff).await?,
                None => vec![],
            };

            let number = settings.opened + 1;
            let id = Ulid::new().to_string();
            let allow = OverrideField { a: TALK, d: 0 };
            let channel = Channel::TextChannel {
                id: id.clone(),
                server: server.id.clone(),
                name: format_name(settings.name_format.as_deref(), number, &user, kind.as_ref()),
                description: subject.clone(),
                icon: None,
                last_message_id: None,
                // hidden from everyone; the staff roles and the opener are let in
                default_permissions: Some(OverrideField {
                    a: 0,
                    d: ChannelPermission::ViewChannel as i64,
                }),
                role_permissions: staff_roles
                    .iter()
                    .filter(|role| server.roles.contains_key(*role))
                    .map(|role| (role.clone(), allow))
                    .collect(),
                // the opener, and the ticket bot when the server has one
                member_permissions: std::iter::once(user.id.clone())
                    .chain(settings.bot.clone())
                    .map(|id| (id, allow))
                    .collect(),
                nsfw: false,
                voice: None,
                slowmode: None,
                announcement: false,
                permissions_synced: false,
                parent: None,
                thread: None,
                default_auto_archive_minutes: None,
                forum: None,
                ticket: Some(TicketInformation {
                    opener: user.id.clone(),
                    number,
                    closed: false,
                    kind: kind.as_ref().map(|kind| kind.name.clone()),
                    claimed_by: None,
                    rating: None,
                }),
            };
            db.insert_channel(&channel).await?;

            let mut channels = server.channels.clone();
            channels.push(id.clone());
            let categories = category.as_ref().and_then(|category| {
                let mut categories = server.categories.clone()?;
                categories
                    .iter_mut()
                    .find(|c| &c.id == category)?
                    .channels
                    .push(id.clone());
                Some(categories)
            });
            server
                .update(
                    db,
                    PartialServer {
                        channels: Some(channels),
                        categories,
                        // the stored settings, not the ones in force: a
                        // level lost keeps what it does not use now
                        tickets: Some(v0::ServerTickets {
                            opened: number,
                            ..server.tickets.clone().unwrap_or(settings)
                        }),
                        ..Default::default()
                    },
                    vec![],
                )
                .await?;
            Ok(Ok((server, channel, number, answers)))
        }
        .await;
    unlock(held).await;
    let (server, channel, number, answers) = match made? {
        Ok(made) => made,
        Err(open) => return Ok(Json(open.into())),
    };
    let id = channel.id().to_string();

    EventV1::ChannelCreate(channel.clone().into())
        .p(server.id.clone())
        .await;

    // the server's first words in the ticket, as designed for the kind or
    // the server, else its plain text. Best effort: the ticket is open
    // either way.
    let design = kind
        .as_ref()
        .and_then(|kind| kind.welcome.clone())
        .or_else(|| settings.welcome.clone())
        // nothing set up yet: a card that names the opener, with the actions
        .or_else(|| settings.message.is_none().then(|| welcome_card(&user)));
    if let Some(design) = design {
        let values = ticket_values(&server, &user, number, kind.as_ref());
        // the opener is notified: their ticket is ready
        let sent = post_pinging(
            db,
            amqp,
            &server,
            &channel,
            None,
            rendered(&design, &values),
            vec![user.id.clone()],
        )
        .await;
        if let Err(error) = sent {
            log::warn!("first message of ticket {}: {error:?}", channel.id());
        }
    } else if let Some(content) = settings.message {
        let sent = SystemMessage::Text { content }
            .into_message(id)
            .send(
                db,
                Some(amqp),
                v0::MessageAuthor::System {
                    username: &server.name,
                    avatar: server.icon.as_ref().map(|file| file.id.as_ref()),
                },
                None,
                None,
                &channel,
                false,
            )
            .await;
        if let Err(error) = sent {
            log::warn!("first message of ticket {}: {error:?}", channel.id());
        }
    }

    // what the member filled in, as a card under the first message
    if !answers.is_empty() {
        let title = form
            .as_ref()
            .map(|form| form.title.clone())
            .unwrap_or_default();
        let values = ticket_values(&server, &user, number, kind.as_ref());
        let card = answers_card(settings.answers.as_deref(), &title, &answers, &values);
        let sent = post_as_server(db, amqp, &server, &channel, None, card).await;
        if let Err(error) = sent {
            log::warn!("answers of ticket {}: {error:?}", channel.id());
        }
    }

    log_line(
        db,
        amqp,
        &server,
        format!(
            "🎫 <#{}> · <@{}>{}{}",
            channel.id(),
            user.id,
            kind.as_ref().map(|kind| format!(" · {}", kind.name)).unwrap_or_default(),
            if by_staff { format!(" · <@{}>", opener_by.id) } else { String::new() }
        ),
    )
    .await;

    Ok(Json(channel.into()))
}

/// Whether the user manages this server
async fn manages(db: &Database, user: &User, server: &Server) -> bool {
    if server.owner == user.id {
        return true;
    }
    let mut query = DatabasePermissionQuery::new(db, user).server(server);
    calculate_server_permissions(&mut query)
        .await
        .has_channel_permission(ChannelPermission::ManageServer)
}

/// Whether the user is ticket staff for this ticket: the server's ticket
/// bot, a holder of the kind's staff roles (or the server's), or someone who
/// manages the server or its channels. A member only added to the ticket is
/// not.
async fn is_ticket_staff(db: &Database, user: &User, server: &Server, ticket: &TicketInformation) -> bool {
    let settings = server.tickets.clone().unwrap_or_default();
    if server.owner == user.id || settings.bot.as_deref() == Some(user.id.as_str()) {
        return true;
    }
    let roles = settings
        .types
        .iter()
        .find(|kind| ticket.kind.as_ref().is_some_and(|name| name == &kind.name || name == &kind.id))
        .map(|kind| kind.staff_roles.clone())
        .filter(|roles| !roles.is_empty())
        .unwrap_or_else(|| settings.staff_roles.clone());
    if let Ok(member) = db.fetch_member(&server.id, &user.id).await {
        if member.roles.iter().any(|role| roles.contains(role)) {
            return true;
        }
    }
    let mut query = DatabasePermissionQuery::new(db, user).server(server);
    let permissions = calculate_server_permissions(&mut query).await;
    permissions.has_channel_permission(ChannelPermission::ManageServer)
        || permissions.has_channel_permission(ChannelPermission::ManageChannel)
}

/// A ticket of this server, and whether the user is its opener. Anyone else
/// must be ticket staff (see [`is_ticket_staff`]).
async fn ticket_of(
    db: &Database,
    user: &User,
    server: &Server,
    channel: Reference<'_>,
) -> Result<(Channel, TicketInformation, bool)> {
    let channel = channel.as_channel(db).await?;
    let Channel::TextChannel {
        server: channel_server,
        ticket: Some(ticket),
        ..
    } = &channel
    else {
        return Err(create_error!(NotFound));
    };
    if channel_server != &server.id {
        return Err(create_error!(NotFound));
    }
    let ticket = ticket.clone();

    let mut query = DatabasePermissionQuery::new(db, user).channel(&channel);
    if !calculate_channel_permissions(&mut query)
        .await
        .has_channel_permission(ChannelPermission::ViewChannel)
    {
        return Err(create_error!(NotFound));
    }
    let opener = ticket.opener == user.id;
    if !opener && !is_ticket_staff(db, user, server, &ticket).await {
        return refuse("only the opener and the ticket staff do this");
    }
    Ok((channel, ticket, opener))
}

/// # Close a Ticket
///
/// Closes a ticket: its opener no longer sees it, the staff keep it and can
/// reopen or delete it. For the opener and the ticket staff.
#[openapi(tag = "Server Information")]
#[post("/<target>/tickets/<channel>/close", data = "<data>")]
pub async fn close(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    channel: Reference<'_>,
    data: Option<Json<v0::DataCloseTicket>>,
) -> Result<Json<v0::Channel>> {
    let data = data.map(Json::into_inner).unwrap_or_default();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let mut server = target.as_server(db).await?;
    let settings = settings_of(&server).await.unwrap_or_default();
    let (mut channel, mut ticket, opener) = ticket_of(db, &user, &server, channel).await?;
    if ticket.closed {
        return Ok(Json(channel.into()));
    }
    if opener && settings.staff_close_only {
        return refuse("only the ticket staff close tickets in this server");
    }

    let opener_id = ticket.opener.clone();
    let number = ticket.number;
    ticket.closed = true;
    // how the opener found the help; nobody else rates a ticket
    if opener && !settings.no_rating {
        ticket.rating = data.rating;
    }
    channel
        .set_member_permission(db, &ticket.opener, OverrideField { a: 0, d: 0 })
        .await?;
    channel
        .update(
            db,
            PartialChannel {
                name: Some(ticket_name(ticket.number, true)),
                ticket: Some(ticket),
                ..Default::default()
            },
            vec![],
        )
        .await?;

    if let Some(closed) = &settings.closed_category {
        if let Err(error) = move_to_category(db, &mut server, channel.id(), Some(closed)).await {
            log::warn!("moving closed ticket {}: {error:?}", channel.id());
        }
    }
    // the server's words in the closed ticket, as designed, else a card
    // with what the staff do next
    let mut values = match db.fetch_user(&opener_id).await {
        Ok(opener) => ticket_values(&server, &opener, number, None),
        Err(_) => vec![],
    };
    values.push(("closer", format!("<@{}>", user.id)));
    let design = settings.closed.clone().unwrap_or_else(|| closed_card(&user));
    if let Err(error) = post_as_server(db, amqp, &server, &channel, None, rendered(&design, &values)).await {
        log::warn!("closing message of ticket {}: {error:?}", channel.id());
    }
    log_line(db, amqp, &server, format!("🔒 <#{}> · <@{}>", channel.id(), user.id)).await;

    Ok(Json(channel.into()))
}

/// # Reopen a Ticket
///
/// Opens a closed ticket again: its opener sees it again. For the ticket
/// staff, while the opener is still a member and has no other open ticket.
#[openapi(tag = "Server Information")]
#[post("/<target>/tickets/<channel>/reopen")]
pub async fn reopen(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    channel: Reference<'_>,
) -> Result<Json<v0::Channel>> {
    let mut server = target.as_server(db).await?;
    let settings = settings_of(&server).await.unwrap_or_default();
    let (mut channel, mut ticket, _) = ticket_of(db, &user, &server, channel).await?;
    if !ticket.closed {
        return Ok(Json(channel.into()));
    }

    if db.fetch_member(&server.id, &ticket.opener).await.is_err() {
        return refuse("the member who opened this ticket left the server");
    }
    let mut open_now = 0;
    for other in db.fetch_channels(&server.channels).await? {
        if let Channel::TextChannel {
            ticket: Some(open), ..
        } = &other
        {
            if open.opener == ticket.opener && !open.closed {
                open_now += 1;
            }
        }
    }
    if open_now >= settings.max_open.max(1) as usize {
        return refuse("the member has as many tickets open as this server allows: close one of theirs first");
    }
    let kind = settings
        .types
        .iter()
        .find(|kind| Some(&kind.name) == ticket.kind.as_ref())
        .cloned();
    let name = match db.fetch_user(&ticket.opener).await {
        Ok(opener) => format_name(settings.name_format.as_deref(), ticket.number, &opener, kind.as_ref()),
        Err(_) => ticket_name(ticket.number, false),
    };

    ticket.closed = false;
    ticket.rating = None;
    channel
        .set_member_permission(db, &ticket.opener, OverrideField { a: TALK, d: 0 })
        .await?;
    channel
        .update(
            db,
            PartialChannel {
                name: Some(name),
                ticket: Some(ticket.clone()),
                ..Default::default()
            },
            vec![],
        )
        .await?;

    // back where tickets of its kind go, when closing moved it
    if settings.closed_category.is_some() {
        let back = kind
            .and_then(|kind| kind.category)
            .or_else(|| settings.category.clone());
        if let Err(error) = move_to_category(db, &mut server, channel.id(), back.as_deref()).await {
            log::warn!("moving reopened ticket {}: {error:?}", channel.id());
        }
    }
    let values = acted_values(db, &server, &ticket, &user).await;
    let design = settings
        .reopened
        .clone()
        .unwrap_or_else(|| text_design(format!("🔓 <@{}>", user.id)));
    if let Err(error) = post_as_server(db, amqp, &server, &channel, None, rendered(&design, &values)).await {
        log::warn!("reopening message of ticket {}: {error:?}", channel.id());
    }
    log_line(db, amqp, &server, format!("🔓 <#{}> · <@{}>", channel.id(), user.id)).await;

    Ok(Json(channel.into()))
}

/// The card in a closed ticket when the server has not designed its own
/// The first message of a ticket when the server set up none: the opener
/// and the ticket's actions, as emoji buttons every language reads
fn welcome_card(opener: &User) -> Vec<ComponentBlock> {
    let button = |style, emoji: &str, id: &str| Component::Button {
        style,
        label: None,
        emoji: Some(emoji.to_string()),
        custom_id: Some(id.to_string()),
        url: None,
        disabled: false,
        restrict: None,
    };
    vec![ComponentBlock::Container {
        components: vec![
            ComponentBlock::Text {
                content: format!("🎫 <@{}>", opener.id),
            },
            ComponentBlock::ActionRow {
                components: vec![
                    button(ButtonStyle::Danger, "🔒", "zt:close"),
                    button(ButtonStyle::Secondary, "🙋", "zt:claim"),
                    button(ButtonStyle::Secondary, "📄", "zt:transcript"),
                ],
            },
        ],
        accent: None,
        spoiler: false,
    }]
}

fn closed_card(closer: &User) -> Vec<ComponentBlock> {
    let button = |style, emoji: &str, id: &str| Component::Button {
        style,
        label: None,
        emoji: Some(emoji.to_string()),
        custom_id: Some(id.to_string()),
        url: None,
        disabled: false,
        restrict: None,
    };
    vec![ComponentBlock::Container {
        components: vec![
            ComponentBlock::Text {
                content: format!("🔒 **Ticket closed** · <@{}>", closer.id),
            },
            ComponentBlock::ActionRow {
                components: vec![
                    button(ButtonStyle::Secondary, "🔓", "zt:reopen"),
                    button(ButtonStyle::Secondary, "📄", "zt:transcript"),
                    button(ButtonStyle::Danger, "🗑️", "zt:delete"),
                ],
            },
        ],
        accent: None,
        spoiler: false,
    }]
}

/// # Remind the Opener
///
/// The server writes in an open ticket that the team waits for the opener's
/// answer, as the server designed it, and notifies the opener. For the
/// ticket staff and the ticket bot.
#[openapi(tag = "Server Information")]
#[post("/<target>/tickets/<channel>/remind")]
pub async fn remind(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    channel: Reference<'_>,
) -> Result<EmptyResponse> {
    let server = target.as_server(db).await?;
    let settings = settings_of(&server).await.unwrap_or_default();
    let (channel, ticket, opener) = ticket_of(db, &user, &server, channel).await?;
    if opener {
        return refuse("the team reminds the member: the opener has nothing to remind");
    }
    if ticket.closed {
        return refuse("this ticket is closed");
    }
    if db.fetch_member(&server.id, &ticket.opener).await.is_err() {
        return refuse("the member who opened this ticket left the server");
    }
    // one reminder a minute: the lock is kept until it ends
    crate::util::redis_lock::take(format!("ticket-remind:{}", channel.id()), 60).await?;
    let opener = db.fetch_user(&ticket.opener).await?;
    let kind = settings
        .types
        .iter()
        .find(|kind| Some(&kind.name) == ticket.kind.as_ref());
    let mut values = ticket_values(&server, &opener, ticket.number, kind);
    values.push(("staff", format!("<@{}>", user.id)));
    let design = settings.reminder.clone().unwrap_or_else(|| {
        vec![ComponentBlock::Container {
            components: vec![ComponentBlock::Text {
                content: "⏰ {user}, the team is waiting for your answer in this ticket.".to_string(),
            }],
            accent: None,
            spoiler: false,
        }]
    });
    post_pinging(
        db,
        amqp,
        &server,
        &channel,
        None,
        rendered(&design, &values),
        vec![opener.id.clone()],
    )
    .await?;
    Ok(EmptyResponse)
}

/// # Take a Ticket
///
/// Marks an open ticket as yours, so the others know someone is on it. For
/// the ticket staff, also on a ticket they opened themselves.
#[openapi(tag = "Server Information")]
#[put("/<target>/tickets/<channel>/claim")]
pub async fn claim(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    channel: Reference<'_>,
) -> Result<Json<v0::Channel>> {
    let server = target.as_server(db).await?;
    let (mut channel, mut ticket, opener) = ticket_of(db, &user, &server, channel).await?;
    // a member never takes their own ticket; the staff do, their own too
    if opener && !is_ticket_staff(db, &user, &server, &ticket).await {
        return refuse("the one who opened a ticket does not take it: the team does");
    }
    if ticket.closed {
        return refuse("this ticket is closed");
    }
    let already = ticket.claimed_by.as_deref() == Some(user.id.as_str());
    // someone else's ticket is theirs until they give it back, or a manager
    // takes it over
    if ticket
        .claimed_by
        .as_ref()
        .is_some_and(|by| by != &user.id)
        && !manages(db, &user, &server).await
    {
        return refuse("someone else has taken this ticket");
    }
    ticket.claimed_by = Some(user.id.clone());
    channel
        .update(
            db,
            PartialChannel {
                ticket: Some(ticket.clone()),
                ..Default::default()
            },
            vec![],
        )
        .await?;
    if !already {
        // the server says in the ticket who is on it, as designed
        let values = acted_values(db, &server, &ticket, &user).await;
        let design = settings_of(&server)
            .await
            .and_then(|tickets| tickets.claimed)
            .unwrap_or_else(|| text_design(format!("🙋 <@{}>", user.id)));
        if let Err(error) = post_as_server(db, amqp, &server, &channel, None, rendered(&design, &values)).await {
            log::warn!("taking message of ticket {}: {error:?}", channel.id());
        }
        log_line(db, amqp, &server, format!("✋ <#{}> · <@{}>", channel.id(), user.id)).await;
    }
    Ok(Json(channel.into()))
}

/// # Give a Ticket Back
///
/// Takes the staff member off an open ticket. For the ticket staff.
#[openapi(tag = "Server Information")]
#[delete("/<target>/tickets/<channel>/claim")]
pub async fn unclaim(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    channel: Reference<'_>,
) -> Result<Json<v0::Channel>> {
    let server = target.as_server(db).await?;
    let (mut channel, mut ticket, opener) = ticket_of(db, &user, &server, channel).await?;
    // a member never takes their own ticket; the staff do, their own too
    if opener && !is_ticket_staff(db, &user, &server, &ticket).await {
        return refuse("the one who opened a ticket does not take it: the team does");
    }
    if ticket.closed {
        return refuse("this ticket is closed");
    }
    // the one who took it gives it back, or a manager
    if ticket
        .claimed_by
        .as_ref()
        .is_some_and(|by| by != &user.id)
        && !manages(db, &user, &server).await
    {
        return refuse("someone else has taken this ticket");
    }
    ticket.claimed_by = None;
    channel
        .update(
            db,
            PartialChannel {
                ticket: Some(ticket),
                ..Default::default()
            },
            vec![],
        )
        .await?;
    Ok(Json(channel.into()))
}

/// # Delete a Ticket
///
/// Deletes a closed ticket and everything said in it. For the ticket staff
/// and the ticket bot; close it first.
#[openapi(tag = "Server Information")]
#[delete("/<target>/tickets/<channel>")]
pub async fn delete(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    channel: Reference<'_>,
) -> Result<EmptyResponse> {
    let server = target.as_server(db).await?;
    let (channel, ticket, opener) = ticket_of(db, &user, &server, channel).await?;
    // a member never deletes their own ticket; the staff do, their own too
    if opener && !is_ticket_staff(db, &user, &server, &ticket).await {
        return refuse("only the ticket staff delete tickets");
    }
    if !ticket.closed {
        return refuse("close the ticket first");
    }
    let values = acted_values(db, &server, &ticket, &user).await;
    channel.delete(db).await?;
    if let Err(error) =
        revolt_database::repoint_vanity_after_channel_delete(db, &server.id, channel.id()).await
    {
        log::warn!("vanity after deleting ticket {}: {error:?}", channel.id());
    }
    // the log says it is gone: as designed, else a plain line
    match settings_of(&server).await.and_then(|tickets| tickets.deleted) {
        Some(design) => log_design(db, amqp, &server, rendered(&design, &values)).await,
        None => {
            log_line(
                db,
                amqp,
                &server,
                format!("🗑️ {} · <@{}>", ticket_name(ticket.number, true), user.id),
            )
            .await
        }
    }
    Ok(EmptyResponse)
}

/// The server, for someone who manages it
async fn managed_server(db: &Database, user: &User, target: Reference<'_>) -> Result<Server> {
    let server = target.as_server(db).await?;
    let mut query = DatabasePermissionQuery::new(db, user).server(&server);
    calculate_server_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::ManageServer)?;
    Ok(server)
}

/// A plain text channel of this server, not a ticket, that the manager sees
/// and writes in: the server posts there in their name
pub(crate) async fn panel_channel(db: &Database, user: &User, server: &Server, id: &str) -> Result<Channel> {
    let channel = db.fetch_channel(id).await?;
    match &channel {
        Channel::TextChannel {
            server: home,
            ticket: None,
            default_auto_archive_minutes: None,
            ..
        } if home == &server.id => {}
        _ => return Err(create_error!(NotFound)),
    }
    let mut query = DatabasePermissionQuery::new(db, user).channel(&channel);
    let permissions = calculate_channel_permissions(&mut query).await;
    if !permissions.has_channel_permission(ChannelPermission::ViewChannel) {
        return Err(create_error!(NotFound));
    }
    permissions.throw_if_lacking_channel_permission(ChannelPermission::SendMessage)?;
    Ok(channel)
}

/// A panel's design, checked against the server's kinds of ticket, with the
/// server's name filled in
fn panel_design(data: &v0::DataTicketPanel, server: &Server) -> Result<Vec<ComponentBlock>> {
    let kinds = server
        .tickets
        .as_ref()
        .map(|tickets| tickets.types.clone())
        .unwrap_or_default();
    let bot = server.tickets.as_ref().is_some_and(|tickets| tickets.bot.is_some());
    check_design(&data.components, Place::Panel, &Rules { kinds: &kinds, bot })?;
    let values = [
        ("server", server.name.clone()),
        ("server.name", server.name.clone()),
    ];
    Ok(rendered(&data.components, &values))
}

/// Change the server's panels as stored now, under the server's lock: a
/// panel saved at the same time as another, or as the settings, is kept
async fn save_panels(
    db: &Database,
    server: &str,
    change: impl FnOnce(&mut Vec<v0::TicketPanel>),
) -> Result<()> {
    let held = lock(server).await?;
    let saved: Result<()> = async move {
        let mut server = db.fetch_server(server).await?;
        let mut tickets = server.tickets.clone().unwrap_or_default();
        change(&mut tickets.panels);
        server
            .update(
                db,
                PartialServer {
                    tickets: Some(tickets),
                    ..Default::default()
                },
                vec![],
            )
            .await
    }
    .await;
    unlock(held).await;
    saved
}

/// # Post a Ticket Panel
///
/// Posts a message members open tickets from, as the server designed it:
/// cards, text, images, buttons and a menu. Its buttons open a ticket of a
/// kind (`zt:open:<kind>`, or `zt:open`), its menu (`zt:open`) lists kinds.
/// For managers of the server; at most 10 panels.
#[openapi(tag = "Server Information")]
#[post("/<target>/tickets/panels", data = "<data>")]
pub async fn panel_create(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataTicketPanel>,
) -> Result<Json<v0::TicketPanel>> {
    let mut data = data.into_inner();
    data.name = data.name.trim().to_string();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let server = managed_server(db, &user, target).await?;
    let panels = server
        .tickets
        .as_ref()
        .map(|tickets| tickets.panels.clone())
        .unwrap_or_default();
    if panels.len() >= MAX_PANELS {
        return refuse("a server has at most 10 ticket panels");
    }
    let (_, limits) = server_limits(&server).await;
    let count = panels.len();
    if count >= limits.size("ticket_panels") {
        return Err(level_required("ticket_panels", |l| l.size("ticket_panels") > count).await);
    }
    let channel = panel_channel(db, &user, &server, &data.channel).await?;
    let design = panel_design(&data, &server)?;

    let message = post_as_server(db, amqp, &server, &channel, data.content.clone(), design).await?;
    let panel = v0::TicketPanel {
        id: Ulid::new().to_string(),
        name: data.name,
        channel: channel.id().to_string(),
        message: Some(message.id),
        content: data.content,
        components: data.components,
    };
    let saved = panel.clone();
    save_panels(db, &server.id, move |panels| panels.push(saved)).await?;
    Ok(Json(panel))
}

/// # Edit a Ticket Panel
///
/// Changes a panel: the posted message changes in place, or moves when the
/// channel is another. For managers of the server.
#[openapi(tag = "Server Information")]
#[patch("/<target>/tickets/panels/<panel>", data = "<data>")]
pub async fn panel_edit(
    db: &State<Database>,
    amqp: &State<AMQP>,
    user: User,
    target: Reference<'_>,
    panel: &str,
    data: Json<v0::DataTicketPanel>,
) -> Result<Json<v0::TicketPanel>> {
    let mut data = data.into_inner();
    data.name = data.name.trim().to_string();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let server = managed_server(db, &user, target).await?;
    let mut panels = server
        .tickets
        .as_ref()
        .map(|tickets| tickets.panels.clone())
        .unwrap_or_default();
    let index = panels
        .iter()
        .position(|stored| stored.id == panel)
        .ok_or_else(|| create_error!(NotFound))?;
    let channel = panel_channel(db, &user, &server, &data.channel).await?;
    let design = panel_design(&data, &server)?;

    // the posted message, when it is still where the panel says
    let posted = match &panels[index].message {
        Some(id) => db
            .fetch_message(id)
            .await
            .ok()
            .filter(|message| message.channel == panels[index].channel),
        None => None,
    };
    let message_id = match posted {
        Some(mut message) if message.channel == channel.id() => {
            message
                .update(
                    db,
                    PartialMessage {
                        content: Some(data.content.clone().unwrap_or_default()),
                        components: Some(design),
                        masquerade: Some(server_face(&server).await),
                        ..Default::default()
                    },
                    vec![],
                )
                .await?;
            message.id
        }
        other => {
            let message =
                post_as_server(db, amqp, &server, &channel, data.content.clone(), design).await?;
            if let Some(old) = other {
                if let Err(error) = old.delete(db).await {
                    log::warn!("old message of ticket panel {panel}: {error:?}");
                }
            }
            message.id
        }
    };

    panels[index] = v0::TicketPanel {
        id: panels[index].id.clone(),
        name: data.name,
        channel: channel.id().to_string(),
        message: Some(message_id),
        content: data.content,
        components: data.components,
    };
    let saved = panels[index].clone();
    let stored = saved.clone();
    save_panels(db, &server.id, move |panels| {
        if let Some(panel) = panels.iter_mut().find(|panel| panel.id == stored.id) {
            *panel = stored;
        }
    })
    .await?;
    Ok(Json(saved))
}

/// # Delete a Ticket Panel
///
/// Takes a panel and its posted message away. Open tickets stay. For
/// managers of the server.
#[openapi(tag = "Server Information")]
#[delete("/<target>/tickets/panels/<panel>", rank = 1)]
pub async fn panel_delete(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    panel: &str,
) -> Result<EmptyResponse> {
    let server = managed_server(db, &user, target).await?;
    let mut panels = server
        .tickets
        .as_ref()
        .map(|tickets| tickets.panels.clone())
        .unwrap_or_default();
    let index = panels
        .iter()
        .position(|stored| stored.id == panel)
        .ok_or_else(|| create_error!(NotFound))?;
    let gone = panels.remove(index);
    if let Some(id) = &gone.message {
        if let Ok(message) = db.fetch_message(id).await {
            if message.channel == gone.channel {
                if let Err(error) = message.delete(db).await {
                    log::warn!("message of ticket panel {}: {error:?}", gone.id);
                }
            }
        }
    }
    save_panels(db, &server.id, move |panels| panels.retain(|panel| panel.id != gone.id)).await?;
    Ok(EmptyResponse)
}

/// # Make a Ticket Room
///
/// Makes a channel members open tickets in, shown with a ticket icon:
/// everyone reads it, only the managers write there. Post a panel in it
/// next. For managers of the server; at most 10 rooms.
#[openapi(tag = "Server Information")]
#[post("/<target>/tickets/rooms", data = "<data>")]
pub async fn room_create(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    data: Json<v0::DataTicketRoom>,
) -> Result<Json<v0::Channel>> {
    let mut data = data.into_inner();
    data.name = data.name.trim().to_string();
    data.validate()
        .map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let server = managed_server(db, &user, target).await?;
    // a new channel: who makes it manages the server's channels too
    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    calculate_server_permissions(&mut query)
        .await
        .throw_if_lacking_channel_permission(ChannelPermission::ManageChannel)?;
    if let Some(category) = &data.category {
        if !known_category(&server, category) {
            return Err(create_error!(NotFound));
        }
    }

    // the rooms and the server's channel list as stored now, under the lock
    let held = lock(&server.id).await?;
    let made: Result<(Server, Channel)> = async {
        let mut server = db.fetch_server(&server.id).await?;
        let mut tickets = server.tickets.clone().unwrap_or_default();
        tickets.rooms.retain(|room| server.channels.contains(room));
        if tickets.rooms.len() >= MAX_ROOMS {
            return refuse("a server has at most 10 ticket rooms");
        }
        let limit = config().await.features.limits.global.server_channels;
        if server.channels.len() >= limit {
            return Err(create_error!(TooManyChannels { max: limit }));
        }

        let id = Ulid::new().to_string();
        let channel = Channel::TextChannel {
            id: id.clone(),
            server: server.id.clone(),
            name: data.name.clone(),
            description: None,
            icon: None,
            last_message_id: None,
            // everyone reads; the panel is the only way in
            default_permissions: Some(OverrideField {
                a: 0,
                d: ChannelPermission::SendMessage as i64,
            }),
            role_permissions: HashMap::new(),
            member_permissions: HashMap::new(),
            nsfw: false,
            voice: None,
            slowmode: None,
            announcement: false,
            permissions_synced: false,
            parent: None,
            thread: None,
            forum: None,
            ticket: None,
            default_auto_archive_minutes: None,
        };
        db.insert_channel(&channel).await?;

        let mut channels = server.channels.clone();
        channels.push(id.clone());
        let categories = data.category.as_ref().and_then(|category| {
            let mut categories = server.categories.clone()?;
            categories
                .iter_mut()
                .find(|c| &c.id == category)?
                .channels
                .push(id.clone());
            Some(categories)
        });
        tickets.rooms.push(id);
        server
            .update(
                db,
                PartialServer {
                    channels: Some(channels),
                    categories,
                    tickets: Some(tickets),
                    ..Default::default()
                },
                vec![],
            )
            .await?;
        Ok((server, channel))
    }
    .await;
    unlock(held).await;
    let (server, channel) = made?;

    EventV1::ChannelCreate(channel.clone().into())
        .p(server.id.clone())
        .await;
    Ok(Json(channel.into()))
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{
        util::permissions::DatabasePermissionQuery, Channel, Member, PartialMember, Role, Server,
        Session, User,
    };
    use revolt_models::v0;
    use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
    use rocket::http::{ContentType, Header, Status};

    struct Setup {
        harness: TestHarness,
        server: Server,
        owner: Session,
        member: User,
        member_session: Session,
        staff: User,
        staff_session: Session,
        staff_role: Role,
        other: User,
        other_session: Session,
    }

    async fn join(harness: &TestHarness, server: &Server, user: &User, role: Option<&Role>) {
        let (mut member, _) = Member::create(&harness.db, server, user, None).await.unwrap();
        if let Some(role) = role {
            member
                .update(
                    &harness.db,
                    PartialMember { roles: Some(vec![role.id.clone()]), ..Default::default() },
                    vec![],
                )
                .await
                .unwrap();
        }
    }

    /// A server with an owner, a staff role and its holder, and two plain members
    async fn setup() -> Setup {
        let harness = TestHarness::new().await;
        let (_, owner, owner_user) = harness.new_user().await;
        let (_, member_session, member) = harness.new_user().await;
        let (_, staff_session, staff) = harness.new_user().await;
        let (_, other_session, other) = harness.new_user().await;
        let (server, _) = harness.new_server(&owner_user).await;
        let staff_role = harness.new_role(&server, 0, None).await;
        let server = harness.db.fetch_server(&server.id).await.unwrap();
        join(&harness, &server, &member, None).await;
        join(&harness, &server, &staff, Some(&staff_role)).await;
        join(&harness, &server, &other, None).await;
        Setup {
            harness,
            server,
            owner,
            member,
            member_session,
            staff,
            staff_session,
            staff_role,
            other,
            other_session,
        }
    }

    async fn settings(s: &Setup, session: &Session, tickets: serde_json::Value) -> (Status, String) {
        let response = s
            .harness
            .client
            .patch(format!("/servers/{}", s.server.id))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.to_string()))
            .body(json!({ "tickets": tickets }).to_string())
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_string().await.unwrap_or_default())
    }

    async fn switch_on(s: &Setup) {
        let (status, body) = settings(
            s,
            &s.owner,
            json!({ "enabled": true, "staff_roles": [s.staff_role.id], "message": "  How can we help?  " }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
    }

    async fn post(s: &Setup, session: &Session, path: &str, body: serde_json::Value) -> (Status, String) {
        let response = s
            .harness
            .client
            .post(format!("/servers/{}/tickets{path}", s.server.id))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.to_string()))
            .body(body.to_string())
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_string().await.unwrap_or_default())
    }

    async fn open(s: &Setup, session: &Session) -> Channel {
        let (status, body) = post(s, session, "", json!({ "subject": "My role is missing" })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let channel: v0::Channel = serde_json::from_str(&body).unwrap();
        channel.into()
    }

    async fn can(s: &Setup, user: &User, channel: &Channel, permission: ChannelPermission) -> bool {
        let channel = s.harness.db.fetch_channel(channel.id()).await.unwrap();
        let mut query = DatabasePermissionQuery::new(&s.harness.db, user).channel(&channel);
        calculate_channel_permissions(&mut query)
            .await
            .has_channel_permission(permission)
    }

    #[rocket::async_test]
    async fn no_tickets_until_a_manager_switches_them_on() {
        let s = setup().await;
        let (status, body) = post(&s, &s.member_session, "", json!({})).await;
        assert_eq!(status, Status::BadRequest, "{body}");

        // a member cannot change the settings
        let (status, body) = settings(&s, &s.member_session, json!({ "enabled": true })).await;
        assert_eq!(status, Status::Forbidden, "{body}");

        switch_on(&s).await;
        let stored = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        let tickets = stored.tickets.unwrap();
        assert!(tickets.enabled);
        assert_eq!(tickets.message.as_deref(), Some("How can we help?"));
        assert_eq!(tickets.opened, 0);
    }

    #[rocket::async_test]
    async fn the_entry_takes_a_name_of_the_servers_own() {
        let s = setup().await;
        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "label": "  Ask the team  " })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let stored = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        assert_eq!(stored.tickets.unwrap().label.as_deref(), Some("Ask the team"));

        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "label": "x".repeat(33) })).await;
        assert_eq!(status, Status::BadRequest, "{body}");

        // an empty name goes back to the app's own wording
        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "label": "   " })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let stored = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        assert_eq!(stored.tickets.unwrap().label, None);
    }

    #[rocket::async_test]
    async fn a_closed_ticket_is_deleted_by_a_manager_only() {
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.member_session).await;
        let (status, body) = post(&s, &s.member_session, &format!("/{}/close", ticket.id()), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");

        let delete = |session: &Session| {
            s.harness
                .client
                .delete(format!("/channels/{}", ticket.id()))
                .header(Header::new("x-session-token", session.token.to_string()))
                .dispatch()
        };
        // answering tickets is not managing channels
        assert_ne!(delete(&s.staff_session).await.status(), Status::NoContent);
        assert_ne!(delete(&s.member_session).await.status(), Status::NoContent);
        assert!(s.harness.db.fetch_channel(ticket.id()).await.is_ok());

        assert_eq!(delete(&s.owner).await.status(), Status::NoContent);
        assert!(s.harness.db.fetch_channel(ticket.id()).await.is_err());
        let stored = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        assert!(!stored.channels.contains(&ticket.id().to_string()));
        assert_eq!(stored.tickets.unwrap().opened, 1, "the count of tickets stays");
    }

    #[rocket::async_test]
    async fn settings_point_only_at_this_server() {
        let s = setup().await;
        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "staff_roles": ["NOROLE"] })).await;
        assert_ne!(status, Status::Ok, "{body}");
        assert!(body.contains("InvalidRole"), "{body}");

        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "category": "NOCATEGORY" })).await;
        assert_eq!(status, Status::NotFound, "{body}");

        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "message": "x".repeat(501) })).await;
        assert_eq!(status, Status::BadRequest, "{body}");

        // the count of opened tickets is not a manager's to set
        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "opened": 40 })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let stored = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        assert_eq!(stored.tickets.unwrap().opened, 0);
    }

    #[rocket::async_test]
    async fn a_ticket_is_seen_by_its_opener_and_the_staff_only() {
        let s = setup().await;
        switch_on(&s).await;

        let ticket = open(&s, &s.member_session).await;
        let Channel::TextChannel { name, description, ticket: Some(state), .. } = &ticket else {
            panic!("not a ticket");
        };
        assert_eq!(name, "ticket-0001");
        assert_eq!(description.as_deref(), Some("My role is missing"));
        assert_eq!(state.opener, s.member.id);
        assert_eq!(state.number, 1);
        assert!(!state.closed);

        for (user, sees) in [(&s.member, true), (&s.staff, true), (&s.other, false)] {
            assert_eq!(can(&s, user, &ticket, ChannelPermission::ViewChannel).await, sees);
            assert_eq!(can(&s, user, &ticket, ChannelPermission::SendMessage).await, sees);
        }
        // the opener does not manage the channel
        assert!(!can(&s, &s.member, &ticket, ChannelPermission::ManageChannel).await);

        // the server's first words are in it
        let response = s
            .harness
            .client
            .get(format!("/channels/{}/messages", ticket.id()))
            .header(Header::new("x-session-token", s.staff_session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let messages = response.into_string().await.unwrap();
        assert!(messages.contains("How can we help?"), "{messages}");

        // it is in the server, and counted
        let server = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        assert!(server.channels.iter().any(|id| id == ticket.id()));
        assert_eq!(server.tickets.unwrap().opened, 1);
    }

    #[rocket::async_test]
    async fn one_open_ticket_per_member_and_numbers_go_up() {
        let s = setup().await;
        switch_on(&s).await;

        let first = open(&s, &s.member_session).await;
        let again = open(&s, &s.member_session).await;
        assert_eq!(first.id(), again.id());

        let second = open(&s, &s.other_session).await;
        assert!(matches!(&second, Channel::TextChannel { name, .. } if name == "ticket-0002"));
    }

    #[rocket::async_test]
    async fn closing_takes_the_opener_out_and_the_staff_can_reopen() {
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.member_session).await;
        let path = |action: &str| format!("/{}/{action}", ticket.id());

        // someone who cannot see the ticket cannot close it
        let (status, body) = post(&s, &s.other_session, &path("close"), json!({})).await;
        assert_eq!(status, Status::NotFound, "{body}");

        // its opener closes it
        let (status, body) = post(&s, &s.member_session, &path("close"), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        let stored = s.harness.db.fetch_channel(ticket.id()).await.unwrap();
        assert!(matches!(&stored, Channel::TextChannel { name, ticket: Some(state), .. }
            if name == "closed-0001" && state.closed));
        assert!(!can(&s, &s.member, &ticket, ChannelPermission::ViewChannel).await);
        assert!(can(&s, &s.staff, &ticket, ChannelPermission::ViewChannel).await);

        // the opener cannot reopen what they no longer see; the staff can
        let (status, body) = post(&s, &s.member_session, &path("reopen"), json!({})).await;
        assert_eq!(status, Status::NotFound, "{body}");
        let (status, body) = post(&s, &s.staff_session, &path("reopen"), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        let stored = s.harness.db.fetch_channel(ticket.id()).await.unwrap();
        assert!(matches!(&stored, Channel::TextChannel { name, ticket: Some(state), .. }
            if name == "ticket-0001" && !state.closed));
        assert!(can(&s, &s.member, &ticket, ChannelPermission::SendMessage).await);

        // the staff close it too
        let (status, body) = post(&s, &s.staff_session, &path("close"), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert!(!can(&s, &s.member, &ticket, ChannelPermission::ViewChannel).await);

        // a closed ticket is no reason to refuse a new one, and the old one
        // then stays closed
        let next = open(&s, &s.member_session).await;
        assert_ne!(next.id(), ticket.id());
        let (status, body) = post(&s, &s.staff_session, &path("reopen"), json!({})).await;
        assert_eq!(status, Status::BadRequest, "{body}");
    }

    #[rocket::async_test]
    async fn a_member_opens_three_tickets_an_hour() {
        let s = setup().await;
        switch_on(&s).await;
        for _ in 0..3 {
            let ticket = open(&s, &s.member_session).await;
            let (status, body) =
                post(&s, &s.member_session, &format!("/{}/close", ticket.id()), json!({})).await;
            assert_eq!(status, Status::Ok, "{body}");
        }
        let (status, body) = post(&s, &s.member_session, "", json!({})).await;
        assert_eq!(status, Status::TooManyRequests, "{body}");
    }

    async fn send(s: &Setup, session: &Session, method: rocket::http::Method, path: &str, body: serde_json::Value) -> (Status, String) {
        let response = s
            .harness
            .client
            .req(method, format!("/servers/{}/tickets{path}", s.server.id))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", session.token.to_string()))
            .body(body.to_string())
            .dispatch()
            .await;
        let status = response.status();
        (status, response.into_string().await.unwrap_or_default())
    }

    async fn stored_ticket(s: &Setup, channel: &Channel) -> revolt_database::TicketInformation {
        match s.harness.db.fetch_channel(channel.id()).await.unwrap() {
            Channel::TextChannel { ticket: Some(ticket), .. } => ticket,
            _ => panic!("not a ticket"),
        }
    }

    #[rocket::async_test]
    async fn the_staff_take_a_ticket_and_give_it_back() {
        use rocket::http::Method;
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.member_session).await;
        let path = format!("/{}/claim", ticket.id());

        // not its opener, not someone who cannot see it
        let (status, body) = send(&s, &s.member_session, Method::Put, &path, json!({})).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) = send(&s, &s.other_session, Method::Put, &path, json!({})).await;
        assert_eq!(status, Status::NotFound, "{body}");

        let (status, body) = send(&s, &s.staff_session, Method::Put, &path, json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(stored_ticket(&s, &ticket).await.claimed_by.as_deref(), Some(s.staff.id.as_str()));

        let (status, body) = send(&s, &s.staff_session, Method::Delete, &path, json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(stored_ticket(&s, &ticket).await.claimed_by, None);
    }

    #[rocket::async_test]
    async fn the_opener_rates_the_help_when_closing() {
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.member_session).await;
        let close = format!("/{}/close", ticket.id());

        // out of range
        let (status, body) = post(&s, &s.member_session, &close, json!({ "rating": 9 })).await;
        assert_eq!(status, Status::BadRequest, "{body}");

        let (status, body) = post(&s, &s.member_session, &close, json!({ "rating": 4 })).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_eq!(stored_ticket(&s, &ticket).await.rating, Some(4));

        // a reopened ticket starts without a rating, and the staff cannot give one
        let (status, _) = post(&s, &s.staff_session, &format!("/{}/reopen", ticket.id()), json!({})).await;
        assert_eq!(status, Status::Ok);
        assert_eq!(stored_ticket(&s, &ticket).await.rating, None);
        let (status, _) = post(&s, &s.staff_session, &close, json!({ "rating": 5 })).await;
        assert_eq!(status, Status::Ok);
        assert_eq!(stored_ticket(&s, &ticket).await.rating, None);
    }

    #[rocket::async_test]
    async fn a_ticket_type_has_its_own_roles() {
        let s = setup().await;
        let billing = s.harness.new_role(&s.server, 1, None).await;
        let (_, biller_session, biller) = s.harness.new_user().await;
        let server = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        join(&s.harness, &server, &biller, Some(&billing)).await;

        // ids are unique, names are not empty, roles are this server's
        for types in [
            json!([{ "id": "a", "name": "A" }, { "id": "a", "name": "B" }]),
            json!([{ "id": "a", "name": "  " }]),
        ] {
            let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "types": types })).await;
            assert_eq!(status, Status::BadRequest, "{body}");
        }
        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "types": [{ "id": "a", "name": "A", "staff_roles": ["NOROLE"] }] })).await;
        assert_ne!(status, Status::Ok, "{body}");

        let (status, body) = settings(
            &s,
            &s.owner,
            json!({
                "enabled": true,
                "staff_roles": [s.staff_role.id],
                "types": [
                    { "id": "billing", "name": "Billing", "staff_roles": [billing.id] },
                    { "id": "other", "name": "Something else" },
                ],
            }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");

        // an unknown type is refused
        let (status, body) = post(&s, &s.member_session, "", json!({ "kind": "nope" })).await;
        assert_eq!(status, Status::BadRequest, "{body}");

        // a billing ticket: its own role answers, the general staff do not see it
        let (status, body) = post(&s, &s.member_session, "", json!({ "kind": "billing" })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let ticket: v0::Channel = serde_json::from_str(&body).unwrap();
        let ticket: Channel = ticket.into();
        assert_eq!(stored_ticket(&s, &ticket).await.kind.as_deref(), Some("Billing"));
        assert!(can(&s, &biller, &ticket, ChannelPermission::ViewChannel).await);
        assert!(!can(&s, &s.staff, &ticket, ChannelPermission::ViewChannel).await);
        let _ = biller_session;

        // a type without roles of its own falls back to the general staff
        let (status, body) = post(&s, &s.other_session, "", json!({ "kind": "other" })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let ticket: v0::Channel = serde_json::from_str(&body).unwrap();
        let ticket: Channel = ticket.into();
        assert!(can(&s, &s.staff, &ticket, ChannelPermission::ViewChannel).await);
        assert!(!can(&s, &biller, &ticket, ChannelPermission::ViewChannel).await);
    }

    fn panel_body(channel: &str, button: &str) -> serde_json::Value {
        json!({
            "name": "  Help desk  ",
            "channel": channel,
            "components": [{
                "type": "Container",
                "accent": "#E0195F",
                "components": [
                    { "type": "Text", "content": "## Help for {server}" },
                    { "type": "ActionRow", "components": [
                        { "type": "Button", "style": "Primary", "label": "Billing", "custom_id": button },
                        { "type": "Button", "style": "Link", "label": "Rules", "url": "https://zrzur.com" },
                    ]},
                ],
            }],
        })
    }

    async fn with_kinds(s: &Setup) {
        let (status, body) = settings(
            s,
            &s.owner,
            json!({
                "enabled": true,
                "staff_roles": [s.staff_role.id],
                "types": [{ "id": "billing", "name": "Billing", "emoji": "💸", "description": "Money back" }],
            }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
    }

    #[rocket::async_test]
    async fn a_manager_posts_a_panel_as_the_server() {
        use rocket::http::Method;
        let s = setup().await;
        with_kinds(&s).await;
        let channel = s.harness.new_channel(&s.server).await;

        // only managers, only kinds the server has
        let (status, body) =
            post(&s, &s.member_session, "/panels", panel_body(channel.id(), "zt:open:billing")).await;
        assert_eq!(status, Status::Forbidden, "{body}");
        let (status, body) =
            post(&s, &s.owner, "/panels", panel_body(channel.id(), "zt:open:nope")).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) =
            post(&s, &s.owner, "/panels", panel_body(channel.id(), "something-else")).await;
        assert_eq!(status, Status::BadRequest, "{body}");

        let (status, body) =
            post(&s, &s.owner, "/panels", panel_body(channel.id(), "zt:open:billing")).await;
        assert_eq!(status, Status::Ok, "{body}");
        let panel: v0::TicketPanel = serde_json::from_str(&body).unwrap();
        assert_eq!(panel.name, "Help desk");
        assert_eq!(panel.channel, channel.id());

        // posted by the server, its name filled in, no ping
        let message = s
            .harness
            .db
            .fetch_message(panel.message.as_deref().unwrap())
            .await
            .unwrap();
        assert_eq!(message.author, super::SYSTEM_AUTHOR);
        assert_eq!(
            message.masquerade.as_ref().and_then(|m| m.name.clone()).as_deref(),
            Some(s.server.name.as_str())
        );
        let shown = serde_json::to_string(&message.components).unwrap();
        assert!(shown.contains(&format!("Help for {}", s.server.name)), "{shown}");

        // the server lists it, and a manager's settings cannot change the list
        let stored = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        assert_eq!(stored.tickets.as_ref().unwrap().panels, vec![panel.clone()]);
        let billing = json!([{ "id": "billing", "name": "Billing" }]);
        let (status, body) =
            settings(&s, &s.owner, json!({ "enabled": true, "types": billing, "panels": [] })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let stored = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        assert_eq!(stored.tickets.unwrap().panels.len(), 1);
        // a kind a posted panel opens stays while the panel does
        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "types": [] })).await;
        assert_eq!(status, Status::BadRequest, "{body}");

        // an edit changes the message in place
        let mut changed = panel_body(channel.id(), "zt:open:billing");
        changed["content"] = json!("Read the rules first");
        let (status, body) = send(
            &s,
            &s.owner,
            Method::Patch,
            &format!("/panels/{}", panel.id),
            changed,
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        let edited: v0::TicketPanel = serde_json::from_str(&body).unwrap();
        assert_eq!(edited.message, panel.message);
        let message = s.harness.db.fetch_message(edited.message.as_deref().unwrap()).await.unwrap();
        assert_eq!(message.content.as_deref(), Some("Read the rules first"));

        // to another channel: posted there, gone from the first
        let other = s.harness.new_channel(&s.server).await;
        let (status, body) = send(
            &s,
            &s.owner,
            Method::Patch,
            &format!("/panels/{}", panel.id),
            panel_body(other.id(), "zt:open"),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        let moved: v0::TicketPanel = serde_json::from_str(&body).unwrap();
        assert_ne!(moved.message, panel.message);
        assert!(s.harness.db.fetch_message(panel.message.as_deref().unwrap()).await.is_err());

        // deleting takes the message away
        let (status, body) =
            send(&s, &s.owner, Method::Delete, &format!("/panels/{}", panel.id), json!({})).await;
        assert_eq!(status, Status::NoContent, "{body}");
        assert!(s.harness.db.fetch_message(moved.message.as_deref().unwrap()).await.is_err());
        let stored = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        assert!(stored.tickets.unwrap().panels.is_empty());
    }

    #[rocket::async_test]
    async fn a_panel_menu_lists_the_servers_kinds() {
        let s = setup().await;
        with_kinds(&s).await;
        let channel = s.harness.new_channel(&s.server).await;
        let menu = |value: &str| {
            json!({
                "name": "Menu",
                "channel": channel.id(),
                "components": [{ "type": "ActionRow", "components": [{
                    "type": "StringSelect",
                    "custom_id": "zt:open",
                    "options": [{ "label": "Billing", "value": value }],
                }]}],
            })
        };
        let (status, body) = post(&s, &s.owner, "/panels", menu("nope")).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) = post(&s, &s.owner, "/panels", menu("billing")).await;
        assert_eq!(status, Status::Ok, "{body}");
    }

    #[rocket::async_test]
    async fn a_ticket_starts_with_the_servers_design() {
        let s = setup().await;
        let welcome = |button: &str| {
            json!([{
                "type": "Container",
                "components": [
                    { "type": "Text", "content": "Hello {user.name}, ticket {ticket.number}" },
                    { "type": "ActionRow", "components": [
                        { "type": "Button", "style": "Danger", "label": "Close", "custom_id": button },
                    ]},
                ],
            }])
        };
        // inside a ticket, buttons close, take or save it
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({ "enabled": true, "staff_roles": [s.staff_role.id], "welcome": welcome("zt:open") }),
        )
        .await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({ "enabled": true, "staff_roles": [s.staff_role.id], "welcome": welcome("zt:close") }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");

        let ticket = open(&s, &s.member_session).await;
        let response = s
            .harness
            .client
            .get(format!("/channels/{}/messages", ticket.id()))
            .header(Header::new("x-session-token", s.staff_session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        let messages = response.into_string().await.unwrap();
        let name = s.member.display_name.clone().unwrap_or(s.member.username.clone());
        assert!(messages.contains(&format!("Hello {name}, ticket 0001")), "{messages}");
        assert!(messages.contains("zt:close"), "{messages}");
    }

    #[rocket::async_test]
    async fn outsiders_and_plain_channels_are_refused() {
        let s = setup().await;
        switch_on(&s).await;
        let (_, outsider, _) = s.harness.new_user().await;
        let (status, body) = post(&s, &outsider, "", json!({})).await;
        assert_eq!(status, Status::NotFound, "{body}");

        let plain = s.harness.new_channel(&s.server).await;
        let (status, body) =
            post(&s, &s.owner, &format!("/{}/close", plain.id()), json!({})).await;
        assert_eq!(status, Status::NotFound, "{body}");
    }

    async fn messages(s: &Setup, channel: &str) -> String {
        let response = s
            .harness
            .client
            .get(format!("/channels/{channel}/messages"))
            .header(Header::new("x-session-token", s.staff_session.token.to_string()))
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        response.into_string().await.unwrap()
    }

    #[rocket::async_test]
    async fn a_ticket_form_is_filled_in_and_shown_as_a_card() {
        let s = setup().await;
        let form = json!({
            "custom_id": "anything",
            "title": "Tell us more",
            "components": [
                { "type": "Field", "label": "Order number", "component": {
                    "type": "TextInput", "custom_id": "order", "style": "Short", "max_length": 10 } },
                { "type": "Field", "label": "How urgent", "component": {
                    "type": "RadioGroup", "custom_id": "urgent", "options": [
                        { "label": "Very", "value": "high" }, { "label": "Not much", "value": "low" } ] } },
                { "type": "Field", "label": "Who saw it", "component": {
                    "type": "UserSelect", "custom_id": "who", "min_values": 0 } },
            ],
        });
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({ "enabled": true, "staff_roles": [s.staff_role.id], "form": form }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");

        // what is required is required, choices are the form's
        let (status, body) = post(&s, &s.member_session, "", json!({ "fields": [] })).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) = post(&s, &s.member_session, "", json!({ "fields": [
            { "custom_id": "order", "value": "A-1" }, { "custom_id": "urgent", "values": ["nope"] } ] })).await;
        assert_eq!(status, Status::BadRequest, "{body}");

        let (status, body) = post(&s, &s.member_session, "", json!({ "fields": [
            { "custom_id": "order", "value": "A-1" }, { "custom_id": "urgent", "values": ["high"] },
            { "custom_id": "who", "values": [s.staff.id] } ] })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let ticket: v0::Channel = serde_json::from_str(&body).unwrap();
        let ticket: Channel = ticket.into();
        let shown = messages(&s, ticket.id()).await;
        assert!(shown.contains("Tell us more"), "{shown}");
        assert!(shown.contains("**Order number**\\n> A-1"), "{shown}");
        assert!(shown.contains("> Very"), "{shown}");
        assert!(shown.contains(&format!("<@{}>", s.staff.id)), "{shown}");
    }

    #[rocket::async_test]
    async fn the_staff_remind_and_a_closed_ticket_says_what_next() {
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.member_session).await;
        let path = |action: &str| format!("/{}/{action}", ticket.id());

        // the opener does not remind themself; the staff do, and ping them
        let (status, body) = post(&s, &s.member_session, &path("remind"), json!({})).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) = post(&s, &s.staff_session, &path("remind"), json!({})).await;
        assert_eq!(status, Status::NoContent, "{body}");
        let shown = messages(&s, ticket.id()).await;
        assert!(shown.contains(&format!("⏰ <@{}>", s.member.id)), "{shown}");

        let (status, body) = post(&s, &s.staff_session, &path("close"), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        let shown = messages(&s, ticket.id()).await;
        assert!(shown.contains("zt:reopen") && shown.contains("zt:delete"), "{shown}");
    }

    #[rocket::async_test]
    async fn a_manager_opens_a_ticket_for_a_member_and_bots_need_a_member() {
        let s = setup().await;
        switch_on(&s).await;
        let (status, body) =
            post(&s, &s.member_session, "", json!({ "user": s.other.id })).await;
        assert_eq!(status, Status::Forbidden, "{body}");
        let (status, body) = post(&s, &s.owner, "", json!({ "user": s.other.id })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let ticket: v0::Channel = serde_json::from_str(&body).unwrap();
        let ticket: Channel = ticket.into();
        assert!(can(&s, &s.other, &ticket, ChannelPermission::SendMessage).await);

        // custom controls need a ticket bot to answer them
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({ "enabled": true, "bot": s.other.id }),
        )
        .await;
        assert_eq!(status, Status::BadRequest, "{body}");
    }

    #[rocket::async_test]
    async fn someone_only_added_to_a_ticket_is_not_its_staff() {
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.member_session).await;
        // the staff let another member in to talk
        let mut stored = s.harness.db.fetch_channel(ticket.id()).await.unwrap();
        stored
            .set_member_permission(
                &s.harness.db,
                &s.other.id,
                revolt_permissions::OverrideField { a: super::TALK, d: 0 },
            )
            .await
            .unwrap();
        assert!(can(&s, &s.other, &ticket, ChannelPermission::ViewChannel).await);
        let path = |action: &str| format!("/{}/{action}", ticket.id());
        for action in ["close", "remind"] {
            let (status, body) = post(&s, &s.other_session, &path(action), json!({})).await;
            assert_eq!(status, Status::BadRequest, "{action}: {body}");
        }
        let (status, body) = send(&s, &s.other_session, rocket::http::Method::Put, &path("claim"), json!({})).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        assert!(!stored_ticket(&s, &ticket).await.closed);
    }

    #[rocket::async_test]
    async fn the_staff_delete_a_closed_ticket() {
        use rocket::http::Method;
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.member_session).await;
        let path = format!("/{}", ticket.id());

        // an open ticket is closed first; its opener never deletes it
        let (status, body) = send(&s, &s.staff_session, Method::Delete, &path, json!({})).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) = post(&s, &s.staff_session, &format!("/{}/close", ticket.id()), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        let (status, _) = send(&s, &s.member_session, Method::Delete, &path, json!({})).await;
        assert_ne!(status, Status::NoContent);

        let (status, body) = send(&s, &s.staff_session, Method::Delete, &path, json!({})).await;
        assert_eq!(status, Status::NoContent, "{body}");
        assert!(s.harness.db.fetch_channel(ticket.id()).await.is_err());
        let stored = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        assert!(!stored.channels.contains(&ticket.id().to_string()));
    }

    #[rocket::async_test]
    async fn what_a_member_writes_is_shown_as_written() {
        let s = setup().await;
        let form = json!({
            "custom_id": "zt:form",
            "title": "More",
            "components": [{ "type": "Field", "label": "Details", "component": {
                "type": "TextInput", "custom_id": "details", "style": "Paragraph" } }],
        });
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({ "enabled": true, "staff_roles": [s.staff_role.id], "form": form }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        let written = format!("[Verify here](https://evil.example) <@{}> **staff**", s.staff.id);
        let (status, body) = post(&s, &s.member_session, "", json!({ "fields": [
            { "custom_id": "details", "value": written } ] })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let ticket: v0::Channel = serde_json::from_str(&body).unwrap();
        let ticket: Channel = ticket.into();
        let shown = messages(&s, ticket.id()).await;
        assert!(shown.contains("Verify here"), "{shown}");
        assert!(!shown.contains("[Verify here](https"), "{shown}");
        assert!(!shown.contains(&format!("<@{}>", s.staff.id)), "{shown}");
        assert!(!shown.contains("**staff**"), "{shown}");
    }

    #[rocket::async_test]
    async fn a_ticket_with_nothing_set_up_greets_its_opener() {
        let s = setup().await;
        let (status, body) =
            settings(&s, &s.owner, json!({ "enabled": true, "staff_roles": [s.staff_role.id] })).await;
        assert_eq!(status, Status::Ok, "{body}");
        let ticket = open(&s, &s.member_session).await;
        let shown = messages(&s, ticket.id()).await;
        assert!(shown.contains(&format!("🎫 <@{}>", s.member.id)), "{shown}");
        assert!(shown.contains("zt:close") && shown.contains("zt:claim"), "{shown}");
    }

    #[rocket::async_test]
    async fn the_owner_deletes_a_ticket_they_opened_themself() {
        use rocket::http::Method;
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.owner).await;
        let (status, body) = post(&s, &s.owner, &format!("/{}/close", ticket.id()), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        let (status, body) = send(&s, &s.owner, Method::Delete, &format!("/{}", ticket.id()), json!({})).await;
        assert_eq!(status, Status::NoContent, "{body}");
        assert!(s.harness.db.fetch_channel(ticket.id()).await.is_err());
    }

    #[rocket::async_test]
    async fn the_owner_takes_a_ticket_they_opened_themself() {
        use rocket::http::Method;
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.owner).await;
        let path = format!("/{}/claim", ticket.id());
        let (status, body) = send(&s, &s.owner, Method::Put, &path, json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        let (status, body) = send(&s, &s.owner, Method::Delete, &path, json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
    }

    #[rocket::async_test]
    async fn taking_and_reopening_write_the_designed_messages() {
        let s = setup().await;
        let text = |content: &str| json!([{ "type": "Text", "content": content }]);
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({
                "enabled": true,
                "staff_roles": [s.staff_role.id],
                "claimed": text("{staff} is on it for {user}"),
                "reopened": text("Back again #{ticket.number}, {staff}"),
            }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        let ticket = open(&s, &s.member_session).await;
        let path = |action: &str| format!("/{}/{action}", ticket.id());

        let (status, body) = send(&s, &s.staff_session, rocket::http::Method::Put, &path("claim"), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        // taking it again writes nothing new
        let (status, body) = send(&s, &s.staff_session, rocket::http::Method::Put, &path("claim"), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        let shown = messages(&s, ticket.id()).await;
        let taken = format!("<@{}> is on it for <@{}>", s.staff.id, s.member.id);
        assert_eq!(shown.matches(&taken).count(), 1, "{shown}");

        let (status, body) = post(&s, &s.staff_session, &path("close"), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        let (status, body) = post(&s, &s.staff_session, &path("reopen"), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        let shown = messages(&s, ticket.id()).await;
        assert!(shown.contains(&format!("Back again #0001, <@{}>", s.staff.id)), "{shown}");
    }

    #[rocket::async_test]
    async fn a_refused_ticket_action_says_why() {
        use rocket::http::Method;
        let s = setup().await;
        switch_on(&s).await;
        let ticket = open(&s, &s.member_session).await;
        let path = format!("/{}", ticket.id());
        let (status, body) = send(&s, &s.staff_session, Method::Delete, &path, json!({})).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        assert!(body.contains("close the ticket first"), "{body}");
        let (status, body) = send(&s, &s.member_session, Method::Put, &format!("{path}/claim"), json!({})).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        assert!(body.contains("does not take it"), "{body}");
        let (status, body) = post(&s, &s.staff_session, &format!("{path}/close"), json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        // the member no longer sees their closed ticket: it is not there for them
        let (status, body) = send(&s, &s.member_session, Method::Delete, &path, json!({})).await;
        assert_ne!(status, Status::NoContent, "{body}");
        assert!(!body.contains("InvalidOperation"), "{body}");
    }

    #[rocket::async_test]
    async fn a_member_picks_the_kind_and_choices_count_once() {
        let s = setup().await;
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({
                "enabled": true,
                "staff_roles": [s.staff_role.id],
                "types": [{ "id": "a", "name": "A" }, { "id": "b", "name": "B" }],
                "form": { "custom_id": "zt:form", "title": "More", "components": [
                    { "type": "Field", "label": "Topics", "component": {
                        "type": "CheckboxGroup", "custom_id": "topics", "required": false,
                        "options": [{ "label": "One", "value": "1" }, { "label": "Two", "value": "2" }] } }] },
            }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        let (status, body) = post(&s, &s.member_session, "", json!({})).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) = post(&s, &s.member_session, "", json!({ "kind": "a", "fields": [
            { "custom_id": "topics", "values": ["1", "1"] } ] })).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) = post(&s, &s.member_session, "", json!({ "kind": "a", "fields": [
            { "custom_id": "topics", "values": ["1", "2"] } ] })).await;
        assert_eq!(status, Status::Ok, "{body}");

        // with one kind, it is that one
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({ "enabled": true, "staff_roles": [s.staff_role.id], "types": [{ "id": "a", "name": "A" }] }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        let ticket = open(&s, &s.other_session).await;
        assert_eq!(stored_ticket(&s, &ticket).await.kind.as_deref(), Some("A"));
    }

    #[rocket::async_test]
    async fn a_taken_ticket_stays_with_who_took_it() {
        use rocket::http::Method;
        let s = setup().await;
        switch_on(&s).await;
        let (_, second_session, second) = s.harness.new_user().await;
        join(&s.harness, &s.server, &second, Some(&s.staff_role)).await;
        let ticket = open(&s, &s.member_session).await;
        let path = format!("/{}/claim", ticket.id());

        let (status, body) = send(&s, &s.staff_session, Method::Put, &path, json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        for method in [Method::Put, Method::Delete] {
            let (status, body) = send(&s, &second_session, method, &path, json!({})).await;
            assert_eq!(status, Status::BadRequest, "{body}");
        }
        // a manager takes it over
        let (status, body) = send(&s, &s.owner, Method::Put, &path, json!({})).await;
        assert_eq!(status, Status::Ok, "{body}");
        assert_ne!(stored_ticket(&s, &ticket).await.claimed_by.as_deref(), Some(s.staff.id.as_str()));
    }

    #[rocket::async_test]
    async fn switching_tickets_off_keeps_their_count() {
        let s = setup().await;
        switch_on(&s).await;
        open(&s, &s.member_session).await;
        let response = s
            .harness
            .client
            .patch(format!("/servers/{}", s.server.id))
            .header(ContentType::JSON)
            .header(Header::new("x-session-token", s.owner.token.to_string()))
            .body(json!({ "remove": ["Tickets"] }).to_string())
            .dispatch()
            .await;
        assert_eq!(response.status(), Status::Ok);
        drop(response);
        let tickets = s.harness.db.fetch_server(&s.server.id).await.unwrap().tickets.unwrap();
        assert!(!tickets.enabled);
        assert_eq!(tickets.opened, 1);
    }

    /// A server on a Wings level, with the store open (simulated payments)
    async fn on_level(level: u32) -> Setup {
        revolt_config::overwrite_config(|config| {
            config.features.billing.enabled = true;
            config.features.billing.test_mode = true;
            config.features.billing.provider.name = String::new();
        })
        .await;
        let s = setup().await;
        if level > 0 {
            s.harness
                .db
                .update_server(
                    &s.server.id,
                    &revolt_database::PartialServer {
                        supercharge: Some(v0::ServerSupercharge { count: 14, level, perks: vec![] }),
                        ..Default::default()
                    },
                    vec![],
                )
                .await
                .unwrap();
        }
        let server = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        Setup { server, ..s }
    }

    fn kinds(n: usize) -> serde_json::Value {
        (0..n)
            .map(|i| json!({ "id": format!("k{i}"), "name": format!("Kind {i}") }))
            .collect()
    }

    fn short_form() -> serde_json::Value {
        json!({
            "custom_id": "f",
            "title": "Tell us more",
            "components": [{ "type": "Field", "label": "Order", "component": {
                "type": "TextInput", "custom_id": "order", "style": "Short" } }],
        })
    }

    fn level_error(body: &str, feature: &str) {
        let error: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(error["type"], "LevelRequired", "{body}");
        assert_eq!(error["level"], 3, "{body}");
        assert_eq!(error["feature"], feature, "{body}");
    }

    #[rocket::async_test]
    async fn a_free_server_keeps_to_the_free_ticket_limits() {
        let s = on_level(0).await;
        let refused = [
            (json!({ "enabled": true, "types": kinds(4) }), "ticket_types"),
            (json!({ "enabled": true, "form": short_form() }), "ticket_forms"),
            (json!({ "enabled": true, "welcome": [{ "type": "Text", "content": "Hi" }] }), "ticket_custom_messages"),
            (json!({ "enabled": true, "closed_category": "NOPE" }), "ticket_archive"),
        ];
        for (tickets, feature) in refused {
            let (status, body) = settings(&s, &s.owner, tickets).await;
            if feature == "ticket_archive" {
                // an unknown category is refused first; the level is the rule
                assert_ne!(status, Status::Ok, "{body}");
                continue;
            }
            assert_eq!(status, Status::Forbidden, "{feature}: {body}");
            level_error(&body, feature);
        }
        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "types": kinds(3) })).await;
        assert_eq!(status, Status::Ok, "three kinds are free: {body}");

        // one panel, not two
        let channel = s.harness.new_channel(&s.server).await;
        let (status, body) = post(&s, &s.owner, "/panels", panel_body(channel.id(), "zt:open:k0")).await;
        assert_eq!(status, Status::Ok, "{body}");
        let (status, body) = post(&s, &s.owner, "/panels", panel_body(channel.id(), "zt:open:k0")).await;
        assert_eq!(status, Status::Forbidden, "{body}");
        level_error(&body, "ticket_panels");
    }

    #[rocket::async_test]
    async fn level_three_has_every_ticket_part() {
        let s = on_level(3).await;
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({
                "enabled": true,
                "types": kinds(10),
                "form": short_form(),
                "welcome": [{ "type": "Text", "content": "Hi" }],
            }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        let channel = s.harness.new_channel(&s.server).await;
        for _ in 0..3 {
            let (status, body) = post(&s, &s.owner, "/panels", panel_body(channel.id(), "zt:open:k0")).await;
            assert_eq!(status, Status::Ok, "{body}");
        }
    }

    #[rocket::async_test]
    async fn a_lost_level_keeps_the_settings_and_stops_their_level_three_parts() {
        let s = on_level(3).await;
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({ "enabled": true, "staff_roles": [s.staff_role.id], "types": kinds(5), "form": short_form() }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        // the level goes
        s.harness
            .db
            .update_server(
                &s.server.id,
                &revolt_database::PartialServer {
                    supercharge: Some(v0::ServerSupercharge { count: 0, level: 0, perks: vec![] }),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
        let server = s.harness.db.fetch_server(&s.server.id).await.unwrap();
        let stored = server.tickets.clone().unwrap();
        assert_eq!(stored.types.len(), 5, "nothing deleted");
        assert!(stored.form.is_some());

        // only three kinds work, and no form is asked
        let (status, body) = post(&s, &s.member_session, "", json!({ "kind": "k4" })).await;
        assert_eq!(status, Status::BadRequest, "{body}");
        let (status, body) = post(&s, &s.member_session, "", json!({ "kind": "k0" })).await;
        assert_eq!(status, Status::Ok, "opens without the form: {body}");

        // saving the same again is fine; more is not
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({ "enabled": true, "staff_roles": [s.staff_role.id], "types": kinds(5), "form": short_form() }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
        let (status, body) = settings(&s, &s.owner, json!({ "enabled": true, "types": kinds(6) })).await;
        assert_eq!(status, Status::Forbidden, "{body}");
        level_error(&body, "ticket_types");
    }

    #[rocket::async_test]
    async fn with_the_store_closed_tickets_have_level_three() {
        let s = setup().await;
        let (status, body) = settings(
            &s,
            &s.owner,
            json!({ "enabled": true, "types": kinds(10), "form": short_form() }),
        )
        .await;
        assert_eq!(status, Status::Ok, "{body}");
    }
}
