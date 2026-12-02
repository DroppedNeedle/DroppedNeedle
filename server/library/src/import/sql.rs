//! The SQL of the import module.

droppedneedle_kernel::sql! {
    pub(super) PLANNED_TRACK_ID = "SELECT id, local_album_id, availability FROM local_tracks \
                 WHERE root_id = ?1 AND relative_path = ?2";
    /// The indexed tracks among the JSON array of ids `?1`, with their files.
    pub(super) INDEXED_COPIES = "SELECT id, root_id, relative_path FROM local_tracks \
                     WHERE id IN (SELECT value FROM json_each(?1)) AND availability = 'indexed'";
    /// One track `INDEXED_COPIES` reads.
    pub(super) row IndexedCopy for [INDEXED_COPIES] {
        id: String,
        root_id: String,
        relative_path: String,
    }
    /// Whether an indexed track already sits directly in folder `?2` (empty,
    /// or ending in `/`) of library folder `?1`.
    pub(super) FOLDER_HAS_OTHER_ALBUM = "SELECT EXISTS (SELECT 1 FROM local_tracks \
                 WHERE root_id = ?1 AND relative_path >= ?2 AND relative_path < ?2 || char(1114111) \
                 AND instr(substr(relative_path, length(?2) + 1), '/') = 0 \
                 AND +availability = 'indexed')";
    /// Release temporary operation blob references held for an import bundle
    /// once the publish settles.
    pub(super) DROP_IMPORT_BLOB_REFS = "DELETE FROM library_publish_blob_refs \
                 WHERE owner_kind = 'operation' AND owner_id = ?1";
}
