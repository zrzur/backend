#![allow(deprecated)]
use super::{File, UserVoiceState};

use revolt_permissions::{Override, OverrideField};
use std::collections::{HashMap, HashSet};

#[cfg(feature = "rocket")]
use rocket::FromForm;
#[cfg(feature = "validator")]
#[allow(unused_imports)]
use validator::Validate;

auto_derived!(
    /// Channel
    #[serde(tag = "channel_type")]
    pub enum Channel {
        /// Personal "Saved Notes" channel which allows users to save messages
        SavedMessages {
            /// Unique Id
            #[cfg_attr(feature = "serde", serde(rename = "_id"))]
            id: String,
            /// Id of the user this channel belongs to
            user: String,
        },
        /// Direct message channel between two users
        DirectMessage {
            /// Unique Id
            #[cfg_attr(feature = "serde", serde(rename = "_id"))]
            id: String,

            /// Whether this direct message channel is currently open on both sides
            active: bool,
            /// 2-tuple of user ids participating in direct message
            recipients: Vec<String>,
            /// Id of the last message sent in this channel
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            last_message_id: Option<String>,
            /// A message request: the recipient (user id) who has not accepted
            /// this conversation yet. Set when someone who is not their friend
            /// starts it; cleared when they accept or reply.
            #[cfg_attr(
                feature = "serde",
                serde(skip_serializing_if = "Option::is_none", default)
            )]
            request_for: Option<String>,
            /// The request went to the Spam folder: its sender looked like a
            /// mass sender (cleared with the request)
            #[cfg_attr(
                feature = "serde",
                serde(skip_serializing_if = "crate::if_false", default)
            )]
            request_spam: bool,
        },
        /// Group channel between 1 or more participants
        Group {
            /// Unique Id
            #[cfg_attr(feature = "serde", serde(rename = "_id"))]
            id: String,

            /// Display name of the channel
            name: String,
            /// User id of the owner of the group
            owner: String,
            /// Channel description
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            description: Option<String>,
            /// Array of user ids participating in channel
            recipients: Vec<String>,

            /// Custom icon attachment
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            icon: Option<File>,
            /// Id of the last message sent in this channel
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            last_message_id: Option<String>,

            /// Permissions assigned to members of this group
            /// (does not apply to the owner of the group)
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            permissions: Option<i64>,

            /// Whether this group is marked as not safe for work
            #[cfg_attr(
                feature = "serde",
                serde(skip_serializing_if = "crate::if_false", default)
            )]
            nsfw: bool,
        },
        /// Text channel belonging to a server
        TextChannel {
            /// Unique Id
            #[cfg_attr(feature = "serde", serde(rename = "_id"))]
            id: String,
            /// Id of the server this channel belongs to
            server: String,

            /// Display name of the channel
            name: String,
            /// Channel description
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            description: Option<String>,

            /// Custom icon attachment
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            icon: Option<File>,
            /// Id of the last message sent in this channel
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            last_message_id: Option<String>,

            /// Default permissions assigned to users in this channel
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            default_permissions: Option<OverrideField>,
            /// Permissions assigned based on role to this channel
            #[cfg_attr(
                feature = "serde",
                serde(
                    default = "HashMap::<String, OverrideField>::new",
                    skip_serializing_if = "HashMap::<String, OverrideField>::is_empty"
                )
            )]
            role_permissions: HashMap<String, OverrideField>,
            /// Permissions for single members, applied after the roles
            #[cfg_attr(
                feature = "serde",
                serde(
                    default = "HashMap::<String, OverrideField>::new",
                    skip_serializing_if = "HashMap::<String, OverrideField>::is_empty"
                )
            )]
            member_permissions: HashMap<String, OverrideField>,

            /// Whether this channel is marked as not safe for work
            #[cfg_attr(
                feature = "serde",
                serde(skip_serializing_if = "crate::if_false", default)
            )]
            nsfw: bool,

            /// Voice Information for when this channel is also a voice channel
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
            voice: Option<VoiceInformation>,

            /// The channel's slowmode delay in seconds
            #[serde(skip_serializing_if = "Option::is_none")]
            slowmode: Option<u64>,

            /// Announcement channel: only people who can manage messages post
            #[cfg_attr(
                feature = "serde",
                serde(skip_serializing_if = "crate::if_false", default)
            )]
            announcement: bool,

            /// Uses its category's default and role permissions instead of
            /// its own; per-member overrides still apply after them
            #[cfg_attr(
                feature = "serde",
                serde(skip_serializing_if = "crate::if_false", default)
            )]
            permissions_synced: bool,

            /// The channel this thread belongs to (a thread uses its permissions)
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
            parent: Option<String>,
            /// Thread state, when this channel is a thread
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
            thread: Option<ThreadInformation>,
            /// Forum settings, when this channel is a forum (posts are threads)
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
            forum: Option<ForumInformation>,
            /// Ticket state, when this channel is a member's ticket
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
            ticket: Option<TicketInformation>,
            /// Quiet time after which new threads here archive themselves, in
            /// minutes: 60, 1440, 4320 or 10080 (absent: 4320, three days)
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
            default_auto_archive_minutes: Option<u32>,
        },
    }

    /// State of a thread
    #[derive(Default)]
    pub struct ThreadInformation {
        /// Who started it
        pub owner: String,
        /// Message it was started from
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub starter_message: Option<String>,
        /// Hidden from the active list; a new message reopens it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub archived: bool,
        /// Only people who can manage messages write in it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub locked: bool,
        /// Forum tags of this post
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub tags: Vec<String>,
        /// Messages sent in it
        #[cfg_attr(feature = "serde", serde(default))]
        pub message_count: u32,
        /// Private: only the people added to it and those who can manage
        /// messages in its channel see it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub private: bool,
        /// Quiet time after which it archives itself, in minutes: 60, 1440,
        /// 4320 or 10080 (absent: 4320, three days)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub auto_archive_minutes: Option<u32>,
        /// Forum post: kept at the top of its forum
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub pinned: bool,
    }

    /// State of a ticket: a private channel between one member and the
    /// server's ticket staff
    #[derive(Default)]
    pub struct TicketInformation {
        /// The member who opened it
        pub opener: String,
        /// Its number in this server, from 1
        pub number: u32,
        /// Closed: the member no longer sees it; the staff can reopen it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub closed: bool,
        /// Name of the ticket type it was opened as, when the server has types
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub kind: Option<String>,
        /// The staff member who took it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub claimed_by: Option<String>,
        /// What its opener gave the help, 1 to 5, when they closed it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub rating: Option<u8>,
    }

    /// Close a ticket
    #[derive(Default)]
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataCloseTicket {
        /// 1 to 5: how the opener found the help (kept only from the opener)
        #[cfg_attr(feature = "validator", validate(range(min = 1, max = 5)))]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub rating: Option<u8>,
    }

    /// Change a temporary room (its member, or someone who manages
    /// permissions there)
    #[derive(Default)]
    pub struct DataEditRoom {
        /// Locked: only the people already let in can join
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub locked: Option<bool>,
        /// Hidden: only the people already let in can see it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub hidden: Option<bool>,
        /// Hand the room to someone who is in it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub owner: Option<String>,
    }

    /// Open a ticket
    #[derive(Default)]
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataOpenServerTicket {
        /// What it is about (1-100 characters), shown as the channel's description
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 100)))]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub subject: Option<String>,
        /// Id of one of the server's ticket types
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub kind: Option<String>,
        /// What the member filled in on the ticket's form, by field id
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        #[cfg_attr(feature = "validator", validate(length(max = 5)))]
        pub fields: Vec<super::ModalFieldValue>,
        /// Open the ticket for this member: for the server's managers and
        /// its ticket bot. The limits of members do not apply
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub user: Option<String>,
    }

    /// Settings of a forum channel
    #[derive(Default)]
    pub struct ForumInformation {
        /// Tags posts can carry
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub tags: Vec<ForumTag>,
        /// Every post needs at least one tag
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub require_tag: bool,
    }

    /// A forum tag
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct ForumTag {
        /// Unique id within the forum (1-32 characters)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        pub id: String,
        /// Shown name (1-20 characters)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 20)))]
        pub name: String,
        /// Unicode emoji or custom emoji id
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub emoji: Option<String>,
    }

    /// Start a thread
    #[derive(Default)]
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataCreateThread {
        /// Thread name (1-100 characters)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 100)))]
        pub name: String,
        /// Message to start the thread from
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub message: Option<String>,
        /// First message of the thread (required in forums)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 2000)))]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub content: Option<String>,
        /// Files of the first message, uploaded as `attachments` (Upload
        /// Files is needed, as on message send)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub attachments: Option<Vec<String>>,
        /// Forum tags
        #[cfg_attr(feature = "serde", serde(default))]
        pub tags: Vec<String>,
        /// Embeds of the first message. The first message is sent as by
        /// `POST /channels/{target}/messages` in the new thread: the same
        /// permissions (Send Embeds), the same mention rules (pinging a role
        /// needs Mention Roles), and if it is refused no thread is made.
        /// A forum post still needs `content`.
        #[cfg_attr(feature = "validator", validate)]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub embeds: Option<Vec<super::SendableEmbed>>,
        /// Buttons and selects of the first message (bots only, as on
        /// message send)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub components: Option<Vec<super::ComponentBlock>>,
        /// A private thread, seen only by the people added to it and those
        /// who can manage messages here. Text channels only, and not from a
        /// message.
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub private: bool,
        /// Private thread: people to add besides yourself
        #[cfg_attr(feature = "validator", validate(length(max = 50)))]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub members: Vec<String>,
        /// Quiet time after which it archives itself, in minutes: 60, 1440,
        /// 4320 or 10080 (absent: what the channel says)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub auto_archive_minutes: Option<u32>,
    }

    /// Order of the posts of a forum
    #[derive(Copy, Default)]
    #[cfg_attr(feature = "rocket", derive(rocket::FromFormField))]
    pub enum ForumSort {
        /// The one written in last first
        #[default]
        Activity,
        /// The newest first
        Created,
    }

    /// Which posts of a forum
    #[derive(Default)]
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    #[cfg_attr(feature = "rocket", derive(rocket::FromForm))]
    pub struct OptionsQueryForumPosts {
        /// Archived posts instead of the active ones
        pub archived: Option<bool>,
        /// Order
        pub sort: Option<ForumSort>,
        /// Where the page before ended: its `next`
        pub before: Option<String>,
        /// Posts with any of these tags, separated by commas
        #[cfg_attr(feature = "validator", validate(length(max = 660)))]
        pub tags: Option<String>,
        /// Words of the title
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 100)))]
        pub query: Option<String>,
        /// Posts per page (1 to 50, 25 when absent)
        pub limit: Option<i64>,
    }

    /// Posts of a forum with what a list shows of them
    pub struct ForumPosts {
        /// The posts; pinned ones come first, on the first page
        pub posts: Vec<Channel>,
        /// The first message of each post that still has it (left out for
        /// people who may not read the history)
        pub first_messages: Vec<super::Message>,
        /// Who started the posts
        pub users: Vec<super::User>,
        /// Their memberships
        pub members: Vec<super::Member>,
        /// Send as `before` for the next page; absent on the last one
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub next: Option<String>,
    }

    /// Change a thread
    #[derive(Default)]
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataEditThread {
        /// New name (1-100 characters)
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 100)))]
        pub name: Option<String>,
        /// Hide it from the active list; a new message reopens it
        pub archived: Option<bool>,
        /// Only people who can manage messages write in it (moderators only)
        pub locked: Option<bool>,
        /// Forum post: its tags
        pub tags: Option<Vec<String>>,
        /// Forum post: keep it at the top of its forum (moderators only, at
        /// most 5 in a forum)
        pub pinned: Option<bool>,
        /// Quiet time after which it archives itself, in minutes: 60, 1440,
        /// 4320 or 10080
        pub auto_archive_minutes: Option<u32>,
    }

    /// Voice information for a channel
    #[derive(Default)]
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct VoiceInformation {
        /// Maximium amount of users allowed in the voice channel at once
        #[cfg_attr(feature = "validator", validate(range(min = 1)))]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub max_users: Option<usize>,
        /// Stage channel: speakers talk, everyone else listens and can
        /// raise a hand
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "crate::if_false", default)
        )]
        pub stage: bool,
        /// Room maker: a member who asks for a room here
        /// (`POST /channels/{target}/rooms`) gets a voice channel of their
        /// own next to it
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "crate::if_false", default)
        )]
        pub maker: bool,
        /// Temporary room: the member it was made for. It is removed when
        /// the last person leaves it. Set by the server only
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub temporary: Option<String>,
        /// Temporary room: locked, only the people let in can join. Set
        /// through `PATCH /channels/{target}/room`
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub locked: bool,
        /// Temporary room: hidden, only the people let in can see it. Set
        /// through `PATCH /channels/{target}/room`
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub hidden: bool,
        /// Room maker: how its rooms are named; `{name}` stands for the
        /// member (at most 32 characters; none: the member's name alone)
        #[cfg_attr(feature = "validator", validate(length(max = 32)))]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub room_name: Option<String>,
        /// The text channel of the same server whose messages show beside
        /// the call (in Zrzur Voice); none: the room's own messages. Set
        /// through `PATCH /channels/{target}` (`voice.chat`); a room made by
        /// a room maker gets the maker's
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub chat: Option<String>,
    }

    /// Change of a voice channel's voice information
    #[derive(Default)]
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataEditVoiceInformation {
        /// Most users in the call at once; 0 takes the limit away
        #[cfg_attr(feature = "validator", validate(range(min = 0)))]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub max_users: Option<usize>,
        /// Make it a stage, or a plain voice channel again (only while
        /// nobody is in the call)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub stage: Option<bool>,
        /// Make it a room maker, or a plain voice channel again (not for a
        /// stage or a temporary room)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub maker: Option<bool>,
        /// Room maker: how its rooms are named, `{name}` stands for the
        /// member; an empty text goes back to the member's name alone
        #[cfg_attr(feature = "validator", validate(length(max = 32)))]
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub room_name: Option<String>,
        /// Link a text channel of the same server as the chat beside the
        /// call (not a voice room, not a thread, one you can see); an empty
        /// text goes back to the room's own messages. Not for a temporary
        /// room: it follows its room maker
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub chat: Option<String>,
    }

    /// What changed on a stage (sent as `StageUpdate`)
    #[derive(Default)]
    pub struct StageChange {
        /// New topic; an empty string clears it
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub topic: Option<String>,
        /// Became speakers
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub speakers_added: Vec<String>,
        /// Went back to the audience (or left)
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub speakers_removed: Vec<String>,
        /// Raised a hand
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub hands_raised: Vec<String>,
        /// Hand went down
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty", default))]
        pub hands_lowered: Vec<String>,
        /// The stage ended: topic, speakers and hands are gone
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "crate::if_false", default))]
        pub ended: bool,
    }

    /// Live state of a stage channel
    #[derive(Default)]
    pub struct StageState {
        /// Topic of the talk, while the stage is live
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub topic: Option<String>,
        /// Users who may speak
        #[cfg_attr(feature = "serde", serde(default))]
        pub speakers: Vec<String>,
        /// Audience members with a raised hand, oldest first
        #[cfg_attr(feature = "serde", serde(default))]
        pub hands: Vec<String>,
    }

    /// A still of someone's screen share, taken by their client
    pub struct StreamPreview {
        /// The picture, base64 (JPEG or WebP, at most 20 KB)
        pub image: String,
        /// `image/jpeg` or `image/webp`
        pub content_type: String,
    }

    /// A new still of your screen share
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataStreamPreview {
        /// The picture, base64 (JPEG or WebP, at most 20 KB)
        #[cfg_attr(feature = "validator", validate(length(min = 8, max = 26_668)))]
        pub image: String,
    }

    /// Change the topic of a stage
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataEditStage {
        /// New topic (1-120 characters); none clears it
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 120)))]
        pub topic: Option<String>,
    }

    /// Partial representation of a channel
    #[derive(Default)]
    pub struct PartialChannel {
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub name: Option<String>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub owner: Option<String>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub description: Option<String>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub icon: Option<File>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub nsfw: Option<bool>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub active: Option<bool>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub permissions: Option<i64>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub role_permissions: Option<HashMap<String, OverrideField>>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub member_permissions: Option<HashMap<String, OverrideField>>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub default_permissions: Option<OverrideField>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub last_message_id: Option<String>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub voice: Option<VoiceInformation>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub slowmode: Option<u64>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub announcement: Option<bool>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub permissions_synced: Option<bool>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub thread: Option<ThreadInformation>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub forum: Option<ForumInformation>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub ticket: Option<TicketInformation>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub request_spam: Option<bool>,
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none"))]
        pub default_auto_archive_minutes: Option<u32>,
    }

    /// Optional fields on channel object
    pub enum FieldsChannel {
        Description,
        Icon,
        DefaultPermissions,
        Voice,
        Slowmode,
        /// A direct message's request was accepted
        RequestFor,
        /// A direct message request left the Spam folder
        RequestSpam,
    }

    /// New webhook information
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataEditChannel {
        /// Channel name
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        pub name: Option<String>,

        /// Channel description
        #[cfg_attr(feature = "validator", validate(length(min = 0, max = 1024)))]
        pub description: Option<String>,

        /// Group owner
        pub owner: Option<String>,

        /// Icon
        ///
        /// Provide an Autumn attachment Id.
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        pub icon: Option<String>,

        /// Whether this channel is age-restricted
        pub nsfw: Option<bool>,

        /// Whether this channel is archived
        pub archived: Option<bool>,

        /// Voice Information for voice channels (fields left out keep
        /// their value)
        pub voice: Option<DataEditVoiceInformation>,

        /// The channel's slow mode delay in seconds, up to 6 hours
        #[cfg_attr(feature = "validator", validate(range(min = 0, max = 21600)))]
        pub slowmode: Option<u64>,

        /// Whether this is an announcement channel (only people who can
        /// manage messages post in it)
        pub announcement: Option<bool>,

        /// Forum: the tags posts can carry (at most 20)
        #[cfg_attr(feature = "validator", validate(length(max = 20)))]
        pub forum_tags: Option<Vec<ForumTag>>,

        /// Forum: every post needs at least one tag
        pub require_tag: Option<bool>,

        /// Text channel or forum: quiet time after which new threads here
        /// archive themselves, in minutes: 60, 1440, 4320 or 10080
        pub default_auto_archive_minutes: Option<u32>,

        /// Fields to remove from channel
        #[cfg_attr(feature = "serde", serde(default))]
        pub remove: Vec<FieldsChannel>,
    }

    /// Create new group
    #[derive(Default)]
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataCreateGroup {
        /// Group name
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        pub name: String,
        /// Group description
        #[cfg_attr(feature = "validator", validate(length(min = 0, max = 1024)))]
        pub description: Option<String>,
        /// Group icon
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        pub icon: Option<String>,
        /// Array of user IDs to add to the group
        ///
        /// Must be friends with these users.
        #[cfg_attr(feature = "validator", validate(length(min = 0, max = 49)))]
        #[serde(default)]
        pub users: HashSet<String>,
        /// Whether this group is age-restricted
        #[serde(skip_serializing_if = "Option::is_none")]
        pub nsfw: Option<bool>,
    }

    /// Server Channel Type
    #[derive(Default)]
    pub enum LegacyServerChannelType {
        /// Text Channel
        #[default]
        Text,
        /// Voice Channel
        Voice,
        /// Forum Channel: every post is a thread
        Forum,
    }

    /// Create new server channel
    #[derive(Default)]
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataCreateServerChannel {
        /// Channel type
        #[serde(rename = "type", default = "LegacyServerChannelType::default")]
        pub channel_type: LegacyServerChannelType,
        /// Channel name
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 32)))]
        pub name: String,
        /// Channel description
        #[cfg_attr(feature = "validator", validate(length(min = 0, max = 1024)))]
        pub description: Option<String>,
        /// Whether this channel is age restricted
        #[serde(skip_serializing_if = "Option::is_none")]
        pub nsfw: Option<bool>,

        /// Voice Information for when this channel is also a voice channel
        #[serde(skip_serializing_if = "Option::is_none")]
        pub voice: Option<VoiceInformation>,

        /// Make it an announcement channel (text channels only)
        #[cfg_attr(feature = "serde", serde(default))]
        pub announcement: Option<bool>,

        /// Put the channel into this category of the server
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub category: Option<String>,

        /// Private: hidden from @everyone; only the owner and the roles and
        /// members given access later see it
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub private: Option<bool>,
    }

    /// New default permissions
    #[serde(untagged)]
    pub enum DataDefaultChannelPermissions {
        Value {
            /// Permission values to set for members in a `Group`
            permissions: u64,
        },
        Field {
            /// Allow / deny values to set for members in this server channel
            permissions: Override,
        },
    }

    /// New role permissions
    pub struct DataSetRolePermissions {
        /// Allow / deny values to set for this role
        pub permissions: Override,
    }

    /// Options when deleting a channel
    #[cfg_attr(feature = "rocket", derive(FromForm))]
    pub struct OptionsChannelDelete {
        /// Whether to not send a leave message
        pub leave_silently: Option<bool>,
    }

    /// Voice server token response
    pub struct CreateVoiceUserResponse {
        /// Token for authenticating with the voice server
        pub token: String,
        /// Url of the livekit server to connect to
        pub url: String,
        /// A commentator joining a tournament's commentary room: the
        /// highest screen share quality, 720 (720p/30) or 1080 (1080p/60).
        /// The client caps its screen share to it.
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub screen_quality: Option<u32>,
        /// A commentator: the highest bitrate of the screen share in bits
        /// per second (1_500_000 at 720, 3_000_000 at 1080)
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub screen_max_bitrate: Option<u32>,
        /// Joining a commentary room: whether to subscribe to the screen
        /// share. False when the instance has as many screen viewers as it
        /// may (`max_screen_viewers_total`): audio only, with a note.
        /// Organisers, referees and commentators always get true.
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub video: Option<bool>,
        /// The call is end-to-end encrypted (proposal 0029): an encrypted
        /// DM or group. The client encrypts every frame with the chat's call
        /// key, or does not join; never a plain call instead.
        #[cfg_attr(
            feature = "serde",
            serde(skip_serializing_if = "Option::is_none", default)
        )]
        pub e2ee: Option<bool>,
    }

    /// Voice state for a channel
    pub struct ChannelVoiceState {
        pub id: String,
        /// The states of the users who are connected to the channel
        pub participants: Vec<UserVoiceState>,
        /// What the people in the room say they are doing
        #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
        pub status: Option<String>,
    }

    /// Change the status line of a voice room
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataVoiceStatus {
        /// New line (at most 100 characters); none or an empty one clears it
        #[cfg_attr(feature = "validator", validate(length(max = 100)))]
        pub status: Option<String>,
    }

    /// Join a voice channel
    #[cfg_attr(feature = "validator", derive(validator::Validate))]
    pub struct DataJoinCall {
        /// Name of the node to join
        pub node: Option<String>,
        /// Whether to force disconnect any other existing voice connections
        ///
        /// Useful for disconnecting on another device and joining on a new.
        pub force_disconnect: Option<bool>,
        /// Users which should be notified of the call starting
        ///
        /// Only used when the user is the first one connected. At most 100
        /// (a group has fewer members).
        #[cfg_attr(feature = "validator", validate(length(max = 100)))]
        pub recipients: Option<Vec<String>>,
        /// LiveKit participant session this device had before its connection
        /// dropped. The join is refused (`AlreadyConnected`) when another
        /// session of the user has taken the seat since, so a device coming
        /// back online does not push out the newer one.
        pub previous_session: Option<String>,
    }

    /// How you are shown in the voice channel you are in
    pub struct DataUpdateOwnVoiceState {
        /// You muted (true) or unmuted (false) your microphone
        pub muted: Option<bool>,
        /// You deafened (true) or undeafened (false) yourself
        pub deafened: Option<bool>,
        /// The people in this call whose shared screen you have open now (the
        /// whole list; empty: none). People who are not sharing in this call,
        /// and yourself, are left out.
        pub watching: Option<Vec<String>>,
    }

    pub struct ChannelSlowmode {
        pub channel_id: String,
        pub duration: u64,
        pub retry_after: u64,
    }
);

impl Channel {
    /// Get a reference to this channel's id
    pub fn id(&self) -> &str {
        match self {
            Channel::DirectMessage { id, .. }
            | Channel::Group { id, .. }
            | Channel::SavedMessages { id, .. }
            | Channel::TextChannel { id, .. } => id,
        }
    }

    /// This returns a Result because the recipient name can't be determined here without a db call,
    /// which can't be done since this is models, which can't reference the database crate.
    ///
    /// If it returns None, you need to fetch the name from the db.
    pub fn name(&self) -> Option<&str> {
        match self {
            Channel::DirectMessage { .. } => None,
            Channel::SavedMessages { .. } => Some("Saved Messages"),
            Channel::TextChannel { name, .. } | Channel::Group { name, .. } => Some(name),
        }
    }
}
