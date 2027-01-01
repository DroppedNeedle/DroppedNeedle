//! Which MusicBrainz release group a Spotify album is.
//!
//! An album is matched only on proof, never on its name alone: MusicBrainz
//! may link the Spotify album page to one release group through `/ws/2/url`
//! (batched by [`AlbumResolver::spotify_album_urls`]); otherwise a release
//! counts when it carries a recording with an ISRC Spotify gave for a
//! track of that album, under one of the album's title forms. The
//! releases come first from a recording search by those ISRCs, which
//! finds every edition whatever a title search would rank first, then,
//! when MusicBrainz knows none of them, from a release search by title
//! and the album's own artist, read with `inc=recordings+isrcs`. A
//! multi-track release (two or more tracks) MusicBrainz lists no ISRCs
//! for at all can't be proven that way, so it counts by its listing
//! instead: the album's title, an artist of it, Spotify's track count
//! and known album type (or a single-artist `Album + Compilation` group
//! for a non-compilation Spotify album credited to that artist), and every
//! song of the album on the playlist on it. One-track singles still require
//! ISRC proof, a release listing any ISRC must prove itself by one, and an
//! ISRC proof wins over a listing. Ties among proven groups (an album and a
//! same-named single carrying the same recording, say) are narrowed by more
//! distinct proving ISRCs, Official status, a matching artist credit,
//! Spotify's album type, then its track count. No proven release, or a tie
//! left after that, leaves the album unresolved, so an import never points a
//! request at the wrong music. Lookups run at background priority, paced by
//! the executor, and each album's answer is kept in the metadata cache.
//!
//! A playlist file's album ([`FileAlbum`]) is proven the same way by an
//! ISRC the file gives, else by its listing, read from one recording
//! search a song ([`AlbumResolver::resolve_file_album`]).
//!
//! Compilation override (`pick_own_group` / `pick_own_group_unproven`): when
//! Spotify files a song on a compilation (type, Various Artists, or all MB
//! groups under that title are Compilation/Soundtrack), or on an unproven
//! single whose ISRC hits match none of its title forms, request it on the
//! artist's own album if MB shows an ISRC-matching recording credited first to
//! the recording's first non-special artist on an official Album/EP/Single
//! with no secondary type (Album > EP > Single, then earliest; ties or
//! disagreements keep Spotify's album). Written onto the playlist entry while
//! the source row keeps Spotify's album; the owner's "Use Spotify's album"
//! action locks it back and withdraws any waiting solo ask.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use droppedneedle_kernel::jobs::CancellationToken;
use droppedneedle_kernel::runtime_config::{Live, sections::MusicBrainzSettings};
use droppedneedle_kernel::text::is_isrc;
use droppedneedle_library::identify::artist_links::placeholder;
use droppedneedle_providers::cache::{CacheKey, Fetched, Policy, ProviderCacheStore, Source};
use droppedneedle_providers::musicbrainz::models::{
    MbRelease, RecordingSearchHit, Relation, Track,
};
use droppedneedle_providers::musicbrainz::{
    Criticality, MAX_URL_BATCH, MusicBrainzClient, MusicBrainzView, SOURCE, escape_lucene_phrase,
    is_valid_mbid, normalize_mb_id,
};
use droppedneedle_providers::{ProviderError, Providers, RequestPriority};

mod matching;
#[cfg(test)]
mod tests;
mod urls;

pub use self::matching::{
    GroupKind, OwnGroup, filed_as_compilation, filed_as_single, pick_own_group,
    pick_own_group_unproven,
};
use self::matching::{
    by_isrc, cache_filing_kinds, credited_various_artists, isrc_search, kind_of, non_empty_forms,
    pick, pick_own_group_inner, pick_with_kind, prove, title_forms,
};
pub(crate) use self::matching::{same_title, title_key};
/// `raw` cleaned and uppercased when it is a well-formed ISRC.
pub(crate) use droppedneedle_kernel::text::clean_isrc;

/// Releases read from one search. Editions of a proven group cost no
/// lookup, so this bounds the lookups to the distinct candidates.
const SEARCH_LIMIT: u32 = 5;

/// Recordings read from one ISRC search, where every hit carries its
/// releases inline with no extra lookups.
const RECORDING_SEARCH_LIMIT: u32 = 25;

/// An album's ISRCs asked by recording search, in order, until one
/// proves a group: one is enough when MusicBrainz knows the album.
pub(crate) const ISRC_SEARCHES: usize = 2;

/// Songs of one file album the listing proof searches for, in file order.
const FILE_SONGS: usize = 5;

/// How long a playlist file album's answer is kept, found or not: a week.
/// A miss outlasts the identify job's three days of retries, so a retry
/// asks MusicBrainz only about albums it has not answered yet.
const FILE_ALBUM_POLICY: Policy = Policy {
    fresh: Duration::from_secs(7 * 24 * 3600),
    miss: Duration::from_secs(7 * 24 * 3600),
};

/// How long the recordings an ISRC names are kept: a month when MusicBrainz
/// knows the ISRC, a day when it does not.
const ISRC_POLICY: Policy = Policy::RECORDING_TO_GROUP;

/// How long a Spotify album's proof is kept: a week when MusicBrainz places
/// it, a day when it does not, so an album it cannot place is asked about
/// once a day.
const RESOLVE_POLICY: Policy = Policy {
    fresh: Duration::from_secs(7 * 24 * 3600),
    miss: Duration::from_secs(24 * 3600),
};

/// One MusicBrainz artist proven for a Spotify artist page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenArtist {
    /// Canonical lowercased artist MBID.
    pub mbid: String,
    /// Canonical artist name from MusicBrainz, trimmed (may be empty if omitted).
    pub name: String,
}

/// Extract a Spotify `kind` (`artist` or `album`) id from a MusicBrainz
/// `resource` URL.
pub(super) fn spotify_id_from_url(resource: &str, kind: &str) -> Option<String> {
    let trimmed = resource.trim().trim_end_matches('/');
    let rest = trimmed
        .strip_prefix("https://open.spotify.com/")
        .or_else(|| trimmed.strip_prefix("http://open.spotify.com/"))?;
    let rest = rest.strip_prefix(kind)?.strip_prefix('/')?;
    let id = rest.split(['?', '#']).next().unwrap_or("");
    if (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        Some(id.to_owned())
    } else {
        None
    }
}

/// Extract the single non-special MusicBrainz artist from URL relations;
/// returns `None` when zero or multiple distinct artists are linked.
fn proven_artist_from_relations(relations: &[Relation]) -> Option<ProvenArtist> {
    let mut by_id: BTreeMap<String, String> = BTreeMap::new();
    for relation in relations {
        let Some(artist) = relation.artist.as_ref() else {
            continue;
        };
        let mbid = normalize_mb_id(&artist.id);
        if !is_valid_mbid(&mbid) || placeholder(&mbid) {
            continue;
        }
        let name = artist.name.trim().to_owned();
        by_id
            .entry(mbid)
            .and_modify(|existing| {
                if existing.is_empty() && !name.is_empty() {
                    *existing = name.clone();
                }
            })
            .or_insert(name);
    }
    if by_id.len() != 1 {
        return None;
    }
    let (mbid, name) = by_id.into_iter().next()?;
    Some(ProvenArtist { mbid, name })
}

/// One song a playlist file filed under an album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSong {
    /// The title as the file gives it.
    pub title: String,
    /// The ISRC the file gives, uppercased and well formed.
    pub isrc: Option<String>,
}

/// An album a playlist file names for songs the library lacks: its title
/// and artist as the file gives them, and its songs in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAlbum {
    /// Album title.
    pub title: String,
    /// The artist text of its first song, every credit included.
    pub artist: String,
    /// Its songs, in file order.
    pub songs: Vec<FileSong>,
}

/// The release group a file album was proven to be, and for each song
/// whose title only one recording on that group carries, that recording,
/// keyed by the song's title as the file gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundAlbum {
    /// The release group, lowercased.
    pub group: String,
    /// Song title key ([`title_key`]) to recording id, lowercased.
    pub recordings: BTreeMap<String, String>,
}

/// One Spotify album as the import knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpotifyAlbum {
    /// Album title.
    pub title: String,
    /// The album's first artist, else the first credited artist of a
    /// track on it.
    pub artist: String,
    /// Spotify's album type: `album`, `single` or `compilation`.
    pub kind: Option<String>,
    /// Tracks on the album, as Spotify counts them.
    pub total_tracks: Option<u32>,
    /// The titles of its tracks on the playlist.
    pub songs: BTreeSet<String>,
    /// The ISRCs of its tracks on the playlist, uppercased and well formed.
    pub isrcs: BTreeSet<String>,
}

impl SpotifyAlbum {
    /// The album with `isrc` added when it is a well-formed ISRC.
    pub fn add_isrc(&mut self, isrc: &str) {
        if let Some(cleaned) = clean_isrc(isrc) {
            self.isrcs.insert(cleaned);
        }
    }
}

/// The one cached read of the recordings an ISRC names, shared by the
/// album proof and the compilation rule: one MusicBrainz call per ISRC a
/// month at most.
#[derive(Clone)]
struct IsrcReads {
    view: MusicBrainzView,
    cache: ProviderCacheStore,
    namespace: String,
    priority: RequestPriority,
}

/// Compact release proof kept in `ProviderCacheStore` for `by_search` so
/// repeated searches across playlists do not re-fetch the same MusicBrainz
/// release document.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProofTrack {
    title: Option<String>,
    isrcs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ProofRelease {
    title: Option<String>,
    #[serde(default)]
    group_title: Option<String>,
    group_id: String,
    primary_type: Option<String>,
    secondary_types: Vec<String>,
    various_artists: bool,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    artist_names: Vec<String>,
    tracks: Vec<ProofTrack>,
}

impl ProofRelease {
    fn from_wire(release: MbRelease) -> Option<Self> {
        let group = release.release_group?;
        let group_id = normalize_mb_id(&group.id);
        if !is_valid_mbid(&group_id) {
            return None;
        }
        let various_artists = credited_various_artists(&group.artist_credit)
            || credited_various_artists(&release.artist_credit);
        let mut artist_names = Vec::new();
        for credit in group.artist_credit.iter().chain(&release.artist_credit) {
            if !credit.name.trim().is_empty() {
                artist_names.push(credit.name.clone());
            }
            if !credit.artist.name.trim().is_empty() {
                artist_names.push(credit.artist.name.clone());
            }
        }
        let tracks = release
            .media
            .iter()
            .flat_map(|medium| &medium.tracks)
            .map(|track: &Track| ProofTrack {
                title: track.display_title().map(str::to_owned),
                isrcs: track
                    .recording
                    .as_ref()
                    .map(|recording| {
                        recording
                            .isrcs
                            .iter()
                            .map(|isrc| isrc.trim().to_ascii_uppercase())
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect();
        Some(Self {
            title: release.title,
            group_title: group.title,
            group_id,
            primary_type: group.primary_type,
            secondary_types: group.secondary_types,
            various_artists,
            status: release.status,
            artist_names,
            tracks,
        })
    }
}

/// Cache how MusicBrainz files release group `group`, beside the existing
/// `rg_studio` flag, under `namespace`.
pub(super) fn cache_group_kind(
    cache: &ProviderCacheStore,
    namespace: &str,
    group: &str,
    kind: GroupKind,
) {
    for (name, value) in [
        ("rg_studio", kind == GroupKind::Studio),
        ("rg_compilation", kind == GroupKind::Compilation),
    ] {
        let key = CacheKey::new(Source::MusicBrainz, &[namespace, name, group]);
        if let Ok(bytes) = serde_json::to_vec(&value) {
            cache.set_bytes(&key, bytes, RESOLVE_POLICY.fresh);
        }
    }
}

impl IsrcReads {
    /// The recordings a search for `isrc` finds, up to
    /// [`RECORDING_SEARCH_LIMIT`].
    async fn hits(&self, isrc: &str) -> Result<Vec<RecordingSearchHit>, ProviderError> {
        let key = CacheKey::hashed(
            Source::MusicBrainz,
            "isrc_recordings",
            &[&self.namespace, isrc],
        );
        let (view, query) = (self.view.clone(), format!("isrc:{isrc}"));
        let found = self
            .cache
            .get_or_fetch(&key, ISRC_POLICY, self.priority, move |_| async move {
                let page = view
                    .search_recordings_query(
                        &query,
                        RECORDING_SEARCH_LIMIT,
                        Criticality::IdentityCritical,
                    )
                    .await?;
                Ok(if page.items.is_empty() {
                    Fetched::Missing
                } else {
                    Fetched::Found(page.items)
                })
            })
            .await?;
        Ok(found.unwrap_or_default())
    }

    /// One release's proof fields, read from the canonical MusicBrainz release
    /// cache under the source namespace.
    async fn proof_release(&self, release_id: &str) -> Result<Option<ProofRelease>, ProviderError> {
        let id = normalize_mb_id(release_id);
        let outcome = droppedneedle_providers::musicbrainz::cache::cached_release(
            &self.cache,
            &self.view,
            &self.namespace,
            &id,
        )
        .await?;
        Ok(outcome
            .value
            .and_then(|lookup| ProofRelease::from_wire(lookup.entity)))
    }
}

/// Finds the release group of Spotify albums through MusicBrainz.
#[derive(Clone)]
pub struct AlbumResolver {
    musicbrainz: MusicBrainzClient,
    settings: Live<MusicBrainzSettings>,
    cache: ProviderCacheStore,
}

impl AlbumResolver {
    /// The resolver over the shared providers, reading the MusicBrainz
    /// source from `settings` at each album.
    pub fn new(providers: &Providers, settings: Live<MusicBrainzSettings>) -> Self {
        Self {
            musicbrainz: providers.musicbrainz.clone(),
            settings,
            cache: providers.cache.clone(),
        }
    }

    /// The album's release group id, `None` when nothing proves one, with
    /// MusicBrainz asked at `priority`.
    ///
    /// # Errors
    ///
    /// A MusicBrainz failure, so the caller can stop asking while the
    /// service is down. Nothing is cached for it.
    pub async fn resolve(
        &self,
        album: &SpotifyAlbum,
        priority: RequestPriority,
    ) -> Result<Option<String>, ProviderError> {
        self.resolve_for(None, album, priority).await
    }

    /// Resolve a Spotify album, keying first by Spotify's stable album ID
    /// (`spotify_id`) when present so the same album appearing across multiple
    /// playlists with different track subsets reuses the proven release group
    /// with 0 MusicBrainz calls.
    pub async fn resolve_for(
        &self,
        spotify_id: Option<&str>,
        album: &SpotifyAlbum,
        priority: RequestPriority,
    ) -> Result<Option<String>, ProviderError> {
        self.resolve_for_with_cache(spotify_id, album, priority, true)
            .await
    }

    /// Like [`Self::resolve_for`] but skips the per-id cache check; for
    /// callers that already read the id's cached proof through
    /// [`Self::known_groups`].
    pub(crate) async fn resolve_for_uncached(
        &self,
        spotify_id: Option<&str>,
        album: &SpotifyAlbum,
        priority: RequestPriority,
    ) -> Result<Option<String>, ProviderError> {
        self.resolve_for_with_cache(spotify_id, album, priority, false)
            .await
    }

    async fn resolve_for_with_cache(
        &self,
        spotify_id: Option<&str>,
        album: &SpotifyAlbum,
        priority: RequestPriority,
        check_cached_id: bool,
    ) -> Result<Option<String>, ProviderError> {
        let can_list = !album.songs.is_empty() && album.total_tracks.is_some_and(|n| n >= 2);
        if album.title.trim().is_empty() || (album.isrcs.is_empty() && !can_list) {
            return Ok(None);
        }
        let reads = self.isrc_reads(priority)?;
        let namespace = reads.namespace.clone();
        let clean_spotify_id = spotify_id.map(str::trim).filter(|id| !id.is_empty());
        if check_cached_id
            && let Some(id) = clean_spotify_id
            && let Some(group) = self.proven_by_id(&namespace, id).await
        {
            return Ok(Some(group));
        }
        let isrcs: Vec<&str> = album.isrcs.iter().map(String::as_str).collect();
        let joined = isrcs.join(",");
        let tracks = album
            .total_tracks
            .map(|n| n.to_string())
            .unwrap_or_default();
        let songs: Vec<&str> = album.songs.iter().map(String::as_str).collect();
        // ASCII unit separator survives CacheKey::hashed's whitespace collapse,
        // keeping {"A B", "C"} distinct from {"A", "B C"}.
        let songs = songs.join("\x1f");
        let key = CacheKey::hashed(
            Source::MusicBrainz,
            "spotify_album",
            &[
                &namespace,
                &album.title,
                &album.artist,
                album.kind.as_deref().unwrap_or_default(),
                &tracks,
                &joined,
                &songs,
            ],
        );
        let album = album.clone();
        let resolved = self
            .cache
            .get_or_fetch(&key, RESOLVE_POLICY, priority, move |_| async move {
                Ok(match prove(&reads, &album).await? {
                    Some(group) => Fetched::Found(group),
                    None => Fetched::Missing,
                })
            })
            .await?;
        if let (Some(id), Some(group)) = (clean_spotify_id, resolved.as_ref()) {
            let id_key = CacheKey::new(Source::MusicBrainz, &[&namespace, "spotify_album_id", id]);
            if let Ok(bytes) = serde_json::to_vec(group) {
                self.cache.set_bytes(&id_key, bytes, RESOLVE_POLICY.fresh);
            }
        }
        Ok(resolved)
    }

    /// The release groups Spotify albums in `spotify_ids` were proven as
    /// before, read from the cache in one batched lookup and keyed by the ids
    /// as given. Never dials out.
    pub async fn known_groups(&self, spotify_ids: &[String]) -> HashMap<String, String> {
        if spotify_ids.is_empty() {
            return HashMap::new();
        }
        let Some(settings) = self.settings.read() else {
            return HashMap::new();
        };
        let namespace = format!("{}:g{}", settings.source_id, settings.generation);
        let mut raw_to_trimmed = Vec::with_capacity(spotify_ids.len());
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        for raw in spotify_ids {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if seen.insert(trimmed.to_owned()) {
                keys.push(trimmed.to_owned());
            }
            raw_to_trimmed.push((raw, trimmed));
        }
        let (held, _) = self
            .cache
            .held_each::<String>(&keys, |id| {
                CacheKey::new(Source::MusicBrainz, &[&namespace, "spotify_album_id", id])
            })
            .await;
        let mut found = HashMap::new();
        for (raw, trimmed) in raw_to_trimmed {
            if let Some(group) = held.get(trimmed) {
                found.insert(raw.clone(), group.clone());
            }
        }
        found
    }

    /// Try to prove a Spotify album solely from the ISRCs already on `album`,
    /// without running the fallback release search. Used by saved-albums
    /// imports after reading track 1 so track 2 is only fetched from Spotify
    /// when track 1 did not prove the album. Callers that already read cached
    /// proofs through [`Self::known_groups`] skip a redundant per-id check.
    pub(crate) async fn resolve_by_isrc_only(
        &self,
        spotify_id: Option<&str>,
        album: &SpotifyAlbum,
        priority: RequestPriority,
    ) -> Result<Option<String>, ProviderError> {
        if album.title.trim().is_empty() || album.isrcs.is_empty() {
            return Ok(None);
        }
        let reads = self.isrc_reads(priority)?;
        let namespace = reads.namespace.clone();
        let clean_spotify_id = spotify_id.map(str::trim).filter(|id| !id.is_empty());
        let proven = by_isrc(&reads, album).await?;
        let picked = pick_with_kind(album, proven);
        if let Some((ref group, kind)) = picked {
            cache_group_kind(&reads.cache, &namespace, group, kind);
            if let Some(id) = clean_spotify_id {
                let id_key =
                    CacheKey::new(Source::MusicBrainz, &[&namespace, "spotify_album_id", id]);
                if let Ok(bytes) = serde_json::to_vec(group) {
                    self.cache.set_bytes(&id_key, bytes, RESOLVE_POLICY.fresh);
                }
            }
        }
        Ok(picked.map(|(group, _)| group))
    }

    /// Cached ISRC (or cached absence) for Spotify track `track_id`, read
    /// from `metadata-cache.db` without dialing out. `None` means uncached;
    /// `Some(None)` means Spotify had no ISRC for it within the last day.
    pub async fn cached_track_isrc(&self, track_id: &str) -> Option<Option<String>> {
        let key = CacheKey::new(Source::MusicBrainz, &["spotify_track_isrc", track_id]);
        self.cache
            .get_bytes(&key)
            .await
            .and_then(|bytes| serde_json::from_slice::<Option<String>>(&bytes).ok())
    }

    /// Cache a Spotify track's ISRC (30 days when present, 24 hours when
    /// absent). Only called after a successful Spotify answer, never on error.
    pub fn cache_track_isrc(&self, track_id: &str, isrc: Option<&str>) {
        let key = CacheKey::new(Source::MusicBrainz, &["spotify_track_isrc", track_id]);
        let ttl = if isrc.is_some() {
            ISRC_POLICY.fresh
        } else {
            ISRC_POLICY.miss
        };
        if let Ok(bytes) = serde_json::to_vec(&isrc) {
            self.cache.set_bytes(&key, bytes, ttl);
        }
    }

    async fn proven_by_id(&self, namespace: &str, spotify_id: &str) -> Option<String> {
        let key = CacheKey::new(
            Source::MusicBrainz,
            &[namespace, "spotify_album_id", spotify_id],
        );
        self.cache
            .get_bytes(&key)
            .await
            .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
    }

    /// The MusicBrainz artists proven for a batch of Spotify artist ids by the
    /// link MusicBrainz keeps from each artist's Spotify page: exactly one
    /// non-special linked artist (`!placeholder`), else none. Never a name
    /// match.
    ///
    /// Serves each id from `metadata-cache.db` (30 days fresh / 24 hours miss
    /// under [`ISRC_POLICY`]) before dialing out, queries cache-missed ids in
    /// batches of [`MAX_URL_BATCH`] (25) via `/ws/2/url?resource=...`, and
    /// checks `cancel` before each batch (returning `Ok(None)` when cancelled).
    ///
    /// # Errors
    ///
    /// A MusicBrainz failure, or settings that cannot be read. Failed batches
    /// store nothing in the cache.
    pub async fn spotify_artists(
        &self,
        spotify_ids: &[String],
        priority: RequestPriority,
        cancel: &CancellationToken,
    ) -> Result<Option<HashMap<String, ProvenArtist>>, ProviderError> {
        const CACHE_BATCH_SIZE: usize = 500;
        let reads = self.isrc_reads(priority)?;
        let mut proven = HashMap::new();
        let mut seen = BTreeSet::new();
        let mut valid_ids = Vec::new();

        for raw in spotify_ids {
            let id = raw.trim();
            if !(1..=64).contains(&id.len())
                || !id.bytes().all(|byte| byte.is_ascii_alphanumeric())
                || !seen.insert(id.to_owned())
            {
                continue;
            }
            valid_ids.push(id.to_owned());
        }

        let mut uncached = Vec::new();
        for chunk in valid_ids.chunks(CACHE_BATCH_SIZE) {
            let (held, missing) = self
                .cache
                .held_each::<Option<ProvenArtist>>(chunk, |id| {
                    CacheKey::new(
                        Source::MusicBrainz,
                        &[&reads.namespace, "spotify_artist_proof", id],
                    )
                })
                .await;
            for (id, cached) in held {
                if let Some(artist) = cached {
                    proven.insert(id, artist);
                }
            }
            uncached.extend(missing);
        }

        for chunk in uncached.chunks(MAX_URL_BATCH) {
            if cancel.is_cancelled() {
                return Ok(None);
            }
            let urls: Vec<String> = chunk
                .iter()
                .map(|id| format!("https://open.spotify.com/artist/{id}"))
                .collect();
            let resolved = reads
                .view
                .resolve_urls(&urls, &["artist-rels"], Criticality::IdentityCritical)
                .await?;
            let mut by_id: HashMap<String, Vec<Relation>> = HashMap::new();
            for entry in resolved {
                if let Some(id) = entry
                    .resource
                    .as_deref()
                    .and_then(|resource| spotify_id_from_url(resource, "artist"))
                {
                    by_id.entry(id).or_default().extend(entry.relations);
                }
            }
            for id in chunk {
                let artist = by_id
                    .get(id)
                    .and_then(|relations| proven_artist_from_relations(relations));
                let key = CacheKey::new(
                    Source::MusicBrainz,
                    &[&reads.namespace, "spotify_artist_proof", id],
                );
                let fetched = artist
                    .as_ref()
                    .map_or(Fetched::Missing, |found| Fetched::Found(found.clone()));
                self.cache.keep(&key, ISRC_POLICY, &fetched);
                if let Some(artist) = artist {
                    proven.insert(id.clone(), artist);
                }
            }
        }
        Ok(Some(proven))
    }

    /// Whether a previously resolved release group is cached as a plain studio
    /// Album, EP, or Single with no secondary types and no Various Artists
    /// credit (so the compilation rule cannot move tracks off it). Never dials
    /// out.
    pub async fn is_known_studio_group(&self, group_mbid: &str) -> bool {
        self.cached_group_kind(group_mbid).await == Some(GroupKind::Studio)
    }

    /// How MusicBrainz files release group `group_mbid` when the cache already
    /// holds it. Never dials out.
    pub async fn cached_group_kind(&self, group_mbid: &str) -> Option<GroupKind> {
        let settings = self.settings.read()?;
        let group = normalize_mb_id(group_mbid);
        if !is_valid_mbid(&group) {
            return None;
        }
        let namespace = format!("{}:g{}", settings.source_id, settings.generation);
        self.cached_group_kind_in(&namespace, &group).await
    }

    /// How MusicBrainz files release group `group_mbid`, from the cache when
    /// `prove` / `own_group` already classified it, else one cached
    /// release-group lookup at background priority.
    ///
    /// # Errors
    ///
    /// A MusicBrainz failure, or settings that cannot be read.
    pub async fn group_kind(&self, group_mbid: &str) -> Result<GroupKind, ProviderError> {
        let reads = self.isrc_reads(RequestPriority::BackgroundSync)?;
        let group = normalize_mb_id(group_mbid);
        if !is_valid_mbid(&group) {
            return Ok(GroupKind::Other);
        }
        if let Some(kind) = self.cached_group_kind_in(&reads.namespace, &group).await {
            return Ok(kind);
        }
        let outcome = droppedneedle_providers::musicbrainz::cache::cached_release_group(
            &reads.cache,
            &reads.view,
            &reads.namespace,
            &group,
        )
        .await?;
        let Some(lookup) = outcome.value.as_ref() else {
            return Ok(GroupKind::Other);
        };
        let kind = kind_of(
            lookup.entity.primary_type.as_deref(),
            &lookup.entity.secondary_types,
            credited_various_artists(&lookup.entity.artist_credit),
        );
        cache_group_kind(&reads.cache, &reads.namespace, &group, kind);
        Ok(kind)
    }

    async fn cached_group_kind_in(&self, namespace: &str, group: &str) -> Option<GroupKind> {
        let studio_key = CacheKey::new(Source::MusicBrainz, &[namespace, "rg_studio", group]);
        let compilation_key =
            CacheKey::new(Source::MusicBrainz, &[namespace, "rg_compilation", group]);
        let studio = self
            .cache
            .get_bytes(&studio_key)
            .await
            .and_then(|bytes| serde_json::from_slice::<bool>(&bytes).ok());
        let compilation = self
            .cache
            .get_bytes(&compilation_key)
            .await
            .and_then(|bytes| serde_json::from_slice::<bool>(&bytes).ok());
        match (studio, compilation) {
            (Some(_), Some(true)) => Some(GroupKind::Compilation),
            (Some(true), Some(false)) => Some(GroupKind::Studio),
            (Some(false), Some(false)) => Some(GroupKind::Other),
            _ => None,
        }
    }

    /// The cached ISRC reads over the MusicBrainz source the settings name
    /// now, at `priority`.
    fn isrc_reads(&self, priority: RequestPriority) -> Result<IsrcReads, ProviderError> {
        let Some(settings) = self.settings.read() else {
            return Err(ProviderError::NotConfigured {
                provider: SOURCE,
                message: "the musicbrainz settings cannot be read".to_owned(),
            });
        };
        Ok(IsrcReads {
            namespace: format!("{}:g{}", settings.source_id, settings.generation),
            view: self
                .musicbrainz
                .fixed(self.musicbrainz.source_from(&settings), priority),
            cache: self.cache.clone(),
            priority,
        })
    }

    /// The artist's own album or single that a song Spotify files on
    /// `album` is on, by its ISRC ([`pick_own_group`]); none when the rule
    /// does not move it.
    ///
    /// # Errors
    ///
    /// A MusicBrainz failure, or settings that cannot be read.
    pub async fn own_group(
        &self,
        album: &SpotifyAlbum,
        isrc: &str,
    ) -> Result<Option<OwnGroup>, ProviderError> {
        self.own_group_inner(album, isrc, false).await
    }

    /// The artist's own album or single for a song whose Spotify album
    /// nothing proves, by its ISRC ([`pick_own_group_unproven`]); covers
    /// compilations and unlisted Spotify singles, none when the rule does not
    /// move it.
    ///
    /// # Errors
    ///
    /// A MusicBrainz failure, or settings that cannot be read.
    pub async fn own_group_unproven(
        &self,
        album: &SpotifyAlbum,
        isrc: &str,
    ) -> Result<Option<OwnGroup>, ProviderError> {
        self.own_group_inner(album, isrc, true).await
    }

    async fn own_group_inner(
        &self,
        album: &SpotifyAlbum,
        isrc: &str,
        allow_unlisted_single: bool,
    ) -> Result<Option<OwnGroup>, ProviderError> {
        let Some(isrc) = clean_isrc(isrc) else {
            return Ok(None);
        };
        let reads = self.isrc_reads(RequestPriority::BackgroundSync)?;
        let hits = reads.hits(&isrc).await?;
        cache_filing_kinds(&reads, album, &hits);
        Ok(pick_own_group_inner(album, &hits, allow_unlisted_single))
    }

    /// The one recording an ISRC names on release group `group`, when
    /// exactly one is there, with MusicBrainz asked at `priority`.
    ///
    /// # Errors
    ///
    /// A MusicBrainz failure, or settings that cannot be read.
    pub async fn recording_on_group(
        &self,
        isrc: &str,
        group: &str,
        priority: RequestPriority,
    ) -> Result<Option<String>, ProviderError> {
        let Some(isrc) = clean_isrc(isrc) else {
            return Ok(None);
        };
        let hits = self.isrc_reads(priority)?.hits(&isrc).await?;
        let on_group: BTreeSet<String> = hits
            .iter()
            .filter(|hit| {
                hit.releases.iter().any(|release| {
                    release
                        .release_group
                        .as_ref()
                        .is_some_and(|found| normalize_mb_id(&found.id) == group)
                })
            })
            .map(|hit| normalize_mb_id(&hit.id))
            .filter(|id| is_valid_mbid(id))
            .collect();
        let mut on_group = on_group.into_iter();
        Ok(match (on_group.next(), on_group.next()) {
            (Some(recording), None) => Some(recording),
            _ => None,
        })
    }

    /// The release group a playlist file's album is, by proof only: an
    /// ISRC the file gives, else the album's listing. `None` when nothing
    /// proves exactly one group.
    ///
    /// # Errors
    ///
    /// A MusicBrainz failure, or settings that cannot be read
    /// ([`ProviderError::NotConfigured`]). Nothing is cached for it.
    pub async fn resolve_file_album(
        &self,
        album: &FileAlbum,
    ) -> Result<Option<FoundAlbum>, ProviderError> {
        if non_empty_forms(&album.title).is_empty()
            || title_key(&album.artist).is_empty()
            || album.songs.is_empty()
        {
            return Ok(None);
        }
        let reads = self.isrc_reads(RequestPriority::BackgroundSync)?;
        let namespace = reads.namespace.clone();
        // The unit separator survives CacheKey::hashed's whitespace
        // collapse, as in `resolve`.
        let songs: Vec<&str> = album.songs.iter().map(|song| song.title.as_str()).collect();
        let isrcs: Vec<&str> = album
            .songs
            .iter()
            .map(|song| song.isrc.as_deref().unwrap_or_default())
            .collect();
        let key = CacheKey::hashed(
            Source::MusicBrainz,
            "playlist_file_album",
            &[
                &namespace,
                &album.title,
                &album.artist,
                &songs.join("\x1f"),
                &isrcs.join("\x1f"),
            ],
        );
        let album = album.clone();
        self.cache
            .get_or_fetch(
                &key,
                FILE_ALBUM_POLICY,
                RequestPriority::BackgroundSync,
                move |_| async move {
                    Ok(match prove_file(&reads, &album).await? {
                        Some(found) => Fetched::Found(found),
                        None => Fetched::Missing,
                    })
                },
            )
            .await
    }
}

/// A file album's group: by its ISRCs when the file gives any; by its
/// listing when it gives none, or when its ISRCs prove no group. ISRCs
/// that prove two groups leave it unknown.
async fn prove_file(
    reads: &IsrcReads,
    album: &FileAlbum,
) -> Result<Option<FoundAlbum>, ProviderError> {
    let view = &reads.view;
    let isrcs: BTreeSet<String> = album
        .songs
        .iter()
        .filter_map(|song| song.isrc.clone())
        .filter(|isrc| is_isrc(isrc))
        .collect();
    if !isrcs.is_empty() {
        let as_listed = SpotifyAlbum {
            title: album.title.clone(),
            artist: album.artist.clone(),
            kind: None,
            total_tracks: None,
            songs: BTreeSet::new(),
            isrcs,
        };
        let (proven, hits) = isrc_search(reads, &as_listed).await?;
        if proven.is_empty() {
            return by_listing(view, album).await;
        }
        let Some(group) = pick(&as_listed, proven) else {
            return Ok(None);
        };
        let songs: Vec<(&FileSong, Vec<&RecordingSearchHit>)> = album
            .songs
            .iter()
            .map(|song| {
                let carrying = hits
                    .iter()
                    .filter(|(isrc, _)| song.isrc.as_deref() == Some(isrc.as_str()))
                    .map(|(_, hit)| hit)
                    .collect();
                (song, carrying)
            })
            .collect();
        return Ok(Some(found_on(&group, &songs)));
    }
    by_listing(view, album).await
}

/// The group of the one release every searched song is on by its listing:
/// for each song, a recording with its title, credited to the album's
/// artist by exact name, on an official release of two or more tracks
/// under one of the album's title forms. A recording MusicBrainz lists
/// under ISRCs none of which is the song's file ISRC never counts for it.
/// A search answering more than it shows proves nothing, and the songs
/// stop once no group is left.
async fn by_listing(
    view: &MusicBrainzView,
    album: &FileAlbum,
) -> Result<Option<FoundAlbum>, ProviderError> {
    let album_forms = non_empty_forms(&album.title);
    let first_credit = album
        .artist
        .split([',', ';'])
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let artists: BTreeSet<String> = [title_key(&album.artist), title_key(&first_credit)]
        .into_iter()
        .filter(|key| !key.is_empty())
        .collect();
    let release = title_forms(&album.title).pop().unwrap_or_default();
    let mut seen = BTreeSet::new();
    let songs: Vec<&FileSong> = album
        .songs
        .iter()
        .filter(|song| {
            let key = title_key(&song.title);
            !key.is_empty() && seen.insert(key)
        })
        .take(FILE_SONGS)
        .collect();
    let mut left: Option<BTreeSet<String>> = None;
    let mut pages = Vec::with_capacity(songs.len());
    for song in songs {
        let query = format!(
            r#"recording:"{}" AND artist:"{}" AND release:"{}""#,
            escape_lucene_phrase(song.title.trim()),
            escape_lucene_phrase(&first_credit),
            escape_lucene_phrase(&release),
        );
        let page = view
            .search_recordings_query(
                &query,
                RECORDING_SEARCH_LIMIT,
                Criticality::IdentityCritical,
            )
            .await?;
        if page.count > page.items.len() as u64 {
            return Ok(None);
        }
        let song_forms = non_empty_forms(&song.title);
        let other_isrcs = |hit: &RecordingSearchHit| {
            song.isrc.as_deref().is_some_and(|isrc| {
                !hit.isrcs.is_empty()
                    && !hit
                        .isrcs
                        .iter()
                        .any(|listed| listed.trim().eq_ignore_ascii_case(isrc))
            })
        };
        let hits: Vec<RecordingSearchHit> = page
            .items
            .into_iter()
            .filter(|hit| {
                hit.video != Some(true)
                    && !other_isrcs(hit)
                    && hit
                        .title
                        .as_deref()
                        .is_some_and(|title| !non_empty_forms(title).is_disjoint(&song_forms))
                    && hit.artist_credit.iter().any(|credit| {
                        artists.contains(&title_key(&credit.name))
                            || artists.contains(&title_key(&credit.artist.name))
                    })
            })
            .collect();
        let groups: BTreeSet<String> = hits
            .iter()
            .flat_map(|hit| listed_groups(hit, &album_forms))
            .collect();
        let narrowed: BTreeSet<String> = match left {
            Some(left) => left.intersection(&groups).cloned().collect(),
            None => groups,
        };
        if narrowed.is_empty() {
            return Ok(None);
        }
        left = Some(narrowed);
        pages.push((song, hits));
    }
    let Some(left) = left else {
        return Ok(None);
    };
    let mut groups = left.into_iter();
    let (Some(group), None) = (groups.next(), groups.next()) else {
        tracing::debug!("a playlist file album matches more than one release group");
        return Ok(None);
    };
    let songs: Vec<(&FileSong, Vec<&RecordingSearchHit>)> = pages
        .iter()
        .map(|(song, hits)| (*song, hits.iter().collect()))
        .collect();
    Ok(Some(found_on(&group, &songs)))
}

/// The groups a hit's releases put it on by their listing: official, two
/// or more tracks, under one of the album's title forms.
fn listed_groups(hit: &RecordingSearchHit, album_forms: &BTreeSet<String>) -> Vec<String> {
    hit.releases
        .iter()
        .filter(|release| {
            release
                .status
                .as_deref()
                .is_some_and(|status| status.eq_ignore_ascii_case("official"))
                && release.track_count.is_some_and(|tracks| tracks >= 2)
                && release
                    .title
                    .as_deref()
                    .is_some_and(|title| !non_empty_forms(title).is_disjoint(album_forms))
        })
        .filter_map(|release| release.release_group.as_ref())
        .map(|group| normalize_mb_id(&group.id))
        .filter(|id| is_valid_mbid(id))
        .collect()
}

/// The found album: `group`, and each song's recording when exactly one
/// of its hits is on that group.
fn found_on(group: &str, songs: &[(&FileSong, Vec<&RecordingSearchHit>)]) -> FoundAlbum {
    let mut recordings = BTreeMap::new();
    for (song, hits) in songs {
        let song_forms = non_empty_forms(&song.title);
        let on_group: BTreeSet<String> = hits
            .iter()
            .filter(|hit| {
                hit.title
                    .as_deref()
                    .is_some_and(|title| !non_empty_forms(title).is_disjoint(&song_forms))
                    && hit.releases.iter().any(|release| {
                        release
                            .release_group
                            .as_ref()
                            .is_some_and(|ref_group| normalize_mb_id(&ref_group.id) == group)
                    })
            })
            .map(|hit| normalize_mb_id(&hit.id))
            .filter(|id| is_valid_mbid(id))
            .collect();
        let mut ids = on_group.into_iter();
        if let (Some(recording), None) = (ids.next(), ids.next()) {
            recordings.insert(title_key(&song.title), recording);
        }
    }
    FoundAlbum {
        group: group.to_owned(),
        recordings,
    }
}
