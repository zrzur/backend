use super::scripts::LATEST_REVISION;

use crate::mongodb::bson::doc;
use crate::mongodb::options::CreateCollectionOptions;
use crate::MongoDb;

/// A collection another service already made (it wrote to the new database
/// before this setup ran) is fine; any other error stops the setup.
fn created(result: crate::mongodb::error::Result<()>, name: &str) {
    match result {
        Ok(()) => {}
        Err(error)
            if matches!(
                *error.kind,
                crate::mongodb::error::ErrorKind::Command(ref command) if command.code == 48
            ) =>
        {
            info!("Collection {name} already exists.");
        }
        Err(error) => panic!("Failed to create {name} collection: {error}"),
    }
}

pub async fn create_database(db: &MongoDb) {
    info!("Creating database.");
    let db = db.db();

    created(db.create_collection("accounts").await, "accounts");

    created(db.create_collection("users").await, "users");

    created(db.create_collection("channels").await, "channels");

    created(db.create_collection("messages").await, "messages");

    created(db.create_collection("servers").await, "servers");

    created(db.create_collection("server_members").await, "server_members");

    created(db.create_collection("server_bans").await, "server_bans");

    created(db.create_collection("channel_invites").await, "channel_invites");

    created(db.create_collection("channel_unreads").await, "channel_unreads");

    created(db.create_collection("channel_webhooks").await, "channel_webhooks");

    created(db.create_collection("migrations").await, "migrations");

    created(db.create_collection("attachments").await, "attachments");

    created(db.create_collection("attachment_hashes").await, "attachment_hashes");

    created(db.create_collection("user_settings").await, "user_settings");

    created(db.create_collection("policy_changes").await, "policy_changes");

    created(db.create_collection("safety_reports").await, "safety_reports");

    created(db.create_collection("safety_snapshots").await, "safety_snapshots");

    created(db.create_collection("safety_strikes").await, "safety_strikes");

    created(db.create_collection("bots").await, "bots");

    created(db.create_collection("ratelimit_events").await, "ratelimit_events");

    created(db.create_collection("pubsub")
        .with_options(
            CreateCollectionOptions::builder()
                .capped(true)
                .size(1_000_000)
                .build(),
        ).await, "pubsub");

    created(db.create_collection("audit_logs").await, "audit_logs");
    created(db.create_collection("sessions").await, "sessions");

    created(db.create_collection("account_invites").await, "account_invites");

    created(db.create_collection("mfa_tickets").await, "mfa_tickets");

    created(db.create_collection("discover_requests").await, "discover_requests");

    db.run_command(doc! {
        "createIndexes": "users",
        "indexes": [
            {
                "key": {
                    "username": 1_i32
                },
                "name": "username",
                "unique": false,
                "collation": {
                    "locale": "en",
                    "strength": 2_i32
                }
            },
            {
                "key": {
                    "username": 1_i32,
                    "discriminator": 1_i32
                },
                "name": "username_discriminator",
                "unique": true,
                "collation": {
                    "locale": "en",
                    "strength": 2_i32
                }
            }
        ]
    })
    .await
    .expect("Failed to create username index.");

    db.run_command(doc! {
        "createIndexes": "messages",
        "indexes": [
            {
                "key": {
                    "content": "text"
                },
                "name": "content"
            },
            {
                "key": {
                    "channel": 1_i32,
                    "_id": 1_i32
                },
                "name": "channel_id_compound"
            },
            {
                "key": {
                    "author": 1_i32
                },
                "name": "author"
            },
            {
                "key": {
                    "channel": 1_i32,
                    "pinned": 1_i32
                },
                "name": "channel_pinned_compound"
            },
        ]
    })
    .await
    .expect("Failed to create message index.");

    db.run_command(doc! {
        "createIndexes": "channel_unreads",
        "indexes": [
            {
                "key": {
                    "_id.channel": 1_i32,
                    "_id.user": 1_i32,
                },
                "name": "compound_id"
            },
            {
                "key": {
                    "_id.user": 1_i32,
                },
                "name": "user_id"
            }
        ]
    })
    .await
    .expect("Failed to create channel_unreads index.");

    db.run_command(doc! {
        "createIndexes": "server_members",
        "indexes": [
            {
                "key": {
                    "_id.server": 1_i32,
                    "_id.user": 1_i32,
                },
                "name": "compound_id"
            },
            {
                "key": {
                    "_id.user": 1_i32,
                },
                "name": "user_id"
            }
        ]
    })
    .await
    .expect("Failed to create server_members index.");

    db.run_command(doc! {
        "createIndexes": "attachments",
        "indexes": [
            {
                "key": {
                    "hash": 1_i32
                },
                "name": "hash"
            },
            {
                "key": {
                    "used_for.id": 1_i32
                },
                "name": "used_for_id"
            }
        ]
    })
    .await
    .expect("Failed to create attachments index.");

    db.run_command(doc! {
        "createIndexes": "attachment_hashes",
        "indexes": [
            {
                "key": {
                    "processed_hash": 1_i32
                },
                "name": "processed_hash"
            }
        ]
    })
    .await
    .expect("Failed to create attachment_hashes index.");

    db.collection("migrations")
        .insert_one(doc! {
            "_id": 0_i32,
            "revision": LATEST_REVISION
        })
        .await
        .expect("Failed to save migration info.");

    db.run_command(doc! {
        "createIndexes": "ratelimit_events",
        "indexes": [
            {
                "key": {
                    "_id": 1_i32,
                    "target_id": 1_i32,
                    "event_type": 1_i32,
                },
                "name": "compound_key"
            }
        ]
    })
    .await
    .expect("Failed to create ratelimit_events index.");

    db.run_command(doc! {
        "createIndexes": "audit_logs",
        "indexes": [
            {
                "key": {
                    "expires_at": 1_i32,
                },
                "name": "expires_at_ttl",
                // We set the expire after to 0 because we store when it expires instead of when the document was inserted,
                // this is because mongo cant read the timestamp from the ulid so we need to do this workaround.
                // relevant docs: https://www.mongodb.com/docs/manual/tutorial/expire-data/#expire-documents-at-a-specific-clock-time
                "expireAfterSeconds": 0
            },
            {
                "key": {
                    "server": 1_i32,
                    "user": 1_i32,
                    "action.type": 1_i32,
                },
                "name": "audit_log_filters",
            },
        ]
    })
    .await
    .expect("Failed to create audit_logs index");

    db.run_command(doc! {
        "createIndexes": "audit_logs",
        "indexes": [
            {
                "key": {
                    "expires_at": 1_i32,
                },
                "name": "expires_at_ttl",
                // We set the expire after to 0 because we store when it expires instead of when the document was inserted,
                // this is because mongo cant read the timestamp from the ulid so we need to do this workaround.
                // relevant docs: https://www.mongodb.com/docs/manual/tutorial/expire-data/#expire-documents-at-a-specific-clock-time
                "expireAfterSeconds": 0
            },
            {
                "key": {
                    "server": 1_i32,
                    "user": 1_i32,
                    "action.type": 1_i32,
                },
                "name": "audit_log_filters",
            },
        ]
    })
    .await
    .expect("Failed to create audit_logs index");

    db.run_command(doc! {
        "createIndexes": "accounts",
        "indexes": [
            {
                "key": {
                    "email": 1
                },
                "name": "email",
                "unique": true,
                "collation": {
                    "locale": "en",
                    "strength": 2
                }
            },
            {
                "key": {
                    "email_index": 1
                },
                "name": "email_index",
                "unique": true,
                "sparse": true
            },
            {
                "key": {
                    "email_normalised": 1
                },
                "name": "email_normalised",
                "unique": true,
                "collation": {
                    "locale": "en",
                    "strength": 2
                }
            },
            {
                "key": {
                    "verification.token": 1
                },
                "name": "email_verification"
            },
            {
                "key": {
                    "password_reset.token": 1
                },
                "name": "password_reset"
            },
            {
                "key": {
                    "deletion.token": 1
                },
                "name": "account_deletion"
            }
        ]
    })
    .await
    .unwrap();

    db.run_command(doc! {
        "createIndexes": "sessions",
        "indexes": [
            {
                // sessions keep only a hash of their token (see scripts.rs, index_sessions_by_token_hash)
                "key": {
                    "token_hash": 1
                },
                "name": "token_hash",
                "unique": true
            },
            {
                "key": {
                    "user_id": 1
                },
                "name": "user_id"
            },
            {
                "key": {
                    "last_seen": 1
                },
                "name": "last_seen"
            }
        ]
    })
    .await
    .unwrap();

    db.run_command(doc! {
        "createIndexes": "mfa_tickets",
        "indexes": [
            {
                // tickets keep only a hash of their token (see scripts.rs, index_mfa_tickets_by_token_hash)
                "key": {
                    "token_hash": 1
                },
                "name": "token_hash",
                "unique": true
            }
        ]
    })
    .await
    .unwrap();

    db.run_command(doc! {
        "createIndexes": "discover_requests",
        "indexes": [
            {
                "key": {
                    "request_type": 1,
                    "request_id": 1
                },
                "name": "request_type_id"
            }
        ]
    })
    .await
    .expect("Failed to create discover_requests index");

    // a fresh database starts at LATEST_REVISION, so it never runs the
    // migration that adds these
    super::scripts::create_lookup_indexes(&db).await;
    super::scripts::create_developer_platform_indexes(&db).await;
    super::scripts::create_oauth_indexes(&db).await;
    super::scripts::create_bot_token_index(&db).await;
    super::scripts::create_trust_safety_indexes(&db).await;
    super::scripts::create_payment_indexes(&db).await;
    super::scripts::create_platform_staff_indexes(&db).await;
    super::scripts::create_staff_feature_indexes(&db).await;
    super::scripts::create_thread_indexes(&db).await;
    super::scripts::create_thread_state_indexes(&db).await;
    super::scripts::create_channel_follow_indexes(&db).await;
    super::scripts::create_official_indexes(&db).await;
    super::scripts::create_list_indexes(&db).await;
    super::scripts::create_command_permission_indexes(&db).await;
    super::scripts::create_poll_index(&db).await;
    super::scripts::create_server_event_indexes(&db).await;
    super::scripts::create_server_event_answer_indexes(&db).await;
    super::scripts::create_status_mutual_indexes(&db).await;
    super::scripts::create_server_insight_indexes(&db).await;
    super::scripts::create_soundboard(&db).await;
    super::scripts::create_sticker_index(&db).await;
    super::scripts::create_user_sticker_index(&db).await;
    super::scripts::create_discord_move_indexes(&db).await;
    super::scripts::create_game_invite_indexes(&db).await;
    super::scripts::create_data_export_indexes(&db).await;
    super::scripts::create_webhook_indexes(&db).await;
    super::scripts::create_linked_account_indexes(&db).await;
    super::scripts::create_saved_reminder_indexes(&db).await;
    super::scripts::create_scheduled_message_indexes(&db).await;
    super::scripts::create_user_note_indexes(&db).await;
    super::scripts::create_gift_code_indexes(&db).await;
    super::scripts::create_linked_role_indexes(&db).await;
    super::scripts::create_room_app_indexes(&db).await;
    super::scripts::create_e2ee_indexes(&db).await;
    super::scripts::create_team_volunteer_indexes(&db).await;
    super::scripts::create_activity_block_indexes(&db).await;
    super::scripts::create_badge_gate_indexes(&db).await;
    super::scripts::create_community_badge_indexes(&db).await;
    super::scripts::create_badge_program_indexes(&db).await;
    super::scripts::create_desk_pending_indexes(&db).await;
    super::scripts::create_purge_at_indexes(&db).await;
    super::scripts::create_safety_account_link_indexes(&db).await;
    super::scripts::create_bot_official_server_indexes(&db).await;
    super::scripts::create_email_log_indexes(&db).await;
    super::scripts::create_data_browser_indexes(&db).await;
    super::scripts::create_team_indexes(&db).await;
    super::scripts::create_application_indexes(&db).await;
    super::scripts::create_tournament_indexes(&db).await;
    super::scripts::create_tournament_crond_indexes(&db).await;
    super::scripts::create_league_indexes(&db).await;
    super::scripts::create_admin_scale_indexes(&db).await;
    super::scripts::create_server_tag_indexes(&db).await;
    super::scripts::seed_platform_words(&db).await;

    info!("Created database.");
}
