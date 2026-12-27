//! Discovery sections on artist and album pages: similar artists, top
//! songs, top albums, similar albums, and more by the same artist.
//!
//! ListenBrainz answers by default, with keyless MusicBrainz/iTunes fallbacks
//! where a person has not linked a ListenBrainz account.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use futures_util::FutureExt as _;
use serde::{Deserialize, Serialize};

use droppedneedle_kernel::db::fold_text;
use droppedneedle_kernel::runtime_config::sections::ListenSource;
use droppedneedle_providers::listenbrainz::ListenBrainzCredentials;
use droppedneedle_providers::musicbrainz::{
    Criticality, RecordingRelease, RecordingSearchHit, ReleaseGroupRef,
};
use droppedneedle_providers::{
    CacheKey, Fetched, Policy, ProviderError, RequestPriority, Source, listenbrainz, wikidata,
};

use super::artist::ReleaseGroupItem;
use super::artist::checked_mbid;
use super::error::CatalogError;
use super::mapping;
use super::models::{
    AlbumRef, ArtistRef, MoreByArtistResponse, ReleaseType, SimilarAlbumsResponse,
    SimilarArtistsResponse, TopAlbumsResponse, TopSong, TopSongsResponse,
};
use super::{Catalog, is_mbid, mb_error, mb_search_error};
use crate::artwork::warm::WarmTargets;
use crate::cache_hold::CacheHold;
use crate::discover::feedback::Feedback;
use crate::discover::listening::gate;
use crate::discover::listening::shared::{self, ArtistAlbumsRead};
use crate::discover::listening::similar::{self, Held};
use crate::discover::listening::{AlbumFacts, AlbumRow, RankedAlbum};
use crate::local::view::LibraryView;
use crate::metadata::library::LocalArtistSong;

/// Releases whose tracklists top songs look up, at most.
const MAX_TOP_SONG_RELEASES: usize = 10;
/// MusicBrainz requests one artist page makes to find its songs' albums,
/// at most: a search per song, and a lookup of the recording the service
/// names.
const MAX_SONG_LOOKUPS: usize = 20;
/// Similar artists consulted for similar albums.
const SIMILAR_ALBUM_ARTISTS: usize = 5;
/// Albums taken per similar artist.
const ALBUMS_PER_SIMILAR_ARTIST: usize = 3;

/// Which section is being built.
#[derive(Debug, Clone, Copy)]
pub(super) enum Section {
    Similar,
    TopSongs,
    TopAlbums,
}

impl Section {
    /// Whether ListenBrainz's shared per-artist endpoint requires a token
    /// (top albums and top songs both fall back to keyless paths cached under
    /// their own keys when no token is present, without polluting the linked
    /// ListenBrainz keys).
    fn needs_token(self) -> bool {
        matches!(self, Self::TopSongs | Self::TopAlbums)
    }

    /// The cache key part. A part names its row shape too, so a cached
    /// answer in an older shape is never read as the new one.
    fn key_part(self) -> &'static str {
        match self {
            Self::Similar => "similar_artist_refs",
            Self::TopSongs => "top_songs",
            Self::TopAlbums => "top_album_refs",
        }
    }
}

/// One section's raw rows before library flags, as cached.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SectionRows {
    similar: Vec<ArtistRef>,
    songs: Vec<TopSong>,
    albums: Vec<AlbumRef>,
}

impl SectionRows {
    fn is_empty(&self) -> bool {
        self.similar.is_empty() && self.songs.is_empty() && self.albums.is_empty()
    }
}

/// A section answer: rows, who answered, and whether that source is set up.
pub(super) struct Answer {
    rows: SectionRows,
    source: ListenSource,
    configured: bool,
    /// The source the caller asked for, or the preferred one.
    asked: ListenSource,
    /// Sources that failed, or are switched off, while the section was
    /// built.
    unavailable: Vec<ListenSource>,
    /// Sources that answer the section only for an account the person
    /// has not linked.
    needs_account: Vec<ListenSource>,
}

/// What a section fetch found: rows, kept when every read behind them
/// answered, "nothing there" when empty, and `Err` when the source failed
/// (a kept answer then stands in).
fn section_answer(
    rows: Option<SectionRows>,
    hold: CacheHold,
) -> Result<Fetched<SectionRows>, CatalogError> {
    let Some(rows) = rows else {
        return Err(CatalogError::Internal("discovery source failed".to_owned()));
    };
    Ok(if hold != CacheHold::default() {
        Fetched::Partial(rows)
    } else if rows.is_empty() {
        Fetched::Missing
    } else {
        Fetched::Found(rows)
    })
}

/// The answer of `source` with `rows`, saying it needs the person's
/// account when it was `refused` for want of one and has nothing.
fn answer_from(source: ListenSource, rows: Option<SectionRows>, refused: &AtomicBool) -> Answer {
    let rows = rows.unwrap_or_default();
    let needs_account = if refused.load(Ordering::Relaxed) && rows.is_empty() {
        vec![source]
    } else {
        Vec::new()
    };
    Answer {
        unavailable: Vec::new(),
        needs_account,
        rows,
        source,
        configured: true,
        asked: source,
    }
}

impl Catalog {
    /// Build one artist section from ListenBrainz, with no library marks:
    /// the precache warms it so.
    pub(super) async fn artist_section(
        &self,
        user_id: &str,
        raw_mbid: &str,
        count: u32,
        asked: Option<ListenSource>,
        section: Section,
        priority: RequestPriority,
    ) -> Result<Answer, CatalogError> {
        let mbid = self.checked_artist_mbid(raw_mbid).await?;
        let source = asked.unwrap_or_default();
        let mut answer = self
            .section_from(source, user_id, &mbid, count, section, priority)
            .await;
        if !answer.configured {
            answer.unavailable.push(source);
        }
        Ok(answer)
    }

    /// The cache key of one section from ListenBrainz. Top songs and top
    /// albums store a count-free canonical pool and truncate per caller.
    fn section_key(&self, mbid: &str, count: u32, section: Section) -> CacheKey {
        let count_part = count.to_string();
        match section {
            Section::TopAlbums | Section::TopSongs => CacheKey::new(
                Source::ListenBrainz,
                &[section.key_part(), &mbid.to_ascii_lowercase()],
            ),
            Section::Similar => CacheKey::new(
                Source::ListenBrainz,
                &[section.key_part(), &mbid.to_ascii_lowercase(), &count_part],
            ),
        }
    }

    async fn section_from(
        &self,
        source: ListenSource,
        user_id: &str,
        mbid: &str,
        count: u32,
        section: Section,
        priority: RequestPriority,
    ) -> Answer {
        let key = self.section_key(mbid, count, section);
        let unconfigured = Answer {
            rows: SectionRows::default(),
            source,
            configured: false,
            asked: source,
            unavailable: Vec::new(),
            needs_account: Vec::new(),
        };
        // Set when the read was not sent for want of the person's account.
        let refused = Arc::new(AtomicBool::new(false));
        let Some(client) = self.upstream().listenbrainz() else {
            return unconfigured;
        };
        let lender = self.upstream().lender(user_id);
        let cache = self.upstream().cache();
        if matches!(section, Section::Similar) {
            // The one similar-artists answer keeps its own rows, so
            // no section row is kept over it.
            let rows = self
                .listenbrainz_rows(
                    &client,
                    &lender,
                    (mbid, count, section, priority),
                    &mut CacheHold::default(),
                )
                .await;
            return match rows {
                Ok(rows) => answer_from(source, Some(rows), &refused),
                Err(_) => Answer {
                    unavailable: vec![source],
                    ..answer_from(source, None, &refused)
                },
            };
        }
        if section.needs_token()
            && !cache.fresh(&key).await
            && !shared::has_token(&lender.credentials().await)
        {
            // Not sent to ListenBrainz's token-gated endpoints without
            // the person's account: a held linked answer stands in
            // first; otherwise fall back to the keyless path cached
            // under its own key so linked users are never polluted.
            let mut held: Option<SectionRows> = cache.peek(&key).await.flatten();
            if let Some(rows) = &mut held
                && !rows.is_empty()
            {
                match section {
                    Section::TopAlbums => rows.albums.truncate(count as usize),
                    Section::TopSongs => rows.songs.truncate(count as usize),
                    Section::Similar => {}
                }
                return answer_from(source, held, &refused);
            }
            match section {
                Section::TopAlbums => {
                    return match self
                        .keyless_top_albums_section(&client, mbid, count, priority)
                        .await
                    {
                        Ok(albums) => answer_from(
                            source,
                            albums.map(|albums| SectionRows {
                                albums,
                                ..SectionRows::default()
                            }),
                            &refused,
                        ),
                        Err(_) => Answer {
                            unavailable: vec![source],
                            ..answer_from(source, None, &refused)
                        },
                    };
                }
                Section::TopSongs => {
                    let songs = self.keyless_itunes_top_songs(mbid, count, priority).await;
                    if !songs.is_empty() {
                        return answer_from(
                            source,
                            Some(SectionRows {
                                songs,
                                ..SectionRows::default()
                            }),
                            &refused,
                        );
                    }
                }
                Section::Similar => {}
            }
            refused.store(true, Ordering::Relaxed);
            return answer_from(source, None, &refused);
        }
        let catalog = self.clone();
        let mbid = mbid.to_owned();
        let refused_fetch = Arc::clone(&refused);
        /// Canonical pool stored under `listenbrainz:top_songs:<mbid>`, fitting
        /// in one ListenBrainz recording metadata batch (`RECORDING_BATCH = 300`).
        const TOP_SONGS_CANONICAL_POOL: u32 = 50;
        let fetch_count = match section {
            Section::TopAlbums => u32::MAX,
            Section::TopSongs => TOP_SONGS_CANONICAL_POOL,
            Section::Similar => count,
        };
        let rows = self
            .cached(
                &key,
                Policy::LISTENBRAINZ_ARTIST,
                priority,
                move |priority| async move {
                    let mut hold = CacheHold::default();
                    let rows = catalog
                        .listenbrainz_rows(
                            &client,
                            &lender,
                            (&mbid, fetch_count, section, priority),
                            &mut hold,
                        )
                        .await;
                    match rows {
                        // Nothing was sent: the person has no account
                        // for this read. What is held answers; nothing
                        // is kept, and it is no failure.
                        Err(ProviderError::NotConfigured { .. }) => {
                            refused_fetch.store(true, Ordering::Relaxed);
                            Ok(Fetched::Partial(SectionRows::default()))
                        }
                        rows => section_answer(rows.ok(), hold),
                    }
                },
            )
            .await;
        match rows {
            Ok(mut rows) => {
                if let Some(rows) = &mut rows {
                    match section {
                        Section::TopAlbums => rows.albums.truncate(count as usize),
                        Section::TopSongs => rows.songs.truncate(count as usize),
                        Section::Similar => {}
                    }
                }
                answer_from(source, rows, &refused)
            }
            Err(_) => Answer {
                unavailable: vec![source],
                ..answer_from(source, None, &refused)
            },
        }
    }

    /// Whether the artist's similar artists, top songs and top albums, at
    /// these counts, are all held, fresh or stale.
    pub(super) async fn artist_sections_held(
        &self,
        mbid: &str,
        (similar, songs, albums): (u32, u32, u32),
    ) -> bool {
        if self.upstream().listenbrainz().is_none() {
            return true;
        }
        for (section, count) in [
            (Section::Similar, similar),
            (Section::TopSongs, songs),
            (Section::TopAlbums, albums),
        ] {
            if matches!(section, Section::Similar) {
                match similar::held(self.facts(), mbid).await {
                    Held::No => return false,
                    Held::Listed | Held::Nothing => continue,
                }
            }
            let key = self.section_key(mbid, count, section);
            if self
                .upstream()
                .cache()
                .peek::<SectionRows>(&key)
                .await
                .is_none()
            {
                match section {
                    Section::TopSongs => {
                        let itunes_key = self.itunes_top_songs_key(mbid);
                        if self
                            .upstream()
                            .cache()
                            .peek::<Vec<TopSong>>(&itunes_key)
                            .await
                            .is_none()
                        {
                            return false;
                        }
                    }
                    Section::TopAlbums => {
                        let keyless_key = self.keyless_top_albums_key(mbid);
                        if self
                            .upstream()
                            .cache()
                            .peek::<SectionRows>(&keyless_key)
                            .await
                            .is_none()
                        {
                            return false;
                        }
                    }
                    Section::Similar => return false,
                }
            }
        }
        true
    }

    /// ListenBrainz's top `count` songs of an artist for Discover's
    /// background work, under the same cached answer the artist page
    /// reads, and how many ListenBrainz calls went out for them. It asks
    /// ListenBrainz only, with `user_id`'s own link, and fills in no track
    /// numbers, so it reads nothing else. Nothing is sent, and no songs
    /// come, while ListenBrainz reads are off or the person has no link,
    /// and none is sent when the answer is not held fresh and either
    /// `may_send` is false or ListenBrainz rests: the job asking reads many
    /// artists and would wait out a rest for each.
    ///
    /// # Errors
    ///
    /// A MusicBrainz id that is not one.
    pub async fn background_top_songs(
        &self,
        user_id: &str,
        raw_mbid: &str,
        count: u32,
        may_send: bool,
    ) -> Result<(Vec<TopSong>, u64), CatalogError> {
        let mbid = self.checked_artist_mbid(raw_mbid).await?;
        let Some(client) = self.upstream().listenbrainz() else {
            return Ok((Vec::new(), 0));
        };
        let lender = self.upstream().lender(user_id);
        if !shared::has_token(&lender.credentials().await) {
            return Ok((Vec::new(), 0));
        }
        let key = self.section_key(&mbid, count, Section::TopSongs);
        let cache = self.upstream().cache();
        if (!may_send || client.resting()) && !cache.fresh(&key).await {
            return Ok((Vec::new(), 0));
        }
        let sent = Arc::new(AtomicU64::new(0));
        let catalog = self.clone();
        let counted = Arc::clone(&sent);
        let priority = RequestPriority::BackgroundSync;
        const TOP_SONGS_CANONICAL_POOL: usize = 50;
        let rows = self
            .cached(
                &key,
                Policy::LISTENBRAINZ_ARTIST,
                priority,
                move |priority| async move {
                    let mut hold = CacheHold::default();
                    let creds = lender.credentials().await;
                    let rows = catalog
                        .top_song_rows(
                            &client,
                            &creds,
                            (&mbid, TOP_SONGS_CANONICAL_POOL, priority),
                            &mut hold,
                            Some(&counted),
                        )
                        .await;
                    section_answer(rows.ok(), hold)
                },
            )
            .await;
        let mut songs = match rows {
            Ok(rows) => rows.map(|rows: SectionRows| rows.songs).unwrap_or_default(),
            Err(error) => {
                tracing::debug!(%error, "an artist's popular songs unavailable");
                Vec::new()
            }
        };
        songs.truncate(count as usize);
        Ok((songs, sent.load(Ordering::Relaxed)))
    }

    /// ListenBrainz's top `count` songs of `mbid`, each with the release
    /// group its listens point at. `sent`, when given, counts the calls
    /// that went out: the list, and one for each batch of recordings whose
    /// group is not held.
    async fn top_song_rows(
        &self,
        client: &super::upstream::CatalogListenBrainz,
        creds: &listenbrainz::ListenBrainzCredentials,
        (mbid, count, priority): (&str, usize, RequestPriority),
        hold: &mut CacheHold,
        sent: Option<&AtomicU64>,
    ) -> Result<SectionRows, ProviderError> {
        let mut recordings = cached_top_recordings(
            self.upstream().cache(),
            client,
            creds,
            (mbid, priority),
            sent,
        )
        .await?;
        recordings.truncate(count);
        let ids: Vec<String> = recordings
            .iter()
            .filter_map(|recording| recording.recording_mbid.clone())
            .collect();
        if let Some(sent) = sent {
            let (_, missing) = self
                .upstream()
                .cache()
                .held_each::<String>(&ids, listenbrainz::recording_group_key)
                .await;
            let mut missing = missing;
            missing.sort();
            missing.dedup();
            let batches = missing.len().div_ceil(listenbrainz::RECORDING_BATCH);
            sent.fetch_add(
                u64::try_from(batches).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
        }
        let groups = client
            .cached_recording_groups(self.upstream().cache(), &ids, creds, priority)
            .await
            .unwrap_or_else(|error| {
                hold.provider(&error);
                HashMap::new()
            });
        Ok(SectionRows {
            songs: recordings
                .into_iter()
                .map(|recording| TopSong {
                    release_group_mbid: recording
                        .recording_mbid
                        .as_ref()
                        .and_then(|id| groups.get(id).cloned()),
                    title: recording.title,
                    artist_name: recording.artist_name,
                    recording_mbid: recording.recording_mbid,
                    original_release_mbid: recording.release_mbid,
                    release_name: recording.release_name,
                    listen_count: Some(recording.listen_count),
                    disc_number: None,
                    track_number: None,
                })
                .collect(),
            ..SectionRows::default()
        })
    }

    /// ListenBrainz rows for one section, or the failure of its read, the
    /// reads lending `lender`'s link. A secondary read that failed is noted
    /// in `hold`.
    async fn listenbrainz_rows(
        &self,
        client: &super::upstream::CatalogListenBrainz,
        lender: &shared::Lender,
        (mbid, count, section, priority): (&str, u32, Section, RequestPriority),
        hold: &mut CacheHold,
    ) -> Result<SectionRows, ProviderError> {
        let count = count as usize;
        match section {
            Section::Similar => {
                let similar =
                    shared::similar_artists(self.facts(), client, mbid, count, priority).await?;
                Ok(SectionRows {
                    similar: similar
                        .into_iter()
                        .filter_map(|row| {
                            let mbid = row.artist.mbid.filter(|mbid| is_mbid(mbid))?;
                            Some(ArtistRef {
                                musicbrainz_id: Some(mbid),
                                listen_count: row.artist.listen_count,
                                ..ArtistRef::named(row.artist.name)
                            })
                        })
                        .collect(),
                    ..SectionRows::default()
                })
            }
            Section::TopSongs => {
                let creds = &lender.credentials().await;
                self.top_song_rows(client, creds, (mbid, count, priority), hold, None)
                    .await
            }
            Section::TopAlbums => {
                let creds = &lender.credentials().await;
                if !shared::has_token(creds) {
                    return Err(ProviderError::NotConfigured {
                        provider: "listenbrainz",
                        message: "ListenBrainz token required".to_owned(),
                    });
                }
                let groups = match shared::artist_release_groups(
                    self.upstream().cache(),
                    client,
                    mbid,
                    count,
                    lender,
                    priority,
                )
                .await
                {
                    Ok(groups) if !groups.is_empty() => groups,
                    // No popularity rows, or the popularity read failed: try
                    // keyless MB discography + anonymous popularity first,
                    // then rebuild from top recordings.
                    other => {
                        if let Err(error) = &other {
                            hold.provider(error);
                        }
                        match self
                            .keyless_top_albums(client, mbid, count, priority, hold)
                            .await
                        {
                            Ok(albums) if !albums.is_empty() => {
                                return Ok(SectionRows {
                                    albums,
                                    ..SectionRows::default()
                                });
                            }
                            Ok(_) => {}
                            Err(error) => hold.provider(&error),
                        }
                        return Ok(SectionRows {
                            albums: albums_from_recordings(
                                self.upstream().cache(),
                                client,
                                creds,
                                (mbid, count, priority),
                                hold,
                            )
                            .await?,
                            ..SectionRows::default()
                        });
                    }
                };
                Ok(SectionRows {
                    albums: groups
                        .into_iter()
                        .map(|group| AlbumRef {
                            artist_name: Some(group.album.artist_name),
                            musicbrainz_id: Some(group.album.release_group_mbid),
                            listen_count: Some(group.listen_count),
                            ..AlbumRef::titled(group.album.title)
                        })
                        .collect(),
                    ..SectionRows::default()
                })
            }
        }
    }

    /// Cache key for keyless artist top albums, isolated from linked
    /// ListenBrainz `top_album_refs` and scoped to the MusicBrainz source
    /// namespace.
    fn keyless_top_albums_key(&self, mbid: &str) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        CacheKey::new(
            Source::ListenBrainz,
            &[
                &namespace,
                "keyless_top_album_refs",
                &mbid.to_ascii_lowercase(),
            ],
        )
    }

    /// Read or fetch keyless artist top albums under their isolated cache key,
    /// truncating to `count`.
    async fn keyless_top_albums_section(
        &self,
        client: &super::upstream::CatalogListenBrainz,
        mbid: &str,
        count: u32,
        priority: RequestPriority,
    ) -> Result<Option<Vec<AlbumRef>>, CatalogError> {
        let key = self.keyless_top_albums_key(mbid);
        let catalog = self.clone();
        let client = client.clone();
        let mbid = mbid.to_owned();
        let mut rows = self
            .cached(
                &key,
                Policy::LISTENBRAINZ_ARTIST,
                priority,
                move |priority| async move {
                    let mut hold = CacheHold::default();
                    let albums = catalog
                        .keyless_top_albums(&client, &mbid, usize::MAX, priority, &mut hold)
                        .await
                        .ok()
                        .map(|albums| SectionRows {
                            albums,
                            ..SectionRows::default()
                        });
                    section_answer(albums, hold)
                },
            )
            .await?;
        if let Some(rows) = &mut rows {
            rows.albums.truncate(count as usize);
        }
        Ok(rows.map(|rows| rows.albums))
    }

    /// Keyless artist top albums: MusicBrainz discography ranked by anonymous
    /// ListenBrainz `POST /1/popularity/release-group`. Handles prolific
    /// artists (>100 release groups while the background walker runs) by
    /// ranking page 0 in memory as partial (never cached permanently as
    /// complete), holds uncounted date-order rows so they are never cached as
    /// final, and handles compilation/soundtrack-only artists by falling back
    /// to unfiltered release groups when `gate::may_offer` empties the list.
    async fn keyless_top_albums(
        &self,
        client: &super::upstream::CatalogListenBrainz,
        mbid: &str,
        count: usize,
        priority: RequestPriority,
        hold: &mut CacheHold,
    ) -> Result<Vec<AlbumRef>, ProviderError> {
        match shared::artist_albums_or_page0(self, client, mbid, count, priority).await? {
            ArtistAlbumsRead::Complete(rows) if !rows.is_empty() => {
                Ok(rows.into_iter().map(album_ref_from_ranked).collect())
            }
            ArtistAlbumsRead::Uncounted(rows) => {
                hold.local();
                Ok(rows.into_iter().map(album_ref_from_ranked).collect())
            }
            ArtistAlbumsRead::Complete(_) => {
                if !priority.is_user_facing() {
                    hold.local();
                    return Ok(Vec::new());
                }
                let list = match self.release_groups(mbid, priority).await {
                    Ok(list) => list,
                    Err(error) => {
                        tracing::debug!(
                            artist = %mbid,
                            %error,
                            "keyless top albums compilation fallback discography unavailable"
                        );
                        note_catalog_failure(hold, &error);
                        return Ok(Vec::new());
                    }
                };
                if list.items.is_empty() {
                    return Ok(Vec::new());
                }
                if list.walking {
                    hold.local();
                }
                Ok(
                    rank_release_groups_in_memory(client, mbid, list.items, count, priority, hold)
                        .await,
                )
            }
            ArtistAlbumsRead::PageZero(items) => {
                hold.local();
                if !priority.is_user_facing() {
                    return Ok(Vec::new());
                }
                let offered: Vec<ReleaseGroupItem> = items
                    .iter()
                    .filter(|item| item_may_offer(item, mbid))
                    .cloned()
                    .collect();
                let candidates = if offered.is_empty() { items } else { offered };
                Ok(
                    rank_release_groups_in_memory(client, mbid, candidates, count, priority, hold)
                        .await,
                )
            }
            ArtistAlbumsRead::NotYet => {
                hold.local();
                if !priority.is_user_facing() {
                    return Ok(Vec::new());
                }
                let list = match self.release_groups(mbid, priority).await {
                    Ok(list) => list,
                    Err(error) => {
                        tracing::debug!(
                            artist = %mbid,
                            %error,
                            "keyless top albums page-0 fallback discography unavailable"
                        );
                        return Ok(Vec::new());
                    }
                };
                if list.items.is_empty() {
                    return Ok(Vec::new());
                }
                let offered: Vec<ReleaseGroupItem> = list
                    .items
                    .iter()
                    .filter(|item| item_may_offer(item, mbid))
                    .cloned()
                    .collect();
                let candidates = if offered.is_empty() {
                    list.items
                } else {
                    offered
                };
                Ok(
                    rank_release_groups_in_memory(client, mbid, candidates, count, priority, hold)
                        .await,
                )
            }
        }
    }

    /// Cache key for keyless iTunes artist top songs (count-free canonical pool).
    fn itunes_top_songs_key(&self, mbid: &str) -> CacheKey {
        CacheKey::new(
            Source::Previews,
            &["itunes_artist_top_songs", &mbid.to_ascii_lowercase()],
        )
    }

    /// Whether `keyless_itunes_top_songs` holds a fresh cached answer or miss
    /// from an iTunes lookup for `mbid` rather than only a missing MusicBrainz
    /// artist row.
    pub(crate) async fn keyless_itunes_top_songs_settled(&self, mbid: &str) -> bool {
        let cache = self.upstream().cache();
        let detail_key = self.artist_detail_key(mbid);
        if matches!(
            cache.peek::<serde::de::IgnoredAny>(&detail_key).await,
            Some(None)
        ) {
            return false;
        }
        let key = self.itunes_top_songs_key(mbid);
        cache.settled::<Vec<TopSong>>(&key).await
    }

    /// Cached Wikidata `P2850` Apple Music artist id for `qid`, reading from
    /// the shared `wikidata:artist_wikidata_ids:<qid>` cache entry.
    async fn artist_apple_music_id(
        &self,
        qid: &str,
        priority: RequestPriority,
    ) -> Result<Option<u64>, CatalogError> {
        Ok(self
            .wikidata_picture_ids(qid, priority)
            .await?
            .and_then(|ids| ids.apple_music_artist))
    }

    /// Keyless artist top songs via iTunes: prefers an exact Apple Music
    /// artist id from MusicBrainz links (zero Wikidata calls), then Wikidata
    /// `P2850`, falling back to strict exact-name iTunes song search when no
    /// Apple Music id exists or the lookup returns empty.
    async fn keyless_itunes_top_songs(
        &self,
        mbid: &str,
        count: u32,
        priority: RequestPriority,
    ) -> Vec<TopSong> {
        const ITUNES_TOP_SONGS_POOL: usize = 20;
        let key = self.itunes_top_songs_key(mbid);
        let catalog = self.clone();
        let mbid = mbid.to_owned();
        let fetched = self
            .cached(
                &key,
                Policy::ITUNES_TOP_SONGS,
                priority,
                move |priority| async move {
                    let Some(detail) = catalog.artist_detail(&mbid, priority).await? else {
                        return Ok(Fetched::Missing);
                    };
                    let artist_name = detail.name;
                    let mut apple_id = detail
                        .store_links
                        .iter()
                        .map(|link| link.url.as_str())
                        .chain(detail.external_links.iter().map(|link| link.url.as_str()))
                        .find_map(droppedneedle_providers::itunes::artist_id_from_url);
                    let mut wikidata_failed = false;
                    if apple_id.is_none() {
                        let qid = detail.wikidata_id.or_else(|| {
                            detail
                                .wiki_url
                                .as_deref()
                                .and_then(wikidata::extract_wikidata_id)
                        });
                        if let Some(qid) = qid {
                            match catalog.artist_apple_music_id(&qid, priority).await {
                                Ok(found) => apple_id = found,
                                Err(error) => {
                                    tracing::debug!(
                                        artist = %mbid,
                                        %error,
                                        "wikidata apple music artist id unavailable"
                                    );
                                    wikidata_failed = true;
                                }
                            }
                        }
                    }
                    let previews = catalog.upstream().previews();
                    let mut tracks = Vec::new();
                    if let Some(apple_id) = apple_id {
                        tracks = previews
                            .artist_top_tracks_by_id(apple_id, ITUNES_TOP_SONGS_POOL, priority)
                            .await
                            .map_err(CatalogError::Unavailable)?;
                    }
                    if tracks.is_empty() && !artist_name.trim().is_empty() {
                        tracks = previews
                            .artist_top_tracks_strict(&artist_name, ITUNES_TOP_SONGS_POOL, priority)
                            .await
                            .map_err(CatalogError::Unavailable)?;
                    }
                    let songs: Vec<TopSong> = tracks
                        .into_iter()
                        .map(|track| TopSong {
                            title: track.title,
                            artist_name: if track.artist_name.is_empty() {
                                artist_name.clone()
                            } else {
                                track.artist_name
                            },
                            recording_mbid: None,
                            release_group_mbid: None,
                            original_release_mbid: None,
                            release_name: track.album_title,
                            listen_count: None,
                            disc_number: None,
                            track_number: None,
                        })
                        .collect();
                    Ok(if songs.is_empty() {
                        if wikidata_failed {
                            Fetched::Partial(Vec::new())
                        } else {
                            Fetched::Missing
                        }
                    } else {
                        Fetched::Found(songs)
                    })
                },
            )
            .await;
        if let Err(error) = &fetched {
            tracing::debug!(%error, "keyless iTunes top songs unavailable");
        }
        let mut songs = fetched.ok().flatten().unwrap_or_default();
        songs.truncate(count as usize);
        songs
    }

    /// `GET /artists/{artist_mbid}/similar`. A page reads at user
    /// priority, the precache at background priority.
    pub async fn similar_artists(
        &self,
        view: &LibraryView,
        mbid: &str,
        count: u32,
        source: Option<ListenSource>,
        priority: RequestPriority,
    ) -> Result<SimilarArtistsResponse, CatalogError> {
        let answer = self
            .artist_section(
                view.user_id(),
                mbid,
                count,
                source,
                Section::Similar,
                priority,
            )
            .await?;
        let mut similar = answer.rows.similar;
        let feedback = self.feedback(view.user_id()).await;
        let mut seen = std::collections::HashSet::new();
        similar.retain(|artist| {
            !feedback.hides_artist_row(artist)
                && seen.insert(
                    artist
                        .musicbrainz_id
                        .as_deref()
                        .unwrap_or_default()
                        .to_ascii_lowercase(),
                )
        });
        let ids: Vec<String> = similar
            .iter()
            .filter_map(|artist| artist.musicbrainz_id.clone())
            .collect();
        let owned = self.artist_flags(view, &ids).await;
        for artist in &mut similar {
            let place = artist
                .musicbrainz_id
                .as_deref()
                .and_then(|id| owned.get(&id.to_ascii_lowercase()));
            artist.in_library = place.is_some();
            artist.place = place.copied().unwrap_or_default();
        }
        if priority.is_user_facing() {
            let mut targets = WarmTargets::default();
            for id in &ids {
                targets.artist(Some(id));
            }
            self.warm_covers("similar", targets);
        }
        Ok(SimilarArtistsResponse {
            similar_artists: similar,
            source: answer.source,
            configured: answer.configured,
            asked_source: answer.asked,
            unavailable_sources: answer.unavailable,
            needs_account: answer.needs_account,
        })
    }

    /// `GET /artists/{artist_mbid}/top-songs`. A page reads at user
    /// priority, the precache at background priority.
    pub async fn top_songs(
        &self,
        user_id: &str,
        mbid: &str,
        count: u32,
        source: Option<ListenSource>,
        priority: RequestPriority,
    ) -> Result<TopSongsResponse, CatalogError> {
        let mut response = self
            .top_songs_raw(user_id, mbid, count, source, priority)
            .await?;
        let missing_releases = self.fill_track_numbers(&mut response.songs).await;
        if !missing_releases.is_empty() && self.has_background_mb_budget().await {
            self.warm_releases(missing_releases);
        }
        Ok(response)
    }

    async fn top_songs_raw(
        &self,
        user_id: &str,
        mbid: &str,
        count: u32,
        source: Option<ListenSource>,
        priority: RequestPriority,
    ) -> Result<TopSongsResponse, CatalogError> {
        let answer = self
            .artist_section(user_id, mbid, count, source, Section::TopSongs, priority)
            .await?;
        Ok(TopSongsResponse {
            songs: answer.rows.songs,
            source: answer.source,
            configured: answer.configured,
            asked_source: answer.asked,
            unavailable_sources: answer.unavailable,
            needs_account: answer.needs_account,
        })
    }

    /// The artist page's top songs: owned library copies are applied first so
    /// songs the library already holds never trigger remote MusicBrainz release
    /// or recording lookups; remaining unowned songs then fill track numbers
    /// and release groups in the background.
    pub async fn artist_page_top_songs(
        &self,
        view: &LibraryView,
        mbid: &str,
        count: u32,
        source: Option<ListenSource>,
    ) -> Result<TopSongsResponse, CatalogError> {
        let artist = self.checked_artist_mbid(mbid).await?;
        let mut answer = self
            .top_songs_raw(
                view.user_id(),
                &artist,
                count,
                source,
                RequestPriority::UserInitiated,
            )
            .await?;
        self.prefer_owned_songs(view, &artist, &mut answer.songs)
            .await;
        let missing_releases = self.fill_track_numbers(&mut answer.songs).await;
        let missing_songs = self.fill_song_groups(&artist, &mut answer.songs).await;
        if (!missing_releases.is_empty() || !missing_songs.is_empty())
            && self.has_background_mb_budget().await
        {
            self.warm_top_songs(missing_releases, missing_songs);
        }
        Ok(answer)
    }

    /// Disc and track numbers for top songs. Numbers come from the cached
    /// tracklist of the release the listens point at, so songs sharing a
    /// release share one lookup and album pages share the cache. The request
    /// only reads the cache and returns the uncached releases for the caller
    /// to warm in the background at background priority.
    async fn fill_track_numbers(&self, songs: &mut [TopSong]) -> Vec<String> {
        let mut releases: Vec<String> = Vec::new();
        for song in songs.iter() {
            if song.disc_number.is_some() && song.track_number.is_some() {
                continue;
            }
            if let Some(release) = song.original_release_mbid.as_deref()
                && is_mbid(release)
                && !releases
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(release))
            {
                releases.push(release.to_ascii_lowercase());
            }
        }
        releases.truncate(MAX_TOP_SONG_RELEASES);
        let mut missing = Vec::new();
        for release in releases {
            let Some(detail) = self.cached_release_detail(&release).await else {
                missing.push(release);
                continue;
            };
            for song in songs.iter_mut().filter(|song| {
                !(song.disc_number.is_some() && song.track_number.is_some())
                    && song
                        .original_release_mbid
                        .as_deref()
                        .is_some_and(|id| id.eq_ignore_ascii_case(&release))
            }) {
                let Some(recording) = song.recording_mbid.as_deref() else {
                    continue;
                };
                if let Some(track) = detail.tracks.iter().find(|track| {
                    track
                        .recording_id
                        .as_deref()
                        .is_some_and(|id| id.eq_ignore_ascii_case(recording))
                }) {
                    song.disc_number = Some(track.disc_number);
                    song.track_number = Some(track.position);
                }
            }
        }
        missing
    }

    /// Release groups for top songs that name none, as Last.fm's do, so
    /// they get a cover. Read from the cache, a stale answer included; returns
    /// songs with no fresh answer (capped at [`MAX_SONG_LOOKUPS`] requests)
    /// for the caller to warm in the background.
    async fn fill_song_groups(
        &self,
        artist: &str,
        songs: &mut [TopSong],
    ) -> Vec<(CacheKey, SongLookup)> {
        let cache = self.upstream().cache();
        let mut missing: Vec<(CacheKey, SongLookup)> = Vec::new();
        for song in songs
            .iter_mut()
            .filter(|song| song.release_group_mbid.is_none())
        {
            let lookup = SongLookup {
                artist: artist.to_owned(),
                title: song.title.clone(),
                recording: song
                    .recording_mbid
                    .as_deref()
                    .filter(|id| is_mbid(id))
                    .map(str::to_ascii_lowercase),
            };
            let key = self.song_group_key(&lookup);
            if let Some(group) = cache.peek::<String>(&key).await {
                song.release_group_mbid = group;
            }
            if !cache.fresh(&key).await {
                missing.push((key, lookup));
            }
        }
        let mut todo = Vec::new();
        let mut requests = 0;
        for (key, lookup) in missing {
            requests += lookup.requests();
            if requests > MAX_SONG_LOOKUPS {
                break;
            }
            todo.push((key, lookup));
        }
        todo
    }

    /// Songs the person's library holds show with their own copy: its
    /// album and its place there, so the row shows that cover and plays the
    /// file. A library that cannot be read changes nothing.
    async fn prefer_owned_songs(&self, view: &LibraryView, artist: &str, songs: &mut [TopSong]) {
        match self.local().artist_songs(view, artist).await {
            Ok(owned) => own_copies(songs, &owned),
            Err(error) => {
                tracing::warn!(%error, "library songs failed; showing the songs as listed");
            }
        }
    }

    /// The cache key of a song's release group: the MusicBrainz server,
    /// the artist, the recording the service names and the folded title,
    /// each of which changes the answer.
    fn song_group_key(&self, song: &SongLookup) -> CacheKey {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        CacheKey::hashed(
            Source::MusicBrainz,
            "song_to_rg",
            &[
                &namespace,
                &song.artist,
                song.recording.as_deref().unwrap_or(""),
                &title_key(&song.title),
            ],
        )
    }

    /// Warm uncached release tracklists and song release groups for a page in
    /// one sequential background task so release and song lookups cannot race
    /// against today's background MusicBrainz budget.
    fn warm_top_songs(&self, releases: Vec<String>, songs: Vec<(CacheKey, SongLookup)>) {
        let (claimed_releases, claimed_songs) = {
            let mut warming = self
                .inner
                .warming
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let releases: Vec<(String, String)> = releases
                .into_iter()
                .map(|release| (format!("release:{release}"), release))
                .filter(|(key, _)| warming.insert(key.clone()))
                .collect();
            let songs: Vec<(String, (CacheKey, SongLookup))> = songs
                .into_iter()
                .map(|(key, song)| (format!("song:{}", key.as_str()), (key, song)))
                .filter(|(key, _)| warming.insert(key.clone()))
                .collect();
            (releases, songs)
        };
        if claimed_releases.is_empty() && claimed_songs.is_empty() {
            return;
        }
        let keys: Vec<String> = claimed_releases
            .iter()
            .map(|(key, _)| key.clone())
            .chain(claimed_songs.iter().map(|(key, _)| key.clone()))
            .collect();
        let catalog = self.clone();
        self.spawn_warm(keys, async move {
            for (_, release) in claimed_releases {
                if catalog
                    .upstream()
                    .cache()
                    .fresh(&catalog.release_key(&release))
                    .await
                {
                    continue;
                }
                if !catalog.has_background_mb_budget().await {
                    return;
                }
                if let Err(error) = catalog
                    .release_detail_at(&release, RequestPriority::BackgroundSync)
                    .await
                {
                    tracing::warn!(release = %release, %error, "release tracklist warm failed");
                }
            }
            for (_, (key, song)) in claimed_songs {
                if catalog.upstream().cache().fresh(&key).await {
                    continue;
                }
                if !catalog.has_background_mb_budget().await {
                    return;
                }
                catalog.warm_song_group(key, song).await;
            }
        });
    }

    /// Look one song's release group up into the cache at background priority:
    /// the recording the service names, and a search for the title among the
    /// artist's recordings when the named recording is absent or not on an
    /// official studio album/EP. Each outbound MusicBrainz call is gated on
    /// and counted against today's background ceiling; running out mid-lookup
    /// leaves the cache untouched.
    async fn warm_song_group(&self, key: CacheKey, song: SongLookup) {
        let upstream = self.clone();
        let title = song.title.clone();
        let looked_up = self
            .cached(
                &key,
                Policy::SONG_TO_GROUP,
                RequestPriority::BackgroundSync,
                move |priority| async move {
                    let (client, _) = upstream.upstream().musicbrainz(priority);
                    let named = match &song.recording {
                        Some(recording) => {
                            if !upstream.has_background_mb_budget().await {
                                return Ok(Fetched::Partial(String::new()));
                            }
                            let lookup = client
                                .lookup_recording(
                                    recording,
                                    &["releases", "release-groups"],
                                    Criticality::IdentityCritical,
                                )
                                .await;
                            if !lookup.as_ref().is_err_and(crate::discover::facts::unsent) {
                                upstream.count_page(priority).await;
                            }
                            lookup
                                .map_err(mb_error)?
                                .map(|found| found.entity.releases)
                                .unwrap_or_default()
                        }
                        None => Vec::new(),
                    };
                    // Skip the extra recording search when the named
                    // recording already sits on an official studio album
                    // or EP. Otherwise search by folded title words to
                    // handle unknown recordings or compilation-only ids.
                    let words = title_key(&song.title);
                    let hits = if words.is_empty() || has_official_studio_release(&named) {
                        Vec::new()
                    } else {
                        if !upstream.has_background_mb_budget().await {
                            return Ok(Fetched::Partial(String::new()));
                        }
                        let query = format!("recording:({words}) AND arid:{}", song.artist);
                        let search = client
                            .search_recordings_query(
                                &query,
                                SONG_SEARCH_LIMIT,
                                Criticality::IdentityCritical,
                            )
                            .await;
                        if !search.as_ref().is_err_and(crate::discover::facts::unsent) {
                            upstream.count_page(priority).await;
                        }
                        search.map_err(mb_search_error)?.items
                    };
                    Ok(song_group(&named, &song.title, &hits)
                        .map_or(Fetched::Missing, Fetched::Found))
                },
            )
            .await;
        if let Err(error) = looked_up {
            tracing::warn!(song = %title, %error, "song release group warm failed");
        }
    }

    /// Fetch release tracklists into the cache at background priority in one
    /// sequential task for the releases not already being fetched. Stops as
    /// soon as today's background MusicBrainz budget is exhausted.
    fn warm_releases(&self, releases: Vec<String>) {
        self.warm_top_songs(releases, Vec::new());
    }

    /// Run `work` in the background for already-claimed warming `keys`.
    /// Each warm logs its own failure; a panic is logged here, and every
    /// claimed key is released either way so a later page can warm it again.
    fn spawn_warm(&self, keys: Vec<String>, work: impl Future<Output = ()> + Send + 'static) {
        let guard = super::WarmGuard::new(self.clone(), keys);
        tokio::spawn(async move {
            let guard = guard;
            if AssertUnwindSafe(work).catch_unwind().await.is_err() {
                tracing::error!(warm = ?guard.keys(), "a catalog warm panicked");
            }
        });
    }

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
    async fn feedback(&self, user_id: &str) -> Feedback {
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
fn album_ref_from_ranked(group: RankedAlbum) -> AlbumRef {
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
fn item_may_offer(item: &ReleaseGroupItem, artist_mbid: &str) -> bool {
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
async fn rank_release_groups_in_memory(
    client: &super::upstream::CatalogListenBrainz,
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
async fn cached_top_recordings(
    cache: &droppedneedle_providers::ProviderCacheStore,
    client: &super::upstream::CatalogListenBrainz,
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
async fn albums_from_recordings(
    cache: &droppedneedle_providers::ProviderCacheStore,
    client: &super::upstream::CatalogListenBrainz,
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
fn note_catalog_failure(hold: &mut CacheHold, error: &CatalogError) {
    match error {
        CatalogError::Unavailable(error) => hold.provider(error),
        CatalogError::Internal(_) => hold.local(),
        CatalogError::Invalid(_) | CatalogError::NotFound | CatalogError::Missing(_) => {}
    }
}

/// A title folded for matching across services: accents and case folded,
/// and every run of punctuation one space.
fn title_key(title: &str) -> String {
    fold_text(title)
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// One top song to find a release group for.
#[derive(Debug, Clone)]
struct SongLookup {
    /// Artist MBID, lowercased.
    artist: String,
    /// Song title as the listening service names it.
    title: String,
    /// Recording MBID the service names, when it is one.
    recording: Option<String>,
}

impl SongLookup {
    /// MusicBrainz requests the lookup makes: the recording lookup, and
    /// the search when the title has words to search for.
    fn requests(&self) -> usize {
        usize::from(self.recording.is_some()) + usize::from(!title_key(&self.title).is_empty())
    }
}

/// Point each song the library holds at its own copy. A copy counts only
/// on one of the artist's own albums or on the album the song is shown
/// with, never by its title alone: another artist's album may hold a cover
/// of the song. Among those, a copy matches by the song's recording or its
/// folded title; the copy on the shown album stays, then the copy of the
/// recording, then the first (the artist's own oldest album).
fn own_copies(songs: &mut [TopSong], owned: &[LocalArtistSong]) {
    for song in songs {
        let wanted = title_key(&song.title);
        let recording = song.recording_mbid.as_deref();
        let shown = song.release_group_mbid.as_deref();
        let on_shown = |copy: &LocalArtistSong| {
            shown.is_some_and(|group| copy.release_group_mbid.eq_ignore_ascii_case(group))
        };
        let same_recording = |copy: &LocalArtistSong| {
            recording.is_some_and(|id| {
                copy.recording_mbid
                    .as_deref()
                    .is_some_and(|own| own.eq_ignore_ascii_case(id))
            })
        };
        let copies: Vec<&LocalArtistSong> = owned
            .iter()
            .filter(|copy| copy.own_album || on_shown(copy))
            .filter(|copy| same_recording(copy) || title_key(&copy.title) == wanted)
            .collect();
        let Some(copy) = copies
            .iter()
            .find(|copy| on_shown(copy))
            .or_else(|| copies.iter().find(|copy| same_recording(copy)))
            .or_else(|| copies.first())
        else {
            continue;
        };
        song.release_group_mbid = Some(copy.release_group_mbid.clone());
        song.release_name = Some(copy.album_title.clone());
        song.disc_number = Some(copy.disc_number);
        song.track_number = Some(copy.track_number);
    }
}

/// Recordings a song title search reads.
const SONG_SEARCH_LIMIT: u32 = 25;

/// Secondary release-group types that mark a gathered release rather than
/// where a song first came out. `Soundtrack` stays un-gathered.
const GATHERED_SECONDARY_TYPES: &[&str] =
    &["compilation", "live", "dj-mix", "remix", "mixtape/street"];

fn is_official(status: Option<&str>) -> bool {
    status.is_some_and(|status| status.trim().eq_ignore_ascii_case("official"))
}

fn is_gathered(group: &ReleaseGroupRef) -> bool {
    group.secondary_types.iter().any(|kind| {
        let trimmed = kind.trim();
        GATHERED_SECONDARY_TYPES
            .iter()
            .any(|bad| trimmed.eq_ignore_ascii_case(bad))
    })
}

fn clean_date(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|date| !date.is_empty())
}

/// The release group a song is best shown with: official releases first,
/// then where it first came out (an album, a soundtrack included, then an
/// EP, a single; compilations, live and remix albums last), then the
/// earliest. A later album that is a compilation in all but name still
/// loses to the original on date. `None` when no candidate names a group.
fn best_group<'a>(
    candidates: impl Iterator<Item = (bool, &'a ReleaseGroupRef, Option<&'a str>)>,
) -> Option<String> {
    candidates
        .filter_map(|(official, group, release_date)| {
            let id = group.id.trim();
            if id.is_empty() {
                return None;
            }
            let primary = group.primary_type.as_deref().map(str::trim);
            let rank = if is_gathered(group) {
                3
            } else if primary.is_some_and(|p| p.eq_ignore_ascii_case("album")) {
                0
            } else if primary.is_some_and(|p| p.eq_ignore_ascii_case("ep")) {
                1
            } else if primary.is_some_and(|p| p.eq_ignore_ascii_case("single")) {
                2
            } else {
                3
            };
            let date = clean_date(group.first_release_date.as_deref())
                .or_else(|| clean_date(release_date))
                .unwrap_or("9999");
            Some(((!official, rank, date), id.to_ascii_lowercase()))
        })
        .min()
        .map(|(_, group)| group)
}

/// Whether `named` already carries an official studio album or EP release,
/// making a fallback recording-title search unnecessary.
fn has_official_studio_release(named: &[RecordingRelease]) -> bool {
    named.iter().any(|release| {
        let Some(group) = release.release_group.as_ref() else {
            return false;
        };
        if group.id.trim().is_empty() {
            return false;
        }
        is_official(release.status.as_deref())
            && !is_gathered(group)
            && group
                .primary_type
                .as_deref()
                .map(str::trim)
                .is_some_and(|primary| {
                    primary.eq_ignore_ascii_case("album") || primary.eq_ignore_ascii_case("ep")
                })
    })
}

/// The best release group for a song among the releases of the recording
/// the service named and the search hits with the song's title (folded).
fn song_group(
    named: &[RecordingRelease],
    title: &str,
    hits: &[RecordingSearchHit],
) -> Option<String> {
    let wanted = title_key(title);
    let from_named = named.iter().filter_map(|release| {
        Some((
            is_official(release.status.as_deref()),
            release.release_group.as_ref()?,
            release.date.as_deref(),
        ))
    });
    let from_search = hits
        .iter()
        .filter(|hit| {
            !wanted.is_empty()
                && hit
                    .title
                    .as_deref()
                    .is_some_and(|found| title_key(found) == wanted)
        })
        .flat_map(|hit| {
            hit.releases.iter().filter_map(|release| {
                Some((
                    is_official(release.status.as_deref()),
                    release.release_group.as_ref()?,
                    release.date.as_deref(),
                ))
            })
        });
    best_group(from_named.chain(from_search))
}

#[cfg(test)]
mod tests {
    use super::*;
    use droppedneedle_providers::musicbrainz::RecordingSearchRelease;

    fn rg(
        id: &str,
        primary: Option<&str>,
        secondary: &[&str],
        first_date: Option<&str>,
    ) -> ReleaseGroupRef {
        ReleaseGroupRef {
            id: id.to_owned(),
            title: None,
            first_release_date: first_date.map(str::to_owned),
            primary_type: primary.map(str::to_owned),
            primary_type_id: None,
            secondary_types: secondary.iter().map(|s| (*s).to_owned()).collect(),
            artist_credit: Vec::new(),
            disambiguation: None,
            genres: Vec::new(),
        }
    }

    fn rec_release(
        status: Option<&str>,
        date: Option<&str>,
        group: Option<ReleaseGroupRef>,
    ) -> RecordingRelease {
        RecordingRelease {
            id: "rel-id".to_owned(),
            status: status.map(str::to_owned),
            date: date.map(str::to_owned),
            release_group: group,
        }
    }

    fn search_hit(title: Option<&str>, releases: Vec<RecordingRelease>) -> RecordingSearchHit {
        RecordingSearchHit {
            id: "rec-id".to_owned(),
            title: title.map(str::to_owned),
            artist_credit: Vec::new(),
            length: None,
            video: None,
            score: None,
            ext_score: None,
            isrcs: Vec::new(),
            releases: releases
                .into_iter()
                .map(|r| RecordingSearchRelease {
                    id: r.id,
                    title: None,
                    status: r.status,
                    date: r.date,
                    artist_credit: Vec::new(),
                    release_group: r.release_group,
                    track_count: None,
                })
                .collect(),
        }
    }

    #[test]
    fn best_group_falls_back_to_release_date_when_group_first_date_is_empty_or_blank() {
        let original = rg("RG-ORIGINAL", Some("Album"), &[], Some(""));
        let later = rg("RG-LATER", Some("Album"), &[], Some("2010-01-01"));
        let blank = rg("RG-BLANK-DATE", Some("Album"), &[], Some("   "));
        let winner = best_group(
            [
                (true, &later, Some("2010-01-01")),
                (true, &blank, Some("   ")),
                (true, &original, Some(" 1997-06-16 ")),
            ]
            .into_iter(),
        );
        assert_eq!(winner.as_deref(), Some("rg-original"));
    }

    #[test]
    fn best_group_ranks_official_then_primary_type_then_earliest_and_demotes_gathered() {
        let soundtrack = rg("RG-OST", Some(" Album "), &["Soundtrack"], Some("2001"));
        let ep = rg("RG-EP", Some("EP"), &[], Some("1995"));
        let single = rg("RG-SINGLE", Some("Single"), &[], Some("1990"));
        let live = rg("RG-LIVE", Some("Album"), &["LIVE"], Some("1985"));
        let mixtape = rg("RG-MIX", Some("Album"), &[" Mixtape/Street "], Some("1984"));
        let comp = rg("RG-COMP", Some("Album"), &["Compilation"], Some("1983"));
        let dj = rg("RG-DJ", Some("Album"), &["DJ-Mix"], Some("1982"));
        let remix = rg("RG-REMIX", Some("Album"), &["Remix"], Some("1981"));
        let unknown = rg("RG-OTHER", None, &[], Some("1980"));
        let bootleg = rg("RG-BOOT", Some("Album"), &[], Some("1970"));

        // Official Album (Soundtrack stays un-gathered) beats everything else.
        assert_eq!(
            best_group(
                [
                    (false, &bootleg, None),
                    (true, &unknown, None),
                    (true, &comp, None),
                    (true, &single, None),
                    (true, &ep, None),
                    (true, &soundtrack, None),
                ]
                .into_iter()
            )
            .as_deref(),
            Some("rg-ost")
        );
        // Official EP beats Single and gathered Albums.
        assert_eq!(
            best_group(
                [
                    (true, &single, None),
                    (true, &live, None),
                    (true, &ep, None)
                ]
                .into_iter()
            )
            .as_deref(),
            Some("rg-ep")
        );
        // Official Single beats every gathered secondary type and unknown primary.
        assert_eq!(
            best_group(
                [
                    (true, &live, None),
                    (true, &mixtape, None),
                    (true, &comp, None),
                    (true, &dj, None),
                    (true, &remix, None),
                    (true, &unknown, None),
                    (true, &single, None),
                ]
                .into_iter()
            )
            .as_deref(),
            Some("rg-single")
        );
        // Official gathered/unknown still beats unofficial studio Album.
        assert_eq!(
            best_group([(false, &bootleg, None), (true, &remix, None)].into_iter()).as_deref(),
            Some("rg-remix")
        );
        // Tie-break on same rank & date uses lowercased id.
        let tie_b = rg("RG-B", Some("Album"), &[], Some("2000"));
        let tie_a = rg("RG-A", Some("Album"), &[], Some("2000"));
        assert_eq!(
            best_group([(true, &tie_b, None), (true, &tie_a, None)].into_iter()).as_deref(),
            Some("rg-a")
        );
    }

    #[test]
    fn best_group_ignores_blank_ids_and_empty_input() {
        assert_eq!(best_group(std::iter::empty()), None);
        let blank = rg("   ", Some("Album"), &[], Some("1990"));
        assert_eq!(best_group([(true, &blank, Some("1990"))].into_iter()), None);
        let valid = rg(" RG-VALID ", Some("Single"), &[], Some("2020"));
        assert_eq!(
            best_group([(true, &blank, Some("1990")), (true, &valid, None)].into_iter()).as_deref(),
            Some("rg-valid")
        );
    }

    #[test]
    fn has_official_studio_release_accepts_official_album_or_ep_and_rejects_gathered_singles_bootlegs_and_blank_ids()
     {
        assert!(has_official_studio_release(&[rec_release(
            Some(" Official "),
            Some("2001"),
            Some(rg("rg-1", Some(" Album "), &["Soundtrack"], Some("2001"))),
        )]));
        assert!(has_official_studio_release(&[rec_release(
            Some("official"),
            None,
            Some(rg("rg-2", Some("ep"), &[], None)),
        )]));
        for rejected in [
            rec_release(
                Some("Official"),
                None,
                Some(rg("rg-s", Some("Single"), &[], None)),
            ),
            rec_release(
                Some("Official"),
                None,
                Some(rg("rg-c", Some("Album"), &["Compilation"], None)),
            ),
            rec_release(
                Some("Official"),
                None,
                Some(rg("rg-l", Some("Album"), &["Live"], None)),
            ),
            rec_release(
                Some("Official"),
                None,
                Some(rg("rg-r", Some("Album"), &["Remix"], None)),
            ),
            rec_release(
                Some("Bootleg"),
                None,
                Some(rg("rg-b", Some("Album"), &[], None)),
            ),
            rec_release(
                Some("Promotion"),
                None,
                Some(rg("rg-p", Some("Album"), &[], None)),
            ),
            rec_release(Some("Official"), None, None),
            rec_release(
                Some("Official"),
                None,
                Some(rg("   ", Some("Album"), &[], None)),
            ),
        ] {
            assert!(
                !has_official_studio_release(&[rejected]),
                "should reject non-studio or invalid release"
            );
        }
    }

    #[test]
    fn song_group_folds_titles_and_prefers_studio_search_hit_over_named_compilation() {
        let named = [rec_release(
            Some("Official"),
            Some("2010"),
            Some(rg("RG-COMP", Some("Album"), &["Compilation"], Some("2010"))),
        )];
        let hits = [
            search_hit(
                Some("Unrelated Song"),
                vec![rec_release(
                    Some("Official"),
                    Some("1990"),
                    Some(rg("RG-WRONG", Some("Album"), &[], Some("1990"))),
                )],
            ),
            search_hit(
                Some("La Noyee!"),
                vec![rec_release(
                    Some("Official"),
                    Some("1998"),
                    Some(rg("RG-STUDIO", Some("Album"), &[], Some("1998"))),
                )],
            ),
        ];
        assert_eq!(
            song_group(&named, "La Noyée", &hits).as_deref(),
            Some("rg-studio")
        );
    }

    #[test]
    fn song_group_does_not_match_search_hits_when_title_key_is_empty() {
        let hits = [search_hit(
            Some("???"),
            vec![rec_release(
                Some("Official"),
                Some("1999"),
                Some(rg("RG-FALSE", Some("Album"), &[], Some("1999"))),
            )],
        )];
        assert_eq!(song_group(&[], "!!!", &hits), None);

        let named = [rec_release(
            Some("Official"),
            Some("2005"),
            Some(rg("RG-NAMED", Some("Album"), &[], Some("2005"))),
        )];
        assert_eq!(
            song_group(&named, "!!!", &hits).as_deref(),
            Some("rg-named")
        );
    }

    #[test]
    fn song_group_falls_back_to_release_date_through_empty_group_first_date() {
        let named = [rec_release(
            Some("Official"),
            Some("2005"),
            Some(rg("RG-REISSUE", Some("Album"), &[], Some("2005"))),
        )];
        let hits = [search_hit(
            Some("Original Cut"),
            vec![rec_release(
                Some("Official"),
                Some("1995"),
                Some(rg("RG-ORIGINAL", Some("Album"), &[], Some(""))),
            )],
        )];
        assert_eq!(
            song_group(&named, "Original Cut", &hits).as_deref(),
            Some("rg-original")
        );
    }

    /// A song the library holds points at the user's copy, so the row
    /// plays it, but only a copy on the artist's own album or on the album
    /// the song is shown with: "Sur le fil" shown with "Le Phare" and owned
    /// on the "Amélie" soundtrack goes there by its recording; "La Dispute",
    /// owned on both, stays with "Le Phare"; "La Noyée" on a pianist's album
    /// is a cover, not the user's copy, unless the song is shown with it.
    #[test]
    fn a_song_the_library_holds_shows_with_its_own_copy() {
        let song = |title: &str, recording: Option<&str>, group: &str| TopSong {
            title: title.to_owned(),
            artist_name: "Yann Tiersen".to_owned(),
            recording_mbid: recording.map(str::to_owned),
            release_group_mbid: Some(group.to_owned()),
            original_release_mbid: None,
            release_name: None,
            listen_count: Some(1),
            disc_number: None,
            track_number: None,
        };
        let copy =
            |title: &str, recording: Option<&str>, group: &str, track: u32| LocalArtistSong {
                title: title.to_owned(),
                recording_mbid: recording.map(str::to_owned),
                release_group_mbid: group.to_owned(),
                album_title: group.to_owned(),
                disc_number: 1,
                track_number: track,
                own_album: group != "piano",
            };
        let mut songs = vec![
            song("Sur le fil", Some("REC-SUR"), "phare"),
            song("La Dispute", None, "phare"),
            song("La Noyée", None, "phare"),
            song("La Noyée", None, "piano"),
        ];
        let owned = [
            copy("La Noyee", None, "piano", 7),
            copy("La Dispute", None, "amelie", 5),
            copy("Le fil", Some("rec-sur"), "amelie", 3),
            copy("La dispute", None, "phare", 2),
        ];
        own_copies(&mut songs, &owned);
        let placed: Vec<(&str, Option<&str>, Option<u32>)> = songs
            .iter()
            .map(|song| {
                (
                    song.title.as_str(),
                    song.release_group_mbid.as_deref(),
                    song.track_number,
                )
            })
            .collect();
        assert_eq!(
            placed,
            [
                ("Sur le fil", Some("amelie"), Some(3)),
                ("La Dispute", Some("phare"), Some(2)),
                ("La Noyée", Some("phare"), None),
                ("La Noyée", Some("piano"), Some(7)),
            ]
        );
    }
}
