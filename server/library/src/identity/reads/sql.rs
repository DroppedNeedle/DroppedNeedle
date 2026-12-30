//! Batched owned-album identity lookup statements (by release MBID and by
//! verified recording MBID).

use super::super::sql::{holds_recording, owned_album};
use crate::accepted;

droppedneedle_kernel::sql! {
    /// Live accepted library albums whose sealed release MBID is in the JSON
    /// array `?1` (lowered). Drives from `json_each` through
    /// `idx_local_album_identity_release_lower` and seeks `local_albums` by PK.
    pub(super) OWNED_ALBUMS_BY_RELEASES = "SELECT DISTINCT \
             lower(ai.release_mbid), lower(ai.release_group_mbid), ai.decision_source \
             FROM json_each(?1) j \
             CROSS JOIN local_album_external_identities ai \
               INDEXED BY idx_local_album_identity_release_lower \
               ON lower(ai.release_mbid) = j.value \
             CROSS JOIN local_albums a \
               ON a.id = ai.local_album_id \
             WHERE ai.provider = 'musicbrainz' \
               AND +a.retired_into_album_id IS NULL \
               AND a.has_indexed_track = 1 \
               AND " + (accepted!("ai"));
    /// Live accepted library albums holding an indexed verified track for any
    /// recording MBID in the JSON array `?1` (lowered). Drives from `json_each`
    /// through `idx_library_track_recordings_recording` and seeks tracks,
    /// albums, and album identities by PK.
    pub(super) OWNED_ALBUMS_BY_RECORDINGS = "SELECT DISTINCT \
             lower(ai.release_mbid), lower(ai.release_group_mbid), ai.decision_source \
             FROM json_each(?1) j \
             CROSS JOIN library_track_recordings tr \
               INDEXED BY idx_library_track_recordings_recording \
               ON tr.recording_mbid = j.value \
             CROSS JOIN local_tracks t \
               ON t.id = tr.local_track_id \
             CROSS JOIN local_albums a \
               ON a.id = t.local_album_id \
             CROSS JOIN local_album_external_identities ai \
               ON ai.local_album_id = a.id AND ai.provider = 'musicbrainz' \
             WHERE +t.availability = 'indexed' \
               AND +a.retired_into_album_id IS NULL \
               AND " + (accepted!("ai"));
    /// The oldest live album holding recording `?1` (lowered) on proof: its
    /// match row (provider `?2`) names it on an album whose match is
    /// accepted, or it has no match row and its file's own tags name it. A
    /// guess's recording holds nothing.
    pub(super) RECORDING_ALBUM = "SELECT r.album_id FROM ("
        + (holds_recording!("= ?1", "?2")) + ") r JOIN local_albums ra ON ra.id = r.album_id \
         WHERE " + (owned_album!("ra")) + " ORDER BY r.album_created_at, r.album_id LIMIT 1";
    /// The indexed tracks holding recording `?1` (lowercased) on proof on
    /// album `?3`.
    pub(super) RECORDING_TRACKS = "SELECT r.track_id FROM ("
        + (holds_recording!("= ?1", "?2")) + ") r WHERE r.album_id = ?3 ORDER BY r.track_id";
}
