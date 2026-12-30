//! Player reads: the catalog as Subsonic and Jellyfin clients see it.
//!
//! The compat protocols need a few things the native read routes do not:
//! every tag a player shows (bit depth, channels, replay gain, sort names,
//! all genres, provider MBIDs), filters by year range and genre, exact
//! artist-name matches, batch lookups by id, and the caller's play history.
//! These are methods of [`LocalCatalog`], over the same `local_*` tables and
//! album columns as the library pages, one pooled read per statement; the
//! statements are in `sql.rs`. Every track read filters
//! `availability = 'indexed'`.

mod albums;
pub(crate) mod models;
mod query;
mod tracks;

#[cfg(test)]
mod tests;

pub use albums::ShuffleSeeds;
pub use models::{
    AlbumArtistCredit, AlbumIds, AlbumOrder, AlbumQuery, ArtistTracks, DiscTotals, OrderKey,
    PlayStat, PlayedValues, PlayerAlbum, PlayerIds, PlayerTrack, TrackOrder, TrackQuery,
    tagged_song_count,
};
pub(crate) use models::{
    AlbumKey, AlbumSequence, AlbumShape, HistoryKey, ItemKind, KeyedBy, PlayedFilter, TextMatch,
    TrackKey, TrackSequence, TrackShape,
};
pub(crate) use query::first_text;
