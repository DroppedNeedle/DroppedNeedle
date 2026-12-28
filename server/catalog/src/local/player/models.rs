//! Public player track, album, query, ordering, play-stat, and SQL shape
//! types used by Subsonic and Jellyfin adapters.

use std::collections::HashMap;

use droppedneedle_kernel::events::PlayQueueTrack;

use crate::local::stores::AlbumRecord;

/// One streamable track with everything a player shows.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlayerTrack {
    /// Local track id.
    pub id: String,
    /// Title.
    pub title: String,
    /// Owning local album id.
    pub album_id: String,
    /// Album title.
    pub album_title: String,
    /// Track artist display name.
    pub artist_name: String,
    /// Lead track artist id, when credited.
    pub artist_id: Option<String>,
    /// Album artist id.
    pub album_artist_id: String,
    /// Album artist display name.
    pub album_artist_name: Option<String>,
    /// Disc number.
    pub disc_number: i64,
    /// Track number.
    pub track_number: i64,
    /// Year.
    pub year: Option<i64>,
    /// Genres in tag order.
    pub genres: Vec<String>,
    /// Duration, seconds.
    pub duration_seconds: Option<f64>,
    /// Container label, lowercased.
    pub format: String,
    /// Bit rate, kbps.
    pub bit_rate: Option<i64>,
    /// Sample rate, Hz.
    pub sample_rate: Option<i64>,
    /// Bit depth.
    pub bit_depth: Option<i64>,
    /// Channels.
    pub channels: Option<i64>,
    /// File size, bytes.
    pub file_size_bytes: i64,
    /// Path under the track's own library folder.
    pub relative_path: String,
    /// Import time, unix seconds.
    pub date_added: Option<f64>,
    /// Title sort tag.
    pub sort_name: Option<String>,
    /// Disc subtitle tag.
    pub disc_subtitle: Option<String>,
    /// Recording MBID: the match row's, else the embedded tag.
    pub recording_mbid: Option<String>,
    /// Track artist MBID, when the artist is identified.
    pub artist_mbid: Option<String>,
    /// Album artist MBID, when identified.
    pub album_artist_mbid: Option<String>,
    /// Album release group, when identified.
    pub release_group_mbid: Option<String>,
    /// Release type tag.
    pub release_type: Option<String>,
    /// Replay gain: track gain dB.
    pub replaygain_track_gain: Option<f64>,
    /// Replay gain: album gain dB.
    pub replaygain_album_gain: Option<f64>,
    /// Replay gain: track peak.
    pub replaygain_track_peak: Option<f64>,
    /// Replay gain: album peak.
    pub replaygain_album_peak: Option<f64>,
    /// Whether the album has stored artwork.
    pub cover_available: bool,
    /// The version of the album's own art, when it has some.
    pub art_version: Option<i64>,
    /// Whether the track's file carries lyrics, as the lyrics sweep found.
    pub has_lyrics: bool,
}

impl PlayerTrack {
    /// The codec a browser needs to know, where `format` is the file's
    /// suffix: `alac` for an MP4 file with a bit depth, which only ALAC has.
    /// The rule of `track_codec!` in `super::sql`.
    pub fn codec(&self) -> &str {
        if self.format == "m4a" && self.bit_depth.is_some() {
            "alac"
        } else {
            &self.format
        }
    }
}

impl From<PlayerTrack> for PlayQueueTrack {
    fn from(track: PlayerTrack) -> Self {
        let format = track.codec().to_owned();
        Self {
            id: track.id,
            title: track.title,
            artist_name: track.artist_name,
            artist_id: track.artist_id,
            album_id: track.album_id,
            album_title: track.album_title,
            disc_number: track.disc_number,
            track_number: track.track_number,
            duration_seconds: track.duration_seconds,
            format,
            bit_rate: track.bit_rate,
            sample_rate: track.sample_rate,
            bit_depth: track.bit_depth,
            channels: track.channels,
        }
    }
}

/// Per artist id: the summed length in seconds and the number of the
/// streamable tracks crediting it (`artist_durations`).
pub type ArtistTracks = HashMap<String, (f64, u64)>;

/// One live album-artist credit on an album, in tag position order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlbumArtistCredit {
    /// Local artist id.
    pub artist_id: String,
    /// Artist display name.
    pub name: String,
    /// Linked MusicBrainz artist id, when identified.
    pub artist_mbid: Option<String>,
}

/// One album with the extra facts players show.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerAlbum {
    /// The catalog row.
    pub record: AlbumRecord,
    /// Genres from indexed tracks, most common first then by name.
    pub genres: Vec<String>,
    /// Album sort name.
    pub sort_name: Option<String>,
    /// Original release date, `YYYY[-MM[-DD]]`.
    pub original_release_date: Option<String>,
    /// Release date, `YYYY[-MM[-DD]]`: the one every indexed track's tags
    /// give, else none.
    pub release_date: Option<String>,
    /// The release type most of the album's indexed tracks carry, trimmed
    /// and lowercased; none when no track carries one.
    pub release_type: Option<String>,
}

/// Track filters; every set field narrows.
#[derive(Debug, Clone, Default)]
pub struct TrackQuery {
    /// Title/artist/album search: every word, any column.
    pub q: Option<String>,
    /// Exact title, matched folded.
    pub title: Option<String>,
    /// One album.
    pub album_id: Option<String>,
    /// Credited (any position) artist ids.
    pub artist_ids: Vec<String>,
    /// Album artist ids.
    pub album_artist_ids: Vec<String>,
    /// Genre, matched folded.
    pub genre: Option<String>,
    /// Lowest year, inclusive.
    pub year_from: Option<i64>,
    /// Highest year, inclusive.
    pub year_to: Option<i64>,
    /// Exact track or album artist name, matched folded.
    pub artist_name: Option<String>,
    /// The user whose plays and marks `played` and the play-history orders
    /// read.
    pub listener: Option<String>,
    /// Only tracks that are played for the listener (`true`) or not
    /// (`false`), as [`PlayedValues`] says.
    pub played: Option<bool>,
    /// When set, restrict to tracks favorited by this user id and drive the
    /// query from `catalog_user_favorites`.
    pub favorites_of: Option<String>,
}

/// A sort key the player protocols can ask for in either direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderKey {
    /// Import time.
    Added,
    /// Title.
    Title,
    /// Year; unknown years sort first ascending.
    Year,
    /// The listener's last play; never played sorts first ascending.
    LastPlayed,
    /// The listener's play count.
    PlayCount,
}

/// Track orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackOrder {
    /// Album artist, album, disc, track.
    Album,
    /// Disc then track (one album's running order).
    Disc,
    /// Title.
    Title,
    /// Newest import first.
    Newest,
    /// A fresh random sample on every call; for one-shot lists
    /// (getRandomSongs, mixes), not for paging.
    Random,
    /// One fixed shuffle per seed: pages of the same seed never repeat or
    /// skip a track. Callers draw the seed with [`ShuffleSeeds`].
    Shuffle(u32),
    /// Insertion order (`search_key`): the full-library sync order. Pages
    /// walk the tracks in key order, and pages already read stay put while
    /// a scan appends tracks.
    Natural,
    /// Most recently favorited first (for `favorites_of` queries).
    Favorited,
    /// One key, ascending or (`true`) descending; ids break ties in the
    /// same direction.
    By(OrderKey, bool),
}

/// Album filters; every set field narrows.
#[derive(Debug, Clone, Default)]
pub struct AlbumQuery {
    /// Title/artist substring.
    pub q: Option<String>,
    /// One album artist.
    pub artist_id: Option<String>,
    /// Any of these album artists.
    pub album_artist_ids: Vec<String>,
    /// Albums where one of these artists is credited on a track but is
    /// not the album artist ("appears on").
    pub appears_on: Vec<String>,
    /// Genre, matched folded on any track.
    pub genre: Option<String>,
    /// Lowest year, inclusive.
    pub year_from: Option<i64>,
    /// Highest year, inclusive.
    pub year_to: Option<i64>,
    /// The user whose plays and marks `played` and the play-history orders
    /// read.
    pub listener: Option<String>,
    /// Only albums that are played for the listener (`true`) or not
    /// (`false`), as [`PlayedValues`] says.
    pub played: Option<bool>,
    /// When set, restrict to albums favorited by this user id and drive the
    /// query from `catalog_user_favorites`.
    pub favorites_of: Option<String>,
}

/// Album orders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlbumOrder {
    /// Newest import first.
    Newest,
    /// Title.
    Title,
    /// Album artist, then title.
    Artist,
    /// Year ascending, unknown last.
    YearAsc,
    /// Year descending, unknown last.
    YearDesc,
    /// One fixed shuffle per seed, for paging (see [`TrackOrder::Shuffle`]).
    Shuffle(u32),
    /// Insertion order (rowid).
    Natural,
    /// Most recently favorited first (for `favorites_of` queries).
    Favorited,
    /// One key, ascending or (`true`) descending; ids break ties in the
    /// same direction.
    By(OrderKey, bool),
}

/// Play statistics for one item: count and last play (unix seconds).
pub type PlayStat = (u64, Option<f64>);

/// One listener's values for a track or an album in Jellyfin answers,
/// where a played mark and an unplayed mark weigh against the plays.
///
/// A track's counted plays are the listener's plays of it later than its
/// unplayed mark, in whole seconds, or all of them when it has none. Its
/// play count is that number, or 1 when it is marked played and has none;
/// its last play is the latest counted play, else the played mark; it is
/// played when its count is above 0.
///
/// An album's play count is the sum of its tracks' (every track on it,
/// streamable or not) plus the plays filed under it with no track, which a
/// mark never cuts off; its last play is the latest of theirs; it is
/// played when every streamable track on it is.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PlayedValues {
    /// Play count.
    pub plays: u64,
    /// Last play, unix seconds.
    pub last_played: Option<f64>,
    /// Whether it counts as played.
    pub played: bool,
}

/// The MusicBrainz ids player apps are sent for one album.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AlbumIds {
    /// True when these are the album's match row's ids (a guess's
    /// included), false when they are the ones its files' tags agree on.
    pub matched: bool,
    /// Release.
    pub release_mbid: Option<String>,
    /// Release group.
    pub release_group_mbid: Option<String>,
}

/// What one disc's indexed tracks carry in their tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscTotals {
    /// The disc number.
    pub disc: u32,
    /// The largest track total its tracks carry.
    pub total_tracks: Option<u32>,
    /// The largest disc total its tracks carry.
    pub total_discs: Option<u32>,
}

/// The songs an album's release has by its files' tags: each disc's track
/// total, summed over discs 1 to N, where N is the largest disc total or
/// disc number the tags carry. `None` when a disc in that range has no
/// known track total, which is also the case for a disc none of the
/// album's files is on.
#[must_use]
pub fn tagged_song_count(discs: &[DiscTotals]) -> Option<u32> {
    let last = discs
        .iter()
        .map(|disc| disc.disc.max(1).max(disc.total_discs.unwrap_or(0)))
        .max()?;
    (1..=last).try_fold(0u32, |sum, number| {
        let total = discs
            .iter()
            .filter(|disc| disc.disc.max(1) == number)
            .filter_map(|disc| disc.total_tracks)
            .max()?;
        sum.checked_add(total)
    })
}

/// MusicBrainz ids for player answers, by local id. An album or artist
/// with no id is absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlayerIds {
    /// Per album.
    pub albums: HashMap<String, AlbumIds>,
    /// Per artist.
    pub artists: HashMap<String, String>,
}

pub(crate) mod shapes {
    droppedneedle_kernel::sql_choice! {
        /// How a player track list matches its text.
        pub enum TextMatch {
            /// No text filter.
            Off,
            /// The whole query as a substring of the title, artist or album.
            Like,
            /// The FTS index.
            Words,
            /// The FTS index, with one short word as a substring.
            OneShort,
            /// The FTS index, with two short words as substrings.
            TwoShort,
            /// The FTS index, with more short words as substrings.
            ManyShort,
        }
    }

    droppedneedle_kernel::sql_choice! {
        /// The played filter of a player list.
        pub enum PlayedFilter {
            /// Played or not.
            Any,
            /// Only the listener's played items.
            Played,
            /// Only the rest.
            Unplayed,
        }
    }

    droppedneedle_kernel::sql_choice! {
        /// The track filters that steer a statement's plan, so each set is its
        /// own statement. The others bind NULL when unset.
        pub struct TrackShape {
            /// How the text matches.
            pub text: TextMatch,
            /// Some album artists, which reads the album row.
            pub album_artists: bool,
            /// A lowest or highest year.
            pub years: bool,
            /// Any of the credited artists, genre or exact artist name.
            pub scoped: bool,
            /// The played filter.
            pub played: PlayedFilter,
        }
    }

    droppedneedle_kernel::sql_choice! {
        /// A player track page's order outside the play history.
        pub enum TrackSequence {
            /// Album artist, album, disc, track.
            Album,
            /// Disc then track.
            Disc,
            /// Title ascending.
            Title,
            /// Newest import first.
            Newest,
            /// A fresh random sample.
            Random,
            /// One fixed shuffle per seed.
            Shuffle,
            /// Insertion order.
            Natural,
            /// Import time ascending.
            AddedUp,
            /// Import time descending.
            AddedDown,
            /// Title descending.
            TitleDown,
            /// Year ascending.
            YearUp,
            /// Year descending.
            YearDown,
        }
    }

    droppedneedle_kernel::sql_choice! {
        /// The album filters that steer a statement's plan. The others bind
        /// NULL when unset.
        pub struct AlbumShape {
            /// One album artist.
            pub artist: bool,
            /// Any of some album artists.
            pub album_artists: bool,
            /// Albums some artists appear on without leading.
            pub appears: bool,
            /// A genre on any streamable track.
            pub genre: bool,
            /// The title or artist pattern, or years.
            pub scoped: bool,
            /// The played filter.
            pub played: PlayedFilter,
        }
    }

    droppedneedle_kernel::sql_choice! {
        /// A player album page's order outside the play history.
        pub enum AlbumSequence {
            /// Newest import first.
            Newest,
            /// Title ascending.
            Title,
            /// Album artist, then title.
            Artist,
            /// Year ascending, unknown last.
            Year,
            /// Year descending, unknown last.
            YearDescending,
            /// One fixed shuffle per seed.
            Shuffle,
            /// Insertion order.
            Natural,
            /// Import time ascending.
            AddedUp,
            /// Import time descending.
            AddedDown,
            /// Title descending.
            TitleDown,
            /// Year ascending, unknown first.
            YearUp,
            /// Year descending, unknown last.
            YearDown,
        }
    }

    droppedneedle_kernel::sql_choice! {
        /// The value a play-history order sorts by.
        pub enum HistoryKey {
            /// The last play.
            LastPlayed,
            /// The play count.
            PlayCount,
        }
    }

    droppedneedle_kernel::sql_choice! {
        /// What an id names.
        pub enum ItemKind {
            /// An artist.
            Artist,
            /// An album.
            Album,
            /// A track.
            Track,
        }
    }

    impl TrackShape {
        /// No filter but streamability.
        pub const OPEN: Self = Self {
            text: TextMatch::Off,
            album_artists: false,
            years: false,
            scoped: false,
            played: PlayedFilter::Any,
        };
    }

    droppedneedle_kernel::sql_choice! {
        /// The tracks a player track statement is narrowed to by an index: the
        /// whole library, one album, one exact title, or both.
        pub enum TrackKey {
            /// The whole library.
            Open,
            /// One album.
            Album,
            /// One exact title.
            Title,
            /// One exact title on one album.
            AlbumAndTitle,
        }
    }
}

pub(crate) use shapes::{
    AlbumSequence, AlbumShape, HistoryKey, ItemKind, PlayedFilter, TextMatch, TrackKey,
    TrackSequence, TrackShape,
};

droppedneedle_kernel::sql_choice! {
    /// A [`TrackKey`] that names one album.
    pub(crate) enum AlbumKey {
        /// One album.
        Album,
        /// One exact title on one album.
        AlbumAndTitle,
    }
}

droppedneedle_kernel::sql_choice! {
    /// A [`TrackKey`] other than the whole library.
    pub(crate) enum KeyedBy {
        /// One album.
        Album,
        /// One exact title.
        Title,
        /// One exact title on one album.
        AlbumAndTitle,
    }
}
