//! Statements for forgetting an empty album and deciding whether one can be
//! forgotten.

/// Whether album `$album` (a `local_albums` alias) has an unsettled publish
/// journal row touching its retired closure, its closure's tracks (directly or
/// via `replaced_track_id`), or its `files_recycled` bundles.
#[macro_export]
macro_rules! album_publish_unsettled {
    ($album:literal) => {
        concat!(
            "EXISTS ( \
             WITH RECURSIVE fp_closure(id, hops) AS ( \
                 SELECT ",
            $album,
            ".id, 0 \
                 UNION \
                 SELECT fpb.id, fp_closure.hops + 1 FROM local_albums fpb \
                 JOIN fp_closure ON fpb.retired_into_album_id = fp_closure.id \
                 WHERE fp_closure.hops < 8 \
             ) \
             SELECT 1 FROM library_publish_journal fpj \
             WHERE ( \
                 fpj.track_id IN (SELECT fpt.id FROM local_tracks fpt \
                     WHERE fpt.local_album_id IN (SELECT id FROM fp_closure)) \
                 OR EXISTS (SELECT 1 FROM library_publish_replacements fpr \
                     WHERE fpr.journal_id = fpj.id \
                     AND fpr.replaced_track_id IN (SELECT fpt.id FROM local_tracks fpt \
                         WHERE fpt.local_album_id IN (SELECT id FROM fp_closure))) \
                 OR fpj.bundle_id IN (SELECT fpca.id FROM library_catalog_actions fpca \
                     WHERE fpca.local_album_id IN (SELECT id FROM fp_closure) \
                     AND fpca.action_kind = 'files_recycled') \
             ) \
             AND ( \
                 fpj.state NOT IN ('cleaned', 'compensated', 'needs_attention') \
                 OR (fpj.state = 'needs_attention' \
                     AND fpj.bundle_id NOT IN (SELECT bundle_id FROM library_publish_resolutions)) \
             ))"
        )
    };
}

/// Whether album `$album` (a `local_albums` alias) can be forgotten: live, no
/// indexed tracks across its retired closure, no offered recycle-bin put-back,
/// no unsettled publish journal row, and no surviving album's custom edition
/// referencing any track in its closure.
#[macro_export]
macro_rules! album_can_forget {
    ($album:literal) => {
        concat!(
            "(WITH RECURSIVE fc_closure(id, hops) AS ( \
                 SELECT ",
            $album,
            ".id, 0 \
                 UNION \
                 SELECT fcb.id, fc_closure.hops + 1 FROM local_albums fcb \
                 JOIN fc_closure ON fcb.retired_into_album_id = fc_closure.id \
                 WHERE fc_closure.hops < 8 \
             ) \
             SELECT ( \
                 ",
            $album,
            ".retired_into_album_id IS NULL \
                 AND ",
            $album,
            ".has_indexed_track = 0 \
                 AND NOT EXISTS (SELECT 1 FROM local_albums fce \
                     WHERE fce.retired_into_album_id IN (SELECT id FROM fc_closure) \
                     AND fce.id NOT IN (SELECT id FROM fc_closure)) \
                 AND NOT EXISTS (SELECT 1 FROM local_albums fca \
                     WHERE fca.id IN (SELECT id FROM fc_closure) \
                     AND fca.has_indexed_track <> 0) \
                 AND NOT EXISTS (SELECT 1 FROM local_tracks fct \
                     WHERE fct.local_album_id IN (SELECT id FROM fc_closure) \
                     AND fct.availability = 'indexed') \
                 AND NOT (",
            $crate::album_removal_offered!($album),
            ") \
                 AND NOT (",
            $crate::album_publish_unsettled!($album),
            ") \
                 AND NOT EXISTS (SELECT 1 FROM library_custom_edition_tracks fcet \
                     JOIN library_custom_edition_manifests fcem ON fcem.id = fcet.manifest_id \
                     WHERE fcem.local_album_id NOT IN (SELECT id FROM fc_closure) \
                     AND fcet.local_track_id IN (SELECT ftt.id FROM local_tracks ftt \
                         WHERE ftt.local_album_id IN (SELECT id FROM fc_closure))) \
             ))"
        )
    };
}

droppedneedle_kernel::sql! {
    /// Live album row's revisions (`?1`), if live.
    pub(super) LIVE_ALBUM_REVISIONS = "SELECT row_revision, listing_revision \
             FROM local_albums WHERE id = ?1 AND retired_into_album_id IS NULL";
    pub(super) row LiveAlbumRevisions for [LIVE_ALBUM_REVISIONS] {
        row_revision: i64,
        listing_revision: i64,
    }

    /// Recursive album closure over `retired_into_album_id` up to 8 hops from `?1`.
    pub(super) ALBUM_CLOSURE = "WITH RECURSIVE closure(id, hops) AS ( \
             SELECT id, 0 FROM local_albums WHERE id = ?1 \
             UNION \
             SELECT b.id, closure.hops + 1 FROM local_albums b \
             JOIN closure ON b.retired_into_album_id = closure.id \
             WHERE closure.hops < 8) \
             SELECT id FROM closure ORDER BY id";

    /// Whether any album outside closure `?1` (JSON array) retires into an album in `?1`.
    pub(super) HAS_OUTSIDE_RETIRED = "SELECT EXISTS ( \
             SELECT 1 FROM local_albums \
             WHERE retired_into_album_id IN (SELECT value FROM json_each(?1)) \
             AND id NOT IN (SELECT value FROM json_each(?1)))";

    /// Whether any album in closure `?1` still holds an indexed track.
    pub(super) HAS_INDEXED_TRACK = "SELECT ( \
             EXISTS (SELECT 1 FROM local_albums \
                 WHERE id IN (SELECT value FROM json_each(?1)) AND has_indexed_track <> 0) \
             OR EXISTS (SELECT 1 FROM local_tracks \
                 WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
                 AND availability = 'indexed'))";

    /// Whether album `?1` still has a recycle-bin removal that can be put back.
    pub(super) HAS_OFFERED_REMOVAL = "SELECT (" + (crate::album_removal_offered!("a")) + ") \
             FROM local_albums a WHERE a.id = ?1";

    /// All tracks belonging to albums in closure `?1` (JSON array).
    pub(super) CLOSURE_TRACKS = "SELECT id FROM local_tracks \
             WHERE local_album_id IN (SELECT value FROM json_each(?1)) ORDER BY id";

    /// Whether any unsettled publish journal row touches closure albums `?1` or tracks `?2`.
    pub(super) HAS_UNSETTLED_PUBLISH = "SELECT EXISTS ( \
             SELECT 1 FROM library_publish_journal j \
             WHERE ( \
                 j.track_id IN (SELECT value FROM json_each(?2)) \
                 OR EXISTS (SELECT 1 FROM library_publish_replacements r \
                     WHERE r.journal_id = j.id \
                     AND r.replaced_track_id IN (SELECT value FROM json_each(?2))) \
                 OR j.bundle_id IN (SELECT ca.id FROM library_catalog_actions ca \
                     WHERE ca.local_album_id IN (SELECT value FROM json_each(?1)) \
                     AND ca.action_kind = 'files_recycled') \
             ) \
             AND ( \
                 j.state NOT IN ('cleaned', 'compensated', 'needs_attention') \
                 OR (j.state = 'needs_attention' \
                     AND j.bundle_id NOT IN (SELECT bundle_id FROM library_publish_resolutions)) \
             ))";

    /// Whether active contribution drafts, live operation jobs, or running
    /// identify jobs touch closure albums `?1` or tracks `?2` at `?3` (now_ms).
    pub(super) HAS_LIVE_WORK = "SELECT ( \
             EXISTS (SELECT 1 FROM library_contribution_drafts \
                 WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
                 AND state IN ('draft','ready','seeded','verifying','needs_review')) \
             OR EXISTS (SELECT 1 FROM library_management_plan_items p \
                 JOIN library_operation_jobs job ON job.id = p.job_id \
                 WHERE (p.local_album_id IN (SELECT value FROM json_each(?1)) \
                     OR p.local_track_id IN (SELECT value FROM json_each(?2))) \
                 AND " + (crate::jobs::sql::live_job!("?3")) + ") \
             OR EXISTS (SELECT 1 FROM library_operation_work w \
                 JOIN library_operation_jobs job ON job.id = w.job_id \
                 WHERE (w.local_album_id IN (SELECT value FROM json_each(?1)) \
                     OR w.local_track_id IN (SELECT value FROM json_each(?2))) \
                 AND " + (crate::jobs::sql::live_job!("?3")) + ") \
             OR EXISTS (SELECT 1 FROM library_identify_jobs \
                 WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
                 AND state = 'running'))";

    /// Whether any surviving album's custom edition manifest references a track in `?2`.
    pub(super) CUSTOM_EDITION_IN_USE = "SELECT EXISTS ( \
             SELECT 1 FROM library_custom_edition_tracks ct \
             JOIN library_custom_edition_manifests cm ON cm.id = ct.manifest_id \
             WHERE cm.local_album_id NOT IN (SELECT value FROM json_each(?1)) \
             AND ct.local_track_id IN (SELECT value FROM json_each(?2)))";

    /// MusicBrainz release group of album `?1`, if matched and not flagged
    /// `NAMED_GROUP_DIFFERS`.
    pub(super) RELEASE_GROUP_MBID = "SELECT i.release_group_mbid \
             FROM local_album_external_identities i \
             WHERE i.local_album_id = ?1 AND i.provider = 'musicbrainz' \
             AND trim(COALESCE(i.release_group_mbid, '')) <> '' \
             AND NOT " + (crate::named_group_guess!("i.local_album_id")) + " LIMIT 1";

    /// Accepted live sibling copy that album `?1`'s hearts and ratings move to
    /// before `?1` is forgotten (same rule as `repairs/sql.rs` `MARKS_TARGET`).
    pub(super) ACCEPTED_LIVE_SIBLING = "SELECT mty.id \
             FROM local_albums a \
             JOIN local_album_external_identities xi ON xi.local_album_id = a.id \
                 AND xi.provider = 'musicbrainz' \
             JOIN local_albums mty ON mty.id = ("
             + (crate::copy_of_group!("= +lower(xi.release_group_mbid)")) + ") \
             JOIN local_album_external_identities yi ON yi.local_album_id = mty.id \
                 AND yi.provider = 'musicbrainz' \
             WHERE a.id = ?1 AND " + (crate::accepted!("xi")) + " \
             AND mty.id <> a.id AND +mty.has_indexed_track = 1 \
             AND lower(yi.release_group_mbid) = lower(xi.release_group_mbid) \
             AND " + (crate::accepted!("yi")) + " LIMIT 1";

    /// Whether album `?1` holds any album favorite or rating.
    pub(super) HAS_ALBUM_MARKS = "SELECT ( \
             EXISTS (SELECT 1 FROM catalog_user_favorites \
                 WHERE item_kind = 'album' AND item_id = ?1) \
             OR EXISTS (SELECT 1 FROM catalog_user_ratings \
                 WHERE item_kind = 'album' AND item_id = ?1))";

    /// Ratings on album `?1` superseded by the same user's rating on `?2`.
    pub(super) SUPERSEDED_RATINGS = "SELECT x.user_id, x.rating, x.rated_at \
             FROM catalog_user_ratings x WHERE x.item_kind = 'album' AND x.item_id = ?1 \
             AND EXISTS (SELECT 1 FROM catalog_user_ratings y WHERE y.user_id = x.user_id \
                 AND y.item_kind = 'album' AND y.item_id = ?2) ORDER BY x.user_id";
    pub(super) row SupersededRating for [SUPERSEDED_RATINGS] {
        user_id: String,
        rating: i64,
        rated_at: i64,
    }

    /// Identification attempt ids referencing closure albums `?1` or tracks `?2`.
    pub(super) CLOSURE_ATTEMPTS = "SELECT id FROM library_identification_attempts \
             WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
             OR local_track_id IN (SELECT value FROM json_each(?2)) ORDER BY id";

    /// Unlink surviving artist identities from forgotten attempts `?1`.
    pub(super) DETACH_ARTIST_ATTEMPTS = "UPDATE local_artist_external_identities \
             SET attempt_id = NULL WHERE attempt_id IN (SELECT value FROM json_each(?1))";

    /// Delete identification attempts referencing closure albums `?1` or tracks `?2`.
    pub(super) DELETE_ATTEMPTS = "DELETE FROM library_identification_attempts \
             WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
             OR local_track_id IN (SELECT value FROM json_each(?2))";

    pub(super) DELETE_TRACK_MGMT_STATE = "DELETE FROM library_track_management_state \
             WHERE local_track_id IN (SELECT value FROM json_each(?1))";
    pub(super) DETACH_MGMT_BASELINES = "UPDATE library_track_management_state \
             SET baseline_id = NULL \
             WHERE baseline_id IN (SELECT id FROM library_management_baselines \
                 WHERE local_track_id IN (SELECT value FROM json_each(?1)))";
    pub(super) DELETE_BASELINE_BLOB_REFS = "DELETE FROM library_publish_blob_refs \
             WHERE owner_kind IN ('baseline', 'v2_baseline') \
             AND (owner_id IN (SELECT value FROM json_each(?1)) \
                 OR owner_id IN (SELECT id FROM library_management_baselines \
                     WHERE local_track_id IN (SELECT value FROM json_each(?1))))";
    pub(super) DELETE_PUBLISH_BASELINES = "DELETE FROM library_publish_baselines \
             WHERE track_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_PUBLISH_COVER_BASELINES = "DELETE FROM library_publish_cover_baselines \
             WHERE track_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_PUBLISH_SIDECAR_BASELINES = "DELETE FROM library_publish_sidecar_baselines \
             WHERE track_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_MGMT_BASELINES = "DELETE FROM library_management_baselines \
             WHERE local_track_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_MGMT_EXCLUSIONS = "DELETE FROM library_management_exclusions \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_MGMT_OVERRIDES = "DELETE FROM library_management_overrides \
             WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
             OR local_track_id IN (SELECT value FROM json_each(?2))";
    pub(super) DELETE_MGMT_PLAN_ITEMS = "DELETE FROM library_management_plan_items \
             WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
             OR local_track_id IN (SELECT value FROM json_each(?2))";
    pub(super) DELETE_OPERATION_WORK = "DELETE FROM library_operation_work \
             WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
             OR local_track_id IN (SELECT value FROM json_each(?2))";
    pub(super) DELETE_REPAIR_FINDINGS = "DELETE FROM library_identity_repair_findings \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_REIDENT_SNAPSHOTS = "DELETE FROM library_reidentification_snapshots \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_CONTRIBUTION_DRAFTS = "DELETE FROM library_contribution_drafts \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_FINGERPRINT_OUTCOMES = "DELETE FROM library_audio_fingerprint_outcomes \
             WHERE local_track_id IN (SELECT value FROM json_each(?1))";
    pub(super) DETACH_SCAN_INVENTORY = "UPDATE library_scan_inventory \
             SET local_track_id = NULL \
             WHERE local_track_id IN (SELECT value FROM json_each(?1))";

    /// Keep catalog action rows that also reference a surviving artist, album,
    /// or track, clearing only the forgotten album/track references.
    pub(super) DETACH_SHARED_CATALOG_ACTIONS = "UPDATE library_catalog_actions \
             SET local_album_id = CASE WHEN local_album_id IN (SELECT value FROM json_each(?1)) \
                     THEN NULL ELSE local_album_id END, \
                 local_track_id = CASE WHEN local_track_id IN (SELECT value FROM json_each(?2)) \
                     THEN NULL ELSE local_track_id END \
             WHERE (local_album_id IN (SELECT value FROM json_each(?1)) \
                 OR local_track_id IN (SELECT value FROM json_each(?2))) \
             AND (local_artist_id IS NOT NULL \
                 OR (local_album_id IS NOT NULL \
                     AND local_album_id NOT IN (SELECT value FROM json_each(?1))) \
                 OR (local_track_id IS NOT NULL \
                     AND local_track_id NOT IN (SELECT value FROM json_each(?2))))";

    /// Delete remaining catalog action rows scoped only to forgotten albums/tracks.
    pub(super) DELETE_CATALOG_ACTIONS = "DELETE FROM library_catalog_actions \
             WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
             OR local_track_id IN (SELECT value FROM json_each(?2))";

    /// Cross-area: keep plays, unlinked from forgotten tracks and albums.
    pub(super) DETACH_PLAY_HISTORY_TRACKS = "UPDATE library_play_history \
             SET local_track_id = NULL \
             WHERE local_track_id IN (SELECT value FROM json_each(?1))";
    pub(super) DETACH_PLAY_HISTORY_ALBUMS = "UPDATE library_play_history \
             SET local_album_id = NULL \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";

    /// Cross-area: unlink local-only playlist entries from forgotten tracks `?1`.
    pub(super) UNLINK_LOCAL_PLAYLIST_TRACKS = "UPDATE catalog_playlist_tracks \
             SET library_file_id = NULL, source_type = '', track_source_id = NULL, \
                 available_sources = '[]' \
             WHERE id IN ( \
               SELECT id FROM catalog_playlist_tracks \
               WHERE source_type = 'local' AND library_file_id IS NOT NULL \
                 AND library_file_id IN (SELECT value FROM json_each(?1)) \
               UNION \
               SELECT id FROM catalog_playlist_tracks \
               WHERE source_type = 'local' AND track_source_id IS NOT NULL \
                 AND track_source_id IN (SELECT value FROM json_each(?1)) \
             )";

    /// Cross-area: unlink hybrid playlist entries from forgotten local tracks `?1`.
    pub(super) UNLINK_HYBRID_PLAYLIST_TRACKS = "UPDATE catalog_playlist_tracks \
             SET library_file_id = NULL, \
                 available_sources = CASE WHEN json_valid(available_sources) THEN \
                     COALESCE((SELECT json_group_array(value) FROM json_each(available_sources) \
                         WHERE value <> 'local'), '[]') \
                     ELSE available_sources END \
             WHERE source_type NOT IN ('', 'local') \
             AND library_file_id IN (SELECT value FROM json_each(?1))";

    /// Cross-area: replace forgotten local album ids (`?1`) in playlist entries
    /// with the album's MusicBrainz release group (`?2`, or NULL).
    pub(super) REWRITE_PLAYLIST_ALBUM_IDS = "UPDATE catalog_playlist_tracks \
             SET album_id = ?2 \
             WHERE album_id IN (SELECT value FROM json_each(?1))";

    /// Cross-area: clear playlist entry cover URLs pointing at forgotten albums (`?1`).
    pub(super) CLEAR_PLAYLIST_ALBUM_COVERS = "UPDATE catalog_playlist_tracks \
             SET cover_url = NULL \
             WHERE rowid IN ( \
               SELECT t.rowid FROM json_each(?1) a \
               JOIN catalog_playlist_tracks t INDEXED BY idx_catalog_playlist_tracks_local_cover \
                 ON t.cover_url IS NOT NULL \
                AND substr(t.cover_url, 1, 23) = '/api/v3/library/albums/' \
                AND t.cover_url >= '/api/v3/library/albums/' || a.value || '/' \
                AND t.cover_url <  '/api/v3/library/albums/' || a.value || '0' \
             )";

    /// Cross-area: remove remaining favorites and ratings on forgotten albums `?1` / tracks `?2`.
    pub(super) DELETE_FAVORITES = "DELETE FROM catalog_user_favorites \
             WHERE (item_kind = 'album' AND item_id IN (SELECT value FROM json_each(?1))) \
             OR (item_kind = 'track' AND item_id IN (SELECT value FROM json_each(?2)))";
    pub(super) DELETE_RATINGS = "DELETE FROM catalog_user_ratings \
             WHERE (item_kind = 'album' AND item_id IN (SELECT value FROM json_each(?1))) \
             OR (item_kind = 'track' AND item_id IN (SELECT value FROM json_each(?2)))";

    /// Core track and album row deletions.
    pub(super) DELETE_TRACK_ALIASES = "DELETE FROM local_track_aliases \
             WHERE local_track_id IN (SELECT value FROM json_each(?1)) \
             OR alias IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_TRACK_ARTISTS = "DELETE FROM local_track_artists \
             WHERE local_track_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_TRACKS = "DELETE FROM local_tracks \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_ALBUM_ALIASES = "DELETE FROM local_album_aliases \
             WHERE local_album_id IN (SELECT value FROM json_each(?1)) \
             OR alias IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_ALBUM_ARTISTS = "DELETE FROM local_album_artists \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_ALBUM_ARTWORK = "DELETE FROM local_album_artwork \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    pub(super) DETACH_RETIRED_LINKS = "UPDATE local_albums \
             SET retired_into_album_id = NULL \
             WHERE id IN (SELECT value FROM json_each(?1))";
    pub(super) DELETE_ALBUMS = "DELETE FROM local_albums \
             WHERE id IN (SELECT value FROM json_each(?1))";
}
