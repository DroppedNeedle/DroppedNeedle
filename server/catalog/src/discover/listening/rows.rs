//! The rows the listening reads answer with, shared by every feature.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::metadata::mapping::year_of;
use crate::metadata::models::{AlbumRef, ReleaseType};

pub use crate::discover::models::StatsRange;
pub use droppedneedle_kernel::runtime_config::sections::ListenSource;

/// One user's listening services, resolved once per build.
#[derive(Debug, Clone, Default)]
pub struct UserMusic {
    /// ListenBrainz username, when the user linked an account.
    pub listenbrainz: Option<String>,
    /// Whether a Jellyfin connection resolves for this user.
    pub jellyfin: bool,
}

/// Which Jellyfin artist list seeds a deck.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JellyfinList {
    /// Most played artists.
    MostPlayed,
    /// Favorite artists.
    Favorites,
}

/// One artist row from any provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtistRow {
    /// Artist name.
    pub name: String,
    /// MusicBrainz artist id, when the provider knows it.
    pub mbid: Option<String>,
    /// Listens or plays behind the row, when the provider counts them.
    pub listen_count: Option<i64>,
}

/// One release from ListenBrainz's sitewide fresh releases, as kept. Ids
/// are lowercased.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreshRow {
    /// Release group id.
    pub release_group_mbid: String,
    /// Release title.
    pub title: String,
    /// The artist credit as it reads.
    pub artist_name: String,
    /// Credited artist ids, in credit order; never empty.
    pub artist_mbids: Vec<String>,
    /// Release date, `YYYY-MM-DD`.
    pub release_date: String,
    /// The release group's primary type, as MusicBrainz spells it.
    pub primary_type: Option<String>,
    /// Its secondary type, when it has one.
    pub secondary_type: Option<String>,
}

/// One album row keyed by its release group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlbumRow {
    /// MusicBrainz release-group id.
    pub release_group_mbid: String,
    /// Album title.
    pub title: String,
    /// Credited artist name.
    pub artist_name: String,
    /// MusicBrainz id of the first credited artist, when known.
    pub artist_mbid: Option<String>,
    /// What the provider said about the album; rows kept before these
    /// were read have none.
    #[serde(default)]
    pub facts: AlbumFacts,
}

impl AlbumRow {
    /// `item` showing the album's first release date, year and type.
    pub fn shown(&self, mut item: AlbumRef) -> AlbumRef {
        if let Some(date) = &self.facts.first_release_date {
            item.year = year_of(Some(date));
            item.release_date = Some(date.clone());
        }
        item.release_type = ReleaseType::from_primary_type(self.facts.primary_type.as_deref());
        item
    }
}

/// The release-group facts a provider sent with an album row. `None` is
/// not known: ListenBrainz's top albums carry no secondary types.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AlbumFacts {
    /// MusicBrainz primary type, as sent (`Album`, `EP`, `Single`, ...).
    #[serde(default)]
    pub primary_type: Option<String>,
    /// MusicBrainz secondary types, as sent (`Live`, `Compilation`, ...).
    #[serde(default)]
    pub secondary_types: Option<Vec<String>>,
    /// First release date, `YYYY` or finer.
    #[serde(default)]
    pub first_release_date: Option<String>,
    /// Distinct listeners.
    #[serde(default)]
    pub listeners: Option<i64>,
    /// MusicBrainz ids of every credited artist, in credit order.
    #[serde(default)]
    pub credited_artist_mbids: Option<Vec<String>>,
}

/// An album row with the listens that rank it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedAlbum {
    /// The album.
    pub album: AlbumRow,
    /// Listens behind the rank (0 when the provider does not count).
    pub listen_count: i64,
}

/// A similar artist with its similarity, from 0 to 1: ListenBrainz's
/// scaled so its best is 1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredArtist {
    /// The artist.
    pub artist: ArtistRow,
    /// Similarity score.
    pub score: f64,
}

/// One artist from the user's Jellyfin play history.
#[derive(Debug, Clone, PartialEq)]
pub struct PlayedArtist {
    /// Artist name.
    pub name: String,
    /// MusicBrainz artist id, when Jellyfin has it.
    pub mbid: Option<String>,
    /// The user's plays.
    pub play_count: i64,
    /// The user's last play (ISO 8601), when known.
    pub last_played: Option<String>,
    /// Artwork URL served through the remotes proxy, when there is art.
    pub image_url: Option<String>,
}

/// One track of the weekly exploration playlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaylistTrack {
    /// Track title.
    pub title: String,
    /// Credited artist.
    pub creator: String,
    /// Album title.
    pub album: String,
    /// Recording MBID, when known.
    pub recording_mbid: Option<String>,
    /// First credited artist MBID, when known.
    pub artist_mbid: Option<String>,
    /// Release the cover comes from, when known.
    pub caa_release_mbid: Option<String>,
    /// Length in milliseconds, when known.
    pub duration_ms: Option<i64>,
}

/// The user's newest weekly exploration playlist.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeeklyPlaylist {
    /// Playlist title.
    pub title: String,
    /// Playlist date as ListenBrainz sends it.
    pub date: String,
    /// The playlist's page on ListenBrainz.
    pub source_url: String,
    /// Tracks in order.
    pub tracks: Vec<PlaylistTrack>,
}

/// The mode of a source whose settings do not read.
const UNREADABLE_MODE: &str = "unreadable";

/// The MusicBrainz source the page is built against: activity recorded
/// under one source is not serviced after a switch to another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceContext {
    /// Source tier (`official`, `community`, ...).
    pub mode: String,
    /// Source identity.
    pub id: String,
    /// Source generation.
    pub generation: i64,
}

impl SourceContext {
    /// The context while the MusicBrainz settings do not read.
    pub fn unreadable() -> Self {
        Self {
            mode: UNREADABLE_MODE.to_owned(),
            id: crate::metadata::upstream::UNREADABLE_NAMESPACE.to_owned(),
            generation: 0,
        }
    }

    /// The cache namespace of this source: `<id>:g<generation>`, so a
    /// source switch or a new generation starts fresh answers.
    pub fn namespace(&self) -> String {
        if self.mode == UNREADABLE_MODE {
            return self.id.clone();
        }
        format!("{}:g{}", self.id, self.generation)
    }

    /// The key activity rows carry: a compact JSON triple. Quirk (v2): the
    /// spelling is v2's so migrated rows keep working.
    pub fn key(&self) -> String {
        serde_json::to_string(&(&self.mode, &self.id, self.generation))
            .unwrap_or_else(|_| format!("[\"{}\",\"{}\",{}]", self.mode, self.id, self.generation))
    }
}

/// One loved track from ListenBrainz feedback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LovedTrack {
    /// Track title.
    pub name: String,
    /// Credited artist name.
    pub artist_name: String,
    /// First credited artist MBID, when known.
    pub artist_mbid: Option<String>,
    /// Album title, when known.
    pub album_name: Option<String>,
    /// Recording MBID, when known.
    pub recording_mbid: Option<String>,
    /// Cover URL, when known.
    pub image_url: Option<String>,
}

/// One release group carrying a tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TagAlbum {
    /// Release-group MBID.
    pub release_group_mbid: String,
    /// Album title.
    pub title: String,
    /// Credited artist name.
    pub artist_name: String,
    /// MusicBrainz id of the first credited artist, when known.
    pub artist_mbid: Option<String>,
    /// First release year, when known.
    pub year: Option<i64>,
}

impl TagAlbum {
    /// The album as a plain row.
    pub fn row(self) -> AlbumRow {
        AlbumRow {
            release_group_mbid: self.release_group_mbid,
            title: self.title,
            artist_name: self.artist_name,
            artist_mbid: self.artist_mbid,
            facts: AlbumFacts::default(),
        }
    }
}

/// One album from a ListenBrainz statistics list. Sitewide and user lists
/// keep rows ListenBrainz could not map to a release group.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListenedAlbum {
    /// MusicBrainz release-group id, when mapped.
    pub release_group_mbid: Option<String>,
    /// Album title.
    pub title: String,
    /// Credited artist name.
    pub artist_name: String,
    /// MusicBrainz id of the first credited artist, when known.
    pub artist_mbid: Option<String>,
    /// Listens behind the rank.
    pub listen_count: i64,
}

impl ListenedAlbum {
    /// The album with its listens, when it maps to a release group.
    pub fn ranked(self) -> Option<RankedAlbum> {
        Some(RankedAlbum {
            album: AlbumRow {
                release_group_mbid: self.release_group_mbid?,
                title: self.title,
                artist_name: self.artist_name,
                artist_mbid: self.artist_mbid,
                facts: AlbumFacts::default(),
            },
            listen_count: self.listen_count,
        })
    }

    /// The album as a plain row, when it maps to a release group.
    pub fn row(self) -> Option<AlbumRow> {
        self.ranked().map(|ranked| ranked.album)
    }
}

/// `rows` with one row per album: deduplicates both by release-group MBID and
/// by normalized `(artist, title)` so ListenBrainz rows without a release-group
/// id never repeat on chart pages. When two rows match, keeps the one with an
/// MBID over one without, breaking ties by the higher listen count, in the
/// first row's position.
pub fn one_per_album<T>(
    rows: Vec<T>,
    group: impl Fn(&T) -> Option<&str>,
    name_key: impl Fn(&T) -> Option<(String, String)>,
    listens: impl Fn(&T) -> i64,
) -> Vec<T> {
    let mut kept: Vec<T> = Vec::with_capacity(rows.len());
    let mut by_group: HashMap<String, usize> = HashMap::new();
    let mut by_name: HashMap<(String, String), usize> = HashMap::new();
    for row in rows {
        let gkey = group(&row)
            .map(|id| id.trim().to_ascii_lowercase())
            .filter(|id| !id.is_empty());
        let nkey = name_key(&row).filter(|(_, title)| !title.is_empty());
        let existing = gkey
            .as_ref()
            .and_then(|key| by_group.get(key).copied())
            .or_else(|| {
                nkey.as_ref()
                    .and_then(|key| by_name.get(key).copied())
                    .filter(|&index| {
                        gkey.is_none()
                            || kept.get(index).is_some_and(|first| {
                                group(first).is_none_or(|id| id.trim().is_empty())
                            })
                    })
            });
        if let Some(index) = existing {
            if let Some(first) = kept.get_mut(index) {
                let first_has_group = group(first).is_some_and(|id| !id.trim().is_empty());
                let row_has_group = gkey.is_some();
                let replace = (row_has_group && !first_has_group)
                    || (row_has_group == first_has_group && listens(&row) > listens(first));
                if replace {
                    *first = row;
                }
            }
            if let Some(key) = gkey {
                by_group.entry(key).or_insert(index);
            }
            if let Some(key) = nkey {
                by_name.entry(key).or_insert(index);
            }
        } else {
            let index = kept.len();
            if let Some(key) = gkey {
                by_group.insert(key, index);
            }
            if let Some(key) = nkey {
                by_name.entry(key).or_insert(index);
            }
            kept.push(row);
        }
    }
    kept
}

/// `rows` with one row per release group: of the rows that share one, the
/// one with the most listens, in the first one's place. ListenBrainz's
/// sitewide chart can list a release group twice. Rows without a group
/// are kept as they are.
pub fn one_per_group<T>(
    rows: Vec<T>,
    group: impl Fn(&T) -> Option<&str>,
    listens: impl Fn(&T) -> i64,
) -> Vec<T> {
    let mut kept: Vec<T> = Vec::with_capacity(rows.len());
    let mut at: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let Some(key) = group(&row).map(str::to_ascii_lowercase) else {
            kept.push(row);
            continue;
        };
        match at.get(&key).and_then(|&index| kept.get_mut(index)) {
            Some(first) => {
                if listens(&row) > listens(first) {
                    *first = row;
                }
            }
            None => {
                at.insert(key, kept.len());
                kept.push(row);
            }
        }
    }
    kept
}
