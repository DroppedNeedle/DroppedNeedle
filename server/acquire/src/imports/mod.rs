//! Imports: Lidarr read-only import, Spotify OAuth/playlist import, and the
//! download client status reads.
//!
//! The Lidarr surface is read-only import: monitored artists become
//! follows keyed on the MusicBrainz MBID, and this module issues no Lidarr
//! management call of any kind.
//!
//! Layout: `lidarr` holds the two-endpoint client plus the import service,
//! `spotify_oauth` holds the OAuth half (states, links, app settings),
//! `spotify_client` the user's tokens over the providers' Spotify client,
//! `spotify` the playlist listing and
//! the populate worker, `spotify_albums` the MusicBrainz release group of
//! each imported album, `spotify_store` holds the SQLite stores behind it (links, authorize
//! states, imported playlists),
//! `saved_albums` files a saved-albums import's albums, `jobs` runs each
//! playlist and saved-albums import as a job on the jobs table, `health`
//! holds the slskd and SABnzbd status reads,
//! and `handlers` owns the native routes; the loopback mock servers the
//! tests run against live in the testkit crate. The app mounts
//! [`handlers::routes`]: the OAuth callback in the public group, the rest
//! behind the session gate.

/// The Spotify ref a Liked Songs import runs under, and the source of its
/// playlist (`spotify:liked`). Spotify's playlist ids are 22 base-62
/// characters, so it never names a playlist; the playlist import refuses
/// it.
pub const LIKED_SONGS_REF: &str = "liked";

/// The Spotify ref a saved-albums import runs under. Like
/// [`LIKED_SONGS_REF`], it never names a playlist.
pub const SAVED_ALBUMS_REF: &str = "albums";

/// The Spotify ref a followed-artists import runs under. Like
/// [`LIKED_SONGS_REF`], it never names a playlist.
pub const FOLLOWED_ARTISTS_REF: &str = "artists";

/// The name of the Liked Songs playlist.
pub const LIKED_SONGS_NAME: &str = "Liked Songs";

pub mod error;
pub mod handlers;
pub mod health;
pub mod jobs;
pub mod lidarr;
pub mod models;
pub mod mount;
pub mod playlist_identify;
pub mod saved_albums;
pub mod spotify;
pub mod spotify_albums;
pub mod spotify_client;
pub mod spotify_oauth;
pub mod spotify_store;
pub(crate) mod sql;
