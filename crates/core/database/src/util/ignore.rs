//! Ignore: a person you ignore can still write to you, and is not told,
//! but nothing of theirs reaches you as a notification: no push, no ping or
//! mention, no ringing, no friend request alert (owner, 2026-12-04, like
//! Discord's Ignore). The list lives on your own user (`User::ignored`) and
//! is never sent to anyone else.

use crate::{Database, Message, SystemMessage};

/// The most people one person can ignore
pub const MAX_IGNORED: usize = 1000;

/// `recipients` without those who ignore `author`. When the list can't be
/// read everyone stays: nobody is silenced by mistake.
pub async fn without_ignorers(db: &Database, author: &str, recipients: &[String]) -> Vec<String> {
    if recipients.is_empty() {
        return vec![];
    }
    match db.fetch_ignorers_of(author, recipients).await {
        Ok(ignorers) if !ignorers.is_empty() => recipients
            .iter()
            .filter(|id| !ignorers.contains(id))
            .cloned()
            .collect(),
        Ok(_) => recipients.to_vec(),
        Err(error) => {
            log::warn!("ignore: could not read who ignores {author}: {error:?}");
            recipients.to_vec()
        }
    }
}

/// Whose message this is for Ignore: a call started in a DM is the
/// caller's, though the system writes it
pub fn sender_of(message: &Message) -> &str {
    match &message.system {
        Some(SystemMessage::CallStarted { by, .. }) => by,
        _ => &message.author,
    }
}

/// Whether `user` ignores `other` (false when it can't be read)
pub async fn ignores(db: &Database, user: &str, other: &str) -> bool {
    db.fetch_ignorers_of(other, std::slice::from_ref(&user.to_string()))
        .await
        .is_ok_and(|ignorers| !ignorers.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::User;
    use lapin::{options::ExchangeDeclareOptions, types::FieldTable, ExchangeKind};

    #[tokio::test]
    async fn ignorers_drop_out_and_only_for_whom_they_ignore() {
        database_test!(|db| async move {
            let a = User::create(&db, "ignorer".into(), None, None).await.unwrap();
            let b = User::create(&db, "loud".into(), None, None).await.unwrap();
            let c = User::create(&db, "other".into(), None, None).await.unwrap();

            db.add_ignored_user(&a.id, &b.id).await.unwrap();
            // twice is the same as once
            db.add_ignored_user(&a.id, &b.id).await.unwrap();
            assert_eq!(db.fetch_user(&a.id).await.unwrap().ignored, Some(vec![b.id.clone()]));

            let everyone = vec![a.id.clone(), c.id.clone()];
            assert_eq!(without_ignorers(&db, &b.id, &everyone).await, vec![c.id.clone()]);
            // someone else's messages still reach the ignorer
            assert_eq!(without_ignorers(&db, &c.id, &everyone).await, everyone);
            assert!(ignores(&db, &a.id, &b.id).await);
            assert!(!ignores(&db, &b.id, &a.id).await);

            db.remove_ignored_user(&a.id, &b.id).await.unwrap();
            assert_eq!(without_ignorers(&db, &b.id, &everyone).await, everyone);
            assert!(!ignores(&db, &a.id, &b.id).await);
        });
    }
}
