use redis_kiss::{get_connection as _get_conn, AsyncCommands, Conn};
use regex::Regex;
use revolt_config::config;
use revolt_database::{
    util::permissions::DatabasePermissionQuery, Channel, Database, Member, MemberCompositeKey,
    Server, User,
};
use revolt_models::v0::PushNotification;
use revolt_parser::parse_message;
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result, ToRevoltError};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};
use tokio::join;

async fn get_connection() -> Result<Conn> {
    _get_conn().await.map_err(|_| create_error!(InternalError))
}

pub async fn render_notification_content(
    notification: &PushNotification,
    db: &Database,
) -> Result<String> {
    let parsed = parse_message(&notification.body);

    let user_mentions: HashMap<String, String>;
    let channel_mentions: HashMap<String, String>;
    let emojis: HashMap<String, String>;
    let roles: HashMap<String, String>;

    let server_id: Option<String> = get_channel_server_id(notification.channel.id(), db)
        .await
        .map(Some)
        .or(Ok(None))?;
    // One text is rendered for everyone who is notified, so it may only name
    // what all of them may see (see `Scope`)
    let scope = Scope::of(notification.channel.id(), server_id.as_deref(), db).await;
    let scope = &scope;

    if server_id.is_some() {
        (user_mentions, channel_mentions, emojis, roles) = join!(
            get_items(
                parsed.user_mentions,
                server_id.as_deref(),
                db,
                scope,
                get_scoped_user_name,
                "Unknown User".to_string()
            ),
            get_items(
                parsed.channel_mentions,
                server_id.as_deref(),
                db,
                scope,
                get_scoped_channel_name,
                "Unknown Channel".to_string()
            ),
            get_items(
                parsed.emojis,
                server_id.as_deref(),
                db,
                scope,
                get_emoji_name,
                "Unknown Emoji".to_string()
            ),
            get_items(
                parsed.role_mentions,
                server_id.as_deref(),
                db,
                scope,
                get_role_name,
                "Unknown Role".to_string()
            ),
        );
    } else {
        roles = HashMap::default();

        (user_mentions, channel_mentions, emojis) = join!(
            get_items(
                parsed.user_mentions,
                server_id.as_deref(),
                db,
                scope,
                get_scoped_user_name,
                "Unknown User".to_string()
            ),
            get_items(
                parsed.channel_mentions,
                server_id.as_deref(),
                db,
                scope,
                get_scoped_channel_name,
                "Unknown Channel".to_string()
            ),
            get_items(
                parsed.emojis,
                server_id.as_deref(),
                db,
                scope,
                get_emoji_name,
                "Unknown Emoji".to_string()
            ),
        );
    }

    let mut body = Cow::Borrowed(notification.body.as_str());

    for (uid, name) in user_mentions {
        replace_all_in_place(
            Regex::new(format!("<@{uid}>").as_str()).unwrap(),
            &mut body,
            format!("@{name}").as_str(),
        );
    }

    for (uid, name) in channel_mentions {
        replace_all_in_place(
            Regex::new(format!("<#{uid}>").as_str()).unwrap(),
            &mut body,
            format!("#{name}").as_str(),
        );
    }

    for (uid, name) in roles {
        replace_all_in_place(
            Regex::new(format!("<%{uid}>").as_str()).unwrap(),
            &mut body,
            format!("%{name}").as_str(),
        );
    }

    for (uid, name) in emojis {
        replace_all_in_place(
            Regex::new(format!(":{uid}:").as_str()).unwrap(),
            &mut body,
            format!(":{name}:").as_str(),
        );
    }

    Ok(without_colour_codes(&body))
}

/// A notification shows text only: the ANSI colour codes of an `ansi` code
/// block (ESC [ 31 m…) would be stray characters there, so they go
fn without_colour_codes(body: &str) -> String {
    Regex::new(r"\x1b\[[0-9;]*m")
        .unwrap()
        .replace_all(body, "")
        .into_owned()
}

async fn get_items<F>(
    items: HashSet<String>,
    server_id: Option<&str>,
    db: &Database,
    scope: &Scope,
    getter: F,
    invalid_string: String,
) -> HashMap<String, String>
where
    F: AsyncFn(&str, Option<&str>, &Database, &Scope) -> Result<String>,
{
    let mut resp = HashMap::default();

    for obj_id in items {
        resp.insert(
            obj_id.clone(),
            getter(&obj_id, server_id, db, scope)
                .await
                .unwrap_or(invalid_string.clone()),
        );
    }

    resp
}

// Getters

async fn get_user_display_name(id: &str, server: Option<&str>, db: &Database) -> Result<String> {
    let config = config().await;

    let mut conn = get_connection().await?;
    let key = format!("pushd-user-cache:{}:{id}", server.unwrap_or("GLOBAL"));

    if let Ok(name) = conn.get(key.clone()).await {
        return Ok(name);
    }

    if let Some(server) = server {
        let member = db.fetch_member(server, id).await?;
        if let Some(nickname) = member.nickname {
            conn.set_ex::<_, _, ()>(key, nickname.clone(), config.pushd.render_cache_time)
                .await
                .to_internal_error()?;
            return Ok(nickname);
        }
    }

    let user = db.fetch_user(id).await?;
    let name = user.display_name.unwrap_or(user.username);

    conn.set_ex::<_, _, ()>(key, name.clone(), config.pushd.render_cache_time)
        .await
        .to_internal_error()?;

    Ok(name)
}

/// Who a rendered notification text is for: everyone who is notified of one
/// message gets the same text (it is rendered once), so it names only what
/// all of them may know
struct Scope {
    channel_id: String,
    /// The server of a server channel
    server: Option<Server>,
    /// The people of a DM or group
    recipients: Vec<String>,
}

impl Scope {
    async fn of(channel_id: &str, server_id: Option<&str>, db: &Database) -> Scope {
        let server = match server_id {
            Some(id) => db.fetch_server(id).await.ok(),
            None => None,
        };
        let recipients = match db.fetch_channel(channel_id).await {
            Ok(Channel::DirectMessage { recipients, .. } | Channel::Group { recipients, .. }) => {
                recipients
            }
            _ => vec![],
        };
        Scope {
            channel_id: channel_id.to_string(),
            server,
            recipients,
        }
    }
}

/// A person named in a DM or group is one of its people; in a server, a
/// member of it (as before)
async fn get_scoped_user_name(
    id: &str,
    server: Option<&str>,
    db: &Database,
    scope: &Scope,
) -> Result<String> {
    if server.is_none() && !scope.recipients.iter().any(|recipient| recipient == id) {
        return Err(create_error!(NotFound));
    }
    get_user_display_name(id, server, db).await
}

/// Whether everybody in a server (a member with no role) sees a channel
async fn visible_to_everyone(db: &Database, server: &Server, channel: &Channel) -> bool {
    let nobody = User {
        id: "00000000000000000000000000".to_string(),
        ..Default::default()
    };
    let member = Member {
        id: MemberCompositeKey {
            server: server.id.clone(),
            user: nobody.id.clone(),
        },
        ..Default::default()
    };
    let mut query = DatabasePermissionQuery::new(db, &nobody)
        .channel(channel)
        .member(&member)
        .server(server);
    calculate_channel_permissions(&mut query)
        .await
        .has_channel_permission(ChannelPermission::ViewChannel)
}

/// The name of a channel a message mentions: only the channel it is in, or
/// a channel of the same server that everybody there sees. A channel a
/// recipient may not see never shows its name in their notification.
async fn get_scoped_channel_name(
    id: &str,
    _server: Option<&str>,
    db: &Database,
    scope: &Scope,
) -> Result<String> {
    let config = config().await;

    let mut conn = get_connection().await?;
    let scope_key = scope.server.as_ref().map_or("DM", |server| server.id.as_str());
    let key = format!("pushd-channel-cache:{scope_key}:{id}");

    if let Ok(name) = conn.get(key.clone()).await {
        return Ok(name);
    }

    let channel = db.fetch_channel(id).await?;
    let allowed = id == scope.channel_id
        || match (&channel, &scope.server) {
            (Channel::TextChannel { server, .. }, Some(scope_server)) => {
                server == &scope_server.id && visible_to_everyone(db, scope_server, &channel).await
            }
            _ => false,
        };
    if !allowed {
        return Err(create_error!(NotFound));
    }

    let name = match channel {
        Channel::DirectMessage { .. } => "DM Channel".to_string(),
        Channel::Group { name, .. } | Channel::TextChannel { name, .. } => name,
        Channel::SavedMessages { .. } => "Err".to_string(),
    };

    conn.set_ex::<_, _, ()>(key, name.clone(), config.pushd.render_cache_time)
        .await
        .to_internal_error()?;

    Ok(name)
}

async fn get_role_name(
    id: &str,
    server: Option<&str>,
    db: &Database,
    _scope: &Scope,
) -> Result<String> {
    let server = server.unwrap(); // Must be passed, but the interface must stay the same as the other getters
    let config: revolt_config::Settings = config().await;

    let mut conn = get_connection().await?;
    let key = format!("pushd-role-cache:{server}:{id}");

    if let Ok(name) = conn.get(key.clone()).await {
        return Ok(name);
    }

    let server = db.fetch_server(server).await?;
    let name = server
        .roles
        .get(id)
        .ok_or_else(|| create_error!(NotFound))?
        .name
        .clone();

    conn.set_ex::<_, _, ()>(key, name.clone(), config.pushd.render_cache_time)
        .await
        .to_internal_error()?;

    Ok(name)
}

async fn get_emoji_name(
    id: &str,
    _server: Option<&str>,
    db: &Database,
    _scope: &Scope,
) -> Result<String> {
    let config: revolt_config::Settings = config().await;

    let mut conn = get_connection().await?;
    let key = format!("pushd-emoji-cache:{id}");

    if let Ok(name) = conn.get(key.clone()).await {
        return Ok(name);
    }

    let emoji = db.fetch_emoji(id).await?;
    let name = emoji.name;

    conn.set_ex::<_, _, ()>(key, name.clone(), config.pushd.render_cache_time)
        .await
        .to_internal_error()?;

    Ok(name)
}

// utility

async fn get_channel_server_id(channel_id: &str, db: &Database) -> Result<String> {
    match db.fetch_channel(channel_id).await? {
        Channel::DirectMessage { .. } | Channel::Group { .. } | Channel::SavedMessages { .. } => {
            Err(create_error!(NotFound))
        }
        Channel::TextChannel { server, .. } => Ok(server),
    }
}

fn replace_all_in_place<R: regex::Replacer>(regex: Regex, s: &mut Cow<'_, str>, replacer: R) {
    let new = regex.replace_all(s, replacer);
    if let Cow::Owned(o) = new {
        *s = Cow::Owned(o);
    }
}

#[cfg(test)]
mod tests {
    use super::without_colour_codes;

    #[test]
    fn colour_codes_leave_the_notification_text() {
        assert_eq!(
            without_colour_codes("```ansi\n\u{1b}[1;31mFailed\u{1b}[0m 2\n```"),
            "```ansi\nFailed 2\n```"
        );
        assert_eq!(without_colour_codes("plain [31m text"), "plain [31m text");
    }
}

#[cfg(test)]
mod scope_tests {
    use super::render_notification_content;
    use revolt_database::{Channel, Database, DatabaseInfo, SystemMessage, User};
    use revolt_models::v0::PushNotification;
    use revolt_permissions::{ChannelPermission, OverrideField, DEFAULT_PERMISSION_SERVER};
    use std::collections::HashMap;

    // the renderer reads the channel-name cache in Redis: without it every
    // name would be "Unknown Channel" and these tests would prove nothing

    fn id() -> String {
        ulid::Ulid::new().to_string()
    }

    fn unique(name: &str) -> String {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("{name}{nanos}")
    }

    fn text_channel(
        id: &str,
        server: &str,
        name: &str,
        default_permissions: Option<OverrideField>,
    ) -> Channel {
        Channel::TextChannel {
            id: id.to_string(),
            server: server.to_string(),
            name: name.to_string(),
            description: None,
            icon: None,
            last_message_id: None,
            default_permissions,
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
        }
    }

    async fn notification(channel: &Channel, body: &str) -> PushNotification {
        let message = SystemMessage::Text {
            content: body.to_string(),
        }
        .into_message(channel.id().to_string())
        .into_model(None, None);
        PushNotification::from(message, None, channel.clone().into()).await
    }

    struct Fixture {
        db: Database,
        public: Channel,
        private: Channel,
        other_server: Channel,
        public_name: String,
        private_name: String,
        other_name: String,
    }

    async fn fixture() -> Fixture {
        let db = DatabaseInfo::Reference.connect().await.unwrap();
        let (server_id, other_id) = (id(), id());
        let view = ChannelPermission::ViewChannel as i64;
        let default = *DEFAULT_PERMISSION_SERVER as i64;
        for id in [&server_id, &other_id] {
            let server: revolt_database::Server = serde_json::from_value(serde_json::json!({
                "_id": id,
                "owner": "owner",
                "name": "Test",
                "channels": [],
                "default_permissions": default,
            }))
            .unwrap();
            db.insert_server(&server).await.unwrap();
        }
        let (public_name, private_name, other_name) =
            (unique("public-"), unique("private-"), unique("elsewhere-"));
        let public = text_channel(&id(), &server_id, &public_name, None);
        let private = text_channel(
            &id(),
            &server_id,
            &private_name,
            Some(OverrideField { a: 0, d: view }),
        );
        let other_server = text_channel(&id(), &other_id, &other_name, None);
        for channel in [&public, &private, &other_server] {
            db.insert_channel(channel).await.unwrap();
        }
        Fixture {
            db,
            public,
            private,
            other_server,
            public_name,
            private_name,
            other_name,
        }
    }

    fn direct_message(recipients: Vec<String>) -> Channel {
        Channel::DirectMessage {
            id: id(),
            active: true,
            recipients,
            last_message_id: None,
            started_by: vec![],
            stopped_by: vec![],
            request_for: None,
            request_spam: false,
        }
    }

    #[tokio::test]
    async fn a_channel_nobody_sees_is_not_named_in_a_notification() {
        let f = fixture().await;
        let body = format!(
            "<#{}> and <#{}> and <#{}>",
            f.public.id(),
            f.private.id(),
            f.other_server.id()
        );
        let rendered = render_notification_content(&notification(&f.public, &body).await, &f.db)
            .await
            .unwrap();
        assert!(rendered.contains(&f.public_name), "{rendered}");
        assert!(!rendered.contains(&f.private_name), "{rendered}");
        assert!(!rendered.contains(&f.other_name), "{rendered}");
    }

    #[tokio::test]
    async fn a_direct_message_names_no_channel_but_its_own() {
        let f = fixture().await;
        let dm = direct_message(vec![id(), id()]);
        f.db.insert_channel(&dm).await.unwrap();
        let body = format!("<#{}> <#{}>", f.public.id(), dm.id());
        let rendered = render_notification_content(&notification(&dm, &body).await, &f.db)
            .await
            .unwrap();
        assert!(!rendered.contains(&f.public_name), "{rendered}");
        assert!(rendered.contains("DM Channel"), "{rendered}");
    }

    #[tokio::test]
    async fn a_direct_message_names_only_its_own_people() {
        let f = fixture().await;
        let (a, b, stranger) = (id(), id(), id());
        for (id, name) in [(&a, "alice"), (&b, "bob"), (&stranger, "dn-private")] {
            let user = User {
                id: id.clone(),
                username: unique(name),
                display_name: Some(name.to_string()),
                ..Default::default()
            };
            f.db.insert_user(&user).await.unwrap();
        }
        let dm = direct_message(vec![a.clone(), b]);
        f.db.insert_channel(&dm).await.unwrap();
        let body = format!("<@{a}> <@{stranger}>");
        let rendered = render_notification_content(&notification(&dm, &body).await, &f.db)
            .await
            .unwrap();
        assert!(rendered.contains("@alice"), "{rendered}");
        assert!(!rendered.contains("dn-private"), "{rendered}");
    }
}
