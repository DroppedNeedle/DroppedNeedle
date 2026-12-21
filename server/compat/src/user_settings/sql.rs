//! The statements of `compat_user_settings`.

droppedneedle_kernel::sql! {
    /// One person's choices; no row means public off, smart on.
    pub(super) CHOICES = "SELECT include_public_playlists, include_smart_playlists \
        FROM compat_user_settings WHERE user_id = ?1";
    /// Row returned by [`CHOICES`].
    pub(super) row Choices for [CHOICES] {
        include_public_playlists: bool,
        include_smart_playlists: bool,
    }
    /// Save both choices.
    pub(super) SET_CHOICES = "INSERT INTO compat_user_settings \
        (user_id, include_public_playlists, include_smart_playlists) VALUES (?1, ?2, ?3) \
        ON CONFLICT (user_id) DO UPDATE SET \
        include_public_playlists = excluded.include_public_playlists, \
        include_smart_playlists = excluded.include_smart_playlists";
}
