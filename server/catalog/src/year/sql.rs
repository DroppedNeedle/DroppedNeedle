//! The year in review's statements: a person's counted plays in a span of
//! time, the artists they first played inside it, whether they have any
//! history before it, and the names and covers of what tops it.
//!
//! Every statement over the plays reads them through [`COUNTED`], the one
//! rule for which plays a year counts, binding the person and the span as
//! `?1`, `?2` and `?3`. The spans are worked out in Rust in the person's
//! time zone and bound as milliseconds; no statement here does dates.

use droppedneedle_kernel::db::time::Millis;
use droppedneedle_library::recording_mbid;
use droppedneedle_library::scan::models::Availability;

use crate::local::sql::{musicbrainz, owned_album};

droppedneedle_kernel::sql! {
    /// The plays that count, as `h`: the person `?1`'s own rows of the plays
    /// table, played from `?2` up to `?3`. How a playback ended and play marks
    /// never count; imported ListenBrainz listens are read only through
    /// [`YEAR_LISTENS`] when the person opts in.
    fragment COUNTED = "h.user_id = ?1 AND h.played_at >= ?2 AND h.played_at < ?3";
    /// Whether person `?1` turned on counting imported ListenBrainz listens in
    /// Your year; no row is off.
    pub(super) YEAR_LISTENS_PREF = "SELECT year_review_include_listens \
         FROM user_listening_prefs WHERE user_id = ?1";
    /// Whether person `?1` has any imported ListenBrainz listens stored.
    pub(super) HAS_IMPORTED_LISTENS = "SELECT EXISTS (SELECT 1 \
         FROM media_imported_listens WHERE user_id = ?1)";
    /// A placeholder artist row ("Various Artists", unknown), over an
    /// artist alias `r` that may be missing: 0 when it is.
    fragment PLACEHOLDER = "COALESCE(r.kind IN ('various_artists', 'unknown'), 0)";

    /// Every counted play in the span, oldest first, with what the review
    /// keys it by.
    ///
    /// The album is the one its track is on now, else the album the play
    /// names: the rule of `ALBUM_PLAYS` in `local/sql.rs`, the phone apps'
    /// most-played lists, so the counts agree. `album_listed` says whether
    /// that album is owned (live with files), the only albums a list may
    /// show. The recording is the track's (its match, else its tags), else
    /// the one the play carries. The length is the play's, else its track's
    /// current length; NULL when neither is above 0. The track keeps its
    /// availability, so only one that is indexed is offered to play.
    pub(super) YEAR_PLAYS = "SELECT h.played_at AS played_at, \
         h.local_track_id AS track_id, t.availability AS availability, \
         t.title AS track_title, h.track_name AS track_name, \
         a.id AS album_id, a.title AS album_title, \
         COALESCE(" + (owned_album!("a")) + ", 0) AS album_listed, \
         h.local_artist_id AS artist_id, r.display_name AS artist_display, \
         " + PLACEHOLDER + " AS artist_placeholder, \
         ai.provider_artist_id AS artist_mbid, h.artist_name AS artist_name, \
         lower(COALESCE(NULLIF(" + (recording_mbid!("tri", "t")) + ", ''), \
           NULLIF(h.recording_mbid, ''))) AS recording, \
         NULL AS release_mbid, \
         CASE WHEN h.duration_ms > 0 THEN h.duration_ms \
           WHEN t.duration_seconds > 0 THEN CAST(t.duration_seconds * 1000 AS INTEGER) \
         END AS length_ms \
         FROM library_play_history h \
         LEFT JOIN local_tracks t ON t.id = h.local_track_id \
         LEFT JOIN local_track_external_identities tri \
           ON tri.local_track_id = t.id AND " + (musicbrainz!("tri")) + " \
         LEFT JOIN local_albums a ON a.id = COALESCE(t.local_album_id, h.local_album_id) \
         LEFT JOIN local_artists r ON r.id = h.local_artist_id \
         LEFT JOIN local_artist_external_identities ai \
           ON ai.local_artist_id = h.local_artist_id AND " + (musicbrainz!("ai")) + " \
         WHERE " + COUNTED + " ORDER BY h.played_at";
    /// The order a listen's candidate tracks `t2` (on albums `a2`) are tried
    /// in: a live indexed track on an owned album first, then any indexed
    /// one, then by id.
    fragment LINK_ORDER = "ORDER BY (t2.availability = 'indexed' AND COALESCE(" + (owned_album!("a2")) + ", 0)) DESC, \
         (t2.availability = 'indexed') DESC, t2.id";
    /// The person `?1`'s imported ListenBrainz listens from `?2` up to `?3`,
    /// oldest first, in the shape of [`YEAR_PLAYS`], for a year that counts
    /// them. A listen matches a live indexed track on an owned album first when
    /// one carries its recording, and a live non-retired library artist by
    /// artist MBID (falling back to the matched track's or album's live artist);
    /// otherwise it counts under its own names. Its length is its track's,
    /// so a listen the library lacks adds no time. A listen this leaves
    /// without a track is linked by title and artist in Rust, through
    /// [`TITLED_TRACKS`].
    pub YEAR_LISTENS = "SELECT l.listened_at AS played_at, \
         t.id AS track_id, t.availability AS availability, \
         t.title AS track_title, l.track_name AS track_name, \
         a.id AS album_id, a.title AS album_title, \
         COALESCE(" + (owned_album!("a")) + ", 0) AS album_listed, \
         r.id AS artist_id, r.display_name AS artist_display, \
         " + PLACEHOLDER + " AS artist_placeholder, \
         COALESCE( \
           (SELECT lower(ai2.provider_artist_id) \
            FROM local_artist_external_identities ai2 \
            WHERE ai2.local_artist_id = r.id AND " + (musicbrainz!("ai2")) + " \
            ORDER BY ai2.provider_artist_id LIMIT 1), \
           NULLIF(lower(l.artist_mbid), '')) AS artist_mbid, \
         l.artist_name AS artist_name, \
         lower(NULLIF(l.recording_mbid, '')) AS recording, \
         lower(NULLIF(trim(l.release_mbid), '')) AS release_mbid, \
         CASE WHEN t.duration_seconds > 0 THEN CAST(t.duration_seconds * 1000 AS INTEGER) \
         END AS length_ms \
         FROM media_imported_listens l \
         LEFT JOIN local_tracks t ON t.id = (SELECT t2.id FROM ( \
           SELECT tri.local_track_id AS id FROM local_track_external_identities tri \
           WHERE l.recording_mbid IS NOT NULL AND l.recording_mbid <> '' \
             AND lower(tri.recording_mbid) = lower(l.recording_mbid) \
             AND " + (musicbrainz!("tri")) + " \
           UNION ALL \
           SELECT tagged.id FROM local_tracks tagged \
           WHERE l.recording_mbid IS NOT NULL AND l.recording_mbid <> '' \
             AND tagged.embedded_recording_mbid IS NOT NULL \
             AND lower(tagged.embedded_recording_mbid) = lower(l.recording_mbid) \
             AND NOT EXISTS (SELECT 1 FROM local_track_external_identities tri \
               WHERE tri.local_track_id = tagged.id AND " + (musicbrainz!("tri")) + " \
                 AND tri.recording_mbid IS NOT NULL) \
           ) candidate JOIN local_tracks t2 ON t2.id = candidate.id \
           LEFT JOIN local_albums a2 ON a2.id = t2.local_album_id \
           " + LINK_ORDER + " LIMIT 1) \
         LEFT JOIN local_albums a ON a.id = t.local_album_id \
         LEFT JOIN local_artists r ON r.id = COALESCE( \
           (SELECT ai.local_artist_id \
            FROM local_artist_external_identities ai \
            JOIN local_artists r2 ON r2.id = ai.local_artist_id \
            WHERE l.artist_mbid IS NOT NULL AND l.artist_mbid <> '' \
              AND lower(ai.provider_artist_id) = lower(l.artist_mbid) \
              AND " + (musicbrainz!("ai")) + " \
              AND r2.retired_into_artist_id IS NULL \
            ORDER BY ai.local_artist_id LIMIT 1), \
           (SELECT ta.local_artist_id \
            FROM local_track_artists ta \
            JOIN local_artists r3 ON r3.id = ta.local_artist_id \
            WHERE ta.local_track_id = t.id \
              AND r3.retired_into_artist_id IS NULL \
            ORDER BY ta.position, ta.local_artist_id LIMIT 1), \
           (SELECT r4.id FROM local_artists r4 \
            WHERE r4.id = a.album_artist_id \
              AND r4.retired_into_artist_id IS NULL)) \
         WHERE l.user_id = ?1 AND l.listened_at >= ?2 AND l.listened_at < ?3 \
         ORDER BY l.listened_at";
    /// The library tracks whose folded title is one in the JSON array `?1`,
    /// for the listens no recording linked: each track once per artist it
    /// credits (none: once, with no artist), in [`LINK_ORDER`] and then
    /// credit order. The artist columns are a live credited artist's; the
    /// credit's own MusicBrainz id stays when its artist is retired.
    pub(super) TITLED_TRACKS = "SELECT t2.id AS track_id, t2.availability AS availability, \
         t2.title AS track_title, \
         t2.title_folded AS title_folded, t2.artist_name_folded AS artist_folded, \
         a2.id AS album_id, a2.title AS album_title, \
         COALESCE(" + (owned_album!("a2")) + ", 0) AS album_listed, \
         lower(NULLIF(" + (recording_mbid!("tri", "t2")) + ", '')) AS recording, \
         CASE WHEN t2.duration_seconds > 0 THEN CAST(t2.duration_seconds * 1000 AS INTEGER) \
         END AS length_ms, \
         r.id AS artist_id, r.display_name AS artist_display, \
         " + PLACEHOLDER + " AS artist_placeholder, r.folded_name AS artist_folded_name, \
         ta.artist_mbid AS credit_mbid, lower(ai.provider_artist_id) AS artist_mbid \
         FROM local_tracks t2 \
         LEFT JOIN local_albums a2 ON a2.id = t2.local_album_id \
         LEFT JOIN local_track_external_identities tri \
           ON tri.local_track_id = t2.id AND " + (musicbrainz!("tri")) + " \
         LEFT JOIN local_track_artists ta ON ta.local_track_id = t2.id \
         LEFT JOIN local_artists r \
           ON r.id = ta.local_artist_id AND r.retired_into_artist_id IS NULL \
         LEFT JOIN local_artist_external_identities ai \
           ON ai.local_artist_id = r.id AND " + (musicbrainz!("ai")) + " \
         WHERE t2.title_folded IN (SELECT value FROM json_each(?1)) \
         " + LINK_ORDER + ", ta.position";
    pub(super) row TitledTrack for [TITLED_TRACKS] {
        track_id: String,
        availability: Availability,
        track_title: String,
        title_folded: String,
        artist_folded: Option<String>,
        album_id: Option<String>,
        album_title: Option<String>,
        album_listed: bool,
        recording: Option<String>,
        length_ms: Option<i64>,
        artist_id: Option<String>,
        artist_display: Option<String>,
        artist_placeholder: bool,
        artist_folded_name: Option<String>,
        credit_mbid: Option<String>,
        artist_mbid: Option<String>,
    }
    pub(crate) row YearPlay for [YEAR_PLAYS, YEAR_LISTENS] {
        played_at: Millis,
        track_id: Option<String>,
        availability: Option<Availability>,
        track_title: Option<String>,
        track_name: String,
        album_id: Option<String>,
        album_title: Option<String>,
        album_listed: bool,
        artist_id: Option<String>,
        artist_display: Option<String>,
        artist_placeholder: bool,
        artist_mbid: Option<String>,
        artist_name: String,
        recording: Option<String>,
        release_mbid: Option<String>,
        length_ms: Option<i64>,
    }

    /// Every counted play in the span with what tells its artist and length,
    /// newest first: the year list's counts and listened duration. The name is
    /// read only for a play no artist row holds.
    pub(super) PLAY_ARTISTS = "SELECT h.played_at AS played_at, \
         h.local_artist_id AS artist_id, " + PLACEHOLDER + " AS artist_placeholder, \
         CASE WHEN h.local_artist_id IS NULL THEN h.artist_name END AS artist_name, \
         CASE WHEN h.duration_ms > 0 THEN h.duration_ms \
           WHEN t.duration_seconds > 0 THEN CAST(t.duration_seconds * 1000 AS INTEGER) \
         END AS length_ms \
         FROM library_play_history h \
         LEFT JOIN local_artists r ON r.id = h.local_artist_id \
         LEFT JOIN local_tracks t ON t.id = h.local_track_id \
         WHERE " + COUNTED + " ORDER BY h.played_at DESC";
    pub(super) row PlayArtist for [PLAY_ARTISTS] {
        played_at: Millis,
        artist_id: Option<String>,
        artist_placeholder: bool,
        artist_name: Option<String>,
        length_ms: Option<i64>,
    }

    /// The artists whose first counted play in the span is at `?4` or
    /// later, with that play's time. Bound from the earliest time there is,
    /// so the first play is over the person's whole history. One grouped
    /// pass over their plays; a probe per artist for an earlier play is
    /// many times slower on a long history.
    pub(super) FIRST_PLAYS = "SELECT h.local_artist_id AS artist_id, \
         MIN(h.played_at) AS first_at FROM library_play_history h \
         WHERE " + COUNTED + " AND h.local_artist_id IS NOT NULL \
         GROUP BY h.local_artist_id HAVING MIN(h.played_at) >= ?4";
    pub(super) row FirstPlay for [FIRST_PLAYS] {
        artist_id: String,
        first_at: Millis,
    }

    /// Whether the person has a counted play in the span, or an imported
    /// listen before its end `?3`: any history before a year, bound from
    /// the earliest time there is to the year's start.
    pub(super) HISTORY_BEFORE = "SELECT EXISTS (SELECT 1 FROM library_play_history h \
         WHERE " + COUNTED + ") OR EXISTS (SELECT 1 FROM media_imported_listens l \
         WHERE l.user_id = ?1 AND l.listened_at < ?3)";
    /// Which lowercase artist MBIDs in JSON array `?1` appear in one of person
    /// `?2`'s imported listens before `?3`, using `idx_media_imported_listens_user_artist`
    /// with short-circuiting `EXISTS` per artist.
    pub(super) HEARD_BEFORE_BATCH = "SELECT q.value AS artist_mbid FROM json_each(?1) q \
         WHERE EXISTS (SELECT 1 FROM media_imported_listens \
         INDEXED BY idx_media_imported_listens_user_artist \
         WHERE user_id = ?2 AND artist_mbid = q.value AND listened_at < ?3)";

    /// The genres of the counted plays, grouped by spelling so Rust can fold
    /// case, accents and punctuation while picking the most played display
    /// form: each play counts once for every genre its track carries, and a
    /// play whose track carries none counts for the genres learned for its
    /// artist.
    pub(super) YEAR_GENRES = "SELECT name AS genre, COUNT(*) AS plays FROM ( \
         SELECT g.name AS name FROM library_play_history h \
         JOIN local_track_genres g ON g.local_track_id = h.local_track_id \
         WHERE " + COUNTED + " \
         UNION ALL \
         SELECT cg.genre AS name FROM library_play_history h \
         JOIN local_artist_external_identities ai \
           ON ai.local_artist_id = h.local_artist_id AND " + (musicbrainz!("ai")) + " \
         JOIN catalog_artist_genres cg ON cg.artist_mbid = lower(ai.provider_artist_id) \
         WHERE " + COUNTED + " AND NOT EXISTS (SELECT 1 FROM local_track_genres t \
           WHERE t.local_track_id = h.local_track_id)) \
         GROUP BY name ORDER BY plays DESC, genre";
    pub(crate) row YearGenre for [YEAR_GENRES] {
        genre: String,
        plays: i64,
    }
    /// Genre tags carried by library tracks in JSON array `?1`.
    pub(super) TRACK_GENRES_BATCH = "SELECT g.local_track_id, g.name \
         FROM json_each(?1) q \
         CROSS JOIN local_track_genres g ON g.local_track_id = q.value";
    pub(super) row TrackGenreRow for [TRACK_GENRES_BATCH] {
        local_track_id: String,
        name: String,
    }
    /// Learned genres for lowercase artist MBIDs in JSON array `?1`.
    pub(super) ARTIST_GENRES_BATCH = "SELECT g.artist_mbid, g.genre \
         FROM json_each(?1) q \
         CROSS JOIN catalog_artist_genres g ON g.artist_mbid = q.value";
    pub(super) row ArtistGenreRow for [ARTIST_GENRES_BATCH] {
        artist_mbid: String,
        genre: String,
    }

    /// Artist name, cover status, and release group for albums in JSON array `?1`.
    pub(super) ALBUM_DETAILS_BATCH = "SELECT a.id AS album_id, \
         COALESCE(an.display_name, a.album_artist_name, '') AS artist_name, \
         COALESCE(w.source IN ('folder', 'embedded', 'manual'), 0) AS cover_available, \
         ae.release_group_mbid AS release_group_mbid \
         FROM json_each(?1) q \
         CROSS JOIN local_albums a ON a.id = q.value \
         LEFT JOIN local_artists an ON an.id = a.album_artist_id \
         LEFT JOIN local_album_external_identities ae \
           ON ae.local_album_id = a.id AND " + (musicbrainz!("ae")) + " \
         LEFT JOIN local_album_artwork w ON w.local_album_id = a.id";
    pub(super) row AlbumDetailRow for [ALBUM_DETAILS_BATCH] {
        album_id: String,
        artist_name: String,
        cover_available: bool,
        release_group_mbid: Option<String>,
    }
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    fn explain(conn: &rusqlite::Connection, sql: &str, params: &[&dyn rusqlite::ToSql]) -> String {
        let plan_sql = format!("EXPLAIN QUERY PLAN {sql}");
        let mut stmt = conn.prepare(&plan_sql).unwrap();
        stmt.query_map(params, |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
            .join("\n")
    }

    #[tokio::test]
    async fn play_artists_stays_index_driven_with_and_without_stat1() {
        let dir = std::env::temp_dir().join(format!("dn-year-plan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("year-plan.db");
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
        for analyzed in [false, true] {
            if analyzed {
                runtime
                    .db()
                    .write(
                        droppedneedle_kernel::db::Lane::Foreground,
                        "test.plan.year_analyze",
                        |tx| {
                            tx.execute_batch("ANALYZE")?;
                            Ok::<_, droppedneedle_kernel::db::DbError>(())
                        },
                    )
                    .await
                    .unwrap();
            }
            let plan = runtime
                .db()
                .read("test.plan.play_artists", |conn| {
                    Ok::<_, droppedneedle_kernel::db::DbError>(explain(
                        conn,
                        PLAY_ARTISTS.text(),
                        &[&"u1", &0_i64, &2_000_000_000_000_i64],
                    ))
                })
                .await
                .unwrap();
            assert!(
                !plan.contains("SCAN h")
                    && !plan.contains("SCAN library_play_history")
                    && !plan.contains("SCAN r")
                    && !plan.contains("SCAN t")
                    && !plan.contains("TEMP B-TREE"),
                "PLAY_ARTISTS (analyzed={analyzed}) must stay index-driven without scans or temp B-trees:\n{plan}"
            );
        }
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
