//! The posts of a forum as its page shows them: with the first message, who
//! wrote it and in the order somebody chose.

use std::collections::HashSet;

use futures::future::try_join_all;
use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    Channel, Database, ForumPostQuery, MessageFilter, MessageQuery, MessageTimePeriod, User,
};
use revolt_models::v0::{self, ForumSort, MessageSort};
use revolt_permissions::{calculate_channel_permissions, ChannelPermission};
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use validator::Validate;

/// Posts a forum keeps at its top
pub const PINNED: usize = 5;
/// The message a post was started with is sent right after the post is made
const FIRST_WITHIN: u64 = 60_000;

/// The pinned posts of a forum that are not archived
pub async fn pinned(db: &Database, forum: &str) -> Result<Vec<Channel>> {
    db.fetch_forum_posts(&ForumPostQuery {
        forum,
        pinned: true,
        limit: PINNED as i64,
        ..Default::default()
    })
    .await
}

/// The message `post` was started with, unless it was deleted
async fn first_message(db: &Database, post: &str) -> Result<Option<revolt_database::Message>> {
    let oldest = db
        .fetch_messages(MessageQuery {
            limit: Some(1),
            filter: MessageFilter {
                channel: Some(post.to_string()),
                ..Default::default()
            },
            time_period: MessageTimePeriod::Absolute {
                before: None,
                after: None,
                sort: Some(MessageSort::Oldest),
            },
        })
        .await?
        .pop();
    let at = |id: &str| ulid::Ulid::from_string(id).map(|id| id.timestamp_ms()).unwrap_or_default();
    Ok(oldest.filter(|message| at(&message.id).saturating_sub(at(post)) < FIRST_WITHIN))
}

/// # Posts Of A Forum
///
/// The posts of a forum with their first messages and who wrote them, by
/// last activity or by when they were made, 25 per page. Pinned posts come
/// first, on the first page only.
#[openapi(tag = "Threads")]
#[get("/<target>/posts?<options..>")]
pub async fn forum_posts(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    options: v0::OptionsQueryForumPosts,
) -> Result<Json<v0::ForumPosts>> {
    options.validate().map_err(|error| revolt_database::util::validation::validation_failed(&error))?;
    let forum = target.as_channel(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).channel(&forum);
    let permissions = calculate_channel_permissions(&mut query).await;
    permissions.throw_if_lacking_channel_permission(ChannelPermission::ViewChannel)?;
    revolt_database::util::age::assert_can_view_channel(db, &user, &forum).await?;
    let Channel::TextChannel { id, server, forum: Some(_), .. } = &forum else {
        return Err(create_error!(InvalidOperation));
    };

    let tags: Vec<&str> = options.tags.iter().flat_map(|tags| tags.split(',')).filter(|tag| !tag.is_empty()).collect();
    let limit = options.limit.unwrap_or(25).clamp(1, 50);
    let by_activity = options.sort.unwrap_or_default() == ForumSort::Activity;
    let mut query = ForumPostQuery {
        forum: id,
        archived: options.archived.unwrap_or_default(),
        pinned: true,
        by_activity,
        before: None,
        tags: &tags,
        title: options.query.as_deref().map(str::trim).filter(|title| !title.is_empty()),
        limit: PINNED as i64,
    };
    let mut posts = match options.before {
        None => db.fetch_forum_posts(&query).await?,
        Some(_) => vec![],
    };
    query.pinned = false;
    query.before = options.before.as_deref();
    query.limit = limit;
    let page = db.fetch_forum_posts(&query).await?;
    let next = page.last().filter(|_| page.len() as i64 == limit).and_then(|post| match post {
        Channel::TextChannel { last_message_id, .. } if by_activity && last_message_id.is_some() => last_message_id.clone(),
        post => Some(post.id().to_string()),
    });
    posts.extend(page);

    let mut first_messages: Vec<v0::Message> = if permissions.has_channel_permission(ChannelPermission::ReadMessageHistory) {
        try_join_all(posts.iter().map(|post| first_message(db, post.id())))
            .await?
            .into_iter()
            .flatten()
            .map(|message| message.into_model_for(&user.id, None, None))
            .collect()
    } else {
        vec![]
    };
    let intents = revolt_database::enabled_intents(db, &user).await;
    revolt_database::hide_message_content(&mut first_messages, &user.id, false, intents);

    let people: Vec<String> = posts
        .iter()
        .filter_map(|post| match post {
            Channel::TextChannel { thread: Some(thread), .. } => Some(thread.owner.clone()),
            _ => None,
        })
        .chain(first_messages.iter().map(|message| message.author.clone()))
        .collect::<HashSet<String>>()
        .into_iter()
        .collect();
    let mut users = User::fetch_many_ids_as_mutuals(db, &user, &people).await?;
    revolt_database::hide_presence(db, &user, &mut users).await;
    let members = db.fetch_members(server, &people).await?.into_iter().map(Into::into).collect();

    Ok(Json(v0::ForumPosts {
        posts: posts.into_iter().map(Into::into).collect(),
        first_messages,
        users,
        members,
        next,
    }))
}
