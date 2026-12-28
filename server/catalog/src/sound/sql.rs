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
}

/// `SOUND_ALBUMS_BY_IDS`.
pub(super) fn sound_albums_by_ids(rule: MineRule) -> String {
    rule.text(format!(
        "SELECT a.id AS album_id, a.title AS title, \
         COALESCE(an.display_name, a.album_artist_name, '') AS artist_name, \
         a.album_artist_id AS artist_id, \
         COALESCE({ALBUM_RELEASE_YEAR}, a.year) AS year, \
         a.indexed_track_count AS track_count, \
         ae.release_group_mbid AS release_group_mbid, \
         COALESCE(w.source IN ('folder','embedded','manual'), 0) AS cover_available \
         FROM local_albums a \
         LEFT JOIN local_artists an ON an.id = a.album_artist_id \
         LEFT JOIN local_album_external_identities ae \
           ON ae.local_album_id = a.id AND {} \
         LEFT JOIN local_album_artwork w ON w.local_album_id = a.id \
         WHERE a.id IN (SELECT value FROM json_each(?1)) AND {}{}",
        musicbrainz!("ae"),
        owned_album!("a"),
        rule.on("a", "id")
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
        rule.on("a", "id")
    ))
}
