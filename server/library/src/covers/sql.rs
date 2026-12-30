//! SQL statements for the curator cover picker (`ArtworkSource::Manual`).
//!
//! Kept in its own module so `scan/sql.rs` stays within its monolith line
//! budget and every folder-sharing lookup uses the `(root_id, relative_path)`
//! index without scanning 100k tracks.

droppedneedle_kernel::sql! {
    /// Live album identity, folded title, and current artwork row.
    pub(super) ALBUM_COVER_CONTEXT = "SELECT a.id AS album_id, a.title_folded AS title_folded, \
        ae.release_mbid AS release_mbid, ae.release_group_mbid AS release_group_mbid, \
        w.source AS art_source, w.source_locator AS art_locator, \
        w.content_hash AS art_content_hash, w.version AS art_version \
        FROM local_albums a \
        LEFT JOIN local_album_external_identities ae \
          ON ae.local_album_id = a.id AND ae.provider = 'musicbrainz' \
        LEFT JOIN local_album_artwork w ON w.local_album_id = a.id \
        WHERE a.id = ?1 AND a.retired_into_album_id IS NULL";

    pub(super) row AlbumCoverContextRow for [ALBUM_COVER_CONTEXT] {
        album_id: String,
        title_folded: String,
        release_mbid: Option<String>,
        release_group_mbid: Option<String>,
        art_source: Option<String>,
        art_locator: Option<String>,
        art_content_hash: Option<String>,
        art_version: Option<i64>,
    }

    /// Indexed tracks of one live album in disc/track order.
    pub(super) ALBUM_INDEXED_TRACKS = "SELECT t.id AS id, t.title AS title, \
        t.disc_number AS disc_number, t.track_number AS track_number, \
        t.root_id AS root_id, t.file_path AS file_path, t.relative_path AS relative_path, \
        t.stat_revision AS stat_revision, t.file_size_bytes AS file_size_bytes \
        FROM local_tracks t \
        WHERE t.local_album_id = ?1 AND t.availability = 'indexed' \
        ORDER BY t.disc_number, t.track_number, t.id";

    pub(super) row AlbumIndexedTrackRow for [ALBUM_INDEXED_TRACKS] {
        id: String,
        title: String,
        disc_number: Option<i64>,
        track_number: Option<i64>,
        root_id: String,
        file_path: String,
        relative_path: String,
        stat_revision: String,
        file_size_bytes: i64,
    }

    /// True when any other live album with a different folded title holds an
    /// indexed track directly in `dir_rel` or one of its direct subfolders,
    /// using the `(root_id, relative_path)` index range scan.
    pub(super) DIR_HAS_OTHER_ALBUM = "SELECT EXISTS ( \
        SELECT 1 FROM local_tracks t \
        JOIN local_albums a ON a.id = t.local_album_id \
        WHERE t.root_id = ?1 AND t.availability = 'indexed' \
          AND t.relative_path > ?2 || '/' AND t.relative_path < ?2 || '0' \
          AND a.retired_into_album_id IS NULL \
          AND a.title_folded <> ?3 \
          AND substr(t.relative_path, length(?2) + 2) NOT LIKE '%/%/%' \
    )";

    /// Root-level counterpart of [`DIR_HAS_OTHER_ALBUM`] when tracks sit
    /// directly in the library root (`dir_rel` is empty), using
    /// `idx_local_tracks_root_depth` directly.
    pub(super) DIR_ROOT_HAS_OTHER_ALBUM = "SELECT EXISTS ( \
        SELECT 1 FROM local_tracks t \
        JOIN local_albums a ON a.id = t.local_album_id \
        WHERE t.root_id = ?1 AND t.availability = 'indexed' \
          AND a.retired_into_album_id IS NULL \
          AND a.title_folded <> ?2 \
          AND (length(t.relative_path) - length(replace(t.relative_path, '/', ''))) IN (0, 1) \
    )";

    /// True when a live (non-retired) album exists for `?1`.
    pub(super) LIVE_ALBUM_EXISTS = "SELECT EXISTS ( \
        SELECT 1 FROM local_albums WHERE id = ?1 AND retired_into_album_id IS NULL \
    )";

    /// Upsert a curator-chosen manual cover row, bumping `version` strictly
    /// above both the prior artwork version and `local_album_artwork_checks.art_version`
    /// whenever switching source or changing bytes.
    pub(super) SET_MANUAL_ARTWORK = "INSERT INTO local_album_artwork \
        (local_album_id, source, source_locator, content_hash, updated_at, version) \
        SELECT ?1, 'manual', ?2, ?3, ?4, \
            COALESCE((SELECT art_version FROM local_album_artwork_checks \
                WHERE local_album_id = ?1), 0) + 1 \
        WHERE EXISTS (SELECT 1 FROM local_albums WHERE id = ?1 AND retired_into_album_id IS NULL) \
        ON CONFLICT(local_album_id) DO UPDATE SET \
            source = 'manual', \
            source_locator = excluded.source_locator, \
            cover_url = NULL, \
            version = CASE \
                WHEN source = 'manual' AND content_hash IS excluded.content_hash THEN version \
                ELSE MAX(version + 1, excluded.version) \
            END, \
            content_hash = excluded.content_hash, \
            updated_at = excluded.updated_at, \
            row_revision = row_revision + 1";

    /// Record the current artwork version high-water mark so deleting a manual
    /// cover and re-sweeping automatic art never moves versions backwards.
    pub(super) BUMP_ARTWORK_CHECK_VERSION = "INSERT INTO local_album_artwork_checks \
        (local_album_id, signature, checked_at, art_version) \
        SELECT ?1, '', ?2, COALESCE((SELECT version FROM local_album_artwork \
            WHERE local_album_id = ?1), 0) \
        WHERE EXISTS (SELECT 1 FROM local_albums WHERE id = ?1) \
        ON CONFLICT(local_album_id) DO UPDATE SET \
            art_version = MAX(art_version, excluded.art_version)";

    /// Remove a manual cover row while leaving non-manual rows untouched.
    pub(super) DELETE_MANUAL_ARTWORK = "DELETE FROM local_album_artwork \
        WHERE local_album_id = ?1 AND source = 'manual'";

    /// Brief current artwork row state for mutation and resweep responses.
    pub(crate) ARTWORK_ROW_BRIEF = "SELECT source, content_hash, version \
        FROM local_album_artwork WHERE local_album_id = ?1";

    pub(crate) row ArtworkRowBrief for [ARTWORK_ROW_BRIEF] {
        source: String,
        content_hash: Option<String>,
        version: i64,
    }

    /// Distinct SHA-256 hashes still referenced by live manual artwork rows.
    pub(super) ALL_MANUAL_COVER_HASHES = "SELECT DISTINCT content_hash \
        FROM local_album_artwork \
        WHERE source = 'manual' AND content_hash IS NOT NULL";
}
