//! The notices' statements: a person's targets, and who a settled request
//! notifies.

droppedneedle_kernel::sql! {
    /// One person's (`?1`) targets and choices: `(ntfy_topic,
    /// discord_webhook_encrypted, on_request_ready, on_request_failed)`.
    pub(crate) TARGETS = "SELECT ntfy_topic, discord_webhook_encrypted, on_request_ready, \
         on_request_failed FROM acquire_notification_targets WHERE user_id = ?1";
    /// Save one person's (`?1`) targets and choices at `?6`.
    pub(crate) SAVE_TARGETS = "INSERT INTO acquire_notification_targets \
         (user_id, ntfy_topic, discord_webhook_encrypted, on_request_ready, on_request_failed, \
          updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
         ON CONFLICT (user_id) DO UPDATE SET ntfy_topic = excluded.ntfy_topic, \
           discord_webhook_encrypted = excluded.discord_webhook_encrypted, \
           on_request_ready = excluded.on_request_ready, \
           on_request_failed = excluded.on_request_failed, updated_at = excluded.updated_at";
    /// What a settled request (stored key `?1`) is called: `(name, artist,
    /// generation)`, the song's title for a song. No row for a followed
    /// artist's release or an upgrade, which were nobody's ask.
    pub(crate) REQUEST_NAMES = "SELECT CASE WHEN request_kind = 'track' \
           THEN COALESCE(NULLIF(track_title, ''), album_title) ELSE album_title END, \
           artist_name, generation FROM request_history \
         WHERE musicbrainz_id_lower = ?1 AND origin NOT IN ('follow', 'upgrade')";
    /// Everyone who asked for request `?1` (its owner and every listener),
    /// has a target set and wants notice `?2`: `(user_id, has_ntfy,
    /// has_discord)`.
    pub(crate) WANTING = "SELECT t.user_id, t.ntfy_topic IS NOT NULL, \
           t.discord_webhook_encrypted IS NOT NULL \
         FROM acquire_notification_targets t \
         WHERE t.user_id IN ( \
             SELECT user_id FROM request_history \
             WHERE musicbrainz_id_lower = ?1 AND user_id IS NOT NULL \
             UNION SELECT user_id FROM request_history_requesters \
             WHERE musicbrainz_id_lower = ?1) \
           AND CASE ?2 WHEN 'ready' THEN t.on_request_ready ELSE t.on_request_failed END = 1 \
           AND (t.ntfy_topic IS NOT NULL OR t.discord_webhook_encrypted IS NOT NULL) \
         ORDER BY t.user_id";
}
