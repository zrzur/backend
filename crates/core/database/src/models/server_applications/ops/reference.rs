use iso8601_timestamp::Timestamp;
use revolt_models::v0::{
    ApplicationForm, ApplicationNote, ApplicationStatus, ApplicationVote, ServerApplication,
};
use revolt_result::Result;

use crate::{AbstractAttachments, FileUsedForType, ReferenceDb};

use super::{AbstractServerApplications, ApplicationQuery};

#[async_trait]
impl AbstractServerApplications for ReferenceDb {
    async fn insert_application_form(&self, form: &ApplicationForm) -> Result<()> {
        let mut forms = self.application_forms.lock().await;
        if forms.contains_key(&form.id) {
            return Err(create_database_error!("insert", "application_forms"));
        }
        forms.insert(form.id.clone(), form.clone());
        Ok(())
    }

    async fn fetch_application_form(&self, id: &str) -> Result<ApplicationForm> {
        self.application_forms
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_application_forms(&self, server: &str) -> Result<Vec<ApplicationForm>> {
        let mut forms: Vec<ApplicationForm> = self
            .application_forms
            .lock()
            .await
            .values()
            .filter(|form| form.server == server)
            .cloned()
            .collect();
        forms.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(forms)
    }

    async fn update_application_form(&self, form: &ApplicationForm) -> Result<()> {
        let mut forms = self.application_forms.lock().await;
        match forms.get_mut(&form.id) {
            Some(stored) => {
                *stored = form.clone();
                Ok(())
            }
            None => Err(create_error!(NotFound)),
        }
    }

    async fn delete_application_form(&self, id: &str) -> Result<()> {
        self.delete_applications_where(|application| application.form == id)
            .await?;
        self.application_forms.lock().await.remove(id);
        Ok(())
    }

    async fn delete_applications_of_server(&self, server: &str) -> Result<()> {
        self.delete_applications_where(|application| application.server == server)
            .await?;
        self.application_forms
            .lock()
            .await
            .retain(|_, form| form.server != server);
        Ok(())
    }

    async fn insert_application(&self, application: &ServerApplication) -> Result<()> {
        let mut all = self.server_applications.lock().await;
        if all.contains_key(&application.id) {
            return Err(create_database_error!("insert", "server_applications"));
        }
        all.insert(application.id.clone(), application.clone());
        Ok(())
    }

    async fn fetch_application(&self, id: &str) -> Result<ServerApplication> {
        self.server_applications
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| create_error!(NotFound))
    }

    async fn fetch_applications(&self, query: &ApplicationQuery) -> Result<Vec<ServerApplication>> {
        let mut list: Vec<ServerApplication> = self
            .server_applications
            .lock()
            .await
            .values()
            .filter(|a| a.server == query.server && query.forms.contains(&a.form))
            .filter(|a| query.status.is_none_or(|status| a.status == status))
            .filter(|a| query.after.as_ref().is_none_or(|after| &a.id > after))
            .cloned()
            .collect();
        list.sort_by(|a, b| a.id.cmp(&b.id));
        list.truncate(query.limit.max(0) as usize);
        Ok(list)
    }

    async fn count_applications(
        &self,
        server: &str,
        forms: &[String],
        status: ApplicationStatus,
    ) -> Result<usize> {
        Ok(self
            .server_applications
            .lock()
            .await
            .values()
            .filter(|a| a.server == server && forms.contains(&a.form) && a.status == status)
            .count())
    }

    async fn fetch_applications_of_user(
        &self,
        user: &str,
        before: Option<&str>,
        limit: i64,
    ) -> Result<Vec<ServerApplication>> {
        let mut list: Vec<ServerApplication> = self
            .server_applications
            .lock()
            .await
            .values()
            .filter(|a| a.user == user)
            .filter(|a| before.is_none_or(|before| a.id.as_str() < before))
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.truncate(limit.max(0) as usize);
        Ok(list)
    }

    async fn fetch_applications_of_user_for_form(
        &self,
        user: &str,
        form: &str,
    ) -> Result<Vec<ServerApplication>> {
        let mut list: Vec<ServerApplication> = self
            .server_applications
            .lock()
            .await
            .values()
            .filter(|a| a.user == user && a.form == form)
            .cloned()
            .collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        Ok(list)
    }

    async fn decide_application(
        &self,
        id: &str,
        to: ApplicationStatus,
        by: &str,
        reason: Option<&str>,
    ) -> Result<bool> {
        let mut all = self.server_applications.lock().await;
        match all.get_mut(id) {
            Some(application) if application.status == ApplicationStatus::Pending => {
                application.status = to;
                application.decided_by = Some(by.to_string());
                application.reason = reason.map(str::to_string);
                application.decided_at = Some(Timestamp::now_utc());
                Ok(true)
            }
            Some(_) => Ok(false),
            None => Err(create_error!(NotFound)),
        }
    }

    async fn vote_application(&self, id: &str, vote: &ApplicationVote) -> Result<bool> {
        let mut all = self.server_applications.lock().await;
        match all.get_mut(id) {
            Some(application) if application.status == ApplicationStatus::Pending => {
                application.votes.retain(|v| v.user != vote.user);
                application.votes.push(vote.clone());
                Ok(true)
            }
            Some(_) => Ok(false),
            None => Err(create_error!(NotFound)),
        }
    }

    async fn add_application_note(&self, id: &str, note: &ApplicationNote, max: usize) -> Result<bool> {
        let mut all = self.server_applications.lock().await;
        match all.get_mut(id) {
            Some(application) if application.notes.len() < max => {
                application.notes.push(note.clone());
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

impl ReferenceDb {
    /// Remove the applications `which` picks, their files first (marked
    /// deleted, as MongoDB does)
    async fn delete_applications_where(
        &self,
        which: impl Fn(&ServerApplication) -> bool + Send,
    ) -> Result<()> {
        let ids: Vec<String> = self
            .server_applications
            .lock()
            .await
            .values()
            .filter(|application| which(application))
            .map(|application| application.id.clone())
            .collect();
        self.mark_files_used_by_as_deleted(FileUsedForType::ServerApplication, &ids)
            .await?;
        self.server_applications
            .lock()
            .await
            .retain(|id, _| !ids.contains(id));
        Ok(())
    }
}
