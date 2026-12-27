//! Similar artists, top songs, track-number enrichment, and background
//! warming for artist discovery pages.

use std::future::Future;
use std::panic::AssertUnwindSafe;

use futures_util::FutureExt as _;

use droppedneedle_kernel::runtime_config::sections::ListenSource;
use droppedneedle_providers::musicbrainz::{
    Criticality, RecordingRelease, RecordingSearchHit, ReleaseGroupRef,
};
use droppedneedle_providers::{CacheKey, Fetched, Policy, RequestPriority, Source};

use super::super::error::CatalogError;
use super::super::models::{SimilarArtistsResponse, TopSong, TopSongsResponse};
use super::super::{Catalog, is_mbid, mb_error, mb_search_error};
use super::sections::Section;
use super::similar::title_key;
use crate::artwork::warm::WarmTargets;
use crate::local::view::LibraryView;
use crate::metadata::library::LocalArtistSong;

/// Releases whose tracklists top songs look up, at most.
const MAX_TOP_SONG_RELEASES: usize = 10;
/// MusicBrainz requests one artist page makes to find its songs' albums,
/// at most: a search per song, and a lookup of the recording the service
/// names.
const MAX_SONG_LOOKUPS: usize = 20;

impl Catalog {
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
        let guard = super::super::WarmGuard::new(self.clone(), keys);
        tokio::spawn(async move {
            let guard = guard;
            if AssertUnwindSafe(work).catch_unwind().await.is_err() {
                tracing::error!(warm = ?guard.keys(), "a catalog warm panicked");
            }
        });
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
pub(super) fn own_copies(songs: &mut [TopSong], owned: &[LocalArtistSong]) {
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
pub(super) fn best_group<'a>(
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
pub(super) fn has_official_studio_release(named: &[RecordingRelease]) -> bool {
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
pub(super) fn song_group(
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
