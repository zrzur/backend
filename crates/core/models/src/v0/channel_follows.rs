use super::File;

#[cfg(feature = "validator")]
use validator::Validate;

auto_derived!(
    /// A channel that receives what another server publishes in one of its
    /// announcement channels
    pub struct ChannelFollow {
        /// Id; copied messages carry it as their author
        #[cfg_attr(feature = "serde", serde(rename = "_id"))]
        pub id: String,
        /// Id of the announcement channel that is followed
        pub origin: String,
        /// Id of its server
        pub origin_server: String,
        /// Its name
        pub origin_name: String,
        /// Name of its server
        pub origin_server_name: String,
        /// Icon of its server
        #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Option::is_none", default))]
        pub origin_server_icon: Option<File>,
        /// Id of the channel the copies arrive in
        pub channel: String,
        /// Who set it up
        pub creator_id: String,
    }

    /// Follow an announcement channel
    #[cfg_attr(feature = "validator", derive(Validate))]
    pub struct DataFollowChannel {
        /// Id of a text channel of another server, where the copies arrive.
        /// Needs Manage Webhooks there.
        #[cfg_attr(feature = "validator", validate(length(min = 1, max = 128)))]
        pub channel: String,
    }

    /// How many channels follow an announcement channel
    pub struct ChannelFollowers {
        pub count: u64,
    }
);
