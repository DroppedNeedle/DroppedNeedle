//! Discovery sections on artist and album pages: similar artists, top
//! songs, top albums, similar albums, and more by the same artist.
//!
//! ListenBrainz answers by default; when it has nothing, Last.fm fills in
//! with the user's Last.fm key or the instance key, so the sections do not
//! go blank while ListenBrainz popularity is switched off upstream.

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::FutureExt as _;
use serde::{Deserialize, Serialize};

use droppedneedle_kernel::db::fold_text;
use droppedneedle_kernel::runtime_config::sections::ListenSource;
use droppedneedle_providers::listenbrainz::ListenBrainzCredentials;
use droppedneedle_providers::musicbrainz::{
    Criticality, RecordingRelease, RecordingSearchHit, ReleaseGroupRef,
};
use droppedneedle_providers::{
    CacheKey, Fetched, IntegrationStatus, Policy, ProviderError, RequestPriority, Source, lastfm,
    listenbrainz, record_current, wikidata,
};

use super::artist::checked_mbid;
use super::artist::{ReleaseGroupItem, ReleaseGroupList};
use super::error::CatalogError;
use super::mapping;
use super::models::{
    AlbumRef, ArtistRef, MoreByArtistResponse, ReleaseType, SimilarAlbumsResponse,
    SimilarArtistsResponse, TopAlbumsResponse, TopSong, TopSongsResponse,
};
use super::{BIOGRAPHY, Catalog, is_mbid, mb_error, mb_search_error, record_mb_down};
use crate::artwork::warm::WarmTargets;
use crate::cache_hold::CacheHold;
use crate::discover::feedback::Feedback;
use crate::discover::listening::gate;
use crate::discover::listening::shared::{self, ArtistAlbumsRead};
use crate::discover::listening::similar::{self, Held};
use crate::discover::listening::{AlbumFacts, AlbumRow, RankedAlbum};
use crate::metadata::library::LocalArtistSong;

/// Releases whose tracklists top songs look up, at most.
const MAX_TOP_SONG_RELEASES: usize = 10;
/// MusicBrainz requests one artist page makes to find its songs' albums,
/// at most: a search per song, and a lookup of the recording the service
/// names.
const MAX_SONG_LOOKUPS: usize = 20;
/// How long one request spends resolving Last.fm releases.
const LASTFM_RESOLVE_BUDGET: Duration = Duration::from_secs(4);
/// Similar artists consulted for similar albums.
const SIMILAR_ALBUM_ARTISTS: usize = 5;
/// Albums taken per similar artist.
const ALBUMS_PER_SIMILAR_ARTIST: usize = 3;

/// Which section is being built.
#[derive(Debug, Clone, Copy)]
enum Section {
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
struct Answer {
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

/// The listening service that stands in for `source`.
fn other_source(source: ListenSource) -> ListenSource {
    match source {
        ListenSource::Listenbrainz => ListenSource::Lastfm,
        ListenSource::Lastfm => ListenSource::Listenbrainz,
    }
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
    fn preferred_source(&self, asked: Option<ListenSource>) -> ListenSource {
        asked.unwrap_or_default()
    }

    /// Build one artist section from the preferred source, and from the
    /// other one when the preferred is switched off, not set up or has
    /// nothing. Similar artists are one answer for everyone, so they ask
    /// ListenBrainz first whichever source is preferred, and name it as
    /// asked unless the preferred one answered. The answer names the
    /// source asked for and the ones that failed or are switched off, so
    /// the page can say why it shows another service.
    async fn artist_section(
        &self,
        user_id: &str,
        raw_mbid: &str,
        count: u32,
        asked: Option<ListenSource>,
        section: Section,
        priority: RequestPriority,
    ) -> Result<Answer, CatalogError> {
        let mbid = checked_mbid(raw_mbid, "artist")?;
        let preferred = self.preferred_source(asked);
        let source = match section {
            Section::Similar => ListenSource::Listenbrainz,
            _ => preferred,
        };
        let mut answer = self
            .section_with_fallback(user_id, &mbid, count, source, section, priority)
            .await;
        if answer.source == preferred {
            answer.asked = preferred;
        }
        Ok(answer)
    }

    /// One artist section from `source`, else from the other one.
    async fn section_with_fallback(
        &self,
        user_id: &str,
        mbid: &str,
        count: u32,
        source: ListenSource,
        section: Section,
        priority: RequestPriority,
    ) -> Answer {
        let mut first = self
            .section_from(source, user_id, mbid, count, section, priority)
            .await;
        // A service switched off cannot be asked either.
        if !first.configured {
            first.unavailable.push(source);
        }
        if first.rows.is_empty() {
            let mut fallback = self
                .section_from(
                    other_source(source),
                    user_id,
                    mbid,
                    count,
                    section,
                    priority,
                )
                .await;
            let mut unavailable = std::mem::take(&mut first.unavailable);
            unavailable.append(&mut fallback.unavailable);
            let mut needs_account = std::mem::take(&mut first.needs_account);
            needs_account.append(&mut fallback.needs_account);
            if fallback.configured && !fallback.rows.is_empty() {
                fallback.asked = source;
                fallback.unavailable = unavailable;
                fallback.needs_account = needs_account;
                return fallback;
            }
            first.unavailable = unavailable;
            first.needs_account = needs_account;
        }
        first
    }

    /// The cache key of one section from one source.
    fn section_key(
        &self,
        source: ListenSource,
        mbid: &str,
        count: u32,
        section: Section,
    ) -> CacheKey {
        let count_part = count.to_string();
        match (source, section) {
            (ListenSource::Listenbrainz, Section::TopAlbums) => CacheKey::new(
                Source::ListenBrainz,
                &[section.key_part(), &mbid.to_ascii_lowercase()],
            ),
            (ListenSource::Listenbrainz, _) => CacheKey::new(
                Source::ListenBrainz,
                &[section.key_part(), &mbid.to_ascii_lowercase(), &count_part],
            ),
            // Last.fm titles are matched against the MusicBrainz
            // discography, so the MusicBrainz source is in the key.
            // `titles2`: rows matched since titles fold accents and
            // punctuation; rows matched before would keep their gaps.
            (ListenSource::Lastfm, Section::TopAlbums) => {
                let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
                CacheKey::new(
                    Source::LastFm,
                    &[&namespace, section.key_part(), "titles2", mbid, &count_part],
                )
            }
            (ListenSource::Lastfm, _) => {
                CacheKey::new(Source::LastFm, &[section.key_part(), mbid, &count_part])
            }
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
        let key = self.section_key(source, mbid, count, section);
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
        let rows = match source {
            ListenSource::Listenbrainz => {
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
                        if matches!(section, Section::TopAlbums) {
                            rows.albums.truncate(count as usize);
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
                            let songs = self.keyless_deezer_top_songs(mbid, count, priority).await;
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
                let refused = Arc::clone(&refused);
                let fetch_count = if matches!(section, Section::TopAlbums) {
                    u32::MAX
                } else {
                    count
                };
                self.cached(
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
                                refused.store(true, Ordering::Relaxed);
                                Ok(Fetched::Partial(SectionRows::default()))
                            }
                            rows => section_answer(rows.ok(), hold),
                        }
                    },
                )
                .await
            }
            ListenSource::Lastfm => {
                let Some((client, creds)) = self.upstream().lastfm(user_id).await else {
                    return unconfigured;
                };
                let catalog = self.clone();
                let mbid = mbid.to_owned();
                self.cached(
                    &key,
                    Policy::DISCOVERY,
                    priority,
                    move |priority| async move {
                        // Top albums match Last.fm titles against the artist's
                        // (cached) discography to find release groups.
                        let mut hold = CacheHold::default();
                        let groups = match section {
                            Section::TopAlbums => {
                                match catalog.release_groups(&mbid, priority).await {
                                    Ok(groups) => Some(groups),
                                    Err(error) => {
                                        note_catalog_failure(&mut hold, &error);
                                        None
                                    }
                                }
                            }
                            _ => None,
                        };
                        let rows = lastfm_rows(
                            &client,
                            &creds,
                            (&mbid, count, section, priority),
                            groups.as_ref(),
                        )
                        .await;
                        // Rows matched against a missing or partial discography
                        // are not kept, so links fill in once it lands.
                        let partial = matches!(section, Section::TopAlbums)
                            && !groups.as_ref().is_some_and(|groups| groups.complete);
                        Ok(match section_answer(rows, hold)? {
                            Fetched::Found(rows) if partial => Fetched::Partial(rows),
                            answer => answer,
                        })
                    },
                )
                .await
            }
        };
        match rows {
            Ok(mut rows) => {
                if let Some(rows) = &mut rows
                    && source == ListenSource::Listenbrainz
                    && matches!(section, Section::TopAlbums)
                {
                    rows.albums.truncate(count as usize);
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
    /// these counts, are all held, fresh or stale, for a user who can
    /// (`lastfm`) or cannot read Last.fm, in the order the user follows
    /// (`lastfm_first`); similar artists ListenBrainz first for everyone.
    /// A section the first source has nothing for counts once the other's
    /// answer, which then fills in, is held too.
    pub(super) async fn artist_sections_held(
        &self,
        lastfm: bool,
        lastfm_first: bool,
        mbid: &str,
        (similar, songs, albums): (u32, u32, u32),
    ) -> bool {
        let listenbrainz = self.upstream().listenbrainz().is_some();
        let preferred = if lastfm_first {
            [ListenSource::Lastfm, ListenSource::Listenbrainz]
        } else {
            [ListenSource::Listenbrainz, ListenSource::Lastfm]
        };
        for (section, count) in [
            (Section::Similar, similar),
            (Section::TopSongs, songs),
            (Section::TopAlbums, albums),
        ] {
            let order = match section {
                Section::Similar => [ListenSource::Listenbrainz, ListenSource::Lastfm],
                _ => preferred,
            };
            for source in order {
                let readable = match source {
                    ListenSource::Listenbrainz => listenbrainz,
                    ListenSource::Lastfm => lastfm,
                };
                if !readable {
                    continue;
                }
                if let (ListenSource::Listenbrainz, Section::Similar) = (source, section) {
                    match similar::held(self.facts(), mbid).await {
                        Held::No => return false,
                        Held::Listed => break,
                        Held::Nothing => continue,
                    }
                }
                let key = self.section_key(source, mbid, count, section);
                match self.upstream().cache().peek::<SectionRows>(&key).await {
                    None => match (source, section) {
                        (ListenSource::Listenbrainz, Section::TopSongs) => {
                            let deezer_key = self.deezer_top_songs_key(mbid, count);
                            match self
                                .upstream()
                                .cache()
                                .peek::<Vec<TopSong>>(&deezer_key)
                                .await
                            {
                                None => return false,
                                Some(Some(_)) => break,
                                Some(None) => {}
                            }
                        }
                        (ListenSource::Listenbrainz, Section::TopAlbums) => {
                            let keyless_key = self.keyless_top_albums_key(mbid);
                            match self
                                .upstream()
                                .cache()
                                .peek::<SectionRows>(&keyless_key)
                                .await
                            {
                                None => return false,
                                Some(Some(_)) => break,
                                Some(None) => {}
                            }
                        }
                        _ => return false,
                    },
                    Some(Some(_)) => break,
                    Some(None) => {}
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
    /// and none is sent when the answer is not held fresh and `may_send` is
    /// false.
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
        let mbid = checked_mbid(raw_mbid, "artist")?;
        let Some(client) = self.upstream().listenbrainz() else {
            return Ok((Vec::new(), 0));
        };
        let lender = self.upstream().lender(user_id);
        if !shared::has_token(&lender.credentials().await) {
            return Ok((Vec::new(), 0));
        }
        let key = self.section_key(ListenSource::Listenbrainz, &mbid, count, Section::TopSongs);
        let cache = self.upstream().cache();
        if !may_send && !cache.fresh(&key).await {
            return Ok((Vec::new(), 0));
        }
        let sent = Arc::new(AtomicU64::new(0));
        let catalog = self.clone();
        let counted = Arc::clone(&sent);
        let priority = RequestPriority::BackgroundSync;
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
                            (&mbid, count as usize, priority),
                            &mut hold,
                            Some(&counted),
                        )
                        .await;
                    section_answer(rows.ok(), hold)
                },
            )
            .await;
        let songs = match rows {
            Ok(rows) => rows.map(|rows: SectionRows| rows.songs).unwrap_or_default(),
            Err(error) => {
                tracing::debug!(%error, "an artist's popular songs unavailable");
                Vec::new()
            }
        };
        Ok((songs, sent.load(Ordering::Relaxed)))
    }

    /// Whether `user_id` can read Last.fm (their own key or the
    /// instance's). Decrypts the user's key, so callers ask once.
    pub(super) async fn lastfm_readable(&self, user_id: &str) -> bool {
        self.upstream().lastfm(user_id).await.is_some()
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
                let cache = self.upstream().cache();
                let similar =
                    shared::similar_artists(self.facts(), cache, client, mbid, count, priority)
                        .await?;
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

    /// Cache key for keyless Deezer artist top songs.
    fn deezer_top_songs_key(&self, mbid: &str, count: u32) -> CacheKey {
        CacheKey::new(
            Source::Previews,
            &[
                "artist_top_songs",
                &mbid.to_ascii_lowercase(),
                &count.to_string(),
            ],
        )
    }

    /// Cached Wikidata `P2722` Deezer artist id for `qid`.
    async fn artist_deezer_id(
        &self,
        qid: &str,
        priority: RequestPriority,
    ) -> Result<Option<u64>, CatalogError> {
        let key = CacheKey::new(Source::Wikidata, &["artist_deezer_id", qid]);
        let catalog = self.clone();
        let qid = qid.to_owned();
        self.cached(&key, BIOGRAPHY, priority, move |priority| async move {
            let ids = catalog
                .upstream()
                .wikidata()
                .artist_picture_ids(&qid, priority)
                .await
                .map_err(CatalogError::Unavailable)?;
            Ok(match ids.and_then(|ids| ids.deezer_artist) {
                Some(deezer_id) => Fetched::Found(deezer_id),
                None => Fetched::Missing,
            })
        })
        .await
    }

    /// Keyless artist top songs via Deezer: prefers exact Deezer artist id
    /// from Wikidata (`P2722`) -> `GET /artist/{id}/top`, falling back to
    /// strict exact-name Deezer search when no `P2722` id exists or the by-id
    /// endpoint returns empty. Never places Deezer's opaque `rank` in
    /// `listen_count`.
    async fn keyless_deezer_top_songs(
        &self,
        mbid: &str,
        count: u32,
        priority: RequestPriority,
    ) -> Vec<TopSong> {
        let key = self.deezer_top_songs_key(mbid, count);
        let catalog = self.clone();
        let mbid = mbid.to_owned();
        let fetched = self
            .cached(
                &key,
                Policy::DISCOVERY,
                priority,
                move |priority| async move {
                    let Some(detail) = catalog.artist_detail(&mbid, priority).await? else {
                        return Ok(Fetched::Missing);
                    };
                    let artist_name = detail.name;
                    let qid = detail.wikidata_id.or_else(|| {
                        detail
                            .wiki_url
                            .as_deref()
                            .and_then(wikidata::extract_wikidata_id)
                    });
                    let previews = catalog.upstream().deezer();
                    let mut tracks = Vec::new();
                    let mut wikidata_failed = false;
                    if let Some(qid) = qid {
                        match catalog.artist_deezer_id(&qid, priority).await {
                            Ok(Some(deezer_id)) => {
                                tracks = previews
                                    .artist_top_tracks_by_id(deezer_id, count as usize, priority)
                                    .await
                                    .map_err(CatalogError::Unavailable)?;
                            }
                            Ok(None) => {}
                            Err(error) => {
                                tracing::debug!(
                                    artist = %mbid,
                                    %error,
                                    "wikidata deezer artist id unavailable"
                                );
                                wikidata_failed = true;
                            }
                        }
                    }
                    if tracks.is_empty() && !artist_name.trim().is_empty() {
                        tracks = previews
                            .artist_top_tracks_strict(&artist_name, count as usize, priority)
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
            tracing::debug!(%error, "keyless Deezer top songs unavailable");
        }
        fetched.ok().flatten().unwrap_or_default()
    }

    /// `GET /artists/{artist_mbid}/similar`. A page reads at user
    /// priority, the precache at background priority.
    pub async fn similar_artists(
        &self,
        user_id: &str,
        mbid: &str,
        count: u32,
        source: Option<ListenSource>,
        priority: RequestPriority,
    ) -> Result<SimilarArtistsResponse, CatalogError> {
        let answer = self
            .artist_section(user_id, mbid, count, source, Section::Similar, priority)
            .await?;
        let mut similar = answer.rows.similar;
        let feedback = self.feedback(user_id).await;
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
        let owned = self.artist_flags(&ids).await;
        for artist in &mut similar {
            artist.in_library = artist
                .musicbrainz_id
                .as_deref()
                .is_some_and(|id| owned.contains(&id.to_ascii_lowercase()));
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
        self.fill_track_numbers(&mut response.songs).await;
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
        user_id: &str,
        mbid: &str,
        count: u32,
        source: Option<ListenSource>,
    ) -> Result<TopSongsResponse, CatalogError> {
        let artist = checked_mbid(mbid, "artist")?;
        let mut answer = self
            .top_songs_raw(
                user_id,
                &artist,
                count,
                source,
                RequestPriority::UserInitiated,
            )
            .await?;
        self.prefer_owned_songs(&artist, &mut answer.songs).await;
        self.fill_track_numbers(&mut answer.songs).await;
        self.fill_song_groups(&artist, &mut answer.songs).await;
        Ok(answer)
    }

    /// Disc and track numbers for top songs. Numbers come from the cached
    /// tracklist of the release the listens point at, so songs sharing a
    /// release share one lookup and album pages share the cache. The request
    /// only reads the cache; releases not cached yet are fetched once in the
    /// background at background priority, so the page answers at once and
    /// carries the numbers from the next load on.
    async fn fill_track_numbers(&self, songs: &mut [TopSong]) {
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
        self.warm_releases(missing);
    }

    /// Release groups for top songs that name none, as Last.fm's do, so
    /// they get a cover. Read from the cache, a stale answer included; a
    /// song with no fresh answer is looked up again in the background, at
    /// most [`MAX_SONG_LOOKUPS`] requests a page, so the page answers at
    /// once and carries the covers from the next load on.
    async fn fill_song_groups(&self, artist: &str, songs: &mut [TopSong]) {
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
        let mut requests = 0;
        for (key, lookup) in missing {
            requests += lookup.requests();
            if requests > MAX_SONG_LOOKUPS {
                break;
            }
            self.warm_song_group(key, lookup);
        }
    }

    /// Songs the library holds show with the user's own copy: its album
    /// and its place there, so the row shows that cover and plays the
    /// file. A library that cannot be read changes nothing.
    async fn prefer_owned_songs(&self, artist: &str, songs: &mut [TopSong]) {
        match self.local().artist_songs(artist).await {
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

    /// Look a song's release group up into the cache at background
    /// priority, unless it is being looked up already: the recording the
    /// service names, and a search for the title among the artist's
    /// recordings (the named recording may be unknown to MusicBrainz, or a
    /// late re-recording).
    fn warm_song_group(&self, key: CacheKey, song: SongLookup) {
        let catalog = self.clone();
        self.warm_once(format!("song:{}", key.as_str()), async move {
            let upstream = catalog.clone();
            let title = song.title.clone();
            let looked_up = catalog
                .cached(
                    &key,
                    Policy::SONG_TO_GROUP,
                    RequestPriority::BackgroundSync,
                    move |priority| async move {
                        let (client, _) = upstream.upstream().musicbrainz(priority);
                        let named = match &song.recording {
                            Some(recording) => client
                                .lookup_recording(
                                    recording,
                                    &["releases", "release-groups"],
                                    Criticality::IdentityCritical,
                                )
                                .await
                                .map_err(mb_error)?
                                .map(|found| found.entity.releases)
                                .unwrap_or_default(),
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
                            let query = format!("recording:({words}) AND arid:{}", song.artist);
                            client
                                .search_recordings_query(
                                    &query,
                                    SONG_SEARCH_LIMIT,
                                    Criticality::IdentityCritical,
                                )
                                .await
                                .map_err(mb_search_error)?
                                .items
                        };
                        Ok(song_group(&named, &song.title, &hits)
                            .map_or(Fetched::Missing, Fetched::Found))
                    },
                )
                .await;
            if let Err(error) = looked_up {
                tracing::warn!(song = %title, %error, "song release group warm failed");
            }
        });
    }

    /// Fetch release tracklists into the cache at background priority, one
    /// task per release not already being fetched.
    fn warm_releases(&self, releases: Vec<String>) {
        for release in releases {
            let catalog = self.clone();
            self.warm_once(format!("release:{release}"), async move {
                if let Err(error) = catalog
                    .release_detail_at(&release, RequestPriority::BackgroundSync)
                    .await
                {
                    tracing::warn!(release = %release, %error, "release tracklist warm failed");
                }
            });
        }
    }

    /// Run `work` in the background unless a warm under `key` is running.
    /// Each warm logs its own failure; a panic is logged here, and the key
    /// is let go either way so a later page can warm it again.
    fn warm_once(&self, key: String, work: impl Future<Output = ()> + Send + 'static) {
        {
            let mut warming = self
                .inner
                .warming
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if !warming.insert(key.clone()) {
                return;
            }
        }
        let catalog = self.clone();
        tokio::spawn(async move {
            if AssertUnwindSafe(work).catch_unwind().await.is_err() {
                tracing::error!(warm = %key, "a catalog warm panicked");
            }
            catalog
                .inner
                .warming
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .remove(&key);
        });
    }

    /// `GET /artists/{artist_mbid}/top-albums`. A page reads at user
    /// priority, the precache at background priority.
    pub async fn top_albums(
        &self,
        user_id: &str,
        mbid: &str,
        count: u32,
        source: Option<ListenSource>,
        priority: RequestPriority,
    ) -> Result<TopAlbumsResponse, CatalogError> {
        let answer = self
            .artist_section(user_id, mbid, count, source, Section::TopAlbums, priority)
            .await?;
        let mut albums = answer.rows.albums;
        let ids: Vec<String> = albums
            .iter()
            .filter_map(|album| album.musicbrainz_id.clone())
            .collect();
        let (owned, requested) = self.album_flags(&ids).await;
        for album in &mut albums {
            let id = album
                .musicbrainz_id
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase();
            album.in_library = owned.contains(&id);
            album.requested = !album.in_library && requested.contains(&id);
            album.cover_url = mapping::release_group_cover_url(&id);
        }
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
    /// this album's artist. The similar artists are the one answer for
    /// everyone; their albums come from the service the person prefers,
    /// then from the other one when the first is switched off, not set up
    /// or has nothing. The answer names the service that answered, and is
    /// unconfigured only when neither can be asked.
    pub async fn similar_albums(
        &self,
        user_id: &str,
        raw_album: &str,
        raw_artist: &str,
        count: u32,
    ) -> Result<SimilarAlbumsResponse, CatalogError> {
        let album = checked_mbid(raw_album, "album")?;
        let artist = checked_mbid(raw_artist, "artist")?;
        let preferred = self.upstream().preferred_source(user_id).await;
        let feedback = self.feedback(user_id).await;
        let mut answered = None;
        for source in [preferred, other_source(preferred)] {
            let found = match source {
                ListenSource::Listenbrainz => {
                    self.similar_albums_listenbrainz(&album, &artist, count)
                        .await
                }
                ListenSource::Lastfm => {
                    self.similar_albums_from_lastfm(user_id, &album, &artist, count)
                        .await
                }
            };
            let Some(mut albums) = found else {
                continue;
            };
            feedback.keep_albums(&mut albums);
            if !albums.is_empty() {
                self.flag_discovery_albums(&mut albums).await;
                return Ok(SimilarAlbumsResponse {
                    albums,
                    source,
                    configured: true,
                });
            }
            answered.get_or_insert(source);
        }
        Ok(SimilarAlbumsResponse {
            albums: Vec::new(),
            // Neither can be asked only while ListenBrainz is off.
            source: answered.unwrap_or(ListenSource::Listenbrainz),
            configured: answered.is_some(),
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
            &[
                "similar_albums_by_one_answer",
                album,
                artist,
                &count.to_string(),
            ],
        );
        let (lb_album, lb_artist) = (album.to_owned(), artist.to_owned());
        let shared_rows = self.upstream().cache().clone();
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
                        &shared_rows,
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
                        for group in groups.into_iter().map(|row| row.album) {
                            if group.release_group_mbid.eq_ignore_ascii_case(&lb_album) {
                                continue;
                            }
                            albums.push(AlbumRef {
                                musicbrainz_id: Some(group.release_group_mbid),
                                artist_name: Some(if group.artist_name.is_empty() {
                                    similar_name.clone()
                                } else {
                                    group.artist_name
                                }),
                                artist_id: Some(similar_mbid.clone()),
                                ..AlbumRef::titled(group.title)
                            });
                        }
                        if albums.len() >= count as usize {
                            break;
                        }
                    }
                    albums.truncate(count as usize);
                    let rows = SimilarAlbumRows { albums, similar };
                    Ok(if hold != CacheHold::default() {
                        Fetched::Partial(rows)
                    } else if rows.albums.is_empty() && rows.similar.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(rows)
                    })
                },
            )
            .await;
        // A failure was recorded where it happened; the section is empty.
        Some(rows.ok().flatten().unwrap_or_default().albums)
    }

    /// Last.fm's similar albums: the artist's similar artists, the one
    /// answer the artist page shows, and their Last.fm top albums. `None`
    /// while Last.fm is switched off or no key can read it.
    async fn similar_albums_from_lastfm(
        &self,
        user_id: &str,
        album: &str,
        artist: &str,
        count: u32,
    ) -> Option<Vec<AlbumRef>> {
        if !self.lastfm_readable(user_id).await {
            return None;
        }
        let answer = self
            .artist_section(
                user_id,
                artist,
                SIMILAR_ALBUM_ARTISTS as u32,
                None,
                Section::Similar,
                RequestPriority::UserInitiated,
            )
            .await
            .ok()?;
        if !answer.configured {
            return None;
        }
        let similar: Vec<(String, String)> = answer
            .rows
            .similar
            .into_iter()
            .filter_map(|row| Some((row.musicbrainz_id?, row.name)))
            .filter(|(mbid, _)| is_mbid(mbid))
            .take(SIMILAR_ALBUM_ARTISTS)
            .collect();
        if similar.is_empty() {
            return Some(Vec::new());
        }
        Some(
            self.similar_albums_lastfm(user_id, album, artist, &similar, count)
                .await,
        )
    }

    /// Last.fm top albums of the similar artists, resolved to release
    /// groups. Last.fm names releases, so each album resolves through
    /// MusicBrainz once and the answer is cached a week; resolution runs
    /// under a short deadline; a partial list is shown but not kept, and
    /// the next visit fills in from the resolutions already made.
    async fn similar_albums_lastfm(
        &self,
        user_id: &str,
        album: &str,
        artist: &str,
        similar: &[(String, String)],
        count: u32,
    ) -> Vec<AlbumRef> {
        let Some((client, creds)) = self.upstream().lastfm(user_id).await else {
            return Vec::new();
        };
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        // The similar artists are the one answer for `artist`, so the key
        // names both; `similar_albums_of` rows were built from Last.fm's own
        // similar artists.
        let key = CacheKey::new(
            Source::LastFm,
            &[
                &namespace,
                "similar_albums_by_one_answer",
                album,
                artist,
                &count.to_string(),
            ],
        );
        let catalog = self.clone();
        let album = album.to_owned();
        let similar = similar.to_vec();
        let priority = RequestPriority::UserInitiated;
        let albums = self
            .cached(
                &key,
                Policy::DISCOVERY,
                priority,
                move |priority| async move {
                    let mut albums: Vec<AlbumRef> = Vec::new();
                    let mut seen: HashSet<String> = HashSet::from([album.clone()]);
                    let mut complete = true;
                    let mut hold = CacheHold::default();
                    let deadline = tokio::time::Instant::now() + LASTFM_RESOLVE_BUDGET;
                    'artists: for (artist_mbid, artist_name) in &similar {
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        let top = match tokio::time::timeout(
                            remaining,
                            client.artist_top_albums(
                                &creds,
                                artist_name,
                                Some(artist_mbid),
                                3,
                                priority,
                            ),
                        )
                        .await
                        {
                            Ok(Ok(top)) => top,
                            Ok(Err(error)) => {
                                hold.provider(&error);
                                complete = false;
                                continue;
                            }
                            Err(_) => {
                                complete = false;
                                break 'artists;
                            }
                        };
                        for item in top {
                            if albums.len() >= count as usize {
                                break 'artists;
                            }
                            let Some(release) = item.mbid.filter(|id| is_mbid(id)) else {
                                continue;
                            };
                            let remaining =
                                deadline.saturating_duration_since(tokio::time::Instant::now());
                            let group = match tokio::time::timeout(
                                remaining,
                                catalog.release_to_group(&release),
                            )
                            .await
                            {
                                Ok(Ok(Some(group))) => group,
                                Ok(Ok(None)) => continue,
                                Ok(Err(error)) => {
                                    note_catalog_failure(&mut hold, &error);
                                    complete = false;
                                    continue;
                                }
                                Err(_) => {
                                    complete = false;
                                    break 'artists;
                                }
                            };
                            if !seen.insert(group.to_ascii_lowercase()) {
                                continue;
                            }
                            albums.push(AlbumRef {
                                musicbrainz_id: Some(group),
                                artist_name: Some(if item.artist_name.is_empty() {
                                    artist_name.clone()
                                } else {
                                    item.artist_name
                                }),
                                artist_id: Some(artist_mbid.clone()),
                                ..AlbumRef::titled(item.name)
                            });
                        }
                    }
                    if !complete {
                        record_current("lastfm", IntegrationStatus::Degraded, false);
                    }
                    Ok(if !complete || hold != CacheHold::default() {
                        Fetched::Partial(albums)
                    } else if albums.is_empty() {
                        Fetched::Missing
                    } else {
                        Fetched::Found(albums)
                    })
                },
            )
            .await;
        albums.ok().flatten().unwrap_or_default()
    }

    /// The release group of one release, cached a week (misses ten
    /// minutes). `None` when MusicBrainz has no such release.
    pub(super) async fn release_to_group(
        &self,
        release: &str,
    ) -> Result<Option<String>, CatalogError> {
        let (_, namespace) = self.upstream().musicbrainz(RequestPriority::UserInitiated);
        let key = CacheKey::new(
            Source::MusicBrainz,
            &[&namespace, "release_to_rg", &release.to_ascii_lowercase()],
        );
        let catalog = self.clone();
        let release = release.to_owned();
        let found = self
            .cached(
                &key,
                Policy::RELEASE_TO_GROUP,
                RequestPriority::UserInitiated,
                move |priority| async move {
                    let (client, _) = catalog.upstream().musicbrainz(priority);
                    let group = client
                        .resolve_release_to_release_group(&release, Criticality::IdentityCritical)
                        .await
                        .map_err(mb_error)?;
                    Ok(group.map_or(Fetched::Missing, Fetched::Found))
                },
            )
            .await;
        match found {
            Ok(group) => Ok(group),
            Err(error) => {
                record_mb_down(&error);
                Err(error)
            }
        }
    }

    /// `GET /albums/{album_id}/more-by-artist`: the artist's other release
    /// groups, in MusicBrainz order. A dead MusicBrainz reads as empty, which
    /// keeps the album page up.
    pub async fn more_by_artist(
        &self,
        raw_album: &str,
        raw_artist: &str,
        count: u32,
    ) -> Result<MoreByArtistResponse, CatalogError> {
        let artist = checked_mbid(raw_artist, "artist")?;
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
        let mut albums: Vec<AlbumRef> = list
            .items
            .iter()
            .filter(|item| item.id.to_ascii_lowercase() != album)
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
        self.flag_discovery_albums(&mut albums).await;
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
            self.upstream().users().clock.now_ms(),
            "similar lists",
        )
        .await
    }

    async fn flag_discovery_albums(&self, albums: &mut [AlbumRef]) {
        let ids: Vec<String> = albums
            .iter()
            .filter_map(|album| album.musicbrainz_id.clone())
            .collect();
        let (owned, requested) = self.album_flags(&ids).await;
        for album in albums {
            let Some(id) = album.musicbrainz_id.as_deref().map(str::to_ascii_lowercase) else {
                continue;
            };
            album.in_library = owned.contains(&id);
            album.requested = !album.in_library && requested.contains(&id);
            album.cover_url = mapping::release_group_cover_url(&id);
        }
    }
}

/// Convert a kept [`RankedAlbum`] row to the artist page's [`AlbumRef`].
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

/// Last.fm rows for one section; `None` when Last.fm failed.
async fn lastfm_rows(
    client: &super::upstream::CatalogLastFm,
    creds: &lastfm::LastFmCredentials,
    (mbid, count, section, priority): (&str, u32, Section, RequestPriority),
    groups: Option<&ReleaseGroupList>,
) -> Option<SectionRows> {
    match section {
        Section::Similar => {
            let similar = client
                .similar_artists(creds, "", Some(mbid), count, priority)
                .await
                .ok()?;
            Some(SectionRows {
                similar: similar
                    .into_iter()
                    .filter_map(|artist| {
                        Some(ArtistRef {
                            musicbrainz_id: Some(artist.mbid.filter(|id| is_mbid(id))?),
                            ..ArtistRef::named(artist.name)
                        })
                    })
                    .collect(),
                ..SectionRows::default()
            })
        }
        Section::TopSongs => Some(SectionRows {
            songs: client
                .artist_top_tracks(creds, "", Some(mbid), count, priority)
                .await
                .ok()?
                .into_iter()
                .map(|track| TopSong {
                    title: track.name,
                    artist_name: track.artist_name,
                    recording_mbid: track.mbid,
                    release_group_mbid: None,
                    original_release_mbid: None,
                    release_name: None,
                    listen_count: track.playcount,
                    disc_number: None,
                    track_number: None,
                })
                .collect(),
            ..SectionRows::default()
        }),
        Section::TopAlbums => {
            let top = client
                .artist_top_albums(creds, "", Some(mbid), count, priority)
                .await
                .ok()?;
            Some(SectionRows {
                albums: match_lastfm_albums(top, groups),
                ..SectionRows::default()
            })
        }
    }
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
    let key = CacheKey::new(
        Source::ListenBrainz,
        &["artist_top_recordings", &mbid.to_ascii_lowercase()],
    );
    let client = client.clone();
    let creds = creds.clone();
    let mbid = mbid.to_owned();
    let fetched = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&fetched);
    let rows = cache
        .get_or_fetch(
            &key,
            Policy::LISTENBRAINZ_ARTIST,
            priority,
            move |priority| async move {
                let rows = client
                    .artist_top_recordings(&mbid, usize::MAX, &creds, priority)
                    .await;
                if !matches!(rows, Err(ProviderError::NotConfigured { .. })) {
                    flag.store(true, Ordering::Relaxed);
                }
                let rows = rows?;
                Ok(if rows.is_empty() {
                    Fetched::Missing
                } else {
                    Fetched::Found(rows)
                })
            },
        )
        .await?;
    if let Some(sent) = sent
        && fetched.load(Ordering::Relaxed)
    {
        sent.fetch_add(1, Ordering::Relaxed);
    }
    Ok(rows.unwrap_or_default())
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
/// and every run of punctuation one space, so Last.fm's `d'Amelie` meets
/// MusicBrainz's `d’Amélie`.
fn title_key(title: &str) -> String {
    fold_text(title)
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// How well a release group fits a title shared by several: a plain album
/// first, then any album, an EP, a single, anything else.
fn type_rank(group: &ReleaseGroupItem) -> u8 {
    match group
        .primary_type
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("album") if group.secondary_types.is_empty() => 0,
        Some("album") => 1,
        Some("ep") => 2,
        Some("single") => 3,
        _ => 4,
    }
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

/// The release group a song is best shown with: official releases first,
/// then where it first came out (an album, a soundtrack included, then an
/// EP, a single; compilations, live and remix albums last), then the
/// earliest. A later album that is a compilation in all but name still
/// loses to the original on date. `None` when no candidate names a group.
fn best_group<'a>(
    candidates: impl Iterator<Item = (bool, &'a ReleaseGroupRef, Option<&'a str>)>,
) -> Option<String> {
    candidates
        .map(|(official, group, release_date)| {
            let gathered = group.secondary_types.iter().any(|kind| {
                ["compilation", "live", "dj-mix", "remix", "mixtape/street"]
                    .contains(&kind.to_ascii_lowercase().as_str())
            });
            let rank = match group
                .primary_type
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                _ if gathered => 3,
                Some("album") => 0,
                Some("ep") => 1,
                Some("single") => 2,
                _ => 3,
            };
            let date = group
                .first_release_date
                .as_deref()
                .or(release_date)
                .filter(|date| !date.is_empty())
                .unwrap_or("9999")
                .to_owned();
            ((!official, rank, date), group.id.to_ascii_lowercase())
        })
        .min()
        .map(|(_, group)| group)
}

/// Whether `named` already carries an official studio album or EP release,
/// making a fallback recording-title search unnecessary.
fn has_official_studio_release(named: &[RecordingRelease]) -> bool {
    named.iter().any(|release| {
        let official = release
            .status
            .as_deref()
            .is_some_and(|status| status.eq_ignore_ascii_case("official"));
        let Some(group) = release.release_group.as_ref() else {
            return false;
        };
        let gathered = group.secondary_types.iter().any(|kind| {
            ["compilation", "live", "dj-mix", "remix", "mixtape/street"]
                .contains(&kind.to_ascii_lowercase().as_str())
        });
        official
            && !gathered
            && group.primary_type.as_deref().is_some_and(|primary| {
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
    let official =
        |status: Option<&str>| status.is_some_and(|status| status.eq_ignore_ascii_case("official"));
    let from_named = named.iter().filter_map(|release| {
        Some((
            official(release.status.as_deref()),
            release.release_group.as_ref()?,
            release.date.as_deref(),
        ))
    });
    let from_search = hits
        .iter()
        .filter(|hit| {
            hit.title
                .as_deref()
                .is_some_and(|found| title_key(found) == wanted)
        })
        .flat_map(|hit| {
            hit.releases.iter().filter_map(|release| {
                Some((
                    official(release.status.as_deref()),
                    release.release_group.as_ref()?,
                    release.date.as_deref(),
                ))
            })
        });
    best_group(from_named.chain(from_search))
}

/// Match Last.fm's top albums to the artist's release groups: a Last.fm id
/// that already is one of the artist's release groups wins, else a title
/// match. Titles compare folded (accents, case, punctuation), also without
/// a trailing bracket like `(Bande originale du film)` or
/// `[Deluxe Edition]`; a title several groups share goes to the
/// best-fitting type, and a tie of the same type stays unlinked. One row
/// per group.
fn match_lastfm_albums(
    top: Vec<lastfm::TopItem>,
    groups: Option<&ReleaseGroupList>,
) -> Vec<AlbumRef> {
    let mut ids: HashSet<String> = HashSet::new();
    let mut by_title: HashMap<String, (u8, Option<String>)> = HashMap::new();
    for group in groups.map(|list| list.items.as_slice()).unwrap_or_default() {
        let id = group.id.to_ascii_lowercase();
        ids.insert(id.clone());
        let Some(title) = group
            .title
            .as_deref()
            .map(title_key)
            .filter(|key| !key.is_empty())
        else {
            continue;
        };
        let rank = type_rank(group);
        by_title
            .entry(title)
            .and_modify(|(best, known)| {
                if rank < *best {
                    (*best, *known) = (rank, Some(id.clone()));
                } else if rank == *best && known.as_deref() != Some(id.as_str()) {
                    *known = None;
                }
            })
            .or_insert((rank, Some(id)));
    }
    let mut seen = HashSet::new();
    let mut albums = Vec::new();
    for item in top {
        let raw = item.mbid.as_deref().map(str::to_ascii_lowercase);
        let by_name = title_candidates(&item.name)
            .into_iter()
            .find_map(|key| by_title.get(&key).map(|(_, id)| id.clone()))
            .flatten();
        let group = raw.filter(|id| ids.contains(id)).or(by_name);
        if let Some(group) = &group
            && !seen.insert(group.clone())
        {
            continue;
        }
        albums.push(AlbumRef {
            artist_name: Some(item.artist_name),
            musicbrainz_id: group,
            listen_count: item.playcount,
            ..AlbumRef::titled(item.name)
        });
    }
    albums
}

/// The folded title and, when it ends in a bracket, the title without it.
fn title_candidates(title: &str) -> Vec<String> {
    let key = title_key(title);
    if key.is_empty() {
        return Vec::new();
    }
    let mut candidates = vec![key];
    let trimmed = title.trim_end();
    if let Some(open) = match trimmed.chars().last() {
        Some(')') => trimmed.rfind('('),
        Some(']') => trimmed.rfind('['),
        _ => None,
    } {
        let stripped = title_key(&trimmed[..open]);
        if !stripped.is_empty() {
            candidates.push(stripped);
        }
    }
    candidates
}

/// Cached ListenBrainz similar-album rows plus the similar artists, so a
/// Last.fm fallback can reuse them.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SimilarAlbumRows {
    albums: Vec<AlbumRef>,
    similar: Vec<(String, String)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(id: &str, title: &str, primary: &str, secondary: &[&str]) -> ReleaseGroupItem {
        ReleaseGroupItem {
            id: id.to_owned(),
            title: Some(title.to_owned()),
            primary_type: Some(primary.to_owned()),
            secondary_types: secondary.iter().map(|value| (*value).to_owned()).collect(),
            first_release_date: None,
            artist_name: None,
            credited_artist_mbids: Vec::new(),
        }
    }

    fn top(name: &str) -> lastfm::TopItem {
        lastfm::TopItem {
            name: name.to_owned(),
            artist_name: "Yann Tiersen".to_owned(),
            mbid: None,
            playcount: Some(1),
        }
    }

    /// Yann Tiersen's Last.fm top albums against his discography
    /// (MusicBrainz, 2026-10-31): before, 2 of 10 rows found a release
    /// group, so 8 showed no cover.
    #[test]
    fn last_fm_titles_find_their_release_groups() {
        let groups = ReleaseGroupList {
            items: vec![
                group(
                    "amelie",
                    "Le Fabuleux Destin d’Amélie Poulain",
                    "Album",
                    &["Soundtrack"],
                ),
                group("cascades-ep", "Rue des cascades", "EP", &[]),
                group("cascades", "Rue des cascades", "Album", &[]),
                group("lenin", "Good Bye Lenin!", "Album", &["Soundtrack"]),
                group("lenin-ep", "Good Bye Lenin!", "EP", &[]),
                group("twin-a", "Twin", "Single", &[]),
                group("twin-b", "Twin", "Single", &[]),
            ],
            complete: true,
            total: 7,
            walking: false,
        };
        let albums = match_lastfm_albums(
            vec![
                top("Le Fabuleux Destin d'Amelie Poulain"),
                top("Le fabuleux destin d'Amélie Poulain (Bande originale du film)"),
                top("Rue Des Cascades"),
                top("Good Bye Lenin!"),
                top("Twin"),
                top("Amelie From Montmartre"),
            ],
            Some(&groups),
        );
        let found: Vec<(&str, Option<&str>)> = albums
            .iter()
            .map(|album| (album.title.as_str(), album.musicbrainz_id.as_deref()))
            .collect();
        assert_eq!(
            found,
            [
                ("Le Fabuleux Destin d'Amelie Poulain", Some("amelie")),
                ("Rue Des Cascades", Some("cascades")),
                ("Good Bye Lenin!", Some("lenin")),
                ("Twin", None),
                ("Amelie From Montmartre", None),
            ],
            "accents and apostrophes fold, a trailing bracket drops (its row is the \
             same group, so it goes), a shared title takes the album, a true tie and \
             an unknown title stay unlinked"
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
