//! Spotify album proof by ISRC or listing, compilation override, and title matching.

use std::borrow::Cow;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use droppedneedle_kernel::db::fold_text;
use droppedneedle_kernel::text::{VARIOUS_ARTISTS_MBID, is_isrc};
use droppedneedle_library::identify::artist_links::placeholder;
use droppedneedle_providers::ProviderError;
use droppedneedle_providers::musicbrainz::models::{
    ArtistCreditName, RecordingSearchHit, ReleaseGroupRef, ReleaseSearchHit,
};
use droppedneedle_providers::musicbrainz::{Criticality, is_valid_mbid, normalize_mb_id};

use super::{
    ISRC_SEARCHES, IsrcReads, ProofRelease, ProofTrack, SEARCH_LIMIT, SpotifyAlbum,
    cache_group_kind,
};

/// How MusicBrainz files a release group, as the compilation rule reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupKind {
    /// A plain studio Album, EP, or Single with no secondary types.
    Studio,
    /// Typed Compilation or Soundtrack, or credited to Various Artists.
    Compilation,
    /// Any other release group.
    Other,
}

/// Whether `credit` names MusicBrainz's Various Artists placeholder.
pub(super) fn credited_various_artists(credit: &[ArtistCreditName]) -> bool {
    credit.iter().any(|name| {
        normalize_mb_id(&name.artist.id) == VARIOUS_ARTISTS_MBID
            || title_key(&name.name) == "various artists"
            || title_key(&name.artist.name) == "various artists"
    })
}

/// Whether a release group's secondary types carry `want`.
fn has_secondary(secondary_types: &[String], want: &str) -> bool {
    secondary_types
        .iter()
        .any(|secondary| secondary.eq_ignore_ascii_case(want))
}

/// How MusicBrainz files a release group, as the compilation rule reads it.
pub(super) fn kind_of(
    primary_type: Option<&str>,
    secondary_types: &[String],
    various_artists: bool,
) -> GroupKind {
    if various_artists
        || has_secondary(secondary_types, "Compilation")
        || has_secondary(secondary_types, "Soundtrack")
    {
        GroupKind::Compilation
    } else if secondary_types.is_empty() && matches!(primary_type, Some("Album" | "EP" | "Single"))
    {
        GroupKind::Studio
    } else {
        GroupKind::Other
    }
}

fn merge_kind(left: GroupKind, right: GroupKind) -> GroupKind {
    match (left, right) {
        (GroupKind::Compilation, _) | (_, GroupKind::Compilation) => GroupKind::Compilation,
        (GroupKind::Studio, _) | (_, GroupKind::Studio) => GroupKind::Studio,
        _ => GroupKind::Other,
    }
}

/// Whether any credited artist name matches the Spotify album artist key.
fn credit_matches_artist(album_artist_key: &str, credit: &[ArtistCreditName]) -> bool {
    !album_artist_key.is_empty()
        && credit.iter().any(|entry| {
            title_key(&entry.name) == album_artist_key
                || title_key(&entry.artist.name) == album_artist_key
        })
}

/// Whether a release group is a single-artist `Album + Compilation` that a
/// non-compilation Spotify album can still be listed on when the artist
/// matches.
fn single_artist_album_compilation(
    album: &SpotifyAlbum,
    primary_type: Option<&str>,
    secondary_types: &[String],
    various_artists: bool,
    artist_matches: bool,
) -> bool {
    !filed_as_compilation(album)
        && artist_matches
        && !various_artists
        && primary_type == Some("Album")
        && secondary_types.len() == 1
        && secondary_types[0].eq_ignore_ascii_case("Compilation")
}

/// A release group a release proved, with what a tie is broken by.
pub(super) struct Proven {
    primary_type: Option<String>,
    secondary_types: Vec<String>,
    various_artists: bool,
    /// Some proving release is Official.
    has_official: bool,
    /// Some proving release is explicitly Bootleg or Pseudo-Release.
    explicit_unofficial: bool,
    /// Some proving release or group credit matches the Spotify album artist.
    artist_matches: bool,
    /// Distinct proving ISRCs that reached this group.
    proving_isrcs: BTreeSet<String>,
    /// The track counts of its proving releases.
    track_counts: BTreeSet<u32>,
}

impl Proven {
    pub(super) fn new(group: &ReleaseGroupRef) -> Self {
        Self {
            primary_type: group.primary_type.clone(),
            secondary_types: group.secondary_types.clone(),
            various_artists: credited_various_artists(&group.artist_credit),
            has_official: false,
            explicit_unofficial: false,
            artist_matches: false,
            proving_isrcs: BTreeSet::new(),
            track_counts: BTreeSet::new(),
        }
    }

    fn with_release_credit(mut self, credit: &[ArtistCreditName], album_artist_key: &str) -> Self {
        self.various_artists |= credited_various_artists(credit);
        self.artist_matches |= credit_matches_artist(album_artist_key, credit);
        self
    }

    fn with_release_status(mut self, status: Option<&str>) -> Self {
        if let Some(status) = status {
            if status.eq_ignore_ascii_case("Official") {
                self.has_official = true;
            }
            if status.eq_ignore_ascii_case("Bootleg")
                || status.eq_ignore_ascii_case("Pseudo-Release")
            {
                self.explicit_unofficial = true;
            }
        }
        self
    }

    /// Merge another proof of the same group without losing flags, proving
    /// ISRCs or track counts.
    fn merge(&mut self, other: Self) {
        self.various_artists |= other.various_artists;
        self.has_official |= other.has_official;
        self.explicit_unofficial |= other.explicit_unofficial;
        self.artist_matches |= other.artist_matches;
        self.proving_isrcs.extend(other.proving_isrcs);
        if self.primary_type.is_none() {
            self.primary_type = other.primary_type;
        }
        for secondary in other.secondary_types {
            if !self
                .secondary_types
                .iter()
                .any(|known| known.eq_ignore_ascii_case(&secondary))
            {
                self.secondary_types.push(secondary);
            }
        }
        self.track_counts.extend(other.track_counts);
    }

    /// How MusicBrainz files this group for the compilation rule.
    pub(super) fn kind(&self) -> GroupKind {
        kind_of(
            self.primary_type.as_deref(),
            &self.secondary_types,
            self.various_artists,
        )
    }

    /// Whether the group is the known kind of release Spotify says the album
    /// is. Returns `None` when `kind` is absent or not one of Spotify's
    /// `album`, `single` or `compilation` types.
    pub(super) fn fits_known(&self, kind: Option<&str>) -> Option<bool> {
        let compilation = has_secondary(&self.secondary_types, "Compilation");
        let soundtrack = has_secondary(&self.secondary_types, "Soundtrack");
        match kind.map(str::to_ascii_lowercase).as_deref() {
            Some("compilation") => Some(compilation || soundtrack),
            Some("single") => Some(matches!(
                self.primary_type.as_deref(),
                Some("Single" | "EP")
            )),
            Some("album") => Some(self.primary_type.as_deref() == Some("Album") && !compilation),
            _ => None,
        }
    }

    /// Whether the group is the kind of release Spotify says the album is;
    /// any group fits an album Spotify gave no type.
    pub(super) fn fits(&self, kind: Option<&str>) -> bool {
        self.fits_known(kind).unwrap_or(true)
    }
}

/// The proven group, by the album's ISRCs first and its title and
/// artist second. Also caches how MusicBrainz files the proven group so
/// `own_album` and the sync's whole-album check skip redundant reads.
pub(super) async fn prove(
    reads: &IsrcReads,
    album: &SpotifyAlbum,
) -> Result<Option<String>, ProviderError> {
    let mut proven = by_isrc(reads, album).await?;
    if proven.is_empty() {
        proven = by_search_cached(reads, album).await?;
    }
    let picked = pick_with_kind(album, proven);
    if let Some((ref group, kind)) = picked {
        cache_group_kind(&reads.cache, &reads.namespace, group, kind);
    }
    Ok(picked.map(|(group, _)| group))
}

/// The groups of the releases a recording search by the album's ISRCs
/// finds under one of its title forms.
pub(super) async fn by_isrc(
    reads: &IsrcReads,
    album: &SpotifyAlbum,
) -> Result<BTreeMap<String, Proven>, ProviderError> {
    Ok(isrc_search(reads, album).await?.0)
}

/// [`by_isrc`]'s groups, with every hit its searches read and the ISRC
/// each was searched by. Each ISRC's hits come through the one cached read
/// ([`IsrcReads::hits`]).
pub(super) async fn isrc_search(
    reads: &IsrcReads,
    album: &SpotifyAlbum,
) -> Result<(BTreeMap<String, Proven>, Vec<(String, RecordingSearchHit)>), ProviderError> {
    let matcher = AlbumTitleMatcher::new(album);
    let mut hits = Vec::new();
    if matcher.is_empty() {
        return Ok((BTreeMap::new(), hits));
    }
    let is_compilation = filed_as_compilation(album);
    let artist_key = title_key(&album.artist);
    let mut exact_proven: BTreeMap<String, Proven> = BTreeMap::new();
    let mut loose_proven: BTreeMap<String, Proven> = BTreeMap::new();
    for isrc in album
        .isrcs
        .iter()
        .filter(|isrc| is_isrc(isrc))
        .take(ISRC_SEARCHES)
    {
        let items = reads.hits(isrc).await?;
        for release in items.iter().flat_map(|hit| &hit.releases) {
            let Some(group) = &release.release_group else {
                continue;
            };
            let id = normalize_mb_id(&group.id);
            if !is_valid_mbid(&id) {
                continue;
            }
            let Some(title_match) =
                best_title_match(&matcher, release.title.as_deref(), group.title.as_deref())
            else {
                continue;
            };
            let mut candidate = Proven::new(group)
                .with_release_credit(&group.artist_credit, &artist_key)
                .with_release_credit(&release.artist_credit, &artist_key)
                .with_release_status(release.status.as_deref());
            candidate.proving_isrcs.insert(isrc.clone());
            let target = match title_match {
                TitleMatch::Exact => &mut exact_proven,
                TitleMatch::Loose => {
                    let kind = candidate.kind();
                    if (is_compilation && kind == GroupKind::Studio)
                        || (!is_compilation && kind == GroupKind::Compilation)
                    {
                        continue;
                    }
                    &mut loose_proven
                }
            };
            match target.entry(id.clone()) {
                Entry::Occupied(mut occupied) => {
                    occupied.get_mut().merge(candidate);
                    occupied.get_mut().track_counts.extend(release.track_count);
                }
                Entry::Vacant(vacant) => {
                    let mut proven = candidate;
                    proven.track_counts.extend(release.track_count);
                    vacant.insert(proven);
                }
            }
        }
        hits.extend(items.into_iter().map(|hit| (isrc.clone(), hit)));
        if exact_proven.len() == 1 {
            break;
        }
    }
    let proven = if !exact_proven.is_empty() {
        exact_proven
    } else {
        loose_proven
    };
    Ok((proven, hits))
}

/// The stronger of a release title and its release-group title match.
fn best_title_match(
    matcher: &AlbumTitleMatcher,
    release_title: Option<&str>,
    group_title: Option<&str>,
) -> Option<TitleMatch> {
    let release_match = release_title.and_then(|title| matcher.match_release(title));
    let group_match = group_title.and_then(|title| matcher.match_release(title));
    match (release_match, group_match) {
        (Some(TitleMatch::Exact), _) | (_, Some(TitleMatch::Exact)) => Some(TitleMatch::Exact),
        (Some(TitleMatch::Loose), _) | (_, Some(TitleMatch::Loose)) => Some(TitleMatch::Loose),
        _ => None,
    }
}

/// The groups proven by a release search for each title form, until one
/// form proves any by ISRC; if none does, the first form's listing
/// matches are returned. Release lookups are cached in `ProviderCacheStore`.
pub(super) async fn by_search_cached(
    reads: &IsrcReads,
    album: &SpotifyAlbum,
) -> Result<BTreeMap<String, Proven>, ProviderError> {
    let matcher = AlbumTitleMatcher::new(album);
    let artist_key = title_key(&album.artist);
    let forms = title_forms(&album.title);
    let queries: Vec<String> = if forms.len() > 1 {
        vec![forms[0].clone(), forms[forms.len() - 1].clone()]
    } else {
        forms
    };
    let mut fallback: Option<BTreeMap<String, Proven>> = None;
    for title in queries {
        let page = reads
            .view
            .search_releases(
                &title,
                &album.artist,
                SEARCH_LIMIT,
                Criticality::IdentityCritical,
            )
            .await?;
        let mut proven: BTreeMap<String, Proven> = BTreeMap::new();
        let mut by_listing: BTreeMap<String, Proven> = BTreeMap::new();
        for hit in &page.items {
            let listed = hit
                .release_group
                .as_ref()
                .map(|group| normalize_mb_id(&group.id));
            if listed.as_ref().is_some_and(|group| {
                proven.contains_key(group)
                    || (album.isrcs.is_empty() && by_listing.contains_key(group))
            }) {
                continue;
            }
            let group_title = hit
                .release_group
                .as_ref()
                .and_then(|group| group.title.as_deref());
            let title_matches =
                best_title_match(&matcher, hit.title.as_deref(), group_title).is_some();
            // With no album ISRCs, a hit is pre-filtered by artist credit and
            // release-group kind rather than its displayed title: MusicBrainz
            // may list a canonical release-group or track display title that
            // differs from Spotify's, so title agreement is checked on the
            // proof release below instead of rejecting the search hit here.
            if album.isrcs.is_empty() {
                let artist_matches = credit_matches_artist(&artist_key, &hit.artist_credit);
                if !artist_matches {
                    continue;
                }
                let kind_ok = hit.release_group.as_ref().is_some_and(|group| {
                    let kind_fits =
                        Proven::new(group).fits_known(album.kind.as_deref()) == Some(true);
                    kind_fits
                        || single_artist_album_compilation(
                            album,
                            group.primary_type.as_deref(),
                            &group.secondary_types,
                            credited_various_artists(&group.artist_credit),
                            artist_matches,
                        )
                });
                if !kind_ok {
                    continue;
                }
            } else if !title_matches {
                continue;
            }
            let Some(release) = reads.proof_release(&hit.id).await? else {
                continue;
            };
            let id = release.group_id.clone();
            let release_matches = best_title_match(
                &matcher,
                release.title.as_deref(),
                release.group_title.as_deref(),
            )
            .is_some();
            let matching_isrcs: BTreeSet<String> = release
                .tracks
                .iter()
                .flat_map(|track| &track.isrcs)
                .filter(|isrc| album.isrcs.contains(*isrc))
                .cloned()
                .collect();
            let carries = release_matches && !matching_isrcs.is_empty();
            let candidate = Proven {
                primary_type: release.primary_type.clone(),
                secondary_types: release.secondary_types.clone(),
                various_artists: release.various_artists,
                has_official: release
                    .status
                    .as_deref()
                    .is_some_and(|status| status.eq_ignore_ascii_case("Official")),
                explicit_unofficial: release.status.as_deref().is_some_and(|status| {
                    status.eq_ignore_ascii_case("Bootleg")
                        || status.eq_ignore_ascii_case("Pseudo-Release")
                }),
                artist_matches: !artist_key.is_empty()
                    && release
                        .artist_names
                        .iter()
                        .any(|name| title_key(name) == artist_key),
                proving_isrcs: matching_isrcs,
                track_counts: BTreeSet::new(),
            };
            let found = if carries {
                &mut proven
            } else if lists_the_album(album, hit, &release, &candidate) {
                &mut by_listing
            } else {
                continue;
            };
            match found.entry(id) {
                Entry::Occupied(mut occupied) => {
                    occupied.get_mut().merge(candidate);
                    occupied
                        .get_mut()
                        .track_counts
                        .extend(u32::try_from(release.tracks.len()).ok());
                }
                Entry::Vacant(vacant) => {
                    let mut proven = candidate;
                    proven
                        .track_counts
                        .extend(u32::try_from(release.tracks.len()).ok());
                    vacant.insert(proven);
                }
            }
        }
        if !proven.is_empty() {
            return Ok(proven);
        }
        if !by_listing.is_empty() {
            if album.isrcs.is_empty() {
                return Ok(by_listing);
            }
            if fallback.is_none() {
                fallback = Some(by_listing);
            }
        }
    }
    Ok(fallback.unwrap_or_default())
}

/// The one proven group, after a tie is narrowed by distinct proving ISRCs,
/// Official status, artist match, the album's type and then its track count;
/// a rule that would rule out every group is skipped.
pub(super) fn pick(album: &SpotifyAlbum, proven: BTreeMap<String, Proven>) -> Option<String> {
    pick_with_kind(album, proven).map(|(group, _)| group)
}

pub(super) fn pick_with_kind(
    album: &SpotifyAlbum,
    proven: BTreeMap<String, Proven>,
) -> Option<(String, GroupKind)> {
    let mut left: Vec<(&String, &Proven)> = proven.iter().collect();
    // More distinct proving ISRCs wins ties.
    if left.len() > 1 {
        let most = left
            .iter()
            .map(|(_, group)| group.proving_isrcs.len())
            .max()
            .unwrap_or(0);
        if most > 0 {
            let kept: Vec<_> = left
                .iter()
                .copied()
                .filter(|(_, group)| group.proving_isrcs.len() == most)
                .collect();
            if !kept.is_empty() && kept.len() < left.len() {
                left = kept;
            }
        }
    }
    // Official beats unknown, which beats explicit Bootleg/Pseudo-Release.
    if left.len() > 1 {
        let rank = |group: &Proven| -> u8 {
            if group.has_official {
                2
            } else if group.explicit_unofficial {
                0
            } else {
                1
            }
        };
        let best = left.iter().map(|(_, group)| rank(group)).max().unwrap_or(0);
        let kept: Vec<_> = left
            .iter()
            .copied()
            .filter(|(_, group)| rank(group) == best)
            .collect();
        if !kept.is_empty() && kept.len() < left.len() {
            left = kept;
        }
    }
    // A release group credited to the Spotify album artist wins next.
    if left.len() > 1 {
        let kept: Vec<_> = left
            .iter()
            .copied()
            .filter(|(_, group)| group.artist_matches)
            .collect();
        if !kept.is_empty() && kept.len() < left.len() {
            left = kept;
        }
    }
    let rules: [&dyn Fn(&Proven) -> bool; 2] =
        [&|group| group.fits(album.kind.as_deref()), &|group| {
            album
                .total_tracks
                .is_none_or(|tracks| group.track_counts.contains(&tracks))
        }];
    for rule in rules {
        if left.len() <= 1 {
            break;
        }
        let kept: Vec<_> = left
            .iter()
            .copied()
            .filter(|(_, group)| rule(group))
            .collect();
        if !kept.is_empty() {
            left = kept;
        }
    }
    match left.as_slice() {
        [(group, info)] => Some(((*group).clone(), info.kind())),
        [] => None,
        _ => {
            tracing::debug!(
                groups = left.len(),
                "spotify album matches more than one release group; left unresolved"
            );
            None
        }
    }
}

/// Whether a multi-track release MusicBrainz lists no ISRCs for is the
/// album by its listing: its title is one of the album's title forms, the
/// album's artist is among its credited artists, it has at least two
/// tracks and as many as Spotify counts, its group is the known kind
/// Spotify gives (or a single-artist `Album + Compilation` group for a
/// non-compilation Spotify album), and every song of the album on the
/// playlist is on it.
fn lists_the_album(
    album: &SpotifyAlbum,
    hit: &ReleaseSearchHit,
    release: &ProofRelease,
    group: &Proven,
) -> bool {
    let artist = title_key(&album.artist);
    let album_forms = non_empty_forms(&album.title);
    if artist.is_empty() || album_forms.is_empty() || album.songs.is_empty() {
        return false;
    }
    let artist_matches = hit.artist_credit.iter().any(|credit| {
        title_key(&credit.name) == artist || title_key(&credit.artist.name) == artist
    });
    let title_matches = [release.title.as_deref(), release.group_title.as_deref()]
        .into_iter()
        .flatten()
        .filter(|title| !title.trim().is_empty())
        .chain(hit.title.as_deref())
        .any(|title| !non_empty_forms(title).is_disjoint(&album_forms));
    let kind_matches = group.fits_known(album.kind.as_deref()) == Some(true)
        || single_artist_album_compilation(
            album,
            group.primary_type.as_deref(),
            &group.secondary_types,
            group.various_artists,
            group.artist_matches || artist_matches,
        );
    album
        .total_tracks
        .is_some_and(|n| n >= 2 && Some(n) == u32::try_from(release.tracks.len()).ok())
        && title_matches
        && artist_matches
        && kind_matches
        && album.songs.iter().all(|song| {
            let song_forms = non_empty_forms(song);
            if song_forms.is_empty() {
                return false;
            }
            let matching: Vec<&ProofTrack> = release
                .tracks
                .iter()
                .filter(|track| {
                    track
                        .title
                        .as_deref()
                        .is_some_and(|title| !non_empty_forms(title).is_disjoint(&song_forms))
                })
                .collect();
            if matching.is_empty() {
                return false;
            }
            matching.iter().all(|track| {
                track.isrcs.is_empty()
                    || album.isrcs.is_empty()
                    || track.isrcs.iter().any(|isrc| album.isrcs.contains(isrc))
            })
        })
}

/// The artist's own album or single a compilation's song is on, by its
/// ISRC: the release group, the title of its earliest release among the
/// hits, and the recording on it when only one hit recording is there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnGroup {
    /// The release group, lowercased.
    pub group: String,
    /// The title of its earliest release among the hits.
    pub title: String,
    /// The recording on it, when exactly one of the hits is.
    pub recording: Option<String>,
}

/// How an own album ranks: an album before an EP before a single.
fn own_kind_rank(group: &ReleaseGroupRef) -> Option<u8> {
    if !group.secondary_types.is_empty() {
        return None;
    }
    match group.primary_type.as_deref() {
        Some("Album") => Some(0),
        Some("EP") => Some(1),
        Some("Single") => Some(2),
        _ => None,
    }
}

/// The first credited artist with a real MusicBrainz id, lowercased; a
/// special-purpose artist (Various Artists, unknown) counts as none.
fn first_real_artist(credit: &[ArtistCreditName]) -> Option<String> {
    let id = credit
        .iter()
        .map(|name| normalize_mb_id(&name.artist.id))
        .find(|id| is_valid_mbid(id))?;
    (!placeholder(&id)).then_some(id)
}

/// Whether Spotify files `album` as a single.
#[must_use]
pub fn filed_as_single(album: &SpotifyAlbum) -> bool {
    album
        .kind
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("single"))
}

/// Whether Spotify itself files `album` as a compilation: its type, or a
/// "Various Artists" album artist.
#[must_use]
pub fn filed_as_compilation(album: &SpotifyAlbum) -> bool {
    album
        .kind
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("compilation"))
        || title_key(&album.artist) == "various artists"
}

/// The compilation rule, on the recordings an ISRC search found. A song
/// Spotify files on `album` as a compilation (its type, a "Various
/// Artists" album artist, or every group the hits list under the album's
/// title typed Compilation or Soundtrack) is on the artist's own album
/// when the hits put the same recording on an official release in a group
/// typed Album, EP or Single with no secondary type, credited first to the
/// recordings' first artist, and not one of the groups Spotify's filing
/// is. Album beats EP beats Single, then the earliest release; two groups
/// on the earliest date, a group of the best kind with no dated release,
/// artists that disagree or no artist leave the song as Spotify files it.
/// Names never decide it: the ISRC is the proof of the same recording.
///
/// Only compilations qualify here, so an already-proven single or EP is
/// never moved when its `rg_studio` cache entry is absent. For unproven
/// albums, see [`pick_own_group_unproven`].
pub fn pick_own_group(album: &SpotifyAlbum, hits: &[RecordingSearchHit]) -> Option<OwnGroup> {
    pick_own_group_inner(album, hits, false)
}

/// Like [`pick_own_group`], for a song whose Spotify album nothing proves:
/// in addition to compilations, a Spotify single whose title appears under
/// none of its forms in the ISRC hits (one MusicBrainz does not list) moves
/// to the artist's own album carrying the same recording.
pub fn pick_own_group_unproven(
    album: &SpotifyAlbum,
    hits: &[RecordingSearchHit],
) -> Option<OwnGroup> {
    pick_own_group_inner(album, hits, true)
}

/// The release groups the song's ISRC hits list under `album`'s title, exact
/// matches and loose matches separately, each with how MusicBrainz files it.
fn filing_groups<'a>(
    album: &SpotifyAlbum,
    hits: &'a [RecordingSearchHit],
) -> (
    BTreeMap<String, (&'a ReleaseGroupRef, GroupKind)>,
    BTreeMap<String, (&'a ReleaseGroupRef, GroupKind)>,
) {
    let matcher = AlbumTitleMatcher::new(album);
    let mut exact: BTreeMap<String, (&'a ReleaseGroupRef, GroupKind)> = BTreeMap::new();
    let mut loose: BTreeMap<String, (&'a ReleaseGroupRef, GroupKind)> = BTreeMap::new();
    if matcher.is_empty() {
        return (exact, loose);
    }
    for release in hits.iter().flat_map(|hit| &hit.releases) {
        let Some(group) = release.release_group.as_ref() else {
            continue;
        };
        let target =
            match best_title_match(&matcher, release.title.as_deref(), group.title.as_deref()) {
                Some(TitleMatch::Exact) => &mut exact,
                Some(TitleMatch::Loose) => &mut loose,
                None => continue,
            };
        let kind = kind_of(
            group.primary_type.as_deref(),
            &group.secondary_types,
            credited_various_artists(&group.artist_credit)
                || credited_various_artists(&release.artist_credit),
        );
        target
            .entry(normalize_mb_id(&group.id))
            .and_modify(|(_, existing)| *existing = merge_kind(*existing, kind))
            .or_insert((group, kind));
    }
    (exact, loose)
}

/// Cache how MusicBrainz files the release groups `hits` list under the
/// album's title, so the sync's compilation check reads no extra page.
pub(super) fn cache_filing_kinds(
    reads: &IsrcReads,
    album: &SpotifyAlbum,
    hits: &[RecordingSearchHit],
) {
    let (exact, loose) = filing_groups(album, hits);
    let filing = if !exact.is_empty() { exact } else { loose };
    for (group, (_, kind)) in filing {
        if is_valid_mbid(&group) {
            cache_group_kind(&reads.cache, &reads.namespace, &group, kind);
        }
    }
}

pub(super) fn pick_own_group_inner(
    album: &SpotifyAlbum,
    hits: &[RecordingSearchHit],
    allow_unlisted_single: bool,
) -> Option<OwnGroup> {
    let (exact_filing, loose_filing) = filing_groups(album, hits);
    let filing = if !exact_filing.is_empty() {
        &exact_filing
    } else {
        &loose_filing
    };
    let compilation = filed_as_compilation(album)
        || (allow_unlisted_single && filing.is_empty() && filed_as_single(album))
        || (!filing.is_empty()
            && filing
                .values()
                .all(|(_, kind)| *kind == GroupKind::Compilation));
    if !compilation {
        return None;
    }
    let artists: BTreeSet<Option<String>> = hits
        .iter()
        .map(|hit| first_real_artist(&hit.artist_credit))
        .collect();
    let artist = match artists.into_iter().collect::<Vec<_>>().as_slice() {
        [Some(artist)] => artist.clone(),
        _ => return None,
    };
    // Group, rank, its earliest dated release's date and title, whether
    // any of its releases is undated, and the recordings on it.
    struct Candidate {
        rank: u8,
        earliest: Option<(String, String)>,
        recordings: BTreeSet<String>,
    }
    let mut candidates: BTreeMap<String, Candidate> = BTreeMap::new();
    for hit in hits {
        for release in &hit.releases {
            let Some(group) = release.release_group.as_ref() else {
                continue;
            };
            let id = normalize_mb_id(&group.id);
            let Some(rank) = own_kind_rank(group) else {
                continue;
            };
            let official = release
                .status
                .as_deref()
                .is_some_and(|status| status.eq_ignore_ascii_case("Official"));
            if !official
                || !is_valid_mbid(&id)
                || exact_filing.contains_key(&id)
                || first_real_artist(&release.artist_credit).as_deref() != Some(artist.as_str())
            {
                continue;
            }
            let candidate = candidates.entry(id).or_insert(Candidate {
                rank,
                earliest: None,
                recordings: BTreeSet::new(),
            });
            candidate.recordings.insert(normalize_mb_id(&hit.id));
            let dated = release
                .date
                .as_deref()
                .map(str::trim)
                .filter(|date| !date.is_empty());
            if let Some(date) = dated {
                let title = release.title.clone().unwrap_or_default();
                if candidate
                    .earliest
                    .as_ref()
                    .is_none_or(|(earliest, _)| date < earliest.as_str())
                {
                    candidate.earliest = Some((date.to_owned(), title));
                }
            }
        }
    }
    let best = candidates.values().map(|candidate| candidate.rank).min()?;
    let mut kind: Vec<(&String, &Candidate)> = candidates
        .iter()
        .filter(|(_, candidate)| candidate.rank == best)
        .collect();
    if kind
        .iter()
        .any(|(_, candidate)| candidate.earliest.is_none())
    {
        return None;
    }
    kind.sort_by(|a, b| a.1.earliest.cmp(&b.1.earliest));
    let (group, chosen) = kind.first()?;
    let date = chosen
        .earliest
        .as_ref()
        .map_or("", |(date, _)| date.as_str());
    // A year and a full date in that year may be the same day: a tie.
    if kind.get(1).is_some_and(|(_, next)| {
        next.earliest
            .as_ref()
            .is_some_and(|(at, _)| at.starts_with(date))
    }) {
        return None;
    }
    let mut recordings = chosen.recordings.iter();
    let recording = match (recordings.next(), recordings.next()) {
        (Some(recording), None) => Some(recording.clone()),
        _ => None,
    };
    Some(OwnGroup {
        group: (*group).clone(),
        title: chosen
            .earliest
            .as_ref()
            .map(|(_, title)| title.clone())
            .unwrap_or_default(),
        recording,
    })
}

/// Map masculine ordinal `'º'` to degree `'°'` only when immediately preceded
/// by an ASCII digit (`42º` -> `42°`), keeping `Nº` distinct so it folds to
/// `no` alongside `No.` and `№`.
fn normalize_degree_ordinal(title: &str) -> Cow<'_, str> {
    if !title.contains('º') {
        return Cow::Borrowed(title);
    }
    let mut out = String::with_capacity(title.len());
    let mut prev: Option<char> = None;
    for ch in title.chars() {
        if ch == 'º' && prev.is_some_and(|p| p.is_ascii_digit()) {
            out.push('°');
        } else {
            out.push(ch);
        }
        prev = Some(ch);
    }
    Cow::Owned(out)
}

/// A title as the proof compares it, and the key a found album's
/// recordings are kept under: folded, with punctuation as spaces,
/// so "Awesome Mix, Vol. 1" reads as "Awesome Mix Vol. 1". Titles made only
/// of symbols (`+`, `÷`, `( )`) keep their folded symbols instead of
/// collapsing to the empty string.
pub(crate) fn title_key(title: &str) -> String {
    let normalized = normalize_degree_ordinal(title);
    let folded = fold_text(&normalized);
    let words = folded
        .chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if words.is_empty() {
        folded.trim().to_owned()
    } else {
        words
    }
}

/// How closely a MusicBrainz release title matches a Spotify album title
/// during ISRC-proven matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TitleMatch {
    /// Shares an exact base or edition-stripped title form.
    Exact,
    /// Matches only by stripping a trailing copy of the album artist's name
    /// or a one-sided `: ` subtitle.
    Loose,
}

/// ISRC-only album title matcher: prefers exact title forms over loose forms
/// (a trailing copy of the album artist's name, a one-sided `: ` subtitle,
/// `&`/`and`, or apostrophe-elided words).
pub(super) struct AlbumTitleMatcher {
    album_base: BTreeSet<String>,
    album_artist_stripped: BTreeSet<String>,
    album_loose: BTreeSet<String>,
    album_artist_stripped_loose: BTreeSet<String>,
    album_sub: Option<String>,
}

impl AlbumTitleMatcher {
    pub(super) fn new(album: &SpotifyAlbum) -> Self {
        let album_base = non_empty_forms(&album.title);
        let artist = title_key(&album.artist);
        let album_artist_stripped = if artist.is_empty() {
            BTreeSet::new()
        } else {
            let suffix = format!(" {artist}");
            album_base
                .iter()
                .filter_map(|form| form.strip_suffix(&suffix))
                .filter(|bare| !bare.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let album_loose: BTreeSet<String> = title_forms(&album.title)
            .iter()
            .map(|form| loose_title_key(form))
            .filter(|key| !key.is_empty())
            .collect();
        let album_artist_stripped_loose: BTreeSet<String> = album_artist_stripped
            .iter()
            .map(|form| loose_title_key(form))
            .filter(|key| !key.is_empty())
            .collect();
        let album_sub = before_subtitle_key(&album.title);
        Self {
            album_base,
            album_artist_stripped,
            album_loose,
            album_artist_stripped_loose,
            album_sub,
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.album_base.is_empty()
    }

    pub(super) fn match_release(&self, release_title: &str) -> Option<TitleMatch> {
        let release_base = non_empty_forms(release_title);
        if !release_base.is_disjoint(&self.album_base) {
            return Some(TitleMatch::Exact);
        }
        let release_loose: BTreeSet<String> = title_forms(release_title)
            .iter()
            .map(|form| loose_title_key(form))
            .filter(|key| !key.is_empty())
            .collect();
        let loose = !release_base.is_disjoint(&self.album_artist_stripped)
            || !release_loose.is_disjoint(&self.album_loose)
            || !release_loose.is_disjoint(&self.album_artist_stripped_loose)
            || self
                .album_sub
                .as_ref()
                .is_some_and(|sub| release_base.contains(sub))
            || before_subtitle_key(release_title).is_some_and(|sub| {
                self.album_base.contains(&sub) || self.album_artist_stripped.contains(&sub)
            });
        loose.then_some(TitleMatch::Loose)
    }
}

/// Title key before a `: ` subtitle (`Album 2: Chill Beats` -> `album 2`),
/// requiring at least two characters to block single-character collisions
/// such as `"1"` or `"a"`.
fn before_subtitle_key(title: &str) -> Option<String> {
    let (main, _) = title.split_once(": ")?;
    let key = title_key(main);
    (key.chars().count() >= 2).then_some(key)
}

/// Whether two titles share a title form, as the proofs compare them.
pub(crate) fn same_title(left: &str, right: &str) -> bool {
    !non_empty_forms(left).is_disjoint(&non_empty_forms(right))
}

/// Non-empty title keys for `title` and its stripped edition form, so an
/// empty or whitespace-only string never matches anything.
pub(super) fn non_empty_forms(title: &str) -> BTreeSet<String> {
    title_forms(title)
        .iter()
        .map(|form| title_key(form))
        .filter(|key| !key.is_empty())
        .collect()
}

/// Trailing `(...)` or `[...]` segment stripped, trimmed, if it leaves a
/// non-empty base.
fn strip_trailing_bracket(title: &str) -> Option<&str> {
    let stripped = if let Some(rest) = title.strip_suffix(')') {
        rest.rfind('(').map(|at| &rest[..at])
    } else if let Some(rest) = title.strip_suffix(']') {
        rest.rfind('[').map(|at| &rest[..at])
    } else {
        None
    }?;
    let trimmed = stripped.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// The title as Spotify gives it, then with up to four trailing
/// `(...)`/`[...]` edition notes and at most one trailing ` - ...` suffix
/// stripped (`Abbey Road (Remastered)`, `Glass Tides - Single`), which
/// MusicBrainz keeps out of the title.
pub(super) fn title_forms(title: &str) -> Vec<String> {
    let title = title.trim();
    let mut forms = vec![title.to_owned()];
    if title.is_empty() {
        return forms;
    }
    let mut base = title;
    let mut brackets = 0usize;
    let mut dash_used = false;
    loop {
        let mut next: Option<&str> = None;
        if brackets < 4
            && let Some(stripped) = strip_trailing_bracket(base)
        {
            brackets += 1;
            next = Some(stripped);
        }
        if next.is_none()
            && !dash_used
            && let Some(at) = base.rfind(" - ")
        {
            let stripped = base[..at].trim();
            if !stripped.is_empty() {
                dash_used = true;
                next = Some(stripped);
            }
        }
        let Some(next) = next else {
            break;
        };
        base = next;
        if base != title && !forms.iter().any(|form| form == base) {
            forms.push(base.to_owned());
        }
    }
    forms
}

/// A loose title key for `&`/`and` and apostrophe-elided comparisons:
/// `&` reads as `and`, apostrophes are dropped, and punctuation folds to
/// spaces as in [`title_key`].
fn loose_title_key(title: &str) -> String {
    let normalized = normalize_degree_ordinal(title);
    let folded = fold_text(&normalized);
    let expanded = folded.replace('&', " and ");
    let without_apostrophes: String = expanded
        .chars()
        .filter(|character| {
            !matches!(
                character,
                '\'' | '\u{2018}' | '\u{2019}' | '\u{02bc}' | '\u{02bb}' | '`'
            )
        })
        .collect();
    let words = without_apostrophes
        .chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if words.is_empty() {
        without_apostrophes.trim().to_owned()
    } else {
        words
    }
}
