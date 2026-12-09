use std::collections::HashMap;

use futures::future::join_all;
use revolt_database::{
    util::{permissions::DatabasePermissionQuery, reference::Reference},
    Database, Member, User,
};
use revolt_models::v0;
use revolt_permissions::PermissionQuery;
use revolt_result::{create_error, Result};
use rocket::{serde::json::Json, State};
use serde::{Deserialize, Serialize};

/// Longest search text, in characters
const MAX_QUERY: usize = 32;
/// Members read per page
const PAGE: i64 = 1000;
/// Members searched at most, on a very large server
const MAX_SCANNED: usize = 100_000;

/// # Query Parameters
#[derive(Deserialize, JsonSchema, FromForm)]
pub struct OptionsQueryMembers {
    /// String to search for
    query: String,

    /// Discourage use of this API
    experimental_api: bool,
}

/// # Query members by name
#[derive(Serialize, JsonSchema)]
pub struct MemberQueryResponse {
    /// List of members
    members: Vec<v0::Member>,
    /// List of users
    users: Vec<v0::User>,
}

/// # Query members by name
///
/// Query members by a given name, this API is not stable and will be removed in the future.
#[openapi(tag = "Server Members")]
#[get("/<target>/members_experimental_query?<options..>")]
pub async fn member_experimental_query(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
    options: OptionsQueryMembers,
) -> Result<Json<MemberQueryResponse>> {
    if !options.experimental_api {
        return Err(create_error!(InternalError));
    }

    let server = target.as_server(db).await?;
    let mut query = DatabasePermissionQuery::new(db, &user).server(&server);
    if !query.are_we_a_member().await {
        return Err(create_error!(NotFound));
    }

    // searching the member list needs the same intent as reading it
    if revolt_database::enabled_intents(db, &user).await & v0::GatewayIntents::SERVER_MEMBERS == 0 {
        return Err(create_error!(MissingIntent {
            intent: "SERVER_MEMBERS".to_string()
        }));
    }

    // a name is 1 to 32 characters; anything else matches nobody useful
    let wanted = options.query.trim();
    if wanted.is_empty() || wanted.chars().count() > MAX_QUERY {
        return Err(create_error!(FailedValidation {
            error: format!("query: between 1 and {MAX_QUERY} characters")
        }));
    }

    // Page through the members (never the whole list in memory at once) and
    // keep only the best ten so far; a very large server is searched up to
    // MAX_SCANNED members (review 2026-12-06, lower 5)
    let shown = |member: &Member, user: &User| -> usize {
        member.nickname.as_ref().unwrap_or(&user.username).len()
    };
    let mut zipped_vec: Vec<(Member, User)> = Vec::new();
    let mut after: Option<String> = None;
    let mut scanned = 0;
    while scanned < MAX_SCANNED {
        let members = db
            .fetch_members_page(&server.id, after.as_deref(), PAGE)
            .await?;
        let Some(last) = members.last() else {
            break;
        };
        after = Some(last.id.user.clone());
        scanned += members.len();
        let full_page = members.len() as i64 == PAGE;

        let user_ids: Vec<String> = members.iter().map(|member| member.id.user.clone()).collect();
        // paired by id: a member whose account is gone (or a list that comes
        // back shorter) must not shift every pair after it onto someone else
        let mut users: HashMap<String, User> = db
            .fetch_users(&user_ids)
            .await?
            .into_iter()
            .map(|user| (user.id.clone(), user))
            .collect();

        zipped_vec.extend(
            members
                .into_iter()
                .filter_map(|member| {
                    let user = users.remove(&member.id.user)?;
                    Some((member, user))
                })
                .filter(|(member, user)| {
                    // the name shown in the server, the display name or the username, in
                    // any spelling (case, alef forms, ta marbuta, vowel marks, digits)
                    [
                        member.nickname.as_deref(),
                        user.display_name.as_deref(),
                        Some(user.username.as_str()),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|name| revolt_database::util::arabic_fold::text_matches(name, wanted))
                }),
        );
        // Sort remaining matches by length
        zipped_vec.sort_by_key(|(member, user)| shown(member, user));
        zipped_vec.truncate(10);

        if !full_page {
            break;
        }
    }

    // Take the first ten and return them
    let (members, users): (Vec<Member>, Vec<User>) = zipped_vec.into_iter().take(10).unzip();
    let mut users = join_all(
        users
            .into_iter()
            .map(|other_user| other_user.into(db, &user)),
    )
    .await;
    revolt_database::hide_presence(db, &user, &mut users).await;
    Ok(Json(MemberQueryResponse {
        members: members.into_iter().map(Into::into).collect(),
        users,
    }))
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_database::{Member, PartialUser};
    use rocket::http::{Header, Status};

    #[rocket::async_test]
    async fn a_member_is_found_however_the_name_is_typed() {
        let harness = TestHarness::new().await;
        let (_, session, owner) = harness.new_user().await;
        let (server, _) = harness.new_server(&owner).await;
        Member::create(&harness.db, &server, &owner, None).await.unwrap();

        let (_, _, mut ahmad) = harness.new_user().await;
        ahmad
            .update(
                &harness.db,
                PartialUser {
                    display_name: Some("أحمد الخطيب".to_string()),
                    ..Default::default()
                },
                vec![],
            )
            .await
            .unwrap();
        Member::create(&harness.db, &server, &ahmad, None).await.unwrap();

        // (typed, found): the display name counts, in any spelling
        for (typed, found) in [
            ("أحمد", true),
            ("احمد", true),
            ("أَحمد", true),
            ("خطيب", true),
            ("الخطيب", true),
            ("سلمى", false),
        ] {
            let response = harness
                .client
                .get(format!(
                    "/servers/{}/members_experimental_query?query={}&experimental_api=true",
                    server.id,
                    rocket::http::RawStr::new(typed).percent_encode()
                ))
                .header(Header::new("x-session-token", session.token.clone()))
                .dispatch()
                .await;
            assert_eq!(response.status(), Status::Ok);
            let body = response.into_string().await.unwrap();
            assert_eq!(body.contains(&ahmad.id), found, "{typed}");
        }
    }
}
