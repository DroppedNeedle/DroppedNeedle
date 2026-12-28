//! Radio track plans, sound-seeded walks, album samples, and playlist suggestions.

use std::collections::{HashMap, HashSet};
use std::future::Future;

use droppedneedle_library::sound::{SoundError, SoundViewScope};
use droppedneedle_providers::error::ProviderError;
use droppedneedle_providers::musicbrainz::is_valid_mbid;
use droppedneedle_providers::preview::PreviewClient;
use droppedneedle_providers::{CacheKey, Fetched, Policy, RequestPriority, Source};
use futures_util::future::join_all;
use futures_util::stream::{self, StreamExt};

use super::super::listening::{ArtistRow, Ask, ListenSource};
use super::super::queue::build::{AlbumCard, is_various_artists, normalize, timed};
use super::super::queue::select::{MAX_PER_ARTIST, Shuffler, round_robin};
use super::super::skips::SkipProfile;
use super::plan::{
    self, LIBRARY_POOL, MAX_SEED_ARTISTS, TRACKS_PER_ARTIST, clean_pool, mix, song_key,
};
use super::walk::STRETCH;
use super::{
    LOOKUP_CONCURRENCY, LiveRadio, PREVIEWS, PreviewTitle, SHELF_TITLE, SOUND_SETTINGS_UNREADABLE,
    SUGGESTIONS_TITLE, YOUTUBE_SETTINGS_UNREADABLE, empty_shelf, reasons, resolve_source, seed,
    sound, station_ids, store, title_case, titles,
};
use crate::discover::models::{
    ChartSection, PlaylistProfile, PlaylistSuggestionsRequest, PlaylistSuggestionsResponse,
    RadioMode, RadioPlanRequest, RadioPlanResponse, RadioPlanTrack, RadioSeedItem, RadioSeedKind,
};
use crate::discover::ports::{ProviderFailure, RadioFailure};
use crate::local::models::LibraryViewKind;
use crate::local::view::LibraryView;

impl LiveRadio {
    /// Genre seeds: library artists in the genre (the same ones all day
    /// for this user), topped up with MusicBrainz's top artists for the tag.
    pub(super) async fn genre_plan_seeds(
        &self,
        view: &LibraryView,
        genre: &str,
    ) -> (Vec<(String, String)>, String) {
        let title = format!("Radio: {}", title_case(genre));
        let want = (MAX_SEED_ARTISTS / 2).max(2);
        let feedback = self.feedback(view.user_id()).await;
        let mut seen = HashSet::new();
        let mut seeds: Vec<(String, String)> = self
            .genre_seeds(view, genre, &[view.user_id(), genre], want)
            .await
            .into_iter()
            .filter(|mbid| !feedback.hides_artist(Some(mbid.as_str())) && seen.insert(mbid.clone()))
            .map(|mbid| (mbid, String::new()))
            .collect();
        if seeds.len() < MAX_SEED_ARTISTS {
            let tagged = timed(
                "musicbrainz tag artists",
                self.listening.tag_artists(genre, 10, 0, &Ask::person()),
            )
            .await;
            for artist in tagged {
                if seeds.len() >= MAX_SEED_ARTISTS {
                    break;
                }
                if let Some(mbid) = normalize(artist.mbid.as_deref())
                    && !is_various_artists(Some(&mbid))
                    && !feedback.hides_artist(Some(mbid.as_str()))
                    && seen.insert(mbid.clone())
                {
                    seeds.push((mbid, artist.name));
                }
            }
        }
        (seeds, title)
    }

    /// Preview titles under `key`, through the provider cache under `policy`.
    /// A failed fetch is an empty answer and keeps nothing.
    async fn preview_titles<F, Fut>(
        &self,
        key: CacheKey,
        policy: Policy,
        fetch: F,
    ) -> Vec<PreviewTitle>
    where
        F: FnOnce(PreviewClient, RequestPriority) -> Fut + Clone + Send + 'static,
        Fut: Future<Output = Result<Fetched<Vec<PreviewTitle>>, ProviderError>> + Send + 'static,
    {
        let previews = self.previews.clone();
        let found = self
            .cache
            .get_or_fetch(
                &key,
                policy,
                RequestPriority::UserInitiated,
                move |priority| fetch(previews, priority),
            )
            .await;
        match found {
            Ok(found) => found.unwrap_or_default(),
            Err(error) => {
                tracing::debug!(%error, "radio previews unavailable");
                Vec::new()
            }
        }
    }

    /// One artist's popular tracks: ListenBrainz (through the catalog, with
    /// keyless iTunes fallback), then iTunes by name when needed.
    async fn top_tracks(&self, user_id: &str, mbid: &str, name: &str) -> Vec<RadioPlanTrack> {
        timed("radio top tracks", async {
            Ok::<_, std::convert::Infallible>(self.fetch_top_tracks(user_id, mbid, name).await)
        })
        .await
    }

    async fn fetch_top_tracks(&self, user_id: &str, mbid: &str, name: &str) -> Vec<RadioPlanTrack> {
        let track = |title: String, artist: String, recording: Option<String>| RadioPlanTrack {
            track_name: title,
            artist_name: if artist.is_empty() {
                name.to_owned()
            } else {
                artist
            },
            artist_mbid: mbid.to_owned(),
            recording_mbid: recording,
            album_mbid: None,
            album_name: None,
            in_library: false,
            local_file_id: None,
            local_album_id: None,
            file_format: None,
            bit_depth: None,
            duration_s: None,
            reason: None,
        };
        let mut skip_name_fallback = false;
        match self
            .catalog
            .top_songs(
                user_id,
                mbid,
                TRACKS_PER_ARTIST as u32,
                Some(ListenSource::Listenbrainz),
                RequestPriority::UserInitiated,
            )
            .await
        {
            Ok(found) if !found.songs.is_empty() => {
                return found
                    .songs
                    .into_iter()
                    .map(|song| track(song.title, song.artist_name, song.recording_mbid))
                    .collect();
            }
            Ok(found) => {
                skip_name_fallback = found.configured
                    && found.needs_account.contains(&ListenSource::Listenbrainz)
                    && self.catalog.keyless_itunes_top_songs_settled(mbid).await;
            }
            Err(error) => tracing::debug!(%error, "radio top songs unavailable"),
        }
        if skip_name_fallback || name.is_empty() {
            return Vec::new();
        }
        const ITUNES_NAME_TOP_POOL: usize = 20;
        let key = CacheKey::hashed(Source::Previews, "itunes_artist_top_tracks", &[name]);
        let name = name.to_owned();
        self.preview_titles(
            key,
            Policy::ITUNES_TOP_SONGS,
            move |previews, priority| async move {
                let tracks = previews
                    .artist_top_tracks_strict(&name, ITUNES_NAME_TOP_POOL, priority)
                    .await?;
                Ok(if tracks.is_empty() {
                    Fetched::Missing
                } else {
                    Fetched::Found(
                        tracks
                            .into_iter()
                            .map(|track| (track.title, track.artist_name))
                            .collect(),
                    )
                })
            },
        )
        .await
        .into_iter()
        .take(TRACKS_PER_ARTIST)
        .map(|(title, artist)| track(title, artist, None))
        .collect()
    }

    /// Whether a source an admin set up plays tracks the library lacks:
    /// the YouTube player with its search key. Settings that cannot be read
    /// are refused, never read as no source.
    fn plays_unowned(&self) -> Result<bool, RadioFailure> {
        let youtube = self.youtube.read().ok_or_else(|| {
            RadioFailure::Provider(ProviderFailure::not_configured(YOUTUBE_SETTINGS_UNREADABLE))
        })?;
        Ok(youtube.enabled && youtube.api_enabled && !youtube.api_key.expose().trim().is_empty())
    }

    /// `user_id`'s private skip profile (rested exclusions + demotion penalties).
    async fn skip_profile(&self, user_id: &str) -> Result<SkipProfile, RadioFailure> {
        SkipProfile::load(self.tracks.db(), user_id, self.clock.now_ms())
            .await
            .map_err(store)
    }

    /// The next library tracks of a station grown from `seeds` by how they
    /// sound, each with its reason; `None` while sound analysis is off or
    /// holds none of the seeds.
    #[allow(clippy::too_many_arguments)]
    async fn by_sound(
        &self,
        view: &LibraryView,
        request: &RadioPlanRequest,
        seeds: &[sound::Seed],
        names: &HashMap<String, (String, String)>,
        excluded: &HashSet<String>,
        skip_penalties: &HashMap<String, f32>,
        count: usize,
    ) -> Result<Option<Vec<RadioPlanTrack>>, RadioFailure> {
        if seeds.is_empty() {
            return Ok(None);
        }
        match self.sound.switch() {
            Some(true) => {}
            Some(false) => {
                // Turned off: the loaded sounds are let go.
                self.sound.release();
                return Ok(None);
            }
            None => {
                return Err(RadioFailure::Provider(ProviderFailure::not_configured(
                    SOUND_SETTINGS_UNREADABLE,
                )));
            }
        }
        let feedback = self.feedback(view.user_id()).await;
        let groups = if request.sound_only {
            HashMap::new()
        } else {
            self.tracks
                .taste_groups(view.user_id())
                .await
                .map_err(store)?
        };
        let search = self.sound.clone();
        let user_id = view.user_id().to_owned();
        let scope = if view.kind() == LibraryViewKind::Server {
            SoundViewScope::Server
        } else {
            SoundViewScope::Mine
        };
        let seeds = seeds.to_vec();
        let excluded = excluded.clone();
        let skip_penalties = skip_penalties.clone();
        let not_this = request.not_this.clone();
        let played = station_ids(request);
        let sound_only = request.sound_only;
        // The load, when the analysis changed, and the scan of every vector
        // are blocking work.
        let searched = tokio::task::spawn_blocking(move || {
            let Some(index) = search.index()? else {
                return Ok(None);
            };
            if !seeds
                .iter()
                .any(|seed| index.track(&seed.track_id).is_some())
            {
                return Ok(None);
            }
            let allow = search.allow_for_user_id(&user_id, scope, &index)?;
            // "Not this artist" holds on a station too, except for the
            // artists the station itself grows from.
            let own: HashSet<String> = seeds
                .iter()
                .filter_map(|seed| {
                    index
                        .track_artist_mbid(index.track(&seed.track_id)?)
                        .map(str::to_owned)
                })
                .collect();
            let hidden_artist =
                |artist: &str| !own.contains(artist) && feedback.hides_artist(Some(artist));
            let steering = sound::Steering {
                excluded: &excluded,
                hidden_artist: &hidden_artist,
                not_this: &not_this,
                played: &played,
                groups: &groups,
                skip_penalties: &skip_penalties,
                sound_only,
            };
            Ok::<_, SoundError>(Some(sound::station_in(
                &index, &seeds, &steering, &allow, count,
            )))
        })
        .await;
        let found = match searched {
            Ok(Ok(Some(found))) => found,
            Ok(Ok(None)) => return Ok(None),
            Ok(Err(error)) => return Err(store(error)),
            Err(error) => return Err(store(error)),
        };
        let ids: Vec<String> = found.iter().map(|found| found.track_id.clone()).collect();
        let mut tracks: HashMap<String, RadioPlanTrack> = self
            .library_tracks(view, &ids)
            .await?
            .into_iter()
            .filter_map(|track| Some((track.local_file_id.clone()?, track)))
            .collect();
        Ok(Some(
            found
                .into_iter()
                .filter_map(|found| {
                    let mut track = tracks.remove(&found.track_id)?;
                    let (title, artist) = names.get(&found.seed.track_id)?;
                    track.reason = Some(if found.seed.more_like {
                        reasons::more_like(title, Some(&found.seed.track_id))
                    } else {
                        reasons::sounds_like(title, artist, &found.seed.track_id, found.distance)
                    });
                    Some(track)
                })
                .collect(),
        ))
    }

    pub(super) async fn build_plan(
        &self,
        view: &LibraryView,
        request: &RadioPlanRequest,
    ) -> Result<RadioPlanResponse, RadioFailure> {
        let count = usize::try_from(request.count).unwrap_or(30);
        let exclude = plan::station_keys(&request.station_tracks);
        let hybrid = request.mode == RadioMode::Hybrid;
        let unowned = hybrid && self.plays_unowned()?;
        let library_only = hybrid && !unowned;
        let skips = self.skip_profile(view.user_id()).await?;
        let mut excluded: HashSet<String> = skips.rested;
        let skip_penalties = skips.demoted;
        excluded.extend(station_ids(request));
        excluded.extend(request.not_this.iter().cloned());
        if request.seed_type == RadioSeedKind::Items
            && request
                .items
                .iter()
                .any(|item| item.album_mbid.is_some() && !item.album_name.is_empty())
        {
            let mut plan = self
                .shelf_plan(view, request, count, &exclude, &excluded, unowned)
                .await?;
            plan.library_only = library_only;
            return Ok(plan);
        }
        let station = self.station(view, request).await?;
        let more_like = self.library_tracks(view, &request.more_like).await?;
        let stations = &request.station_tracks;
        let recent: Vec<String> = stations[stations.len().saturating_sub(STRETCH)..]
            .iter()
            .map(plan::station_artist_key)
            .collect();
        let seed_tracks: Vec<(&RadioPlanTrack, bool)> = station
            .seed_tracks
            .iter()
            .map(|track| (track, false))
            .chain(more_like.iter().map(|track| (track, true)))
            .collect();
        let seeds: Vec<sound::Seed> = seed_tracks
            .iter()
            .filter_map(|(track, more_like)| {
                Some(sound::Seed {
                    track_id: track.local_file_id.clone()?,
                    more_like: *more_like,
                })
            })
            .collect();
        let names: HashMap<String, (String, String)> = seed_tracks
            .iter()
            .filter_map(|(track, _)| {
                Some((
                    track.local_file_id.clone()?,
                    (track.track_name.clone(), track.artist_name.clone()),
                ))
            })
            .collect();
        let (library, artists) = match self
            .by_sound(
                view,
                request,
                &seeds,
                &names,
                &excluded,
                &skip_penalties,
                count,
            )
            .await?
        {
            Some(library) => {
                let artists = if unowned {
                    let tracks: Vec<(&RadioPlanTrack, bool)> = more_like
                        .iter()
                        .map(|track| (track, true))
                        .chain(station.seed_tracks.iter().map(|track| (track, false)))
                        .collect();
                    self.sound_pool_artists(view, &station, &tracks).await?
                } else {
                    Vec::new()
                };
                (library, artists)
            }
            None => {
                let artists = self.pool_artists(view, &station, &more_like).await?;
                if artists.is_empty() {
                    return Ok(RadioPlanResponse {
                        title: station.title,
                        tracks: Vec::new(),
                        library_only,
                    });
                }
                let ids: Vec<String> = artists.iter().map(|artist| artist.mbid.clone()).collect();
                let pool = self
                    .tracks
                    .pool_tracks(view, &ids, LIBRARY_POOL)
                    .await
                    .map_err(store)?;
                // A track goes by the artist that brought it: its own, else
                // its album's.
                let library = pool
                    .into_iter()
                    .map(|(mut track, album_artist)| {
                        let by = artists
                            .iter()
                            .find(|artist| artist.mbid == track.artist_mbid)
                            .or_else(|| artists.iter().find(|artist| artist.mbid == album_artist));
                        track.reason = by.map(|artist| artist.reason.clone());
                        track
                    })
                    .collect();
                let artists = if unowned { artists } else { Vec::new() };
                (library, artists)
            }
        };
        let external = if unowned {
            let lookups: Vec<_> = artists
                .iter()
                .map(|artist| async move {
                    let mut tracks = self
                        .top_tracks(view.user_id(), &artist.mbid, &artist.name)
                        .await;
                    for track in &mut tracks {
                        track.reason = Some(artist.reason.clone());
                    }
                    tracks
                })
                .collect();
            stream::iter(lookups)
                .buffered(LOOKUP_CONCURRENCY)
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .flatten()
                .collect()
        } else {
            Vec::new()
        };
        Ok(RadioPlanResponse {
            title: station.title,
            tracks: mix(
                clean_pool(library, &exclude, &excluded),
                clean_pool(external, &exclude, &excluded),
                count,
                unowned,
                &recent,
            ),
            library_only,
        })
    }

    /// A shelf of albums as a station: each album's owned tracks, or in
    /// hybrid mode its 30-second samples when the library lacks it, album
    /// by album in shelf order.
    async fn shelf_plan(
        &self,
        view: &LibraryView,
        request: &RadioPlanRequest,
        count: usize,
        exclude: &HashSet<String>,
        excluded_tracks: &HashSet<String>,
        hybrid: bool,
    ) -> Result<RadioPlanResponse, RadioFailure> {
        let items: Vec<_> = request
            .items
            .iter()
            .filter_map(|item| {
                let album = normalize(item.album_mbid.as_deref()).filter(|id| is_valid_mbid(id))?;
                Some((album, item))
            })
            .collect();
        let album_ids: Vec<String> = items.iter().map(|(album, _)| album.clone()).collect();
        let local = self
            .tracks
            .tracks_of_albums(view, &album_ids, count as i64)
            .await
            .map_err(store)?;
        let mut by_album: std::collections::HashMap<String, Vec<RadioPlanTrack>> =
            std::collections::HashMap::new();
        for track in clean_pool(local, exclude, excluded_tracks) {
            let album = track.album_mbid.clone().unwrap_or_default();
            by_album.entry(album).or_default().push(track);
        }
        let per_album = (count / items.len().max(1)).clamp(1, 5);
        let missing: Vec<_> = items
            .iter()
            .filter(|(album, item)| {
                hybrid
                    && !by_album.contains_key(album)
                    && !item.artist_name.is_empty()
                    && !item.album_name.is_empty()
            })
            .collect();
        let lookups: Vec<_> = missing
            .iter()
            .map(|(album, item)| self.album_samples(album, item, per_album))
            .collect();
        let samples: Vec<Vec<RadioPlanTrack>> = stream::iter(lookups)
            .buffered(LOOKUP_CONCURRENCY)
            .collect()
            .await;
        for ((album, _), found) in missing.into_iter().zip(samples) {
            by_album.insert(album.clone(), clean_pool(found, exclude, excluded_tracks));
        }
        let mut seen = HashSet::new();
        let mut tracks = Vec::new();
        'albums: for album in &album_ids {
            for track in by_album.remove(album).unwrap_or_default() {
                if tracks.len() >= count {
                    break 'albums;
                }
                if seen.insert(song_key(&track.artist_name, &track.track_name)) {
                    tracks.push(RadioPlanTrack {
                        reason: Some(reasons::shelf()),
                        ..track
                    });
                }
            }
        }
        Ok(RadioPlanResponse {
            title: SHELF_TITLE.to_owned(),
            tracks,
            library_only: false,
        })
    }

    /// The first few songs of an album the library lacks, from the
    /// keyless preview services, cached and under the read timeout.
    async fn album_samples(
        &self,
        album: &str,
        item: &RadioSeedItem,
        per_album: usize,
    ) -> Vec<RadioPlanTrack> {
        let key = CacheKey::hashed(
            Source::Previews,
            "album_samples",
            &[&item.artist_name, &item.album_name, &per_album.to_string()],
        );
        let (artist, title) = (item.artist_name.clone(), item.album_name.clone());
        let found = timed("radio album samples", async {
            Ok::<_, std::convert::Infallible>(
                self.preview_titles(key, PREVIEWS, move |previews, priority| async move {
                    previews
                        .itunes_album_tracks(&artist, &title, per_album, priority)
                        .await
                        .map(titles)
                })
                .await,
            )
        })
        .await;
        let artist_mbid = normalize(Some(&item.artist_mbid)).unwrap_or_default();
        found
            .into_iter()
            .map(|(track_name, artist_name)| RadioPlanTrack {
                track_name,
                artist_name: if artist_name.is_empty() {
                    item.artist_name.clone()
                } else {
                    artist_name
                },
                artist_mbid: artist_mbid.clone(),
                recording_mbid: None,
                album_mbid: Some(album.to_owned()),
                album_name: Some(item.album_name.clone()),
                in_library: false,
                local_file_id: None,
                local_album_id: None,
                file_format: None,
                bit_depth: None,
                duration_s: None,
                reason: None,
            })
            .collect()
    }

    pub(super) async fn suggestions(
        &self,
        view: &LibraryView,
        request: &PlaylistSuggestionsRequest,
    ) -> Result<PlaylistSuggestionsResponse, RadioFailure> {
        let (artist_mbids, track_count) = self
            .tracks
            .playlist_artists(view.user_id(), request.playlist_id.trim())
            .await
            .map_err(|cause| RadioFailure::Provider(ProviderFailure::failed(cause)))?
            .ok_or(RadioFailure::NotFound)?;
        if artist_mbids.is_empty() {
            return Err(RadioFailure::Invalid(
                "This playlist has no artist data to base suggestions on".to_owned(),
            ));
        }
        let genre_distribution = self
            .genres
            .genres_for_artists(&artist_mbids)
            .await
            .unwrap_or_else(|cause| {
                tracing::warn!(%cause, "playlist genre read failed; suggesting without genres");
                Default::default()
            });
        let profile = PlaylistProfile {
            artist_mbids,
            genre_distribution,
            track_count,
        };
        let policy = self.listening.policy(view.user_id()).await;
        let source = resolve_source(request.source, &policy);
        let respond = |suggestions: ChartSection| PlaylistSuggestionsResponse {
            suggestions,
            playlist_id: request.playlist_id.clone(),
            profile: profile.clone(),
        };
        if !policy.ready(source) {
            return Ok(respond(empty_shelf(
                SUGGESTIONS_TITLE,
                source,
                Some("The music source you selected isn't set up yet.".to_owned()),
            )));
        }
        let mut sample = profile.artist_mbids.clone();
        Shuffler::random().shuffle(&mut sample);
        sample.truncate(3);
        let seeds: Vec<ArtistRow> = sample.iter().map(|id| seed(id, id)).collect();
        let mut pools = self.similar_pools(view.user_id(), &seeds, 15, 3).await?;
        let genres = self.genre_albums(&profile).await;
        if !genres.is_empty() {
            pools.push(genres);
        }
        // Leave out the playlist's own artists, matched on artist id, and
        // what the person hid.
        let own: HashSet<&str> = profile.artist_mbids.iter().map(String::as_str).collect();
        let feedback = self.feedback(view.user_id()).await;
        for pool in &mut pools {
            pool.retain(|card| {
                !own.contains(card.artist_id.to_ascii_lowercase().as_str())
                    && !feedback.hides_album(Some(&card.musicbrainz_id), Some(&card.artist_id))
            });
        }
        let count = usize::try_from(request.count).unwrap_or(10);
        let picked = round_robin(pools, count, MAX_PER_ARTIST, &mut Shuffler::random());
        if picked.is_empty() {
            return Ok(respond(empty_shelf(
                SUGGESTIONS_TITLE,
                source,
                Some(
                    "Not enough suggestions for this playlist yet. Try adding more tracks."
                        .to_owned(),
                ),
            )));
        }
        let mut section = empty_shelf(SUGGESTIONS_TITLE, source, None);
        section.items = self.album_rows(view, picked).await;
        Ok(respond(section))
    }

    /// Albums tagged with up to four of the playlist artists' genres.
    async fn genre_albums(&self, profile: &PlaylistProfile) -> Vec<AlbumCard> {
        let mut genres: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        'artists: for artist in &profile.artist_mbids {
            for genre in profile.genre_distribution.get(artist).into_iter().flatten() {
                if seen.insert(genre.to_lowercase()) {
                    genres.push(genre.clone());
                }
                if genres.len() >= 4 {
                    break 'artists;
                }
            }
        }
        let ask = Ask::build(RequestPriority::UserInitiated);
        let ask = &ask;
        let found = join_all(genres.iter().map(|genre| {
            timed(
                "musicbrainz tag albums",
                self.listening.tag_albums(genre, 8, 0, ask),
            )
        }))
        .await;
        let mut taken = HashSet::new();
        let mut cards = Vec::new();
        for albums in found {
            for album in albums {
                let Some(group) = normalize(Some(&album.release_group_mbid)) else {
                    continue;
                };
                if !taken.insert(group.clone()) {
                    continue;
                }
                cards.push(AlbumCard {
                    musicbrainz_id: group,
                    title: album.title,
                    artist_name: album.artist_name,
                    artist_id: album.artist_mbid.unwrap_or_default(),
                });
            }
        }
        cards
    }
}
