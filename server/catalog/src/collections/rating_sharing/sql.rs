//! The statements of rating sharing. Every write here keeps the invariant
//! the 0223 triggers rely on: `catalog_user_ratings.shared = 1` only on a
//! verified copy (`library_track_recordings`) of a person with a
//! `catalog_rating_sharing` row. Rows become shared only through the share
//! view; these statements feed the recording rows the triggers spread, or
//! turn shared rows direct, or delete them.

droppedneedle_kernel::sql! {
    /// The verified recording of track `?2`, and whether person `?1`
    /// shares ratings across copies.
    pub(crate) SHARING_TARGET = "SELECT \
         (SELECT recording_mbid FROM library_track_recordings WHERE local_track_id = ?2), \
         EXISTS (SELECT 1 FROM catalog_rating_sharing WHERE user_id = ?1)";
    /// Person `?1` rates recording `?2` `?3` stars at `?4`. Unconditional,
    /// so an explicit click always wins, even after a clock step; the
    /// triggers spread it to every verified copy.
    pub(crate) RATE_RECORDING = "INSERT INTO catalog_recording_ratings \
         (user_id, recording_mbid, rating, rated_at) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (user_id, recording_mbid) \
         DO UPDATE SET rating = excluded.rating, rated_at = excluded.rated_at";
    /// The clicked track `?2` becomes person `?1`'s direct rating, so it
    /// keeps these stars if it later leaves the recording.
    pub(crate) MARK_DIRECT = "UPDATE catalog_user_ratings \
         SET shared = 0, own_rating = NULL, own_rated_at = NULL \
         WHERE user_id = ?1 AND item_kind = 'track' AND item_id = ?2 AND shared = 1";
    /// Clear person `?1`'s rating on every verified copy of recording `?2`,
    /// direct ratings sharing displaced included.
    pub(crate) CLEAR_COPIES = "DELETE FROM catalog_user_ratings \
         WHERE user_id = ?1 AND item_kind = 'track' AND item_id IN \
         (SELECT local_track_id FROM library_track_recordings WHERE recording_mbid = ?2)";
    /// Forget person `?1`'s rating of recording `?2`.
    pub(crate) CLEAR_RECORDING = "DELETE FROM catalog_recording_ratings \
         WHERE user_id = ?1 AND recording_mbid = ?2";
    /// Person `?1` starts sharing at `?2`; a no-op while already on.
    pub(crate) SHARING_ON = "INSERT INTO catalog_rating_sharing (user_id, enabled_at) \
         VALUES (?1, ?2) ON CONFLICT (user_id) DO NOTHING";
    /// When person `?1` turned sharing on; no row while off.
    pub(crate) SHARING_SINCE = "SELECT enabled_at FROM catalog_rating_sharing WHERE user_id = ?1";
    /// The verified recordings person `?1` rated a copy of.
    pub(crate) RATED_RECORDINGS = "SELECT DISTINCT m.recording_mbid FROM catalog_user_ratings r \
         CROSS JOIN library_track_recordings m ON m.local_track_id = r.item_id \
         WHERE r.user_id = ?1 AND r.item_kind = 'track' ORDER BY 1";
    /// Converge person `?1`'s recordings in the JSON list `?2`, only while
    /// the sharing that began at `?3` is still on: a job from an earlier
    /// switch-on, or one running past a switch-off, writes nothing.
    pub(crate) CONVERGE_CHUNK = "INSERT INTO catalog_recording_ratings_converge \
         (user_id, recording_mbid) SELECT ?1, value FROM json_each(?2) \
         WHERE EXISTS (SELECT 1 FROM catalog_rating_sharing WHERE user_id = ?1 AND enabled_at = ?3)";
    /// How many verified recordings person `?1` rated copies of differently.
    pub(crate) CONFLICTS = "SELECT COUNT(*) FROM (SELECT 1 FROM catalog_user_ratings r \
         CROSS JOIN library_track_recordings m ON m.local_track_id = r.item_id \
         WHERE r.user_id = ?1 AND r.item_kind = 'track' \
         GROUP BY m.recording_mbid HAVING MIN(r.rating) <> MAX(r.rating))";
    /// Person `?1`'s shared rows keep their current stars as direct ratings.
    pub(crate) UNSHARE_USER = "UPDATE catalog_user_ratings \
         SET shared = 0, own_rating = NULL, own_rated_at = NULL \
         WHERE user_id = ?1 AND item_kind = 'track' AND shared = 1";
    /// Person `?1` stops sharing; their recording rows go by cascade.
    pub(crate) SHARING_OFF = "DELETE FROM catalog_rating_sharing WHERE user_id = ?1";
}
