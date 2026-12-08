use revolt_models::v0::{VoiceCapture, VoiceCaptureKind};
use revolt_result::Result;

#[cfg(feature = "mongodb")]
mod mongodb;
mod reference;

#[async_trait]
pub trait AbstractVoiceCaptures: Sync + Send {
    /// Insert a clip or an episode
    async fn insert_voice_capture(&self, capture: &VoiceCapture) -> Result<()>;

    /// Fetch one by its id (removed ones included)
    async fn fetch_voice_capture(&self, id: &str) -> Result<VoiceCapture>;

    /// Clips and episodes made in a voice room, newest first, without the
    /// removed ones
    async fn fetch_voice_captures_in_channel(
        &self,
        channel_id: &str,
        limit: usize,
    ) -> Result<Vec<VoiceCapture>>;

    /// Everything of one kind saved since `since_id` by a person (clips) or
    /// in a server (episodes). Removed ones are included: they still count
    /// towards the month.
    async fn fetch_voice_captures_since(
        &self,
        kind: VoiceCaptureKind,
        author_id: Option<&str>,
        server_id: Option<&str>,
        since_id: &str,
    ) -> Result<Vec<VoiceCapture>>;

    /// The seconds of every episode saved since `since_id` in a server,
    /// removed ones included, however many there are
    async fn sum_voice_episode_seconds_since(
        &self,
        server_id: &str,
        since_id: &str,
    ) -> Result<u64>;

    /// Episodes saved before `before_id` that are not removed yet, oldest
    /// first
    async fn fetch_voice_episodes_before(
        &self,
        before_id: &str,
        limit: usize,
    ) -> Result<Vec<VoiceCapture>>;

    /// Mark as removed: the file, the message, the name and the list of
    /// people go; the length stays for the count of the month
    async fn remove_voice_capture(&self, id: &str) -> Result<()>;

    /// Clips and episodes this person saved or whose voice is in them, not
    /// removed yet, oldest first
    async fn fetch_voice_captures_with_person(
        &self,
        user_id: &str,
        limit: usize,
    ) -> Result<Vec<VoiceCapture>>;

    /// Take a person's id off every record they saved (removed ones
    /// included), once their account is deleted
    async fn forget_voice_capture_author(&self, user_id: &str) -> Result<()>;
}
