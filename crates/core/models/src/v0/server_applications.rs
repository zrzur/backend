//! Server applications (proposal 0011): forms people fill in to apply to a
//! server's staff, a team or a programme. Reviewers read the answers, vote,
//! leave notes, and accept (the form's roles are given) or refuse with a
//! reason.
//!
//! The questions of a form are a [`Modal`], the same form model as a ticket
//! form (`ServerTickets.form`), so the apps reuse the ticket form editor and
//! the form a member fills in.

use iso8601_timestamp::Timestamp;

#[cfg(feature = "validator")]
use validator::Validate;

use super::{File, Member, Modal, ModalFieldValue, User};

auto_derived!(
    /// Applications of a server, as its managers set them
    /// (`PATCH /servers/<id>`, field `applications`; needs Manage Server)
    #[derive(Default)]
    pub struct ServerApplications {
        /// Members can apply with the server's open forms
        #[cfg_attr(feature = "serde", serde(default))]
        pub enabled: bool,
        /// Roles that review the applications of every form that names no
        /// reviewer roles of its own (at most 10). People with Manage Server
        /// always review.
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub reviewer_roles: Vec<String>,
        /// Text channel the server writes to when an application comes in
        /// and when it is decided
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub log_channel: Option<String>,
    }

    /// Who may apply with a form
    #[derive(Default)]
    pub struct ApplicationRequirements {
        /// The account is at least this many days old (0-3650)
        #[cfg_attr(feature = "serde", serde(default))]
        pub min_account_age_days: u32,
        /// The person has been a member at least this many days (0-3650)
        #[cfg_attr(feature = "serde", serde(default))]
        pub min_member_days: u32,
        /// The person holds one of these roles; none: anyone (at most 10)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub roles_any: Vec<String>,
    }

    /// The message people apply from, posted by the server
    pub struct ApplicationPanel {
        pub channel: String,
        pub message: String,
    }

    /// A form of a server people apply with
    pub struct ApplicationForm {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub server: String,
        /// Title (1-64 characters)
        pub title: String,
        /// What the form is for, its rules (at most 1000 characters)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub description: Option<String>,
        /// The questions: a form like a ticket form (custom id `za:form`),
        /// without file uploads. Fields: 5 on the free level, 25 on Level 3
        /// (`application_questions`)
        pub form: Modal,
        /// Roles given when an application is accepted (1 on the free
        /// level, 10 on Level 3: `application_roles`)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub roles_on_accept: Vec<String>,
        /// Roles that review this form; none: the server's reviewer roles
        /// (at most 10)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub reviewer_roles: Vec<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub requirements: ApplicationRequirements,
        /// Days a refused person waits before applying again (0-90)
        #[cfg_attr(feature = "serde", serde(default))]
        pub cooldown_days: u32,
        /// Pending applications the form holds at once (1-1000)
        pub max_pending: u32,
        /// People can apply now
        #[cfg_attr(feature = "serde", serde(default))]
        pub open: bool,
        /// The panel message posted for this form
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub panel: Option<ApplicationPanel>,
        pub created_at: Timestamp,
        pub updated_at: Timestamp,
    }

    /// Where an application stands
    #[derive(Copy)]
    pub enum ApplicationStatus {
        Pending,
        Accepted,
        Refused,
        Withdrawn,
    }

    /// A reviewer's vote
    #[derive(Copy)]
    pub enum ApplicationVoteChoice {
        Yes,
        No,
    }

    /// One answer, as it was shown when the person applied
    pub struct ApplicationAnswer {
        /// Custom id of the form field
        pub question: String,
        /// The field's label when the person applied
        pub label: String,
        /// The answer as shown: text as written (no formatting of the
        /// person's own), choices by their labels, mentions of members,
        /// roles and channels; empty for a question answered with files
        pub value: String,
        /// The files sent as the answer to a file question (at most 10)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub files: Vec<File>,
    }

    /// A reviewer's vote on an application
    pub struct ApplicationVote {
        pub user: String,
        pub vote: ApplicationVoteChoice,
        pub at: Timestamp,
    }

    /// A reviewer's note on an application; reviewers only
    pub struct ApplicationNote {
        pub user: String,
        /// 1-500 characters
        pub text: String,
        pub at: Timestamp,
    }

    /// An application to a server's form
    pub struct ServerApplication {
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        pub form: String,
        pub server: String,
        /// The person who applied
        pub user: String,
        /// The form's title when they applied
        pub title: String,
        pub answers: Vec<ApplicationAnswer>,
        pub status: ApplicationStatus,
        /// Who accepted or refused it (reviewers only)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub decided_by: Option<String>,
        /// Why it was accepted or refused, as the reviewer wrote it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub reason: Option<String>,
        /// Votes of the reviewers (reviewers only)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub votes: Vec<ApplicationVote>,
        /// Notes of the reviewers (reviewers only)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub notes: Vec<ApplicationNote>,
        pub created_at: Timestamp,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub decided_at: Option<Timestamp>,
    }

    /// # Application Form Data
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataCreateApplicationForm {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 64)))]
        pub title: String,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        #[cfg_attr(feature = "validator", validate(length(max = 1000)))]
        pub description: Option<String>,
        /// The questions (see [`ApplicationForm::form`])
        pub form: Modal,
        #[cfg_attr(feature = "serde", serde(default))]
        pub roles_on_accept: Vec<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub reviewer_roles: Vec<String>,
        #[cfg_attr(feature = "serde", serde(default))]
        pub requirements: ApplicationRequirements,
        #[cfg_attr(feature = "serde", serde(default))]
        pub cooldown_days: u32,
        /// Default 50
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub max_pending: Option<u32>,
        /// Default open
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub open: Option<bool>,
    }

    /// # Application Form Edit
    ///
    /// Every field is optional; what is given replaces what is stored
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataEditApplicationForm {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 64)))]
        pub title: Option<String>,
        /// An empty text removes the description
        #[cfg_attr(feature = "validator", validate(length(max = 1000)))]
        pub description: Option<String>,
        pub form: Option<Modal>,
        pub roles_on_accept: Option<Vec<String>>,
        pub reviewer_roles: Option<Vec<String>>,
        pub requirements: Option<ApplicationRequirements>,
        pub cooldown_days: Option<u32>,
        pub max_pending: Option<u32>,
        pub open: Option<bool>,
    }

    /// # Application Panel Data
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataApplicationPanel {
        /// Text channel of this server to post it in
        pub channel: String,
        /// Text of the Apply button (1-40 characters; default "Apply").
        /// The apps show the button in the reader's language when it is
        /// left out.
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 40)))]
        pub label: Option<String>,
    }

    /// # Apply
    pub struct DataApply {
        /// The filled-in form, by field custom id
        #[cfg_attr(feature = "serde", serde(default))]
        pub answers: Vec<ModalFieldValue>,
    }

    /// # Vote on an Application
    pub struct DataApplicationVote {
        pub vote: ApplicationVoteChoice,
    }

    /// # Note on an Application
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataApplicationNote {
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 500)))]
        pub text: String,
    }

    /// # Decide an Application
    #[cfg_attr(feature = "validator", derive(Validate))]
    #[derive(Default)]
    pub struct DataApplicationDecision {
        /// Told to the applicant (at most 500 characters)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        #[cfg_attr(feature = "validator", validate(length(max = 500)))]
        pub reason: Option<String>,
    }

    /// The applications a reviewer sees, with the people who applied
    pub struct ApplicationList {
        pub applications: Vec<ServerApplication>,
        /// The applicants
        pub users: Vec<User>,
        /// The applicants who are still members: when they joined, their
        /// roles
        pub members: Vec<Member>,
        /// Pending applications of the forms this person reviews (the
        /// counter in the server menu)
        pub pending: usize,
    }

    /// One application with its applicant, and whether you review it
    pub struct ApplicationView {
        pub application: ServerApplication,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub user: Option<User>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub member: Option<Member>,
        /// You review this application (votes, notes, accept and refuse)
        pub reviewer: bool,
    }

    /// The forms of a server as one person sees them
    pub struct ApplicationFormList {
        pub forms: Vec<ApplicationForm>,
        /// You may change the forms (Manage Server)
        pub manager: bool,
        /// Ids of the forms whose applications you review
        pub reviews: Vec<String>,
    }
);

impl ApplicationStatus {
    pub fn is_pending(&self) -> bool {
        matches!(self, ApplicationStatus::Pending)
    }
}

impl ServerApplication {
    /// The application as the applicant sees it: no votes, notes or name of
    /// the reviewer who decided
    pub fn for_applicant(mut self) -> Self {
        self.votes.clear();
        self.notes.clear();
        self.decided_by = None;
        self
    }
}
