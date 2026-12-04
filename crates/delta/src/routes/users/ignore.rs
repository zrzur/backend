//! Ignore someone: unlike a block they can still write to you and are not
//! told, but nothing of theirs notifies you any more (no push, ping,
//! mention, ringing or friend request alert). See `util/ignore.rs`.

use revolt_database::events::client::EventV1;
use revolt_database::util::ignore::MAX_IGNORED;
use revolt_database::util::reference::Reference;
use revolt_database::{Database, User};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::serde::json::Json;
use rocket::State;

/// The list as stored, and every session of the person learns it
async fn answer(db: &Database, user_id: &str) -> Result<Json<v0::IgnoredUsers>> {
    let users = db.fetch_user(user_id).await?.ignored.unwrap_or_default();
    EventV1::IgnoredUpdate {
        users: users.clone(),
    }
    .private(user_id.to_string())
    .await;
    Ok(Json(v0::IgnoredUsers { users }))
}

/// # Fetch Ignored Users
///
/// The people you ignore, oldest first. Only you ever see this list.
#[openapi(tag = "Relationships")]
#[get("/@me/ignored")]
pub async fn list(user: User) -> Result<Json<v0::IgnoredUsers>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    Ok(Json(v0::IgnoredUsers {
        users: user.ignored.unwrap_or_default(),
    }))
}

/// # Ignore User
///
/// Stop all notifications from someone: no push, ping, mention, ringing or
/// friend request alert. They are not told and can still message you.
#[openapi(tag = "Relationships")]
#[put("/<target>/ignore")]
pub async fn ignore(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::IgnoredUsers>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    let target = target.as_user(db).await?;
    if target.id == user.id {
        return Err(create_error!(InvalidOperation));
    }

    let ignored = user.ignored.as_deref().unwrap_or_default();
    if !ignored.contains(&target.id) {
        if ignored.len() >= MAX_IGNORED {
            return Err(create_error!(FailedValidation {
                error: format!("You can ignore at most {MAX_IGNORED} people")
            }));
        }
        db.add_ignored_user(&user.id, &target.id).await?;
    }
    answer(db, &user.id).await
}

/// # Stop Ignoring User
///
/// Their notifications reach you again from now on.
#[openapi(tag = "Relationships")]
#[delete("/<target>/ignore")]
pub async fn unignore(
    db: &State<Database>,
    user: User,
    target: Reference<'_>,
) -> Result<Json<v0::IgnoredUsers>> {
    if user.bot.is_some() {
        return Err(create_error!(IsBot));
    }
    // by id: someone deleted since can still come off the list
    let target_id = target.id.to_string();
    db.remove_ignored_user(&user.id, &target_id).await?;
    answer(db, &user.id).await
}

#[cfg(test)]
mod test {
    use crate::{rocket, util::test::TestHarness};
    use revolt_models::v0;
    use rocket::http::{Header, Status};

    async fn call(
        harness: &TestHarness,
        method: &str,
        token: &str,
        path: &str,
    ) -> (Status, Option<v0::IgnoredUsers>) {
        let request = match method {
            "PUT" => harness.client.put(path.to_string()),
            "DELETE" => harness.client.delete(path.to_string()),
            _ => harness.client.get(path.to_string()),
        };
        let response = request
            .header(Header::new("x-session-token", token.to_string()))
            .dispatch()
            .await;
        let status = response.status();
        let body = if status == Status::Ok {
            response.into_json::<v0::IgnoredUsers>().await
        } else {
            None
        };
        (status, body)
    }

    #[rocket::async_test]
    async fn ignore_list_and_undo() {
        let harness = TestHarness::new().await;
        let (_, session, me) = harness.new_user().await;
        let (_, other_session, other) = harness.new_user().await;

        let (status, body) = call(&harness, "GET", &session.token, "/users/@me/ignored").await;
        assert_eq!(status, Status::Ok);
        assert!(body.unwrap().users.is_empty());

        let path = format!("/users/{}/ignore", other.id);
        let (status, body) = call(&harness, "PUT", &session.token, &path).await;
        assert_eq!(status, Status::Ok);
        assert_eq!(body.unwrap().users, vec![other.id.clone()]);
        // twice is the same as once
        let (_, body) = call(&harness, "PUT", &session.token, &path).await;
        assert_eq!(body.unwrap().users, vec![other.id.clone()]);

        let (_, body) = call(&harness, "GET", &session.token, "/users/@me/ignored").await;
        assert_eq!(body.unwrap().users, vec![other.id.clone()]);

        // the ignored person is not told: nothing of it is on their side
        let (_, body) = call(&harness, "GET", &other_session.token, "/users/@me/ignored").await;
        assert!(body.unwrap().users.is_empty());
        let them = harness.db.fetch_user(&other.id).await.unwrap();
        assert!(them.ignored.is_none());
        let mine = harness.db.fetch_user(&me.id).await.unwrap();
        // no relationship either side: unlike a block, nothing to see
        for (user, other_id) in [(&them, &me.id), (&mine, &other.id)] {
            assert!(user
                .relations
                .iter()
                .flatten()
                .all(|relation| &relation.id != other_id));
        }

        let (status, body) = call(&harness, "DELETE", &session.token, &path).await;
        assert_eq!(status, Status::Ok);
        assert!(body.unwrap().users.is_empty());
    }

    #[rocket::async_test]
    async fn yourself_cannot_be_ignored() {
        let harness = TestHarness::new().await;
        let (_, session, me) = harness.new_user().await;
        let (status, _) = call(
            &harness,
            "PUT",
            &session.token,
            &format!("/users/{}/ignore", me.id),
        )
        .await;
        assert_eq!(status, Status::BadRequest);
    }
}
