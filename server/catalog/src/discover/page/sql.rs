//! What the discover page reads from the person's library: the albums
//! that own a release group, and the artists credited on a genre's tracks.
//! Both keep what the person's library shows ([`MineRule`]).

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_kernel::db::statement::ListLen;
use droppedneedle_library::all_owners;

use crate::local::sql::musicbrainz;
use crate::local::view::sql::MineRule;

droppedneedle_kernel::sql! {
    /// Every album that owns a release group, by [`all_owners!`], up to the
    /// rule on the album `a`.
    fragment LIBRARY_ALBUMS_HEAD = (concat!(
        "SELECT o.group_mbid AS release_group_mbid, \
         lower(aie.provider_artist_id) AS artist_mbid \
         FROM (",
        all_owners!(),
        ") o JOIN local_albums a ON a.id = o.album_id"
    ));
    /// The album artist's MBID.
    fragment LIBRARY_ALBUMS_TAIL = (concat!(
        " LEFT JOIN local_artist_external_identities aie \
           ON aie.local_artist_id = a.album_artist_id AND ",
        musicbrainz!("aie")
    ));
    /// Every album that owns a release group, by [`all_owners!`], the rule
    /// the serve's hide reads, with its album artist's MBID.
    family LIBRARY_ALBUMS = library_albums;
    pub(super) row LibraryAlbumColumns for family [library_albums] {
        release_group_mbid: String,
        artist_mbid: Option<String>,
    }
    /// Indexed tracks per genre, up to the place a filter on the genre goes.
    fragment GENRE_CREDITS_START = "WITH genre_tracks AS (SELECT track.id, track.local_album_id, \
         genre.folded_name AS genre_folded FROM local_tracks track \
         JOIN local_track_genres genre ON genre.local_track_id = track.id \
         WHERE +track.availability = 'indexed' ";
    /// Credits those tracks to every artist that appears on them.
    fragment GENRE_CREDITS_END = "), \
         genre_credits(genre_folded, local_artist_id) AS (\
         SELECT gt.genre_folded, lta.local_artist_id FROM genre_tracks gt \
         JOIN local_track_artists lta ON lta.local_track_id = gt.id UNION \
         SELECT gt.genre_folded, laa.local_artist_id FROM genre_tracks gt \
         JOIN local_album_artists laa ON laa.local_album_id = gt.local_album_id UNION \
         SELECT gt.genre_folded, a.album_artist_id FROM genre_tracks gt \
         JOIN local_albums a ON a.id = gt.local_album_id) ";
    /// Lowercased artist MBIDs of some genres.
    family ARTISTS_FOR_GENRES = artists_for_genres;
    pub(super) row GenreArtist for family [artists_for_genres] {
        genre_folded: String,
        artist_mbid: String,
    }
}

/// `LIBRARY_ALBUMS`.
pub(super) fn library_albums(rule: MineRule) -> String {
    rule.text(format!(
        "{LIBRARY_ALBUMS_HEAD}{}{LIBRARY_ALBUMS_TAIL}",
        rule.on("a", "id")
    ))
}

/// `ARTISTS_FOR_GENRES`: binds the folded genres.
pub(super) fn artists_for_genres(genres: ListLen, rule: MineRule) -> String {
    rule.text(format!(
        "{GENRE_CREDITS_START}AND genre.folded_name IN ({}){}{GENRE_CREDITS_END}\
         SELECT DISTINCT gc.genre_folded AS genre_folded, \
         lower(aie.provider_artist_id) AS artist_mbid \
         FROM genre_credits gc JOIN local_artist_external_identities aie \
         ON aie.local_artist_id = gc.local_artist_id AND aie.provider = 'musicbrainz' \
         ORDER BY gc.genre_folded, artist_mbid",
        vec!["?"; genres.get()].join(","),
        rule.on("track", "local_album_id")
    ))
}
