use revolt_models::v0::{
    ApplicationForm, ApplicationNote, ApplicationStatus, ApplicationVote, ServerApplication,
};
use revolt_result::Result;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

/// A page of a server's applications for its reviewers: oldest first, the
/// order they are reviewed in
#[derive(Debug, Clone)]
pub struct ApplicationQuery {
    pub server: String,
    /// Only these forms (the ones the reader reviews); empty finds nothing
    pub forms: Vec<String>,
    pub status: Option<ApplicationStatus>,
    /// Continue after this application id
    pub after: Option<String>,
    pub limit: i64,
}

#[async_trait]
pub trait AbstractServerApplications: Sync + Send {
    async fn insert_application_form(&self, form: &ApplicationForm) -> Result<()>;

    async fn fetch_application_form(&self, id: &str) -> Result<ApplicationForm>;

    /// A server's forms, oldest first
    async fn fetch_application_forms(&self, server: &str) -> Result<Vec<ApplicationForm>>;

    /// Write the whole form
    async fn update_application_form(&self, form: &ApplicationForm) -> Result<()>;

    /// Remove a form with every application sent with it; the files sent
    /// with them are marked deleted
    async fn delete_application_form(&self, id: &str) -> Result<()>;

    /// Remove every form and application of a server (the server is gone);
    /// the files sent with them are marked deleted
    async fn delete_applications_of_server(&self, server: &str) -> Result<()>;

    async fn insert_application(&self, application: &ServerApplication) -> Result<()>;

    async fn fetch_application(&self, id: &str) -> Result<ServerApplication>;

    /// A page of a server's applications (see [`ApplicationQuery`])
    async fn fetch_applications(&self, query: &ApplicationQuery) -> Result<Vec<ServerApplication>>;

    /// How many applications of these forms are in this status
    async fn count_applications(
        &self,
        server: &str,
        forms: &[String],
        status: ApplicationStatus,
    ) -> Result<usize>;

    /// A person's applications in every server, newest first; with
    /// `before`, only those sent before that application
    async fn fetch_applications_of_user(
        &self,
        user: &str,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ServerApplication>>;

    /// A person's applications with one form, newest first
    async fn fetch_applications_of_user_for_form(
        &self,
        user: &str,
        form: &str,
    ) -> Result<Vec<ServerApplication>>;

    /// Move a pending application to `to` in one step, with who decided
    /// and why. False when it was no longer pending (decided at the same
    /// time by someone else, or withdrawn).
    async fn decide_application(
        &self,
        id: &str,
        to: ApplicationStatus,
        by: &str,
        reason: Option<&str>,
    ) -> Result<bool>;

    /// A reviewer's vote on a pending application, replacing their earlier
    /// one. False when it is no longer pending.
    async fn vote_application(&self, id: &str, vote: &ApplicationVote) -> Result<bool>;

    /// Add a reviewer's note while the application holds fewer than `max`,
    /// checked in the same step as the write. False when it is full (or gone).
    async fn add_application_note(&self, id: &str, note: &ApplicationNote, max: usize) -> Result<bool>;
}
