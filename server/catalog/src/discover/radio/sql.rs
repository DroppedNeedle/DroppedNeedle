//! Radio's reads of the person's library: owned, indexed tracks with their
//! MusicBrainz ids, by artist, album or id. Each keeps what the listener's
//! library shows ([`MineRule`]).

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::{not_yet_identified, recording_mbid};

use crate::local::sql::track_codec;
use crate::local::view::sql::MineRule;

droppedneedle_kernel::sql! {
    /// Candidate indexed track ids whose track artist, album artist, or
    /// embedded MusicBrainz artist tags match an id in materialized CTE
    /// `wanted(mbid)`. Driving every arm from `wanted w CROSS JOIN ... = w.mbid`
    /// hits the expression indexes (`idx_local_artist_identity_provider_lower`,
    /// `idx_local_tracks_embedded_artist_lower`, and
    /// `idx_local_tracks_embedded_album_artist_lower`) in every `stat1` mode.
    pub(in crate::discover) fragment ARTIST_MBID_CANDIDATES = "SELECT t.id \
         FROM wanted w \
         CROSS JOIN local_artist_external_identities ae \
             ON +ae.provider = 'musicbrainz' AND lower(ae.provider_artist_id) = w.mbid \
         CROSS JOIN local_track_artists ta ON ta.local_artist_id = ae.local_artist_id \
             AND ta.position = 0 \
         CROSS JOIN local_tracks t ON t.id = ta.local_track_id \
         WHERE +t.availability = 'indexed' \
         UNION \
         SELECT t.id \
         FROM wanted w \
         CROSS JOIN local_artist_external_identities ae \
             ON +ae.provider = 'musicbrainz' AND lower(ae.provider_artist_id) = w.mbid \
         CROSS JOIN local_albums a ON a.album_artist_id = ae.local_artist_id \
         CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
             ON t.local_album_id = a.id \
         WHERE +a.retired_into_album_id IS NULL \
           AND t.availability = 'indexed' \
         UNION \
         SELECT t.id \
         FROM wanted w \
         CROSS JOIN local_tracks t \
             ON t.embedded_artist_mbid IS NOT NULL \
            AND lower(t.embedded_artist_mbid) = w.mbid \
         WHERE +t.availability = 'indexed' \
         UNION \
         SELECT t.id \
         FROM wanted w \
         CROSS JOIN local_tracks t \
             ON t.embedded_album_artist_mbid IS NOT NULL \
            AND lower(t.embedded_album_artist_mbid) = w.mbid \
         WHERE +t.availability = 'indexed'";
    /// The columns radio reads from [`RADIO_TRACK_SELECT`].
    fragment RADIO_TRACK_COLUMNS = "SELECT id, title, artist_name, album_title, file_format, \
         duration_seconds, recording_mbid, artist_mbid, album_artist_mbid, release_group_mbid, \
         local_album_id ";
    /// Owned, indexed tracks with their MusicBrainz ids. The artist and
    /// album columns prefer the identified ids over the embedded tags.
    fragment RADIO_TRACK_SELECT = "SELECT t.id AS id, t.title AS title, \
         COALESCE(NULLIF(t.artist_name, ''), t.album_artist_name, '') AS artist_name, \
         t.album_title AS album_title, "
         + (track_codec!("t"))
         + " AS file_format, \
         t.duration_seconds AS duration_seconds, t.disc_number AS disc_number, \
         t.track_number AS track_number, "
         + (recording_mbid!("te", "t"))
         + " AS recording_mbid, \
         lower(COALESCE(tae.provider_artist_id, t.embedded_artist_mbid, '')) AS artist_mbid, \
         lower(COALESCE(aae.provider_artist_id, t.embedded_album_artist_mbid, '')) \
             AS album_artist_mbid, \
         lower(COALESCE(ae.release_group_mbid, CASE WHEN "
         + (not_yet_identified!("a"))
         + " THEN t.embedded_release_group_mbid END)) AS release_group_mbid, \
         t.local_album_id AS local_album_id \
         FROM local_tracks t \
         JOIN local_albums a ON a.id = t.local_album_id \
         LEFT JOIN local_track_artists ta ON ta.local_track_id = t.id AND ta.position = 0 \
         LEFT JOIN local_track_external_identities te ON te.local_track_id = t.id \
             AND te.provider = 'musicbrainz' \
         LEFT JOIN local_artist_external_identities tae ON tae.local_artist_id = ta.local_artist_id \
             AND tae.provider = 'musicbrainz' \
         LEFT JOIN local_artist_external_identities aae ON aae.local_artist_id = a.album_artist_id \
             AND aae.provider = 'musicbrainz' \
         LEFT JOIN local_album_external_identities ae ON ae.local_album_id = a.id \
             AND ae.provider = 'musicbrainz' \
         WHERE t.availability = 'indexed' AND a.retired_into_album_id IS NULL";
    /// Radio's tracks by track or album artist, in random order.
    family RADIO_TRACKS_BY_ARTISTS = radio_tracks_by_artists;
    /// Radio's tracks of some albums, in disc and track order.
    family RADIO_TRACKS_OF_ALBUMS = radio_tracks_of_albums;
    /// Radio's tracks by their ids, identified or not.
    family RADIO_TRACKS_BY_IDS = radio_tracks_by_ids;
    pub(super) row RadioTrackColumns for family
        [radio_tracks_by_artists, radio_tracks_of_albums, radio_tracks_by_ids] {
        id: String,
        title: String,
        artist_name: String,
        album_title: Option<String>,
        file_format: Option<String>,
        duration_seconds: Option<f64>,
        recording_mbid: Option<String>,
        artist_mbid: String,
        album_artist_mbid: String,
        release_group_mbid: Option<String>,
        local_album_id: String,
    }
}

/// `len` placeholders for an `IN (...)` list.
fn marks(len: ListLen) -> String {
    vec!["?"; len.get()].join(",")
}

/// `RADIO_TRACKS_BY_ARTISTS`: binds the artists twice, then the limit.
pub(super) fn radio_tracks_by_artists(artists: ListLen, rule: MineRule) -> String {
    let rows = vec!["(?)"; artists.get()].join(",");
    rule.text(format!(
        "WITH wanted(mbid) AS MATERIALIZED (VALUES {rows} UNION VALUES {rows}), \
         candidates(id) AS ({ARTIST_MBID_CANDIDATES}) \
         {RADIO_TRACK_COLUMNS}FROM ({RADIO_TRACK_SELECT}{rule} AND t.id IN (SELECT id FROM candidates)) \
         WHERE release_group_mbid IS NOT NULL \
           AND (artist_mbid IN (SELECT mbid FROM wanted) \
                OR album_artist_mbid IN (SELECT mbid FROM wanted)) \
         ORDER BY RANDOM() LIMIT ?",
        rule = rule.on("a", "id")
    ))
}

/// `RADIO_TRACKS_BY_IDS`: binds the ids.
pub(super) fn radio_tracks_by_ids(ids: ListLen, rule: MineRule) -> String {
    rule.text(format!(
        "{RADIO_TRACK_COLUMNS}FROM ({RADIO_TRACK_SELECT}{rule}) WHERE id IN ({})",
        marks(ids),
        rule = rule.on("a", "id")
    ))
}

/// `RADIO_TRACKS_OF_ALBUMS`: binds the albums, then the limit.
pub(super) fn radio_tracks_of_albums(albums: ListLen, rule: MineRule) -> String {
    let rows = vec!["(?)"; albums.get()].join(",");
    rule.text(format!(
        "WITH wanted(mbid) AS MATERIALIZED (VALUES {rows}), \
         candidates(id) AS ( \
           SELECT t.id FROM wanted w \
           CROSS JOIN local_album_external_identities ae \
             ON +ae.provider = 'musicbrainz' AND lower(ae.release_group_mbid) = w.mbid \
           CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
             ON t.local_album_id = ae.local_album_id \
           WHERE t.availability = 'indexed' \
           UNION \
           SELECT t.id FROM wanted w \
           CROSS JOIN local_tracks t \
             ON t.embedded_release_group_mbid IS NOT NULL \
            AND lower(t.embedded_release_group_mbid) = w.mbid \
           WHERE +t.availability = 'indexed' \
         ) \
         {RADIO_TRACK_COLUMNS}FROM ({RADIO_TRACK_SELECT}{rule} AND t.id IN (SELECT id FROM candidates)) \
         WHERE release_group_mbid IN (SELECT mbid FROM wanted) \
         ORDER BY disc_number, track_number, id LIMIT ?",
        rule = rule.on("a", "id")
    ))
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    #[tokio::test]
    async fn radio_tracks_of_albums_uses_indexes_without_scanning_local_tracks() {
        let dir = std::env::temp_dir().join(format!("dn-radio-plan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("radio-plan.db");
        droppedneedle_kernel::db::migrate::migrate_file(
            &path,
            &droppedneedle_kernel::schema::CHAIN,
        )
        .unwrap();
        let runtime = droppedneedle_kernel::db::factory::open_runtime(
            &droppedneedle_kernel::db::factory::DbConfig::new(
                &path,
                std::sync::Arc::new(droppedneedle_kernel::clock::SystemClock),
            ),
        )
        .await
        .unwrap();
        let sql = format!(
            "EXPLAIN QUERY PLAN {}",
            radio_tracks_of_albums(ListLen::new(2), MineRule::Everything)
        );
        let plan: String = runtime
            .db()
            .read("test.plan.radio_albums", move |conn| {
                let mut stmt = conn.prepare(&sql)?;
                let details: Vec<String> = stmt
                    .query_map(rusqlite::params!["rg-1", "rg-2", 25_i64], |row| row.get(3))?
                    .collect::<Result<_, _>>()?;
                Ok::<_, droppedneedle_kernel::db::DbError>(details.join("\n"))
            })
            .await
            .unwrap();
        assert!(
            !plan.contains("SCAN t") && !plan.contains("(availability=?)"),
            "RADIO_TRACKS_OF_ALBUMS must not full-scan or walk availability on local_tracks:\n{plan}"
        );
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
