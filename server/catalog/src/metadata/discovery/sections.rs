//! Artist discovery section fetching and caching: ListenBrainz sections,
//! keyless MusicBrainz top albums, and keyless iTunes top songs.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use droppedneedle_kernel::runtime_config::sections::ListenSource;
use droppedneedle_providers::{
    CacheKey, Fetched, Policy, ProviderError, RequestPriority, Source, listenbrainz, wikidata,
};

use super::super::artist::ReleaseGroupItem;
use super::super::error::CatalogError;
use super::super::models::{AlbumRef, ArtistRef, TopSong};
use super::super::{Catalog, is_mbid};
use super::similar::{
    album_ref_from_ranked, albums_from_recordings, cached_top_recordings, item_may_offer,
    note_catalog_failure, rank_release_groups_in_memory,
};
use crate::cache_hold::CacheHold;
use crate::discover::listening::shared::{self, ArtistAlbumsRead};
use crate::discover::listening::similar::{self, Held};

/// Which section is being built.
#[derive(Debug, Clone, Copy)]
pub(in crate::metadata) enum Section {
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
pub(super) struct SectionRows {
    pub(super) similar: Vec<ArtistRef>,
    pub(super) songs: Vec<TopSong>,
    pub(super) albums: Vec<AlbumRef>,
}

impl SectionRows {
    fn is_empty(&self) -> bool {
        self.similar.is_empty() && self.songs.is_empty() && self.albums.is_empty()
    }
}

/// A section answer: rows, who answered, and whether that source is set up.
pub(in crate::metadata) struct Answer {
    pub(super) rows: SectionRows,
    pub(super) source: ListenSource,
    pub(super) configured: bool,
    /// The source the caller asked for, or the preferred one.
    pub(super) asked: ListenSource,
    /// Sources that failed, or are switched off, while the section was
    /// built.
    pub(super) unavailable: Vec<ListenSource>,
    /// Sources that answer the section only for an account the person
    /// has not linked.
    pub(super) needs_account: Vec<ListenSource>,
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
    pub(in crate::metadata) async fn artist_section(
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
    pub(in crate::metadata) async fn artist_sections_held(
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
        client: &super::super::upstream::CatalogListenBrainz,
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
        client: &super::super::upstream::CatalogListenBrainz,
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
        client: &super::super::upstream::CatalogListenBrainz,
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
        client: &super::super::upstream::CatalogListenBrainz,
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
}
