//! Statements owned by the catalog metadata library reads: track ISRC
//! lookups for external playlist handoff.

use droppedneedle_kernel::db::statement::ListLen;

droppedneedle_kernel::sql! {
    /// One ISRC of each asked track whose tags carry any.
    family TRACK_ISRCS = track_isrcs_in;
    /// One track's ISRC.
    pub(crate) row TrackIsrcRow for family [track_isrcs_in] {
        local_track_id: String,
        isrc: String,
    }
}

/// The lowest ISRC of each of `ids` tracks whose tags carry any, by the
/// primary key of `local_track_isrcs`.
pub(crate) fn track_isrcs_in(ids: ListLen) -> String {
    format!(
        "SELECT local_track_id, MIN(isrc) AS isrc FROM local_track_isrcs \
         WHERE local_track_id IN ({}) GROUP BY local_track_id",
        ids.marks()
    )
}
