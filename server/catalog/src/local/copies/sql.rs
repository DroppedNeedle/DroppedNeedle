//! The statements of a track's other copies: tracks the library holds as
//! the same verified recording (`library_track_recordings`, kept by the
//! 0222 triggers). The map leaves availability out, so each read here adds
//! the playable test itself.

droppedneedle_kernel::sql! {
    /// The playable copies of the recording live track `?1` is verified as,
    /// this copy first, then by album title, disc, track and id; at most
    /// 200. `+t.availability` keeps the planner on the track's key: on the
    /// column it walks every playable track in album-title order.
    pub(crate) TRACK_COPIES = "SELECT c.local_track_id AS track_id, \
         c.local_track_id = m.local_track_id AS this_copy, m.recording_mbid AS recording_mbid \
         FROM library_track_recordings m \
         CROSS JOIN library_track_recordings c ON c.recording_mbid = m.recording_mbid \
         CROSS JOIN local_tracks t ON t.id = c.local_track_id \
         WHERE m.local_track_id = ?1 AND +t.availability = 'indexed' \
         ORDER BY this_copy DESC, t.album_title_folded, t.disc_number, t.track_number, t.id \
         LIMIT 200";
    /// One copy of a recording.
    pub(crate) row CopyRow for [TRACK_COPIES] {
        track_id: String,
        this_copy: bool,
        recording_mbid: String,
    }
    /// Whether person `?1` shares ratings across copies.
    pub(crate) USER_SHARING = "SELECT EXISTS (SELECT 1 FROM catalog_rating_sharing WHERE user_id = ?1)";
    /// The tracks of album `?1` whose recording is verified.
    pub(crate) ALBUM_VERIFIED_TRACKS = "SELECT m.local_track_id FROM local_tracks t \
         CROSS JOIN library_track_recordings m ON m.local_track_id = t.id \
         WHERE t.local_album_id = ?1";
}
