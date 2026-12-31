//! The body of a staff request, after the permission.
//!
//! Rocket reads the body before a route runs. With `Json` a body that does
//! not fit was therefore answered before anybody asked whether the person may
//! do this at all. `Form<T, N>` asks first: whoever `N` leaves out is refused
//! (and the attempt recorded) whatever they sent. A body that fits goes to
//! the route as with `Json`, and the route's own checks stay what decides;
//! `N` is the first of them.

use std::{marker::PhantomData, ops::Deref};

use revolt_database::{
    manages_rank, record_platform_audit, AuditOutcome, Database, StaffPermission, StaffPermission::*, TEAM_RANKS,
};
use revolt_result::{create_error, rocket::GuardRefusal, Result};
use rocket::{
    data::{FromData, Outcome},
    http::Status,
    serde::{json::Json, Deserialize},
    Data, Request,
};

use super::StaffContext;

pub struct Form<T, N>(T, PhantomData<fn() -> N>);

impl<T, N> Form<T, N> {
    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T, N> Deref for Form<T, N> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// The person of this request, left by their guard: asking for it again would
/// use up a second code
#[derive(Default)]
pub(super) struct Asked(pub(super) Option<StaffContext>);

pub enum Who {
    /// Any one of these is enough to come in; the first is named in a refusal
    Holds(&'static [StaffPermission]),
    Owner,
    /// Who may give at least one rank
    GivesRanks,
    /// The owner and Leadership
    Leads,
}

pub trait Need: 'static {
    const WHO: Who;
}

impl Who {
    async fn check(&self, db: &Database, staff: &StaffContext) -> Result<()> {
        let may = match self {
            Who::Holds(any) => {
                let held = any.iter().copied().find(|permission| staff.has(*permission));
                return staff.require_protective(db, held.unwrap_or(any[0])).await;
            }
            Who::Owner => return staff.require_owner(db).await,
            Who::Leads => super::ranks::leads(db, staff).await?,
            Who::GivesRanks => {
                let ranks = db.fetch_staff_ranks(&staff.user.id).await?.map(|r| r.ranks).unwrap_or_default();
                let owner = staff.grant.is_owner(staff.now);
                TEAM_RANKS.iter().any(|rank| manages_rank(owner, &ranks, rank.key))
            }
        };
        if may {
            return Ok(());
        }
        let mut record = staff.record("staff.access.denied", None);
        record.summary = Some(staff.path.clone());
        record_platform_audit(db, record, AuditOutcome::Denied).await?;
        Err(create_error!(NotPrivileged))
    }
}

#[rocket::async_trait]
impl<'r, T: Deserialize<'r> + Send, N: Need> FromData<'r> for Form<T, N> {
    type Error = ();

    async fn from_data(request: &'r Request<'_>, data: Data<'r>) -> Outcome<'r, Self> {
        let status = match Json::<T>::from_data(request, data).await {
            Outcome::Success(Json(body)) => return Outcome::Success(Form(body, PhantomData)),
            Outcome::Forward(to) => return Outcome::Forward(to),
            Outcome::Error((status, _)) => status,
        };
        let db = request.rocket().state::<Database>().expect("`Database`");
        let Some(staff) = &request.local_cache(Asked::default).0 else {
            return Outcome::Error((status, ()));
        };
        match N::WHO.check(db, staff).await {
            Ok(()) => Outcome::Error((status, ())),
            // the catcher answers with it
            Err(error) => {
                let refused = matches!(
                    error.error_type,
                    revolt_result::ErrorType::MissingPlatformPermission { .. } | revolt_result::ErrorType::NotPrivileged
                );
                request.local_cache(|| GuardRefusal(Some(error)));
                Outcome::Error((if refused { Status::Forbidden } else { Status::InternalServerError }, ()))
            }
        }
    }
}

macro_rules! needs {
    ($($name:ident: $who:expr,)*) => {$(
        pub struct $name;
        impl Need for $name {
            const WHO: Who = $who;
        }
    )*};
}

/// Who may send which form
pub mod may {
    use super::*;

    needs! {
        Own: Who::Owner,
        GiveRanks: Who::GivesRanks,
        Lead: Who::Leads,
        Ads: Who::Holds(&[AdsManage]),
        Badges: Who::Holds(&[BadgesManage]),
        Billing: Who::Holds(&[BillingManage]),
        Bugs: Who::Holds(&[SupportManage, SecurityRespond]),
        CheckWords: Who::Holds(&[ReportsRead]),
        Creators: Who::Holds(&[CreatorsManage]),
        DeleteUsers: Who::Holds(&[UsersDeleteRequest]),
        LookAtUsers: Who::Holds(&[UsersRead]),
        Notices: Who::Holds(&[SupportManage, SettingsManage]),
        Official: Who::Holds(&[OfficialManage]),
        Operations: Who::Holds(&[OperationsManage]),
        Recover: Who::Holds(&[UsersRecover]),
        Reports: Who::Holds(&[ReportsResolve]),
        ReviewBots: Who::Holds(&[ReviewsBots]),
        ReviewDesigns: Who::Holds(&[ReviewsDesigns]),
        ReviewDiscover: Who::Holds(&[ReviewsDiscover]),
        RestrictServers: Who::Holds(&[ServersRestrict]),
        Respond: Who::Holds(&[SecurityRespond]),
        Settings: Who::Holds(&[SettingsManage]),
        SignOut: Who::Holds(&[UsersSessionsRevoke]),
        SignOutOrRecover: Who::Holds(&[UsersSessionsRevoke, UsersRecover]),
        Staff: Who::Holds(&[StaffManage]),
        StopActivities: Who::Holds(&[ReportsResolve, ReviewsBots]),
        Support: Who::Holds(&[SupportManage]),
        Team: Who::Holds(&[TeamManage]),
    }
}
