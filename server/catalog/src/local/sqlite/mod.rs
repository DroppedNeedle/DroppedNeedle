//! The library pages' reads on [`LocalCatalog`], and the caller's
//! favorites.
//!
//! Conventions:
//!
//! - Every track read filters `local_tracks.availability = 'indexed'`.
//!   Missing or excluded files are invisible here, which is what keeps all
//!   counts streamable-only.
//! - Text filters match the pre-folded columns (`title_folded`,
//!   `album_artist_name_folded`, `folded_name`) with an escaped LIKE pattern
//!   folded by the shared [`fold_text`](droppedneedle_kernel::db::fold_text), the
//!   same fold the scan path writes.
//! - Optional filters bind NULL-means-absent so every statement keeps a
//!   static bind list; only id IN-lists build placeholders.
//! - Retired artists (`retired_into_artist_id` set) are merged away and read
//!   as absent everywhere. Live, owned albums and a track's recording id
//!   mean what [`super::sql`] says.
//! - Long lists page by keyset: each page reads the rows after the last
//!   one sent, in an order that ends in the row id, so a deep page costs
//!   what the first does. Their totals come from the maintained counts or
//!   are remembered per catalog revision.
//! - List methods page ids first, then aggregate over the page only; the
//!   read models (trigram FTS index, maintained format totals) keep
//!   text search and stats off full scans.
//! - Each list takes the caller's [`LibraryView`]. Where it narrows nothing
//!   the statements here run as they are; where it does, the rule lists
//!   answer (`rules/*/eval.rs`), whose statements take the view.
//! - Track text search runs through the trigram FTS index: every word of 3
//!   or more characters must appear in the title, artist or album (any
//!   column, any order), so "midnight radio" finds a "Radio" track by a
//!   "Midnight" artist. Queries with no such word keep the LIKE substring
//!   match.

mod albums_artists;
pub(crate) mod filters;
mod tracks_and_meta;

pub(crate) use albums_artists::hydrate_artists_on_conn;
pub(crate) use filters::{
    Start, TextSearch, album_filter_values, albums_by_id_on_conn, any_dash, dashes_as_spaces,
    first_total, key_of, like_pattern, name_filter, rating_values, split_page, track_filter_values,
};
pub(crate) use tracks_and_meta::{PlacedPage, tracks_for_ids_on_conn};
