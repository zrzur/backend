use std::io::Cursor;

use rocket::{
    http::{ContentType, Status},
    response::{self, Responder},
    Request, Response,
};

use crate::{Error, ErrorType};

/// The error a request guard refused with, for the catcher that answers
/// (Rocket gives catchers only the status)
#[derive(Default)]
pub struct GuardRefusal(pub Option<Error>);

/// HTTP response builder for Error enum
impl<'r> Responder<'r, 'static> for Error {
    fn respond_to(mut self, request: &'r Request<'_>) -> response::Result<'static> {
        self.log();

        // Callers of webhook routes are outside services: they get no source
        // paths, on any error
        if request.uri().path().as_str().contains("/webhooks") {
            self.location = None;
        }

        let status = match self.error_type {
            ErrorType::LabelMe => Status::InternalServerError,

            ErrorType::ContactSupport { .. } => Status::BadRequest,

            ErrorType::AlreadyOnboarded => Status::Forbidden,
            ErrorType::AgeNotDeclared => Status::Forbidden,

            ErrorType::UnknownUser => Status::NotFound,
            ErrorType::InvalidUsername => Status::BadRequest,
            ErrorType::UsernameTaken => Status::Conflict,
            ErrorType::DiscriminatorChangeRatelimited => Status::TooManyRequests,
            ErrorType::AlreadyFriends => Status::Conflict,
            ErrorType::AlreadySentRequest => Status::Conflict,
            ErrorType::Blocked => Status::Conflict,
            ErrorType::BlockedByOther => Status::Forbidden,
            ErrorType::NotFriends => Status::Forbidden,
            ErrorType::DirectMessagesRestricted => Status::Forbidden,
            ErrorType::GroupInvitesRestricted => Status::Forbidden,
            ErrorType::FriendRequestsRestricted => Status::Forbidden,
            ErrorType::TooManyPendingFriendRequests { .. } => Status::BadRequest,

            ErrorType::UnknownChannel => Status::NotFound,
            ErrorType::UnknownMessage => Status::NotFound,
            ErrorType::UnknownAttachment => Status::BadRequest,
            ErrorType::CannotDeleteMessage => Status::Forbidden,
            ErrorType::CannotEditMessage => Status::Forbidden,
            ErrorType::CannotJoinCall => Status::BadRequest,
            ErrorType::TooManyAttachments { .. } => Status::BadRequest,
            ErrorType::TooManyReplies { .. } => Status::BadRequest,
            ErrorType::EmptyMessage => Status::UnprocessableEntity,
            ErrorType::PayloadTooLarge => Status::UnprocessableEntity,
            ErrorType::CannotRemoveYourself => Status::BadRequest,
            ErrorType::GroupTooLarge { .. } => Status::Forbidden,
            ErrorType::AlreadyInGroup => Status::Conflict,
            ErrorType::NotInGroup => Status::NotFound,
            ErrorType::AlreadyPinned => Status::BadRequest,
            ErrorType::NotPinned => Status::BadRequest,
            ErrorType::InSlowmode { retry_after: _ } => Status::TooManyRequests,
            ErrorType::InvalidFlagValue => Status::BadRequest,

            ErrorType::CantCreateServers => Status::Forbidden,
            ErrorType::UnknownServer => Status::NotFound,
            ErrorType::InvalidRole => Status::NotFound,
            ErrorType::Banned => Status::Forbidden,
            ErrorType::AlreadyInServer => Status::Conflict,
            ErrorType::CannotTimeoutYourself => Status::BadRequest,
            ErrorType::VanityUnavailable => Status::Forbidden,
            ErrorType::VanityTaken => Status::Conflict,
            ErrorType::VanityReserved => Status::BadRequest,
            ErrorType::VanityPaused => Status::Gone,
            ErrorType::VanityNotEligible { .. } => Status::Forbidden,

            ErrorType::TooManyServers { .. } => Status::BadRequest,
            ErrorType::TooManyEmbeds { .. } => Status::BadRequest,
            ErrorType::TooManyChannelWebhooks { .. } => Status::BadRequest,
            ErrorType::TooManyServerWebhooks { .. } => Status::BadRequest,
            ErrorType::RateLimited { .. } => Status::TooManyRequests,
            ErrorType::ForumThreadRequired => Status::BadRequest,
            ErrorType::ThreadsDisabled => Status::Forbidden,
            ErrorType::ForumsDisabled => Status::Forbidden,
            ErrorType::PluginsDisabled => Status::Forbidden,
            ErrorType::ImportInvalid { .. } => Status::BadRequest,
            ErrorType::ImportTemplateNotFound => Status::NotFound,
            ErrorType::ImportSourceUnavailable => Status::ServiceUnavailable,
            ErrorType::ImportTargetNotEmpty => Status::Conflict,
            ErrorType::DiscordUnavailable => Status::ServiceUnavailable,
            ErrorType::DiscordGuildNotAllowed => Status::Forbidden,
            ErrorType::DiscordWrongGuild => Status::BadRequest,
            ErrorType::DiscordMoveActive { .. } => Status::Conflict,
            ErrorType::DiscordMoveState { .. } => Status::Conflict,
            ErrorType::DiscordCannotPost => Status::BadRequest,
            ErrorType::TooManyEmoji { .. } => Status::BadRequest,
            ErrorType::TooManySounds { .. } => Status::BadRequest,
            ErrorType::TooManyStickers { .. } => Status::BadRequest,
            ErrorType::TooManyVoiceClips { .. } => Status::BadRequest,
            ErrorType::RecordingTimeUsedUp { .. } => Status::BadRequest,
            ErrorType::VoiceNotAgreed => Status::Forbidden,
            ErrorType::SoundAlreadyAdded => Status::Conflict,
            ErrorType::SoundLibraryUnavailable => Status::ServiceUnavailable,
            ErrorType::TooManySpeakers { .. } => Status::BadRequest,
            ErrorType::TooManyCommunityItems { .. } => Status::BadRequest,
            ErrorType::CommunityDailyLimit { .. } => Status::TooManyRequests,
            ErrorType::MissingPlatformPermission { .. } => Status::Forbidden,
            ErrorType::MfaRequired => Status::Forbidden,
            ErrorType::CommunityItemConflict => Status::Conflict,
            ErrorType::ProfileTextFiltered { .. } => Status::UnprocessableEntity,
            ErrorType::TooManyReports { .. } => Status::TooManyRequests,
            ErrorType::SafetyCaseConflict => Status::Conflict,
            ErrorType::E2eeConflict => Status::Conflict,
            ErrorType::E2eeRequired => Status::BadRequest,
            ErrorType::UnknownApplication => Status::NotFound,
            ErrorType::ApplicationNotInstalled => Status::Forbidden,
            ErrorType::ApplicationOffline => Status::ServiceUnavailable,
            ErrorType::SignedDeliveryRejected { .. } => Status::BadRequest,
            ErrorType::UnknownCommand => Status::NotFound,
            ErrorType::CommandAlreadyExists => Status::Conflict,
            ErrorType::TooManyCommands { .. } => Status::BadRequest,
            ErrorType::UnknownInteraction => Status::NotFound,
            ErrorType::InteractionExpired => Status::Gone,
            ErrorType::InteractionAlreadyAcknowledged => Status::Conflict,
            ErrorType::TooManyFollowups { .. } => Status::BadRequest,
            ErrorType::TooManySupercharges { .. } => Status::BadRequest,
            ErrorType::GiftCodeUsed => Status::Conflict,
            ErrorType::TooManyBotCreations { .. } => Status::TooManyRequests,
            ErrorType::TooManyServerCreations { .. } => Status::TooManyRequests,
            ErrorType::TooManyOwnedServers { .. } => Status::BadRequest,
            ErrorType::TooManyFriends { .. } => Status::BadRequest,
            ErrorType::FriendHasTooManyFriends { .. } => Status::BadRequest,
            ErrorType::TooManyInvites { .. } => Status::BadRequest,
            ErrorType::TooManyCategories { .. } => Status::BadRequest,
            ErrorType::TooManyCategoryChannels { .. } => Status::BadRequest,
            ErrorType::PromotionSlotsFull => Status::Conflict,
            ErrorType::NotOnDiscover => Status::BadRequest,
            ErrorType::TooManyChannels { .. } => Status::BadRequest,
            ErrorType::TooManyServerEvents { .. } => Status::BadRequest,
            ErrorType::TooManyReminders { .. } => Status::BadRequest,
            ErrorType::TooManyScheduledMessages { .. } => Status::BadRequest,
            ErrorType::TooManySavedMessages { .. } => Status::BadRequest,
            ErrorType::TooManyUserNotes { .. } => Status::BadRequest,
            ErrorType::TooManyServerEventDrafts { .. } => Status::BadRequest,
            ErrorType::ServerEventReasonRequired => Status::Forbidden,
            ErrorType::ServerEventFull => Status::Conflict,
            ErrorType::ServerEventOverCapacity { .. } => Status::Conflict,
            ErrorType::PlusRequired { .. } => Status::Forbidden,
            ErrorType::TeamsDisabled => Status::Forbidden,
            ErrorType::LeaguesDisabled => Status::Forbidden,
            ErrorType::TeamInvalid { .. } => Status::BadRequest,
            ErrorType::TeamNameTaken => Status::Conflict,
            ErrorType::TeamConflict { .. } => Status::Conflict,
            ErrorType::TeamRoleRequired { .. } => Status::Forbidden,
            ErrorType::TooManyTeams { .. } => Status::BadRequest,
            ErrorType::TeamFull { .. } => Status::Forbidden,
            ErrorType::TeamLogoTooLarge { .. } => Status::BadRequest,
            ErrorType::ServerEventInvalid { .. } => Status::BadRequest,
            ErrorType::ServerTagInvalid { .. } => Status::BadRequest,
            ErrorType::PerkRequired { .. } => Status::Forbidden,
            ErrorType::ServerTagCooldown { .. } => Status::Conflict,
            ErrorType::NotEnoughWings { .. } => Status::Forbidden,
            ErrorType::LevelRequired { .. } => Status::Forbidden,
            ErrorType::CommentaryRoomFull { .. } => Status::Conflict,
            ErrorType::TournamentsDisabled => Status::Forbidden,
            ErrorType::TournamentInvalid { .. } => Status::BadRequest,
            ErrorType::TournamentConflict { .. } => Status::Conflict,
            ErrorType::TournamentIneligible { .. } => Status::Forbidden,
            ErrorType::TooManyTournaments { .. } => Status::BadRequest,
            ErrorType::GameNotFound => Status::NotFound,
            ErrorType::GameCatalogueUnavailable => Status::ServiceUnavailable,
            ErrorType::TooManyRoles { .. } => Status::BadRequest,

            ErrorType::ReachedMaximumBots => Status::BadRequest,
            ErrorType::IsBot => Status::BadRequest,
            ErrorType::IsNotBot => Status::BadRequest,
            ErrorType::BotIsPrivate => Status::Forbidden,

            ErrorType::CannotReportYourself => Status::BadRequest,

            ErrorType::MissingPermission { .. } => Status::Forbidden,
            ErrorType::MissingUserPermission { .. } => Status::Forbidden,
            ErrorType::MissingIntent { .. } => Status::Forbidden,
            ErrorType::MasqueradeNameTaken => Status::BadRequest,
            ErrorType::OfficialAccount => Status::Forbidden,
            ErrorType::VerificationRequired { .. } => Status::Forbidden,
            ErrorType::InvitesPaused => Status::Forbidden,
            ErrorType::RulesNotAccepted => Status::Forbidden,
            ErrorType::AutoModBlocked { .. } => Status::Forbidden,
            ErrorType::BlockedLink { .. } => Status::BadRequest,
            ErrorType::DirectMessagesPaused => Status::Forbidden,
            ErrorType::ContactLimited { .. } => Status::Forbidden,
            ErrorType::BotNeedsVerification => Status::Forbidden,
            ErrorType::BotNotVerified => Status::Forbidden,
            ErrorType::BotNotInServer => Status::BadRequest,
            ErrorType::OfficialServerTaken => Status::Conflict,
            ErrorType::NotElevated => Status::Forbidden,
            ErrorType::NotPrivileged => Status::Forbidden,
            ErrorType::CannotGiveMissingPermissions => Status::Forbidden,
            ErrorType::NotOwner => Status::Forbidden,
            ErrorType::IsElevated => Status::Forbidden,

            ErrorType::DatabaseError { .. } => Status::InternalServerError,
            ErrorType::InternalError => Status::InternalServerError,
            ErrorType::InvalidOperation => Status::BadRequest,
            ErrorType::InvalidCredentials => Status::Unauthorized,
            ErrorType::InvalidProperty => Status::BadRequest,
            ErrorType::InvalidSession => Status::Unauthorized,
            ErrorType::NotAuthenticated => Status::Unauthorized,
            ErrorType::DuplicateNonce => Status::Conflict,
            ErrorType::NotFound => Status::NotFound,
            ErrorType::NoEffect => Status::BadRequest,
            ErrorType::FailedValidation { .. } => Status::BadRequest,
            ErrorType::LiveKitUnavailable => Status::BadRequest,
            ErrorType::NotAVoiceChannel => Status::BadRequest,
            ErrorType::AlreadyConnected => Status::BadRequest,
            ErrorType::NotConnected => Status::BadRequest,
            ErrorType::UnknownNode => Status::BadRequest,
            ErrorType::LinkedAccountTaken => Status::Conflict,
            ErrorType::LinkedSignInFailed => Status::BadRequest,
            ErrorType::LinkedServiceFailed => Status::BadGateway,
            ErrorType::LinkedRefreshTooSoon { .. } => Status::TooManyRequests,
            ErrorType::FeatureDisabled { .. } => Status::BadRequest,
            ErrorType::ApplicationsDisabled => Status::Forbidden,
            ErrorType::ApplicationInvalid { .. } => Status::BadRequest,
            ErrorType::ApplicationConflict { .. } => Status::Conflict,
            ErrorType::ApplicationIneligible { .. } => Status::Forbidden,
            ErrorType::HeaderTooLarge => Status::BadRequest,

            ErrorType::ProxyError => Status::BadRequest,
            ErrorType::FileTooSmall => Status::UnprocessableEntity,
            ErrorType::FileTooLarge { .. } => Status::UnprocessableEntity,
            ErrorType::FileTypeNotAllowed => Status::BadRequest,
            ErrorType::MediaBlocked => Status::BadRequest,
            ErrorType::ImageProcessingFailed => Status::InternalServerError,
            ErrorType::NoEmbedData => Status::BadRequest,
            ErrorType::VosoUnavailable => Status::BadRequest,

            ErrorType::RenderFail => Status::InternalServerError,
            ErrorType::MissingHeaders => Status::BadRequest,
            ErrorType::CaptchaFailed => Status::BadRequest,
            ErrorType::BlockedByShield => Status::BadRequest,
            ErrorType::UnverifiedAccount => Status::Forbidden,
            ErrorType::EmailFailed => Status::InternalServerError,
            ErrorType::InvalidToken => Status::Unauthorized,
            ErrorType::MissingInvite => Status::BadRequest,
            ErrorType::InvalidInvite => Status::BadRequest,
            ErrorType::CompromisedPassword => Status::BadRequest,
            ErrorType::ShortPassword => Status::BadRequest,
            ErrorType::Blacklisted => {
                // Fail blacklisted email addresses.
                const RESP: &str = "{\"type\":\"DisallowedContactSupport\", \"note\":\"If you see this messages right here, you're probably doing something you shouldn't be.\"}";

                return Response::build()
                    .status(Status::Unauthorized)
                    .sized_body(RESP.len(), std::io::Cursor::new(RESP))
                    .ok();
            }
            ErrorType::LockedOut => Status::Forbidden,
            ErrorType::TotpAlreadyEnabled => Status::BadRequest,
            ErrorType::DisallowedMFAMethod => Status::BadRequest,
            ErrorType::AgeRequirementNotMet => Status::Forbidden,
            ErrorType::AgeChangeNotAllowed => Status::Forbidden,
            ErrorType::AgeRestricted => Status::Forbidden,
            ErrorType::ForwardMatureContent => Status::Forbidden,
            ErrorType::PollEnded => Status::Conflict,
            ErrorType::OperationFailed => Status::InternalServerError,
            ErrorType::IncorrectData { .. } => Status::BadRequest,
        };

        // Serialize the error data structure into JSON.
        let string = serde_json::to_string(&self).unwrap();

        // Build and send the request.
        let mut response = Response::build();
        response
            .sized_body(string.len(), Cursor::new(string))
            .header(ContentType::new("application", "json"))
            .status(status);
        // the body has the wait in milliseconds; the header in whole seconds
        if let ErrorType::RateLimited { retry_after, .. } = &self.error_type {
            response.raw_header("Retry-After", retry_after.div_ceil(1000).to_string());
        }
        response.ok()
    }
}
