auto_derived!(
    /// Your private note about someone. Only you see it, on every device.
    pub struct UserNote {
        /// Id of the person the note is about
        pub user: String,
        /// The note (at most 256 characters)
        pub note: String,
        /// When it last changed, in milliseconds since the epoch
        pub updated_at: i64,
    }

    /// New text for a note. An empty note removes it.
    pub struct DataEditUserNote {
        /// The note (at most 256 characters)
        pub note: String,
    }
);
