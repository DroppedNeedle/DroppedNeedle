#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_library::current_track;

droppedneedle_kernel::sql! {
    pub(super) TRACK_IDS = "SELECT q.value AS requested, (" + (current_track!("q.value")) + ") AS current_id FROM json_each(?1) q";
    pub(super) row TrackIds for [TRACK_IDS] { requested: String, current_id: String, }
    pub(super) REVISION = "SELECT COALESCE((SELECT revision FROM catalog_saved_queue_revisions WHERE user_id = ?1), 0)";
    pub(super) ADVANCE = "INSERT INTO catalog_saved_queue_revisions (user_id, revision) VALUES (?1, 1) \
        ON CONFLICT(user_id) DO UPDATE SET revision = revision + 1";
    /// List only the names and sizes of this person's queues.
    pub(super) LIST = "SELECT id, name, track_count, revision FROM catalog_saved_queues \
        WHERE user_id = ?1 ORDER BY name COLLATE NOCASE, id";
    pub(super) row Summary for [LIST] { id: String, name: String, track_count: usize, revision: i64, }
    /// Read a snapshot for restore or to recognise a repeated save.
    pub(super) ONE = "SELECT name, track_count, position, revision, digest FROM catalog_saved_queues
        WHERE user_id = ?1 AND id = ?2";
    pub(super) row Stored for [ONE] {
        name: String, track_count: usize, position: String, revision: i64, digest: Vec<u8>,
    }
    pub(super) CHUNKS = "SELECT entries FROM catalog_saved_queue_chunks
        WHERE user_id = ?1 AND queue_id = ?2 AND chunk BETWEEN ?3 AND ?4 ORDER BY chunk";
    pub(super) ADD_CHUNK = "INSERT INTO catalog_saved_queue_chunks (user_id, queue_id, chunk, entries)
        VALUES (?1, ?2, ?3, ?4)";
    /// The maximum applies to each person's queues.
    pub(super) COUNT = "SELECT COUNT(*) FROM catalog_saved_queues WHERE user_id = ?1";
    pub(super) INSERT = "INSERT INTO catalog_saved_queues (user_id, id, name, track_count, revision, position, digest) \
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";
    pub(super) EXISTS = "SELECT EXISTS(SELECT 1 FROM catalog_saved_queues WHERE user_id = ?1 AND id = ?2)";
    pub(super) DELETE = "DELETE FROM catalog_saved_queues WHERE user_id = ?1 AND id = ?2";
}
