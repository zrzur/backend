use revolt_database::{util::permissions::DatabasePermissionQuery, Database, User};
use revolt_models::v0::{CommandApplication, ServerCommands};
use revolt_permissions::calculate_server_permissions;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};

use crate::routes::channels::room_apps::entry_commands;

use super::command_permissions::{rules_channel, ServerCommandRules};

/// # Fetch Server Commands
///
/// Commands a member can pick from in this server: those of every bot
/// installed here, global or limited to this server. Commands that need
/// server permissions the member lacks, or that the server's command
/// permission rules keep from them, are left out. With `channel`, the
/// channel rules count too (a thread or forum post uses its channel's); the
/// channel is checked again when a command is used. With `room_apps=true` the
/// commands that open a bot's activity (type `EntryPoint`) are in it too: the
/// app opens the start card itself, no interaction is made for them.
#[openapi(tag = "Application Commands")]
#[get("/<server_id>/commands?<channel>&<room_apps>")]
pub async fn fetch_server_commands(
    db: &State<Database>,
    user: User,
    server_id: &str,
    channel: Option<&str>,
    room_apps: Option<bool>,
) -> Result<Json<ServerCommands>> {
    let server = db.fetch_server(server_id).await?;
    let member = db
        .fetch_member(server_id, &user.id)
        .await
        .map_err(|_| create_error!(NotFound))?;

    // Applications with commands, limited to the ones installed in this server
    let candidates = db.fetch_command_application_ids(server_id).await?;
    let mut installed: Vec<String> = db
        .fetch_members(server_id, &candidates)
        .await?
        .into_iter()
        .map(|member| member.id.user)
        .collect();

    let mut query = DatabasePermissionQuery::new(db, &user)
        .server(&server)
        .member(&member);
    let permissions = calculate_server_permissions(&mut query).await;

    // a thread follows its channel; a channel of another server counts as none
    let channel = match channel {
        Some(id) => match db.fetch_channel(id).await {
            Ok(channel) if channel.server() == Some(server_id) => {
                Some(rules_channel(&channel).to_string())
            }
            _ => return Err(create_error!(UnknownChannel)),
        },
        None => None,
    };
    let entries = match room_apps {
        Some(true) => entry_commands(db, &user, &server).await?,
        _ => vec![],
    };
    for entry in &entries {
        if !installed.contains(&entry.application_id) {
            installed.push(entry.application_id.clone());
        }
    }
    let rules = ServerCommandRules::load_for_apps(db, server_id, &installed).await?;
    let commands = db
        .fetch_server_application_commands(server_id, &installed)
        .await?
        .into_iter()
        .chain(entries)
        .filter(|command| {
            rules
                .access(
                    command,
                    &server,
                    &user.id,
                    &member.roles,
                    channel.as_deref(),
                    permissions,
                )
                .allowed()
        })
        .collect();

    let applications = db
        .fetch_users(&installed)
        .await?
        .into_iter()
        .filter(|user| user.bot.is_some())
        .map(|user| CommandApplication {
            id: user.id,
            username: user.username,
            display_name: user.display_name,
            avatar: user.avatar.map(Into::into),
        })
        .collect();

    Ok(Json(ServerCommands {
        applications,
        commands,
    }))
}
