//! Reusable SQL predicate macros and artist credit-filter builders shared
//! across [`super`] and the local catalog query builders.

use droppedneedle_library::owned_album;

use crate::local::view::sql::ViewRule;

/// An album that has not been merged into another, over an album alias.
macro_rules! live_album {
    ($album:literal) => {
        concat!("+", $album, ".retired_into_album_id IS NULL")
    };
}

/// An indexed track on a live album, over a track alias. The album is
/// probed by key per track, so a page keeps walking its own index.
macro_rules! live_track {
    ($track:literal) => {
        concat!(
            $track,
            ".availability = 'indexed' AND NOT EXISTS (SELECT 1 FROM local_albums ra \
             WHERE ra.id = ",
            $track,
            ".local_album_id AND +ra.retired_into_album_id IS NOT NULL)"
        )
    };
}

/// The provider every identity join names, over an identity alias.
macro_rules! musicbrainz {
    ($identity:literal) => {
        concat!($identity, ".provider = 'musicbrainz'")
    };
}

/// A track's format as a person or a browser needs it: an MP4 file is AAC or
/// ALAC, and the scan reads a bit depth only from ALAC.
macro_rules! track_codec {
    ($track:literal) => {
        concat!(
            "CASE WHEN ",
            $track,
            ".file_format = 'm4a' AND ",
            $track,
            ".bit_depth IS NOT NULL THEN 'alac' ELSE ",
            $track,
            ".file_format END"
        )
    };
}

/// An owned artist, over an artist alias: live and credited as an album
/// artist on an owned album (primary or co-credited).
macro_rules! owned_artist {
    ($artist:literal) => {
        concat!(
            "(",
            $artist,
            ".retired_into_artist_id IS NULL AND (EXISTS (SELECT 1 FROM local_albums oa \
             WHERE oa.album_artist_id = ",
            $artist,
            ".id AND ",
            $crate::local::sql::owned_album!("oa"),
            ") OR EXISTS (SELECT 1 FROM local_album_artists oc \
             JOIN local_albums ob ON ob.id = oc.local_album_id WHERE oc.local_artist_id = ",
            $artist,
            ".id AND ",
            $crate::local::sql::owned_album!("ob"),
            ")))"
        )
    };
}

/// A track an album's track count counts, over a track alias and the
/// album's id column: an indexed track on that album, whoever is credited
/// on it. The album's card, the minimum-tracks filters and an artist's
/// led-album tracks all count this.
macro_rules! album_track {
    ($track:expr, $album_id:expr) => {
        concat!(
            $track,
            ".local_album_id = ",
            $album_id,
            " AND ",
            $track,
            ".availability = 'indexed'"
        )
    };
}

/// Album `$album`'s primary bitrate over already-joined indexed tracks
/// `$track`: the rounded average bitrate in kbps of indexed tracks whose
/// codec matches the trigger-kept `$album.primary_format` with a positive
/// bitrate, NULL when none exists.
macro_rules! album_primary_bitrate {
    ($album:literal, $track:literal) => {
        concat!(
            "CAST(ROUND(AVG(CASE WHEN ",
            $track,
            ".bit_rate > 0 AND LOWER(",
            $crate::local::sql::track_codec!($track),
            ") = ",
            $album,
            ".primary_format THEN ",
            $track,
            ".bit_rate END)) AS INTEGER)"
        )
    };
}

/// The album list's track-count filter over an album alias: at least the
/// bound number of [`album_track!`]s, or with the direction 0 fewer, or no
/// bound (NULL). It asks for the track at the bound's place, so it reads
/// that many at most. Binds the bound, the bound less one, then the
/// direction: 1 keeps the albums that reach it, 0 the ones that do not.
macro_rules! album_min_tracks {
    ($album:literal) => {
        concat!(
            "(? IS NULL OR EXISTS (SELECT 1 FROM local_tracks mat WHERE ",
            $crate::local::sql::album_track!("mat", concat!($album, ".id")),
            " LIMIT 1 OFFSET ?) = ?)"
        )
    };
}

/// Whether credit `$laa` of `local_album_artists` is its artist's first on
/// the album (`$lae` names the inner row), so an artist credited twice
/// leads the album once. Every count of the albums an artist leads uses it.
macro_rules! first_co_credit {
    ($laa:literal, $lae:literal) => {
        concat!(
            "NOT EXISTS (SELECT 1 FROM local_album_artists ",
            $lae,
            " WHERE ",
            $lae,
            ".local_album_id = ",
            $laa,
            ".local_album_id AND ",
            $lae,
            ".local_artist_id = ",
            $laa,
            ".local_artist_id AND ",
            $lae,
            ".position < ",
            $laa,
            ".position)"
        )
    };
}

/// The owned albums artist `artist_id` leads, as its first album artist or
/// at its first other credit, once each, as the columns given for `mla` and
/// `mlb`. `on_mla` and `on_mlb` keep the view's albums on each arm.
fn artist_led_albums(artist_id: &str, [mla, mlb]: [&str; 2], on_mla: &str, on_mlb: &str) -> String {
    format!(
        "SELECT {mla} FROM local_albums mla \
         INDEXED BY idx_local_albums_artist_id WHERE mla.album_artist_id = {artist_id} AND {}{on_mla} \
         UNION ALL SELECT {mlb} FROM local_album_artists mlaa \
         INDEXED BY idx_local_album_artists_reverse \
         JOIN local_albums mlb ON mlb.id = mlaa.local_album_id \
         WHERE mlaa.local_artist_id = {artist_id} AND mlb.album_artist_id != {artist_id} AND {}{on_mlb} \
         AND {}",
        owned_album!("mla"),
        owned_album!("mlb"),
        first_co_credit!("mlaa", "mlae"),
    )
}

/// Whether artist `artist_id` leads more than `?` indexed tracks on
/// [`artist_led_albums`], summing the trigger-kept `indexed_track_count`
/// without touching `local_tracks`. `tracks` counts one album alias's.
pub fn artist_led_tracks_over(
    artist_id: &str,
    tracks: impl Fn(&str) -> String,
    on_mla: &str,
    on_mlb: &str,
) -> String {
    let columns = ["mla", "mlb"].map(|album| format!("{} AS tracks", tracks(album)));
    format!(
        "(SELECT COALESCE(SUM(owned.tracks), 0) FROM ( {}) owned) > ?",
        artist_led_albums(artist_id, [&columns[0], &columns[1]], on_mla, on_mlb),
    )
}

/// Whether an album artist, over the artist id column `artist_id`, reaches
/// a number of tracks: the [`album_track!`]s of the distinct owned albums
/// of the view it leads (primary or co-credited), the count its card shows.
/// Narrowed rules sum the trigger-kept `indexed_track_count` inline without
/// touching `local_tracks`; `Everything` keeps the baseline statement text.
/// Binds the number less one.
pub fn artist_min_led_tracks(artist_id: &str, rule: ViewRule) -> String {
    let (on_mla, on_mlb) = (rule.on("mla.id"), rule.on("mlb.id"));
    if rule != ViewRule::Everything {
        let tracks = |album: &str| format!("{album}.indexed_track_count");
        return artist_led_tracks_over(artist_id, tracks, &on_mla, &on_mlb);
    }
    format!(
        "EXISTS (SELECT 1 FROM ({}) owned \
         JOIN local_tracks ml INDEXED BY idx_local_tracks_album_availability ON {} \
         LIMIT 1 OFFSET ?)",
        artist_led_albums(
            artist_id,
            ["mla.id AS album_id", "mlb.id AS album_id"],
            &on_mla,
            &on_mlb
        ),
        album_track!("ml", "owned.album_id"),
    )
}

/// Whether a contributor, over the artist id column `artist_id`, reaches a
/// number of appearances: its tracks on live albums of the view someone
/// else leads, as the kept credit pairs count them and its card shows.
/// Binds the number less one.
pub fn artist_min_appearances(artist_id: &str, rule: ViewRule) -> String {
    format!(
        "(SELECT COALESCE(SUM(map.indexed_tracks), 0) \
         FROM library_artist_album_credits map WHERE map.local_artist_id = {artist_id} \
         AND map.live = 1 AND map.appearance = 1{}) > ?",
        rule.on("map.local_album_id"),
    )
}

/// Whether one user rated an item, its kind and id column given, within a
/// span of stars. Binds the user, the fewest stars, then the most.
macro_rules! rated_within {
    ($kind:literal, $item_id:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM catalog_user_ratings ur WHERE ur.user_id = ? \
             AND ur.item_kind = '",
            $kind,
            "' AND ur.item_id = ",
            $item_id,
            " AND ur.rating BETWEEN ? AND ?)"
        )
    };
}

/// A seeded shuffle key over a row's integer key (an album's rowid, a
/// track's `search_key`): `h = (key * a + b) mod p`, then
/// `(k * h^2 + h) mod p`, with `p` the prime 2^31 - 1, above any realistic
/// key so every product stays inside 64 bits. The square makes it
/// non-linear, so neighbouring rows land far apart. One seed is one fixed
/// order.
macro_rules! shuffle_key {
    ($key:literal) => {
        concat!(
            "((((",
            $key,
            " * s.sa + s.sb) % 2147483647) * ((",
            $key,
            " * s.sa + s.sb) % 2147483647)) % 2147483647 * s.sk + ((",
            $key,
            " * s.sa + s.sb) % 2147483647)) % 2147483647"
        )
    };
}

/// Album-level mastering aggregate columns over `t` + `lm`.
macro_rules! album_mastering_columns {
    () => {
        concat!(
            "AVG(CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.dr_score END) AS dr_score, \
             MIN(CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.dr_score END) AS dr_min, \
             MAX(CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.dr_score END) AS dr_max, ",
            droppedneedle_library::album_integrity_sql!(),
            " AS integrity_status"
        )
    };
}

/// Track-level v3 mastering forensic columns over `lm` (never selects `blocks` or `waveform`).
macro_rules! track_mastering_columns {
    () => {
        "CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.dr_score END AS dr_score, \
         CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.lra_lu END AS lra_lu, \
         CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.true_peak_dbtp END AS true_peak_dbtp, \
         CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.plr_db END AS plr_db, \
         CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.effective_bit_depth END AS effective_bit_depth, \
         CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.flac_md5_status END AS flac_md5_status, \
         CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.transcode_verdict END AS transcode_verdict, \
         CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.spectral_cutoff_hz END AS spectral_cutoff_hz, \
         CASE WHEN lm.measure_version >= 3 AND lm.outcome = 'measured' THEN lm.bit_depth_padded END AS bit_depth_padded"
    };
}

/// Left join to `library_loudness_measurements lm` by PK + stat_revision.
macro_rules! track_loudness_join {
    () => {
        " LEFT JOIN library_loudness_measurements lm ON lm.local_track_id = t.id AND lm.stat_revision = t.stat_revision"
    };
}

pub(super) use {
    album_mastering_columns, album_min_tracks, album_primary_bitrate, live_track, shuffle_key,
    track_loudness_join, track_mastering_columns,
};
pub(crate) use {
    album_track, first_co_credit, live_album, musicbrainz, owned_artist, rated_within, track_codec,
};
