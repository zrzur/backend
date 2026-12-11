use revolt_database::{RelationshipStatus, User};
use revolt_result::Result;
use rocket::serde::json::Json;

/// # Friend Requests in the Spam Folder
///
/// The ids of the people whose friend requests wait in your Spam folder
/// (`[features.dm_spam]`): their sender looked like a mass sender. They are
/// ordinary incoming requests otherwise; accepting or declining one works
/// as usual and takes it out of the folder.
#[openapi(tag = "Relationships")]
#[get("/@me/friend_requests/spam")]
pub async fn spam_friend_requests(user: User) -> Result<Json<Vec<String>>> {
    Ok(Json(
        user.relations
            .iter()
            .flatten()
            .filter(|relation| relation.spam && relation.status == RelationshipStatus::Incoming)
            .map(|relation| relation.id.clone())
            .collect(),
    ))
}
