//! Top albums, similar albums, more by artist, and shared discovery ranking
//! helpers.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use droppedneedle_kernel::db::fold_text;
use droppedneedle_kernel::runtime_config::sections::ListenSource;
use droppedneedle_providers::listenbrainz::ListenBrainzCredentials;
use droppedneedle_providers::{
    CacheKey, Fetched, Policy, ProviderError, RequestPriority, Source, listenbrainz,
};

use super::super::artist::{ReleaseGroupItem, checked_mbid};
use super::super::error::CatalogError;
use super::super::mapping;
use super::super::models::{
    AlbumRef, MoreByArtistResponse, ReleaseType, SimilarAlbumsResponse, TopAlbumsResponse,
};
use super::super::{Catalog, is_mbid};
use super::sections::Section;
use crate::cache_hold::CacheHold;
use crate::discover::feedback::Feedback;
use crate::discover::listening::gate;
use crate::discover::listening::shared;
use crate::discover::listening::{AlbumFacts, AlbumRow, RankedAlbum};
use crate::local::view::LibraryView;

/// Similar artists consulted for similar albums.
const SIMILAR_ALBUM_ARTISTS: usize = 5;
/// Albums taken per similar artist.
const ALBUMS_PER_SIMILAR_ARTIST: usize = 3;

impl Catalog {
    /// `GET /artists/{artist_mbid}/top-albums`. A page reads at user
    /// priority, the precache at background priority.
    pub async fn top_albums(
        &self,
        view: &LibraryView,
        mbid: &str,
        count: u32,
        source: Option<ListenSource>,
        priority: RequestPriority,
    ) -> Result<TopAlbumsResponse, CatalogError> {
        let answer = self
            .artist_section(
                view.user_id(),
                mbid,
                count,
                source,
                Section::TopAlbums,
                priority,
            )
            .await?;
        let mut albums = answer.rows.albums;
        self.flag_discovery_albums(view, &mut albums).await;
        Ok(TopAlbumsResponse {
            albums,
            source: answer.source,
            configured: answer.configured,
            asked_source: answer.asked,
            unavailable_sources: answer.unavailable,
            needs_account: answer.needs_account,
        })
    }

    /// `GET /albums/{album_id}/similar`: top albums of artists similar to
    /// this album's artist, answered by ListenBrainz.
    pub async fn similar_albums(
        &self,
        view: &LibraryView,
        raw_album: &str,
        raw_artist: &str,
        count: u32,
    ) -> Result<SimilarAlbumsResponse, CatalogError> {
        let album = checked_mbid(raw_album, "album")?;
        let artist = self.checked_artist_mbid(raw_artist).await?;
        let feedback = self.feedback(view.user_id()).await;
        let Some(mut albums) = self
            .similar_albums_listenbrainz(&album, &artist, count)
            .await
        else {
            return Ok(SimilarAlbumsResponse {
                albums: Vec::new(),
                source: ListenSource::Listenbrainz,
                configured: false,
            });
        };
        feedback.keep_albums(&mut albums);
        if !albums.is_empty() {
            self.flag_discovery_albums(view, &mut albums).await;
        }
        Ok(SimilarAlbumsResponse {
            albums,
            source: ListenSource::Listenbrainz,
            configured: true,
        })
    }

    /// ListenBrainz's similar albums: its similar artists and their most
    /// played albums. `None` while ListenBrainz reads are off.
    async fn similar_albums_listenbrainz(
        &self,
        album: &str,
        artist: &str,
        count: u32,
    ) -> Option<Vec<AlbumRef>> {
        let client = self.upstream().listenbrainz()?;
        let key = CacheKey::new(
            Source::ListenBrainz,
            &["similar_albums_dated", album, artist, &count.to_string()],
        );
        let (lb_album, lb_artist) = (album.to_owned(), artist.to_owned());
        let catalog = self.clone();
        // Album pages and radio wait on this.
        let priority = RequestPriority::UserInitiated;
        let rows = self
            .cached(
                &key,
                Policy::LISTENBRAINZ_ARTIST,
                priority,
                move |priority| async move {
                    let similar = shared::similar_artists(
                        catalog.facts(),
                        &client,
                        &lb_artist,
                        SIMILAR_ALBUM_ARTISTS,
                        priority,
                    )
                    .await
                    .map_err(CatalogError::Unavailable)?;
                    let similar: Vec<(String, String)> = similar
                        .into_iter()
                        .filter_map(|row| Some((row.artist.mbid?, row.artist.name)))
                        .filter(|(mbid, _)| is_mbid(mbid))
                        .take(SIMILAR_ALBUM_ARTISTS)
                        .collect();
                    let mut albums = Vec::new();
                    let mut hold = CacheHold::default();
                    for (similar_mbid, similar_name) in &similar {
                        let groups = match shared::artist_albums(
                            &catalog,
                            &client,
                            similar_mbid,
                            ALBUMS_PER_SIMILAR_ARTIST,
                            priority,
                        )
                        .await
                        {
                            Ok(Some(groups)) => groups,
                            // Still being read: shown without it and not kept.
                            Ok(None) => {
                                hold.local();
                                continue;
                            }
                            Err(error) => {
                                hold.provider(&error);
                                continue;
                            }
                        };
                        for group in groups {
                            if group
                                .album
                                .release_group_mbid
                                .eq_ignore_ascii_case(&lb_album)
                            {
                                continue;
                            }
                            let mut album = album_ref_from_ranked(group);
                            album
                                .artist_name
                                .get_or_insert_with(|| similar_name.clone());
                            album.artist_id = Some(similar_mbid.clone());
                            albums.push(album);
                        }
                        if albums.len() >= count as usize {
                            break;
                        }
                    }
                    albums.truncate(count as usize);
                    Ok(if hold != CacheHold::default() {
                        Fetched::Partial(albums)
                    } else if albums.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(albums)
                    })
                },
            )
            .await;
        // A failure was recorded where it happened; the section is empty.
        Some(rows.ok().flatten().unwrap_or_default())
    }

    /// `GET /albums/{album_id}/more-by-artist`: the artist's other release
    /// groups, in MusicBrainz order. A dead MusicBrainz reads as empty, which
    /// keeps the album page up.
    pub async fn more_by_artist(
        &self,
        view: &LibraryView,
        raw_album: &str,
        raw_artist: &str,
        count: u32,
    ) -> Result<MoreByArtistResponse, CatalogError> {
        let artist = self.checked_artist_mbid(raw_artist).await?;
        let album = raw_album.trim().to_ascii_lowercase();
        let list = match self
            .release_groups(&artist, RequestPriority::UserInitiated)
            .await
        {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(artist = %artist, %error, "more-by-artist unavailable");
                return Ok(MoreByArtistResponse {
                    albums: Vec::new(),
                    artist_name: String::new(),
                });
            }
        };
        let artist_name = list
            .items
            .iter()
            .find_map(|item| item.artist_name.clone())
            .unwrap_or_default();
        let mut ordered: Vec<_> = list
            .items
            .iter()
            .filter(|item| item.id.to_ascii_lowercase() != album)
            .collect();
        ordered.sort_by(|a, b| {
            more_by_artist_tier(a)
                .cmp(&more_by_artist_tier(b))
                .then_with(|| {
                    let a_date = a.first_release_date.as_deref().unwrap_or("");
                    let b_date = b.first_release_date.as_deref().unwrap_or("");
                    b_date.cmp(a_date)
                })
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut albums: Vec<AlbumRef> = ordered
            .into_iter()
            .take(count as usize)
            .map(|item| AlbumRef {
                musicbrainz_id: Some(item.id.clone()),
                artist_name: Some(
                    item.artist_name
                        .clone()
                        .unwrap_or_else(|| artist_name.clone()),
                ),
                artist_id: Some(artist.clone()),
                year: mapping::year_of(item.first_release_date.as_deref()),
                ..AlbumRef::titled(item.title.clone().unwrap_or_else(|| "Unknown".to_owned()))
            })
            .collect();
        self.flag_discovery_albums(view, &mut albums).await;
        Ok(MoreByArtistResponse {
            albums,
            artist_name,
        })
    }

    /// What the person told Discover to hide, which the similar lists
    /// leave out.
    pub(super) async fn feedback(&self, user_id: &str) -> Feedback {
        Feedback::load_or_none(
            self.local().db(),
            user_id,
            self.upstream().cache().clock().now_ms(),
            "similar lists",
        )
        .await
    }

    /// Mark `albums` held by the server, where each stands for `view`,
    /// and which have an open request.
    async fn flag_discovery_albums(&self, view: &LibraryView, albums: &mut [AlbumRef]) {
        let ids: Vec<String> = albums
            .iter()
            .filter_map(|album| album.musicbrainz_id.clone())
            .collect();
        let (owned, requested) = self.album_flags(view, &ids).await;
        for album in albums {
            let Some(id) = album.musicbrainz_id.as_deref().map(str::to_ascii_lowercase) else {
                continue;
            };
            let held = owned.get(&id);
            album.in_library = held.is_some();
            album.place = held.map_or(crate::local::models::LibraryPlace::NotHeld, |held| {
                held.place
            });
            if let Some(held) = held {
                album.local_id.get_or_insert_with(|| held.local_id.clone());
            }
            album.requested = !album.in_library && requested.contains(&id);
            album.cover_url = mapping::release_group_cover_url(&id);
        }
    }
}

/// Convert a kept [`RankedAlbum`] row to an [`AlbumRef`].
pub(super) fn album_ref_from_ranked(group: RankedAlbum) -> AlbumRef {
    let release_date = group
        .album
        .facts
        .first_release_date
        .filter(|date| !date.is_empty());
    let year = mapping::year_of(release_date.as_deref());
    let release_type = ReleaseType::from_primary_type(group.album.facts.primary_type.as_deref());
    let listen_count = (group.listen_count > 0 || group.album.facts.listeners.is_some())
        .then_some(group.listen_count);
    AlbumRef {
        artist_name: (!group.album.artist_name.is_empty()).then_some(group.album.artist_name),
        artist_id: group.album.artist_mbid,
        musicbrainz_id: Some(group.album.release_group_mbid),
        release_date,
        year,
        release_type,
        listen_count,
        ..AlbumRef::titled(group.album.title)
    }
}

/// Ordering tier for `GET /albums/{album_id}/more-by-artist`: primary studio
/// albums first, then studio EPs, then secondary-typed albums/EPs (live,
/// compilations, soundtracks, remixes), then singles, then everything else.
fn more_by_artist_tier(item: &ReleaseGroupItem) -> u8 {
    let primary = item.primary_type.as_deref().map(str::trim).unwrap_or("");
    let has_secondary = !item.secondary_types.is_empty();
    if primary.eq_ignore_ascii_case("Album") {
        if has_secondary { 2 } else { 0 }
    } else if primary.eq_ignore_ascii_case("EP") {
        if has_secondary { 3 } else { 1 }
    } else if primary.eq_ignore_ascii_case("Single") {
        4
    } else {
        5
    }
}

/// Whether one MusicBrainz discography item passes the standard album/EP gate.
pub(super) fn item_may_offer(item: &ReleaseGroupItem, artist_mbid: &str) -> bool {
    let row = AlbumRow {
        release_group_mbid: item.id.trim().to_ascii_lowercase(),
        title: item.title.clone().unwrap_or_default(),
        artist_name: item.artist_name.clone().unwrap_or_default(),
        artist_mbid: Some(artist_mbid.to_owned()),
        facts: AlbumFacts {
            primary_type: item.primary_type.clone(),
            secondary_types: Some(item.secondary_types.clone()),
            first_release_date: item.first_release_date.clone(),
            listeners: None,
            credited_artist_mbids: Some(item.credited_artist_mbids.clone())
                .filter(|ids| !ids.is_empty()),
        },
    };
    gate::may_offer(&row, artist_mbid)
}

/// Rank MusicBrainz release groups in memory via anonymous ListenBrainz
/// `POST /1/popularity/release-group` counts, falling back to newest-first
/// ordering for uncounted groups or when the popularity call fails.
pub(super) async fn rank_release_groups_in_memory(
    client: &super::super::upstream::CatalogListenBrainz,
    artist_mbid: &str,
    items: Vec<ReleaseGroupItem>,
    count: usize,
    priority: RequestPriority,
    hold: &mut CacheHold,
) -> Vec<AlbumRef> {
    if items.is_empty() {
        return Vec::new();
    }
    let ids: Vec<String> = items
        .iter()
        .map(|item| item.id.trim().to_ascii_lowercase())
        .filter(|id| !id.is_empty())
        .collect();
    let counts: HashMap<String, listenbrainz::ReleaseGroupCounts> = match client
        .release_group_counts(&ids, &ListenBrainzCredentials::default(), priority)
        .await
    {
        Ok(found) => found
            .into_iter()
            .map(|(id, row)| (id.trim().to_ascii_lowercase(), row))
            .collect(),
        Err(error) => {
            hold.provider(&error);
            HashMap::new()
        }
    };
    let artist_lower = artist_mbid.trim().to_ascii_lowercase();
    let mut ranked: Vec<(Option<i64>, i64, Option<String>, AlbumRef)> = items
        .into_iter()
        .filter_map(|item| {
            let title = item.title.unwrap_or_default();
            if title.trim().is_empty() {
                return None;
            }
            let id = item.id.trim().to_ascii_lowercase();
            let entry = counts.get(&id);
            let listeners = entry.and_then(|c| c.listeners);
            let listen_count = entry.and_then(|c| c.listen_count).unwrap_or(0);
            let release_date = item.first_release_date.filter(|date| !date.is_empty());
            let year = mapping::year_of(release_date.as_deref());
            let release_type = ReleaseType::from_primary_type(item.primary_type.as_deref());
            let row = AlbumRef {
                artist_name: item.artist_name.filter(|name| !name.is_empty()),
                artist_id: Some(artist_lower.clone()),
                musicbrainz_id: Some(id),
                release_date: release_date.clone(),
                year,
                release_type,
                listen_count: entry.and_then(|c| c.listen_count),
                ..AlbumRef::titled(title)
            };
            Some((listeners, listen_count, release_date, row))
        })
        .collect();
    ranked.sort_by(|a, b| {
        let a_counted = a.0.is_some() || a.1 > 0;
        let b_counted = b.0.is_some() || b.1 > 0;
        match (a_counted, b_counted) {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            (true, true) => b.0.unwrap_or(0).cmp(&a.0.unwrap_or(0)).then(b.1.cmp(&a.1)),
            (false, false) => match (&a.2, &b.2) {
                (Some(left), Some(right)) => right.cmp(left),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            },
        }
    });
    ranked
        .into_iter()
        .take(count)
        .map(|(_, _, _, row)| row)
        .collect()
}

/// Raw top recordings for one artist, cached without `count` so top-songs
/// pages, daily mixes and `albums_from_recordings` all share one ListenBrainz
/// call regardless of how many rows each caller keeps.
pub(super) async fn cached_top_recordings(
    cache: &droppedneedle_providers::ProviderCacheStore,
    client: &super::super::upstream::CatalogListenBrainz,
    creds: &listenbrainz::ListenBrainzCredentials,
    (mbid, priority): (&str, RequestPriority),
    sent: Option<&AtomicU64>,
) -> Result<Vec<listenbrainz::TopRecording>, ProviderError> {
    let (rows, fetched_live) = client
        .cached_artist_top_recordings(cache, mbid, creds, priority)
        .await?;
    if let Some(sent) = sent
        && fetched_live
    {
        sent.fetch_add(1, Ordering::Relaxed);
    }
    Ok(rows)
}

/// Rebuild an artist's top albums from their most played recordings: listens
/// add up per release group (or per release title when the group is
/// unknown), most played first. The failure of the recordings read when
/// ListenBrainz failed; a failed release group lookup is noted in `hold`.
pub(super) async fn albums_from_recordings(
    cache: &droppedneedle_providers::ProviderCacheStore,
    client: &super::super::upstream::CatalogListenBrainz,
    creds: &listenbrainz::ListenBrainzCredentials,
    (mbid, count, priority): (&str, usize, RequestPriority),
    hold: &mut CacheHold,
) -> Result<Vec<AlbumRef>, ProviderError> {
    let mut recordings =
        cached_top_recordings(cache, client, creds, (mbid, priority), None).await?;
    recordings.truncate(count.saturating_mul(8).max(80));
    let ids: Vec<String> = recordings
        .iter()
        .filter_map(|recording| recording.recording_mbid.clone())
        .collect();
    let groups = client
        .cached_recording_groups(cache, &ids, creds, priority)
        .await
        .unwrap_or_else(|error| {
            hold.provider(&error);
            HashMap::new()
        });
    let mut order: Vec<String> = Vec::new();
    let mut totals: HashMap<String, AlbumRef> = HashMap::new();
    for recording in recordings {
        let group = recording
            .recording_mbid
            .as_ref()
            .and_then(|id| groups.get(id))
            .map(|group| group.to_ascii_lowercase());
        let title = recording.release_name.clone().unwrap_or_default();
        let key = match (&group, title.trim()) {
            (Some(group), _) => group.clone(),
            (None, "") => continue,
            (None, title) => format!("name:{}", title.to_lowercase()),
        };
        let entry = totals.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            AlbumRef {
                artist_name: Some(recording.artist_name.clone()),
                musicbrainz_id: group.clone(),
                listen_count: Some(0),
                ..AlbumRef::titled(if title.trim().is_empty() {
                    "Unknown".to_owned()
                } else {
                    title.trim().to_owned()
                })
            }
        });
        entry.listen_count = Some(entry.listen_count.unwrap_or(0) + recording.listen_count);
    }
    let mut albums: Vec<AlbumRef> = order
        .into_iter()
        .filter_map(|key| totals.remove(&key))
        .collect();
    albums.sort_by_key(|left| std::cmp::Reverse(left.listen_count));
    albums.truncate(count);
    Ok(albums)
}

/// Note a catalog read an answer was built past: a MusicBrainz outage
/// holds for its wait, a local failure is not cached, and absence or a
/// rejected id is a real answer.
pub(super) fn note_catalog_failure(hold: &mut CacheHold, error: &CatalogError) {
    match error {
        CatalogError::Unavailable(error) => hold.provider(error),
        CatalogError::Internal(_) => hold.local(),
        CatalogError::Invalid(_) | CatalogError::NotFound | CatalogError::Missing(_) => {}
    }
}

/// A title folded for matching across services: accents and case folded,
/// and every run of punctuation one space.
pub(super) fn title_key(title: &str) -> String {
    fold_text(title)
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}
