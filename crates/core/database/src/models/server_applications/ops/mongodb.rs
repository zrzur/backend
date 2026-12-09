use bson::{to_bson, Bson, Document};
use futures::StreamExt;
use iso8601_timestamp::Timestamp;
use mongodb::options::FindOptions;
use revolt_models::v0::{
    ApplicationForm, ApplicationNote, ApplicationStatus, ApplicationVote, ServerApplication,
};
use revolt_result::Result;
use serde::de::DeserializeOwned;

use crate::{AbstractAttachments, FileUsedForType, MongoDb};

use super::{AbstractServerApplications, ApplicationQuery};

static FORMS: &str = "application_forms";
static APPLICATIONS: &str = "server_applications";

fn bson_of<T: serde::Serialize>(value: &T, collection: &'static str) -> Result<Bson> {
    to_bson(value).map_err(|_| create_database_error!("to_bson", collection))
}

impl MongoDb {
    async fn find_application_docs<T: DeserializeOwned + Send + Sync + Unpin>(
        &self,
        collection: &'static str,
        filter: Document,
        sort: Document,
        limit: Option<i64>,
    ) -> Result<Vec<T>> {
        let options = FindOptions::builder().sort(sort).limit(limit).build();
        let mut cursor = self
            .col::<T>(collection)
            .find(filter)
            .with_options(options)
            .await
            .map_err(|_| create_database_error!("find", collection))?;
        let mut found = vec![];
        while let Some(item) = cursor.next().await {
            found.push(item.map_err(|_| create_database_error!("find", collection))?);
        }
        Ok(found)
    }

    /// Remove the applications this filter finds, their files first (marked
    /// deleted, so nobody downloads them and they leave the storage)
    async fn delete_applications_where(&self, filter: Document) -> Result<()> {
        let ids: Vec<String> = self
            .col::<Document>(APPLICATIONS)
            .distinct("_id", filter.clone())
            .await
            .map_err(|_| create_database_error!("distinct", APPLICATIONS))?
            .into_iter()
            .filter_map(|id| id.as_str().map(str::to_string))
            .collect();
        self.mark_files_used_by_as_deleted(FileUsedForType::ServerApplication, &ids)
            .await?;
        self.col::<Document>(APPLICATIONS)
            .delete_many(filter)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", APPLICATIONS))
    }
}

#[async_trait]
impl AbstractServerApplications for MongoDb {
    async fn insert_application_form(&self, form: &ApplicationForm) -> Result<()> {
        self.col::<ApplicationForm>(FORMS)
            .insert_one(form)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_one", FORMS))
    }

    async fn fetch_application_form(&self, id: &str) -> Result<ApplicationForm> {
        self.col::<ApplicationForm>(FORMS)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", FORMS))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_application_forms(&self, server: &str) -> Result<Vec<ApplicationForm>> {
        self.find_application_docs(FORMS, doc! { "server": server }, doc! { "_id": 1_i32 }, None)
            .await
    }

    async fn update_application_form(&self, form: &ApplicationForm) -> Result<()> {
        let result = self
            .col::<ApplicationForm>(FORMS)
            .replace_one(doc! { "_id": &form.id }, form)
            .await
            .map_err(|_| create_database_error!("replace_one", FORMS))?;
        if result.matched_count == 0 {
            return Err(create_error!(NotFound));
        }
        Ok(())
    }

    async fn delete_application_form(&self, id: &str) -> Result<()> {
        self.delete_applications_where(doc! { "form": id }).await?;
        self.col::<Document>(FORMS)
            .delete_one(doc! { "_id": id })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_one", FORMS))
    }

    async fn delete_applications_of_server(&self, server: &str) -> Result<()> {
        self.delete_applications_where(doc! { "server": server }).await?;
        self.col::<Document>(FORMS)
            .delete_many(doc! { "server": server })
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("delete_many", FORMS))
    }

    async fn insert_application(&self, application: &ServerApplication) -> Result<()> {
        self.col::<ServerApplication>(APPLICATIONS)
            .insert_one(application)
            .await
            .map(|_| ())
            .map_err(|_| create_database_error!("insert_one", APPLICATIONS))
    }

    async fn fetch_application(&self, id: &str) -> Result<ServerApplication> {
        self.col::<ServerApplication>(APPLICATIONS)
            .find_one(doc! { "_id": id })
            .await
            .map_err(|_| create_database_error!("find_one", APPLICATIONS))?
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_applications(&self, query: &ApplicationQuery) -> Result<Vec<ServerApplication>> {
        let mut filter = doc! { "server": &query.server, "form": { "$in": &query.forms } };
        if let Some(status) = query.status {
            filter.insert("status", bson_of(&status, APPLICATIONS)?);
        }
        if let Some(after) = &query.after {
            filter.insert("_id", doc! { "$gt": after });
        }
        self.find_application_docs(
            APPLICATIONS,
            filter,
            doc! { "_id": 1_i32 },
            Some(query.limit),
        )
        .await
    }

    async fn count_applications(
        &self,
        server: &str,
        forms: &[String],
        status: ApplicationStatus,
    ) -> Result<usize> {
        self.col::<Document>(APPLICATIONS)
            .count_documents(doc! {
                "server": server,
                "form": { "$in": forms },
                "status": bson_of(&status, APPLICATIONS)?,
            })
            .await
            .map(|n| n as usize)
            .map_err(|_| create_database_error!("count_documents", APPLICATIONS))
    }

    async fn fetch_applications_of_user(
        &self,
        user: &str,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ServerApplication>> {
        let mut filter = doc! { "user": user };
        if let Some(before) = before {
            filter.insert("_id", doc! { "$lt": before });
        }
        self.find_application_docs(APPLICATIONS, filter, doc! { "_id": -1_i32 }, Some(limit))
            .await
    }

    async fn fetch_applications_of_user_for_form(
        &self,
        user: &str,
        form: &str,
    ) -> Result<Vec<ServerApplication>> {
        self.find_application_docs(
            APPLICATIONS,
            doc! { "user": user, "form": form },
            doc! { "_id": -1_i32 },
            None,
        )
        .await
    }

    async fn decide_application(
        &self,
        id: &str,
        to: ApplicationStatus,
        by: &str,
        reason: Option<&str>,
    ) -> Result<bool> {
        let mut set = doc! {
            "status": bson_of(&to, APPLICATIONS)?,
            "decided_by": by,
            "decided_at": bson_of(&Timestamp::now_utc(), APPLICATIONS)?,
        };
        if let Some(reason) = reason {
            set.insert("reason", reason);
        }
        // only a pending application is decided: two reviewers at once
        // cannot both win
        self.col::<Document>(APPLICATIONS)
            .update_one(doc! { "_id": id, "status": "Pending" }, doc! { "$set": set })
            .await
            .map(|result| result.matched_count == 1)
            .map_err(|_| create_database_error!("update_one", APPLICATIONS))
    }

    async fn vote_application(&self, id: &str, vote: &ApplicationVote) -> Result<bool> {
        // one step: the earlier vote of this reviewer is dropped and the new
        // one added together, so two votes at once can't leave two behind
        let user = vote.user.as_str();
        let vote = bson_of(vote, APPLICATIONS)?;
        self.col::<Document>(APPLICATIONS)
            .update_one(
                doc! { "_id": id, "status": "Pending" },
                vec![doc! {
                    "$set": {
                        "votes": {
                            "$concatArrays": [
                                {
                                    "$filter": {
                                        "input": { "$ifNull": ["$votes", []] },
                                        "cond": { "$ne": ["$$this.user", { "$literal": user }] }
                                    }
                                },
                                { "$literal": [vote] }
                            ]
                        }
                    }
                }],
            )
            .await
            .map(|result| result.matched_count == 1)
            .map_err(|_| create_database_error!("update_one", APPLICATIONS))
    }

    async fn add_application_note(&self, id: &str, note: &ApplicationNote, max: usize) -> Result<bool> {
        if max == 0 {
            return Ok(false);
        }
        // the limit is part of the filter: notes added at once can't pass it
        let mut filter = doc! { "_id": id };
        filter.insert(format!("notes.{}", max - 1), doc! { "$exists": false });
        self.col::<Document>(APPLICATIONS)
            .update_one(
                filter,
                doc! { "$push": { "notes": bson_of(note, APPLICATIONS)? } },
            )
            .await
            .map(|result| result.matched_count == 1)
            .map_err(|_| create_database_error!("update_one", APPLICATIONS))
    }
}
