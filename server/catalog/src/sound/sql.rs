//! Static `sql!` statements for the Sound Hub and Queue DJs.
//!
//! Never reads raw sound vectors directly (all acoustic queries go through
//! `droppedneedle_library::sound::SoundSearch`). Every read touching
//! `local_albums` / `local_tracks` / `local_artists` is a [`MineRule`] family
//! so the caller's library view is enforced inside SQLite.

use droppedneedle_kernel::db::time::Millis;

use crate::discover::listening::band_links::{BandLinkKind, LinkDirection};
use crate::local::sql::{ALBUM_RELEASE_YEAR, musicbrainz, owned_album, track_codec};
use crate::local::view::sql::MineRule;

droppedneedle_kernel::sql! {
    /// Album metadata for a bounded list of local album ids (`?1` JSON array),
    /// filtered by the caller's [`MineRule`] view.
    family SOUND_ALBUMS_BY_IDS = sound_albums_by_ids;
    pub(super) row SoundAlbumRow for family [sound_albums_by_ids] {
        album_id: String,
        title: String,
        artist_name: String,
        artist_id: String,
        year: Option<i64>,
        track_count: i64,
        release_group_mbid: Option<String>,
        cover_available: bool,
    }

    /// Playable track metadata for a bounded list of local track ids (`?1` JSON
    /// array), filtered by the caller's [`MineRule`] view.
    family SOUND_TRACKS_BY_IDS = sound_tracks_by_ids;
    pub(super) row SoundTrackRow for family [sound_tracks_by_ids] {
        track_id: String,
        album_id: String,
        artist_id: Option<String>,
        title: String,
        artist_name: String,
        album_title: Option<String>,
        duration_seconds: Option<f64>,
        track_number: i64,
        disc_number: i64,
        format: String,
        bit_rate: Option<i64>,
        sample_rate: Option<i64>,
        bit_depth: Option<i64>,
        channels: Option<i64>,
        release_group_mbid: Option<String>,
        cover_available: bool,
    }

    /// Bounded play-history lookup for Deep Cut DJ over `<= 250` candidate track
    /// ids (`?2` JSON array) for user `?1`, driven by `idx_play_history_user_track`.
    pub(super) TRACK_PLAY_STATS = "SELECT q.value AS track_id, \
         COUNT(h.played_at) AS play_count, \
         MAX(h.played_at) AS last_played_at \
         FROM json_each(?2) q \
         LEFT JOIN library_play_history h INDEXED BY idx_play_history_user_track \
           ON h.user_id = ?1 AND h.local_track_id = q.value \
         GROUP BY q.value";
    pub(super) row TrackPlayStatRow for [TRACK_PLAY_STATS] {
        track_id: String,
        play_count: i64,
        last_played_at: Option<Millis>,
    }

    /// Bounded PK-indexed check for tracks among `?3` (JSON array) that user `?1`
    /// rated strictly below `?2` stars.
    pub(super) TRACK_RATINGS_BELOW = "SELECT item_id \
         FROM catalog_user_ratings \
         WHERE user_id = ?1 AND item_kind = 'track' AND rating < ?2 \
           AND item_id IN (SELECT value FROM json_each(?3))";

    /// Kept MusicBrainz band links for a bounded set of lowercased artist MBIDs
    /// (`?1` JSON array), PK-indexed on `(artist_mbid, ...)`.
    pub(super) BAND_LINKS_FOR_ARTISTS = "SELECT artist_mbid, linked_mbid, linked_name, kind, \
         direction, ended \
         FROM catalog_band_links \
         WHERE artist_mbid IN (SELECT value FROM json_each(?1)) \
         ORDER BY artist_mbid, position";
    pub(super) row BandLinkRow for [BAND_LINKS_FOR_ARTISTS] {
        artist_mbid: String,
        linked_mbid: String,
        linked_name: String,
        kind: BandLinkKind,
        direction: LinkDirection,
        ended: bool,
    }

    /// Kept ListenBrainz Labs similar artists for artist `?1` (lowercased MBID),
    /// PK-indexed on `(artist_mbid, source, rank)`.
    pub(super) ARTIST_NEIGHBOURS = "SELECT neighbour_mbid, neighbour_name, score \
         FROM catalog_artist_neighbours \
         WHERE artist_mbid = ?1 \
         ORDER BY rank LIMIT ?2";
    pub(super) row ArtistNeighbourRow for [ARTIST_NEIGHBOURS] {
        neighbour_mbid: String,
        neighbour_name: Option<String>,
        score: f64,
    }

    /// Albums explicitly removed by user `?1` (`idx_library_user_albums_removed`),
    /// excluded from Scout Tier 3 for Whole-mode users.
    pub(super) USER_REMOVED_ALBUMS = "SELECT local_album_id \
         FROM library_user_albums \
         WHERE user_id = ?1 AND state = 'removed'";
    /// Caller `?1`'s ratings (with numeric value) for a bounded list of track
    /// ids (`?2` JSON array), PK-indexed on `(user_id, item_kind, item_id)`.
    pub(super) TRACK_RATINGS_FOR_IDS = "SELECT item_id, rating \
         FROM catalog_user_ratings \
         WHERE user_id = ?1 AND item_kind = 'track' \
           AND item_id IN (SELECT value FROM json_each(?2))";
    pub(super) row TrackRatingRow for [TRACK_RATINGS_FOR_IDS] {
        item_id: String,
        rating: i64,
    }

    /// Mean measured DR score per album across live indexed tracks whose
    /// measurement matches their current `stat_revision` (Mastering DR Atlas lens).
    pub(super) ALBUM_DR_SCORES = "SELECT t.local_album_id AS album_id, AVG(m.dr_score) AS mean_dr \
         FROM library_loudness_measurements m \
         JOIN local_tracks t ON t.id = m.local_track_id AND t.stat_revision = m.stat_revision \
         WHERE m.outcome = 'measured' AND m.dr_score IS NOT NULL AND +t.availability = 'indexed' \
         GROUP BY t.local_album_id";
    pub(super) row AlbumDrRow for [ALBUM_DR_SCORES] {
        album_id: String,
        mean_dr: f64,
    }

    /// Caller `?1`'s strictly private album play counts and last-played timestamps
    /// (`S2-5`), PK-covered on `library_user_album_plays (user_id, local_album_id)`.
    pub(super) USER_ALBUM_PLAYS = "SELECT local_album_id AS album_id, plays, last_played_at \
         FROM library_user_album_plays WHERE user_id = ?1";
    pub(super) row UserAlbumPlayRow for [USER_ALBUM_PLAYS] {
        album_id: String,
        plays: i64,
        last_played_at: Option<Millis>,
    }

    /// Bounded loudness lookup for `?1` (JSON array of track ids): measured
    /// loudness blocks (for current `stat_revision`) + fallback ReplayGain track gain.
    pub(super) TRACK_LOUDNESS_BY_IDS = "SELECT t.id AS track_id, \
         t.replaygain_track_gain AS track_gain, \
         m.blocks AS measured_blocks \
         FROM json_each(?1) q \
         JOIN local_tracks t ON t.id = q.value AND +t.availability = 'indexed' \
         LEFT JOIN library_loudness_measurements m \
           ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
           AND m.outcome = 'measured'";
    pub(super) row TrackLoudnessRow for [TRACK_LOUDNESS_BY_IDS] {
        track_id: String,
        track_gain: Option<f64>,
        measured_blocks: Option<Vec<u8>>,
    }

    /// Track ids in user `?1`'s live Jam (`?2` = now_ms) or readable playlists
    /// owned by others: candidate extra tracks for restricted users passed to
    /// canonical `may_play_on`.
    pub(super) RESTRICTED_EXTRA_CANDIDATES = "SELECT DISTINCT tid FROM ( \
         SELECT s.track_id AS tid \
         FROM catalog_jam_people jp \
         JOIN catalog_jams jj ON jj.id = jp.jam_id AND jj.expires_at > ?2 \
         JOIN catalog_jam_songs s ON s.jam_id = jj.id AND s.place IS NOT NULL \
         WHERE jp.user_id = ?1 AND jp.state = 'joined' AND s.track_id IS NOT NULL \
         UNION \
         SELECT pt.library_file_id AS tid \
         FROM catalog_playlists p \
         JOIN catalog_playlist_tracks pt ON pt.playlist_id = p.id \
         WHERE pt.library_file_id IS NOT NULL \
           AND COALESCE(p.user_id, '') <> ?1 \
           AND (p.is_public = 1 OR EXISTS ( \
               SELECT 1 FROM catalog_playlist_members pm \
               WHERE pm.playlist_id = p.id AND pm.user_id = ?1)))";

    /// Distinct track ids user `?1` has ever played (`idx_play_history_user_track`),
    /// used when `JourneyBias::Unplayed` is requested.
    pub(super) USER_PLAYED_TRACK_IDS = "SELECT DISTINCT local_track_id \
         FROM library_play_history INDEXED BY idx_play_history_user_track \
         WHERE user_id = ?1 AND local_track_id IS NOT NULL";

    /// Sibling live indexed copies sharing `recording_mbid` with any track in
    /// `?1` (JSON array), filtered by caller's [`MineRule`] view, with codec,
    /// album/artist identity (for caller invariant checks), and mastering forensics.
    family MASTERING_COPY_CANDIDATES = mastering_copy_candidates;
    pub(super) row MasteringCopyRow for family [mastering_copy_candidates] {
        requested_track_id: String,
        candidate_track_id: String,
        local_album_id: String,
        release_group_mbid: Option<String>,
        artist_mbid: Option<String>,
        format: String,
        bit_depth: Option<i64>,
        sample_rate: Option<i64>,
        measurement_outcome: Option<String>,
        dr_score: Option<f64>,
        transcode_verdict: Option<String>,
        flac_md5_status: Option<String>,
        bit_depth_padded: Option<i64>,
    }

    /// Songs explicitly removed one by one by user `?1`
    /// (`idx_library_user_track_marks_single`), excluded from Scout Tier 3.
    pub(super) USER_REMOVED_SONGS = "SELECT local_track_id \
         FROM library_user_track_marks \
         WHERE user_id = ?1 AND state = 'removed' AND by_album = 0";
}

/// `SOUND_ALBUMS_BY_IDS`.
pub(super) fn sound_albums_by_ids(rule: MineRule) -> String {
    rule.text(format!(
        "SELECT a.id AS album_id, a.title AS title, \
         COALESCE(an.display_name, a.album_artist_name, '') AS artist_name, \
         a.album_artist_id AS artist_id, \
         COALESCE({ALBUM_RELEASE_YEAR}, a.year) AS year, \
         {} AS track_count, \
         ae.release_group_mbid AS release_group_mbid, \
         COALESCE(w.source IN ('folder','embedded','manual'), 0) AS cover_available \
         FROM local_albums a \
         LEFT JOIN local_artists an ON an.id = a.album_artist_id \
         LEFT JOIN local_album_external_identities ae \
           ON ae.local_album_id = a.id AND {} \
         LEFT JOIN local_album_artwork w ON w.local_album_id = a.id \
         WHERE a.id IN (SELECT value FROM json_each(?1)) AND {}{}",
        rule.walk().album_tracks("a"),
        musicbrainz!("ae"),
        owned_album!("a"),
        rule.on("a", "id")
    ))
}

/// `MASTERING_COPY_CANDIDATES`.
pub(super) fn mastering_copy_candidates(rule: MineRule) -> String {
    rule.text(format!(
        "WITH seeds AS MATERIALIZED ( \
             SELECT q.value AS requested_track_id, r.recording_mbid AS rec \
             FROM json_each(?1) q \
             JOIN library_track_recordings r ON r.local_track_id = q.value \
             WHERE r.recording_mbid IS NOT NULL AND r.recording_mbid <> '' \
         ) \
         SELECT s.requested_track_id, \
                t.id AS candidate_track_id, \
                t.local_album_id AS local_album_id, \
                ae.release_group_mbid AS release_group_mbid, \
                COALESCE(ar_t.provider_artist_id, ar_a.provider_artist_id) AS artist_mbid, \
                COALESCE(LOWER({}), '') AS format, \
                t.bit_depth AS bit_depth, \
                t.sample_rate AS sample_rate, \
                m.outcome AS measurement_outcome, \
                m.dr_score AS dr_score, \
                m.transcode_verdict AS transcode_verdict, \
                m.flac_md5_status AS flac_md5_status, \
                m.bit_depth_padded AS bit_depth_padded \
         FROM seeds s \
         JOIN library_track_recordings r2 ON r2.recording_mbid = s.rec \
         JOIN local_tracks t ON t.id = r2.local_track_id AND +t.availability = 'indexed' \
         JOIN local_albums a ON a.id = t.local_album_id \
         LEFT JOIN local_album_external_identities ae \
           ON ae.local_album_id = a.id AND {} \
         LEFT JOIN local_track_artists ta ON ta.local_track_id = t.id AND ta.position = 0 \
         LEFT JOIN local_artist_external_identities ar_t \
           ON ar_t.local_artist_id = ta.local_artist_id AND ar_t.provider = 'musicbrainz' \
         LEFT JOIN local_artist_external_identities ar_a \
           ON ar_a.local_artist_id = a.album_artist_id AND ar_a.provider = 'musicbrainz' \
         LEFT JOIN library_loudness_measurements m \
           ON m.local_track_id = t.id AND m.stat_revision = t.stat_revision \
         WHERE {}{}",
        track_codec!("t"),
        musicbrainz!("ae"),
        owned_album!("a"),
        rule.on_track("t")
    ))
}

/// `SOUND_TRACKS_BY_IDS`.
pub(super) fn sound_tracks_by_ids(rule: MineRule) -> String {
    rule.text(format!(
        "SELECT t.id AS track_id, t.local_album_id AS album_id, \
         ta.local_artist_id AS artist_id, \
         t.title AS title, \
         COALESCE(NULLIF(t.artist_name, ''), t.album_artist_name, '') AS artist_name, \
         t.album_title AS album_title, \
         t.duration_seconds AS duration_seconds, \
         t.track_number AS track_number, \
         t.disc_number AS disc_number, \
         COALESCE(LOWER({}), '') AS format, \
         t.bit_rate AS bit_rate, \
         t.sample_rate AS sample_rate, \
         t.bit_depth AS bit_depth, \
         t.channels AS channels, \
         ae.release_group_mbid AS release_group_mbid, \
         COALESCE(w.source IN ('folder','embedded','manual'), 0) AS cover_available \
         FROM local_tracks t \
         JOIN local_albums a ON a.id = t.local_album_id \
         LEFT JOIN local_track_artists ta ON ta.local_track_id = t.id AND ta.position = 0 \
         LEFT JOIN local_album_external_identities ae \
           ON ae.local_album_id = a.id AND {} \
         LEFT JOIN local_album_artwork w ON w.local_album_id = a.id \
         WHERE t.id IN (SELECT value FROM json_each(?1)) \
           AND t.availability = 'indexed' AND {}{}",
        track_codec!("t"),
        musicbrainz!("ae"),
        owned_album!("a"),
        rule.on_track("t")
    ))
}
