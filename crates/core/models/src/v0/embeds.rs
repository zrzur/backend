use iso8601_timestamp::Timestamp;

use super::File;

auto_derived!(
    /// Image positioning and size
    pub enum ImageSize {
        /// Show large preview at the bottom of the embed
        Large,
        /// Show small preview to the side of the embed
        Preview,
    }

    /// Image
    pub struct Image {
        /// URL to the original image
        pub url: String,
        /// Width of the image
        pub width: usize,
        /// Height of the image
        pub height: usize,
        /// Positioning and size
        pub size: ImageSize,
    }

    /// Video
    pub struct Video {
        /// URL to the original video
        pub url: String,
        /// Width of the video
        pub width: usize,
        /// Height of the video
        pub height: usize,
    }

    /// Type of remote Twitch content
    pub enum TwitchType {
        Channel,
        Video,
        Clip,
    }

    /// Type of remote Lightspeed.tv content
    pub enum LightspeedType {
        Channel,
    }

    /// Type of remote Bandcamp content
    pub enum BandcampType {
        Album,
        Track,
    }

    /// Information about special remote content
    #[serde(tag = "type")]
    #[allow(clippy::large_enum_variant)]
    pub enum Special {
        /// No remote content
        None,
        /// Content hint that this contains a GIF
        ///
        /// Use metadata to find video or image to play
        GIF,
        /// YouTube video
        YouTube {
            id: String,
            creator_name: Option<String>,
            creator_url: Option<String>,

            #[serde(skip_serializing_if = "Option::is_none")]
            timestamp: Option<String>,
        },
        /// Lightspeed.tv stream
        Lightspeed {
            content_type: LightspeedType,
            id: String,
        },
        /// Twitch stream or clip
        Twitch {
            content_type: TwitchType,
            id: String,
        },
        /// X/Twitter post
        XApp {
            id: String,
            text: String,
            author_name: String,
            author_handle: String,
            author_url: String,
            author_avatar_url: Option<String>,
            created_timestamp: usize,

            quote_id: Option<String>,
            quote_text: Option<String>,
            quote_author_handle: Option<String>,
            quote_author_name: Option<String>,
            quote_author_url: Option<String>,

            replies: usize,
            reposts: usize,
            likes: usize,
            views: usize,
        },
        /// Spotify track
        Spotify { content_type: String, id: String },
        /// Soundcloud track
        Soundcloud,
        /// Bandcamp track
        Bandcamp {
            content_type: BandcampType,
            id: String,
        },
        AppleMusic {
            album_id: String,

            #[serde(skip_serializing_if = "Option::is_none")]
            track_id: Option<String>,
        },
        /// Streamable Video
        Streamable { id: String },
        /// The own player of a site on the fixed list in January (Vimeo,
        /// TikTok, Instagram, Deezer, Dailymotion, Apple Podcasts, Kick,
        /// Mixcloud, Tidal). The address is built by the server from the
        /// link; clients still load only addresses on their own list.
        Player {
            /// Site name, as shown to people ("Vimeo")
            provider: String,
            /// Address of the site's player, always https
            embed_url: String,
            /// Natural size of the player, in CSS pixels
            width: u32,
            height: u32,
        },
    }

    /// Website metadata
    pub struct WebsiteMetadata {
        /// Direct URL to web page
        #[serde(skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        /// Original direct URL
        #[serde(skip_serializing_if = "Option::is_none")]
        pub original_url: Option<String>,
        /// Remote content
        #[serde(skip_serializing_if = "Option::is_none")]
        pub special: Option<Special>,

        /// Title of website
        #[serde(skip_serializing_if = "Option::is_none")]
        pub title: Option<String>,
        /// Description of website
        #[serde(skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        /// Embedded image
        #[serde(skip_serializing_if = "Option::is_none")]
        pub image: Option<Image>,
        /// Embedded video
        #[serde(skip_serializing_if = "Option::is_none")]
        pub video: Option<Video>,

        /// Site name
        #[serde(skip_serializing_if = "Option::is_none")]
        pub site_name: Option<String>,
        /// URL to site icon
        #[serde(skip_serializing_if = "Option::is_none")]
        pub icon_url: Option<String>,
        /// CSS Colour
        #[serde(skip_serializing_if = "Option::is_none")]
        pub colour: Option<String>,
    }

    /// Text Embed
    #[derive(Default)]
    pub struct Text {
        /// URL to icon
        #[serde(skip_serializing_if = "Option::is_none")]
        pub icon_url: Option<String>,
        /// URL for title
        #[serde(skip_serializing_if = "Option::is_none")]
        pub url: Option<String>,
        /// Title of text embed
        #[serde(skip_serializing_if = "Option::is_none")]
        pub title: Option<String>,
        /// Description of text embed
        #[serde(skip_serializing_if = "Option::is_none")]
        pub description: Option<String>,
        /// ID of uploaded autumn file
        #[serde(skip_serializing_if = "Option::is_none")]
        pub media: Option<File>,
        /// CSS Colour
        #[serde(skip_serializing_if = "Option::is_none")]
        pub colour: Option<String>,

        /// Line above the title naming who the embed is about
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub author: Option<EmbedAuthor>,
        /// Name / value pairs below the description
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub fields: Option<Vec<EmbedField>>,
        /// Small image at the top end of the embed
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub thumbnail: Option<File>,
        /// Small text at the bottom
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub footer: Option<EmbedFooter>,
        /// Time shown next to the footer
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub timestamp: Option<Timestamp>,
        /// Large image by web address; clients load it through the media proxy
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub image_url: Option<String>,
        /// Small image by web address; clients load it through the media proxy
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub thumbnail_url: Option<String>,
        /// Live progress bar that clients move by themselves
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub progress: Option<EmbedProgress>,
    }

    /// Live progress bar of a text embed (a song, a stream). The bot sends
    /// the timing once and every client moves the bar itself: position is
    /// `(paused_at ?? now) - started_at`, clamped to `0 ..= duration_ms`.
    /// Seek, pause and resume are one message edit each.
    pub struct EmbedProgress {
        /// When the bar was at zero: ISO 8601 text or Unix milliseconds on
        /// input, always ISO 8601 on output
        pub started_at: Timestamp,
        /// The whole length in milliseconds, 1 to 86 400 000 (one day)
        pub duration_ms: u64,
        /// Set: paused at this moment (ISO 8601 or Unix milliseconds)
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub paused_at: Option<Timestamp>,
    }

    /// Author line of a text embed
    pub struct EmbedAuthor {
        /// Name
        pub name: String,
        /// URL to a small icon
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub icon_url: Option<String>,
        /// URL the name links to
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub url: Option<String>,
    }

    /// Name / value pair of a text embed
    pub struct EmbedField {
        /// Field name
        pub name: String,
        /// Field value, supports markdown
        pub value: String,
        /// Whether this field may share a row with its neighbours
        #[serde(skip_serializing_if = "crate::if_false", default)]
        pub inline: bool,
    }

    /// Footer of a text embed
    pub struct EmbedFooter {
        /// Footer text
        pub text: String,
        /// URL to a small icon
        #[serde(skip_serializing_if = "Option::is_none", default)]
        pub icon_url: Option<String>,
    }

    /// Embed
    #[serde(tag = "type")]
    #[derive(Default)]
    pub enum Embed {
        Website(WebsiteMetadata),
        Image(Image),
        Video(Video),
        Text(Text),
        #[default]
        None,
    }
);

/// Truncate a string to at most `max_len` bytes without splitting a character
fn truncate_on_char_boundary(s: &mut String, max_len: usize) {
    if s.len() > max_len {
        let mut end = max_len;
        while !s.is_char_boundary(end) {
            end -= 1;
        }

        s.truncate(end);
    }
}

impl WebsiteMetadata {
    /// Truncate strings in metadata
    pub fn truncate(&mut self) {
        if let Some(s) = self.url.as_mut() {
            truncate_on_char_boundary(s, 256);
        }

        if let Some(s) = self.original_url.as_mut() {
            truncate_on_char_boundary(s, 256);
        }

        if let Some(s) = self.title.as_mut() {
            truncate_on_char_boundary(s, 100);
        }

        if let Some(s) = self.description.as_mut() {
            truncate_on_char_boundary(s, 1000);
        }

        if let Some(s) = self.site_name.as_mut() {
            truncate_on_char_boundary(s, 32);
        }

        if let Some(s) = self.icon_url.as_mut() {
            truncate_on_char_boundary(s, 256);
        }

        if let Some(s) = self.colour.as_mut() {
            truncate_on_char_boundary(s, 32);
        }

        if let Some(Special::XApp {
            text, quote_text, ..
        }) = self.special.as_mut()
        {
            truncate_on_char_boundary(text, 1000);

            if let Some(s) = quote_text.as_mut() {
                truncate_on_char_boundary(s, 1000);
            }
        }
    }

    /// Check if this is considered "empty"
    pub fn is_empty(&self) -> bool {
        (self.title.is_none() || self.title.as_ref().is_some_and(|f| f.is_empty()))
            && (self.description.is_none()
                || self.description.as_ref().is_some_and(|f| f.is_empty()))
            && self.special.is_none()
            && self.video.is_none()
            && self.image.is_none()
    }
}

impl EmbedProgress {
    /// The longest bar: one day (songs, podcasts, long streams)
    pub const MAX_DURATION_MS: u64 = 24 * 60 * 60 * 1000;
    /// How far `started_at` and `paused_at` may be from now
    pub const MAX_DISTANCE_MS: i64 = 366 * 24 * 60 * 60 * 1000;

    /// Check the timing against the server's clock: `1 <= duration_ms <=`
    /// one day, `started_at` and `paused_at` within a year of now, and
    /// `paused_at`, if set, not before `started_at`
    pub fn validate_at(&self, now: Timestamp) -> Result<(), String> {
        if !(1..=Self::MAX_DURATION_MS).contains(&self.duration_ms) {
            return Err(format!(
                "progress.duration_ms must be 1 to {}",
                Self::MAX_DURATION_MS
            ));
        }

        let near = |at: Timestamp| {
            at.duration_since(now).whole_milliseconds().abs() <= Self::MAX_DISTANCE_MS as i128
        };
        if !near(self.started_at) {
            return Err("progress.started_at must be within a year of now".to_string());
        }
        if let Some(paused_at) = self.paused_at {
            if !near(paused_at) {
                return Err("progress.paused_at must be within a year of now".to_string());
            }
            if paused_at < self.started_at {
                return Err("progress.paused_at must not be before progress.started_at".to_string());
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod progress_tests {
    use super::{Embed, EmbedProgress, Text};
    use iso8601_timestamp::{Duration, Timestamp};

    fn now() -> Timestamp {
        Timestamp::parse("2026-12-18T20:00:00Z").unwrap()
    }

    #[test]
    fn iso_and_milliseconds_are_read_and_iso_is_written() {
        let iso: EmbedProgress = serde_json::from_value(serde_json::json!({
            "started_at": "2026-12-18T20:00:00Z", "duration_ms": 219000, "paused_at": null
        }))
        .unwrap();
        // 2026-12-18T20:00:00Z in Unix milliseconds, as the native client reads it
        let ms: EmbedProgress = serde_json::from_value(serde_json::json!({
            "started_at": 1_797_624_000_000u64, "duration_ms": 219000
        }))
        .unwrap();
        assert_eq!(iso, ms);
        assert_eq!(iso.paused_at, None);

        let out = serde_json::to_value(&iso).unwrap();
        assert_eq!(
            out["started_at"]
                .as_str()
                .map(|s| s.starts_with("2026-12-18T20:00:00")),
            Some(true)
        );
        assert_eq!(out["duration_ms"], 219000);
        // paused_at left out when not set
        assert!(out.get("paused_at").is_none());

        let paused: EmbedProgress = serde_json::from_value(serde_json::json!({
            "started_at": 1_797_624_000_000u64, "duration_ms": 219000, "paused_at": 1_797_624_044_000u64
        }))
        .unwrap();
        assert_eq!(paused.paused_at, Some(now() + Duration::seconds(44)));
    }

    #[test]
    fn limits() {
        let ok = EmbedProgress {
            started_at: now(),
            duration_ms: 219_000,
            paused_at: None,
        };
        assert_eq!(ok.validate_at(now()), Ok(()));
        // one day exactly is fine, a millisecond more is not, nor zero
        let day = EmbedProgress {
            duration_ms: EmbedProgress::MAX_DURATION_MS,
            ..ok.clone()
        };
        assert_eq!(day.validate_at(now()), Ok(()));
        assert!(EmbedProgress {
            duration_ms: EmbedProgress::MAX_DURATION_MS + 1,
            ..ok.clone()
        }
        .validate_at(now())
        .is_err());
        assert!(EmbedProgress {
            duration_ms: 0,
            ..ok.clone()
        }
        .validate_at(now())
        .is_err());
        // started far in the past or future
        assert!(EmbedProgress {
            started_at: now() - Duration::days(400),
            ..ok.clone()
        }
        .validate_at(now())
        .is_err());
        assert!(EmbedProgress {
            started_at: now() + Duration::days(400),
            ..ok.clone()
        }
        .validate_at(now())
        .is_err());
        assert_eq!(
            EmbedProgress {
                started_at: now() - Duration::days(30),
                ..ok.clone()
            }
            .validate_at(now()),
            Ok(())
        );
        // paused: not before the start
        let paused = EmbedProgress {
            paused_at: Some(now() + Duration::seconds(44)),
            ..ok.clone()
        };
        assert_eq!(paused.validate_at(now()), Ok(()));
        assert!(EmbedProgress {
            paused_at: Some(now() - Duration::seconds(1)),
            ..ok.clone()
        }
        .validate_at(now())
        .is_err());
        assert!(EmbedProgress {
            paused_at: Some(now() + Duration::days(400)),
            ..ok
        }
        .validate_at(now())
        .is_err());
    }

    #[cfg(feature = "schemas")]
    #[test]
    fn the_openapi_schema_has_it() {
        let schema = serde_json::to_value(schemars::schema_for!(crate::v0::SendableEmbed)).unwrap();
        let progress = &schema["definitions"]["EmbedProgress"];
        let required: Vec<&str> = progress["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_str())
            .collect();
        assert_eq!(required, ["duration_ms", "started_at"]);
        assert!(schema["properties"]["progress"].is_object());
    }

    #[test]
    fn old_text_embeds_round_trip_unchanged() {
        let old = serde_json::json!({
            "type": "Text", "title": "Now playing", "description": "▬▬▬🔘▬▬▬▬ 0:44 / 3:39", "colour": "#E0195F"
        });
        let embed: Embed = serde_json::from_value(old.clone()).unwrap();
        assert!(matches!(&embed, Embed::Text(Text { progress: None, .. })));
        assert_eq!(serde_json::to_value(&embed).unwrap(), old);
    }

    #[test]
    fn text_embeds_carry_it() {
        let embed: Embed = serde_json::from_value(serde_json::json!({
            "type": "Text", "title": "Now playing",
            "progress": { "started_at": "2026-12-18T20:00:00Z", "duration_ms": 219000 }
        }))
        .unwrap();
        let Embed::Text(text) = &embed else {
            panic!("not a text embed")
        };
        assert_eq!(text.progress.as_ref().map(|p| p.duration_ms), Some(219_000));
        let back = serde_json::to_value(&embed).unwrap();
        assert_eq!(back["progress"]["duration_ms"], 219000);
    }
}
