use revolt_database::util::reference::Reference;
use revolt_database::{Database, User, AMQP};
use revolt_models::v0;
use revolt_result::{create_error, Result};
use rocket::serde::json::Json;
use rocket::State;

/// # Accept Friend Request
///
/// Accept another user's friend request (or send one). `captcha` is the
/// captcha token when the last answer was
/// `VerificationRequired { requirement: "captcha" }`.
#[openapi(tag = "Relationships")]
#[put("/<target>/friend?<captcha>")]
pub async fn add(
    db: &State<Database>,
    amqp: &State<AMQP>,
    mut user: User,
    target: Reference<'_>,
    captcha: Option<String>,
) -> Result<Json<v0::User>> {
    let mut target = target.as_user(db).await?;

    if user.bot.is_some() || target.bot.is_some() {
        return Err(create_error!(IsBot));
    }

    // a new request is counted and may go to the Spam folder; accepting
    // one never counts
    let spam = if user.relationship_with(&target.id) == revolt_database::RelationshipStatus::None {
        crate::util::dm_spam::new_request(
            db,
            &user,
            crate::util::dm_spam::RequestKind::Friend,
            captcha.as_deref(),
        )
        .await?
    } else {
        false
    };
    user.add_friend_marked(db, amqp, &mut target, spam).await?;
    Ok(Json(target.into(db, &user).await))
}
