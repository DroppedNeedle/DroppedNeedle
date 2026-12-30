//! Which album is this folder? The scanner's tiers, on the landing's
//! matching engine.
//!
//! 1. Consistent MusicBrainz tags name the album: the files are scored
//!    against that album's editions only. Tags that name an album the
//!    files do not match go to review; they never fall through to a
//!    guess.
//! 2. Otherwise the album and artist (tags, else the folder name) are
//!    searched and every edition found is scored.
//! 3. When that finds nothing close and an AcoustID key is set, the audio
//!    is fingerprinted and the releases it is heard on are scored.
//!
//! A match must be close (library distance at most
//! [`ACCEPT_ALBUM`], album title and artist agreeing). Once the album is
//! known, the edition the library already keeps for it wins: files that
//! are not close to that edition go to review instead of importing as
//! another edition.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::extract::LOOSE_UNIT_NAME;
use crate::landing::matching::{
    FoundRelease, MatchState, MatchSummary, album_tag, choose, find, is_various, local_album,
    merged_recordings,
};
use crate::landing::ports::{LandingLibrary, LocalOnlyAlbum};
use crate::landing::probe::{LandedFile, Landing};
use crate::landing::specs::Target;
use crate::reason::Reason;
use droppedneedle_kernel::db::DbError;
use droppedneedle_kernel::jobs::{Schedule, SplitMix64};
use droppedneedle_library::matching::Release;
use droppedneedle_library::matching::decide::ACCEPT_ALBUM;
use droppedneedle_library::matching::score::NAME_GATE;
use droppedneedle_library::matching::strings::{
    artist_dist, artist_subset, string_dist, strip_edition_words,
};
use droppedneedle_library::scan::naming::VARIOUS_ARTISTS;
use droppedneedle_providers::RequestPriority;

/// Releases fetched from fingerprint or group lookups.
const FETCH: usize = 3;

/// A person matching a review item by hand waits on the answer; working
/// out a dropped folder by itself runs in the background.
const PERSON: RequestPriority = RequestPriority::UserInitiated;

/// How many times a person's Match reads a busy chosen edition before it
/// answers busy. Background work asks until the database answers.
const PERSON_TRIES: u32 = 4;
/// Background work reads a busy chosen edition until it answers.
const UNTIL_FREE: u32 = u32::MAX;

/// What identification decided.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// The album, its chosen edition, and how the files pair with it.
    Matched(Box<MatchSummary>),
    /// A person has to decide.
    Review {
        reason: Reason,
        /// Specifics for the sentence (the album the tags name, ...).
        detail: Option<String>,
    },
    /// MusicBrainz could not answer; worth another try later.
    Unavailable(String),
    /// The audio was the only way left to tell and AcoustID could not be
    /// reached; worth another try later.
    AcoustidUnavailable,
    /// The database stayed busy while a person waited on the album's
    /// chosen edition: nothing was decided.
    Busy,
    /// The database is closing for a stop: nothing was decided, and the
    /// sweep at the next start picks the work up.
    Closed,
}

fn review(reason: Reason) -> Outcome {
    Outcome::Review {
        reason,
        detail: None,
    }
}

/// The album's chosen edition. A busy database is asked again, up to
/// `tries` reads in all, after waits that grow from about a second to 30 s
/// with jitter: only this read is repeated, never the lookups before it.
/// Any other failure is never taken as no edition: the files wait and are
/// tried again.
async fn read_chosen(
    library: &dyn LandingLibrary,
    group: &str,
    tries: u32,
) -> Result<Option<String>, Outcome> {
    let pacing = Schedule::new(Duration::ZERO)
        .with_jitter(Duration::from_millis(500))
        .with_backoff(Duration::from_millis(500), Duration::from_secs(30));
    let mut rng = SplitMix64::new(SplitMix64::seed_from_time());
    let mut failures: u32 = 0;
    loop {
        match library.chosen_edition(group).await {
            Ok(chosen) => return Ok(chosen),
            Err(DbError::LaneClosed) => return Err(Outcome::Closed),
            Err(DbError::Busy { .. }) if failures.saturating_add(1) < tries => {
                failures = failures.saturating_add(1);
                tracing::info!(group, "drop import waits for a busy database");
                tokio::time::sleep(pacing.retry_delay(&mut rng, failures)).await;
            }
            Err(DbError::Busy { .. }) => return Err(Outcome::Busy),
            Err(error) => {
                return Err(Outcome::Unavailable(format!(
                    "the album's chosen edition cannot be read: {error}"
                )));
            }
        }
    }
}

/// Close enough to import without asking (Lidarr's `CloseAlbumMatch`).
fn close(found: &FoundRelease) -> bool {
    !found.scored.pairs.is_empty()
        && found.scored.names_agree
        && found.scored.conflicts.is_empty()
        && found.scored.library_distance() <= ACCEPT_ALBUM
}

/// The one release group every file's tags name, when they all agree.
fn tagged_group(landing: &Landing) -> Option<String> {
    let mut groups = landing.audio.iter().map(|file| {
        file.tag
            .musicbrainz_release_group_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_ascii_lowercase)
    });
    let first = groups.next()??;
    groups
        .all(|group| group.as_deref() == Some(first.as_str()))
        .then_some(first)
}

/// Album and artist to search with: the tags, else `Artist - Album` from
/// the folder name, else the folder name as the album. Empty when neither
/// names one.
pub(super) fn names(landing: &Landing, folder: &str) -> (String, String) {
    let common = |values: Vec<&str>| {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for value in values.into_iter().filter(|value| !value.is_empty()) {
            *counts.entry(value).or_default() += 1;
        }
        counts
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0)))
            .map(|(value, _)| value.to_owned())
    };
    let album = common(landing.audio.iter().map(album_tag).collect());
    let artist = common(
        landing
            .audio
            .iter()
            .map(|file| {
                file.tag
                    .album_artist
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(file.tag.artist.trim())
            })
            .collect(),
    );
    let from_folder = (folder != LOOSE_UNIT_NAME).then(|| match folder.split_once(" - ") {
        Some((artist, album)) => (album.trim().to_owned(), artist.trim().to_owned()),
        None => (folder.trim().to_owned(), String::new()),
    });
    let (folder_album, folder_artist) = from_folder.unwrap_or_default();
    (
        album.unwrap_or(folder_album),
        artist.unwrap_or(folder_artist),
    )
}

/// The release id every file's tags name, when they all name the same one
/// (or none names any).
fn tagged_release(landing: &Landing) -> Result<Option<String>, ()> {
    let mut releases = landing.audio.iter().map(|file| {
        file.tag
            .musicbrainz_release_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_ascii_lowercase)
    });
    let first = releases.next().flatten();
    if releases.all(|release| release == first) {
        Ok(first)
    } else {
        Err(())
    }
}

/// Whether files identification held for `reason` go in as a local-only
/// album: nothing found, or tags naming an album the files do not fit
/// while the library does not hold that album.
pub(super) async fn places_local(
    library: &dyn LandingLibrary,
    landing: &Landing,
    reason: Reason,
) -> bool {
    match reason {
        Reason::NoAlbumMatch => true,
        Reason::TagsDisagree => match tagged_group(landing) {
            Some(group) => {
                let owned = library.owned(&group, None).await;
                owned.release_tracks.is_empty() && owned.recordings.is_empty()
            }
            None => false,
        },
        _ => false,
    }
}

/// The local-only album a folder's files make, named the way the scan will
/// name them once placed: every file's album tag and album artist (else
/// its artist, as [`untagged_album_artist`] reads it) agree when folded,
/// or, when no file has an album tag, the folder is named
/// `Artist - Album`. The files must also agree on their release id, which
/// the scan groups by first. `Err` holds the files instead, with what
/// the person is told (`None` when nothing names the album).
pub(super) fn local_only(
    landing: &Landing,
    folder: &str,
) -> Result<LocalOnlyAlbum, Option<String>> {
    use droppedneedle_kernel::db::fold_text;
    use droppedneedle_library::scan::naming::untagged_album_artist;

    let names: Vec<(&str, &str)> = landing
        .audio
        .iter()
        .map(|file| {
            let artist = file
                .tag
                .album_artist
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| untagged_album_artist(file.tag.compilation, &file.tag.artist));
            (file.tag.album.trim(), artist)
        })
        .collect();
    let Some(&(first_album, first_artist)) = names.first() else {
        return Err(None);
    };
    let tagged = names.iter().filter(|(album, _)| !album.is_empty()).count();
    let (title, album_artist) = if tagged == 0 {
        match folder.split_once(" - ") {
            // The scan reads a tagged artist over the folder's.
            Some((artist, album))
                if folder != LOOSE_UNIT_NAME
                    && !artist.trim().is_empty()
                    && !album.trim().is_empty()
                    && names.iter().all(|(_, named)| {
                        named.is_empty() || fold_text(named) == fold_text(artist)
                    }) =>
            {
                (album.trim().to_owned(), artist.trim().to_owned())
            }
            _ => return Err(None),
        }
    } else {
        let agree = tagged == names.len()
            && names.iter().all(|(album, artist)| {
                fold_text(album) == fold_text(first_album)
                    && fold_text(artist) == fold_text(first_artist)
            });
        if !agree {
            let mut named: Vec<&str> = names
                .iter()
                .map(|(album, _)| *album)
                .filter(|album| !album.is_empty())
                .collect();
            named.sort_unstable();
            named.dedup();
            return Err((named.len() > 1).then(|| format!("The tags name {}.", named.join(", "))));
        }
        // A placeholder album tag names nothing, though the scan would
        // take it as the album's name.
        if first_artist.is_empty() || album_tag(&landing.audio[0]).is_empty() {
            return Err(None);
        }
        (first_album.to_owned(), first_artist.to_owned())
    };
    let tagged_release = tagged_release(landing).map_err(|()| None)?;
    Ok(LocalOnlyAlbum {
        title,
        album_artist,
        date: landing
            .audio
            .iter()
            .find_map(|file| file.tag.year)
            .map(|year| year.to_string()),
        tagged_group: tagged_group(landing),
        tagged_release,
    })
}

/// Explicit album-artist grouping key for splitting multi-album folders:
/// trimmed `album_artist`, falling back only to `Various Artists` when the
/// compilation flag is set, and otherwise empty. Never falls back to per-track
/// `artist`, so unmatched compilations lacking `ALBUMARTIST`/`TCMP=1` and
/// collaboration albums stay grouped intact instead of shattering.
pub(super) fn explicit_album_artist_from_tag(tag: &droppedneedle_library::tags::AudioTag) -> &str {
    tag.album_artist
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(if tag.compilation { VARIOUS_ARTISTS } else { "" })
}

fn explicit_album_artist(file: &LandedFile) -> &str {
    explicit_album_artist_from_tag(&file.tag)
}

/// Whether a folder matched as one album also holds a file of another: one
/// the release does not list, whose tags name another album title or (on a
/// non-compilation release) a distinct explicit album artist. Never splits a
/// matched folder whose matched tracks lack an album tag, so matched untagged
/// files cannot be stranded in held leftovers.
pub(super) fn holds_another_album(landing: &Landing, summary: &MatchSummary) -> bool {
    let Some(found) = summary.best() else {
        return false;
    };
    let has_paired_without_album =
        landing.audio.iter().enumerate().any(|(index, file)| {
            found.scored.pair_for(index).is_some() && album_tag(file).is_empty()
        });
    if has_paired_without_album {
        return false;
    }
    let title = strip_edition_words(&found.release.title);
    let release_artist = found.release.artist_text();
    let check_artist = !found.release.is_various_artists() && !is_various(&release_artist);
    landing.audio.iter().enumerate().any(|(index, file)| {
        let album = album_tag(file);
        if album.is_empty() || found.scored.pair_for(index).is_some() {
            return false;
        }
        if string_dist(&strip_edition_words(album), &title) > NAME_GATE {
            return true;
        }
        if check_artist {
            let file_artist = explicit_album_artist(file);
            if !file_artist.is_empty()
                && artist_dist(file_artist, &release_artist) > NAME_GATE
                && !artist_subset(file_artist, &release_artist)
            {
                return true;
            }
        }
        false
    })
}

/// Files of a folder split by the album their tags name.
pub(super) struct AlbumParts<'a> {
    /// Tagged album parts grouped by album title and explicit album artist
    /// (or compilation flag).
    pub(super) tagged: Vec<Vec<&'a Path>>,
    /// Untagged audio together with unreadable files and samples, when any.
    pub(super) rest: Option<Vec<&'a Path>>,
}

/// The files of a folder by the album their tags name, when they name
/// several: tagged album parts grouped by album title and explicit album
/// artist (or compilation flag), plus an optional leftover part for untagged
/// audio together with unreadable files and samples. `None` when the audio
/// files are one part already.
pub(super) fn parts_by_album(landing: &Landing) -> Option<AlbumParts<'_>> {
    use droppedneedle_kernel::db::fold_text;

    if landing.truncated {
        return None;
    }

    let mut albums: BTreeMap<(String, String), Vec<&Path>> = BTreeMap::new();
    let mut rest: Vec<&Path> = Vec::new();
    for file in &landing.audio {
        let album = fold_text(album_tag(file));
        if album.is_empty() {
            rest.push(&file.path);
        } else {
            let artist = fold_text(explicit_album_artist(file));
            albums.entry((album, artist)).or_default().push(&file.path);
        }
    }
    if albums.len() + usize::from(!rest.is_empty()) < 2 {
        return None;
    }
    rest.extend(landing.unreadable.iter().map(PathBuf::as_path));
    rest.extend(landing.samples.iter().map(PathBuf::as_path));
    let tagged: Vec<Vec<&Path>> = albums.into_values().collect();
    let rest = (!rest.is_empty()).then_some(rest);
    Some(AlbumParts { tagged, rest })
}

/// Identify one folder's files.
pub async fn identify(library: &dyn LandingLibrary, landing: &Landing, folder: &str) -> Outcome {
    let (album_title, artist_name) = names(landing, folder);
    let tagged = tagged_group(landing);
    let target = Target {
        artist_name,
        album_title,
        release_group_mbid: tagged.clone().unwrap_or_default(),
        ..Target::default()
    };
    let summary = find(library, &target, landing).await;
    if let MatchState::Unavailable(detail) = &summary.state {
        return Outcome::Unavailable(detail.clone());
    }
    if summary.best().is_some_and(close) {
        return chosen_edition(library, landing, summary, &target, UNTIL_FREE).await;
    }
    if tagged.is_some() {
        return Outcome::Review {
            reason: Reason::TagsDisagree,
            detail: summary
                .best()
                .map(|found| format!("The tags name {}.", found.release.title)),
        };
    }
    match by_fingerprint(library, landing, &target).await {
        Ok(Some(summary)) => chosen_edition(library, landing, summary, &target, UNTIL_FREE).await,
        Ok(None) => review(Reason::NoAlbumMatch),
        Err(FingerprintFailure::MusicBrainz(detail)) => Outcome::Unavailable(detail),
        Err(FingerprintFailure::AcoustId) => Outcome::AcoustidUnavailable,
    }
}

/// Why the fingerprint tier could not answer.
enum FingerprintFailure {
    AcoustId,
    MusicBrainz(String),
}

/// Files a person assigned to one release group: the library's edition of
/// it when it keeps one, else the group's closest edition, out of the
/// release the files' tags name (when it is of the group) and the
/// editions closest by track count. No closeness gate: the person's choice
/// of album is the authority.
pub async fn assigned(
    library: &dyn LandingLibrary,
    landing: &Landing,
    release_group_mbid: &str,
) -> Outcome {
    let group = release_group_mbid.trim().to_ascii_lowercase();
    let chosen = match read_chosen(library, &group, PERSON_TRIES).await {
        Ok(chosen) => chosen,
        Err(outcome) => return outcome,
    };
    let edition_mode = if chosen.is_some() {
        crate::edition::EditionMode::Pinned
    } else {
        crate::edition::EditionMode::AnyOfGroup
    };
    let mut target = Target {
        release_group_mbid: group.clone(),
        release_mbid: chosen,
        edition_mode,
        ..Target::default()
    };
    let local = local_album(&landing.audio, &target);
    let mut releases: Vec<Release> = Vec::new();
    if let Some(pin) = target.release_mbid.clone() {
        match library.release(&pin, PERSON).await {
            Ok(Some(release)) => releases.push(release),
            Ok(None) => {
                target.release_mbid = None;
                target.edition_mode = crate::edition::EditionMode::AnyOfGroup;
            }
            Err(error) => return Outcome::Unavailable(error.0),
        }
    }
    if releases.is_empty()
        && let Some(tagged) = local.tagged_release()
    {
        match library.release(&tagged, PERSON).await {
            Ok(Some(release)) if release.release_group_id.eq_ignore_ascii_case(&group) => {
                releases.push(release);
            }
            Ok(_) => {}
            Err(error) => return Outcome::Unavailable(error.0),
        }
    }
    if target.release_mbid.is_none() {
        let mut hits = match library.group_releases(&group, PERSON).await {
            Ok(hits) => hits,
            Err(error) => return Outcome::Unavailable(error.0),
        };
        let files = landing.audio.len();
        hits.sort_by_key(|hit| {
            hit.track_count
                .map_or(usize::MAX, |count| (count as usize).abs_diff(files))
        });
        hits.retain(|hit| !releases.iter().any(|known| known.answers_to(&hit.id)));
        for hit in hits.iter().take(FETCH) {
            match library.release(&hit.id, PERSON).await {
                Ok(Some(release)) if release.release_group_id.eq_ignore_ascii_case(&group) => {
                    releases.push(release);
                }
                Ok(_) => {}
                Err(error) => return Outcome::Unavailable(error.0),
            }
        }
    }
    let aliases = match merged_recordings(library, &local, &releases, PERSON).await {
        Ok(aliases) => aliases,
        Err(detail) => return Outcome::Unavailable(detail),
    };
    let mut summary = choose(&local, releases, &aliases, &target);
    if summary.best().is_none() {
        return review(Reason::AlbumNotFound);
    }
    summary.owned = library.owned(&group, None).await;
    Outcome::Matched(Box::new(summary))
}

/// The third tier: releases the audio is heard on, voted by file.
async fn by_fingerprint(
    library: &dyn LandingLibrary,
    landing: &Landing,
    target: &Target,
) -> Result<Option<MatchSummary>, FingerprintFailure> {
    let files: Vec<(String, std::path::PathBuf)> = landing
        .audio
        .iter()
        .enumerate()
        .map(|(index, file)| (index.to_string(), file.path.clone()))
        .collect();
    let heard = library
        .fingerprint_releases(files, RequestPriority::BackgroundSync)
        .await
        .map_err(|_| FingerprintFailure::AcoustId)?;
    if heard.is_empty() {
        return Ok(None);
    }
    let mut votes: HashMap<String, usize> = HashMap::new();
    for releases in heard.values() {
        for release in releases {
            *votes.entry(release.clone()).or_default() += 1;
        }
    }
    let mut ranked: Vec<(String, usize)> = votes.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let mut releases = Vec::new();
    for (id, _) in ranked.into_iter().take(FETCH) {
        if let Some(release) = library
            .release(&id, RequestPriority::BackgroundSync)
            .await
            .map_err(|error| FingerprintFailure::MusicBrainz(error.0))?
        {
            releases.push(release);
        }
    }
    let local = local_album(&landing.audio, target);
    let aliases = merged_recordings(library, &local, &releases, RequestPriority::BackgroundSync)
        .await
        .map_err(FingerprintFailure::MusicBrainz)?;
    let summary = choose(&local, releases, &aliases, target);
    Ok(summary.best().is_some_and(close).then_some(summary))
}

/// Honour the edition the library keeps for the matched album, and note
/// what the library already holds of it.
async fn chosen_edition(
    library: &dyn LandingLibrary,
    landing: &Landing,
    mut summary: MatchSummary,
    target: &Target,
    tries: u32,
) -> Outcome {
    let Some(found) = summary.best() else {
        return review(Reason::NoAlbumMatch);
    };
    let group = found.release.release_group_id.to_ascii_lowercase();
    let chosen = match read_chosen(library, &group, tries).await {
        Ok(chosen) => chosen,
        Err(outcome) => return outcome,
    };
    if let Some(pin) = chosen
        && !found.release.answers_to(&pin)
    {
        let pinned = Target {
            release_group_mbid: group.clone(),
            release_mbid: Some(pin),
            edition_mode: crate::edition::EditionMode::Pinned,
            ..target.clone()
        };
        let again = find(library, &pinned, landing).await;
        if let MatchState::Unavailable(detail) = &again.state {
            return Outcome::Unavailable(detail.clone());
        }
        if !again.best().is_some_and(close) {
            return Outcome::Review {
                reason: Reason::NotChosenEdition,
                detail: Some(format!(
                    "They look like {} by {}.",
                    found.release.title,
                    found.release.artist_text()
                )),
            };
        }
        summary = again;
    }
    summary.owned = library.owned(&group, None).await;
    Outcome::Matched(Box::new(summary))
}

#[cfg(test)]
mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;

    use droppedneedle_kernel::db::DbError;
    use droppedneedle_library::identify::sources::{HeardFiles, ReleaseHit, SourceError};
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};
    use droppedneedle_library::tags::read::HeaderInfo;
    use droppedneedle_library::tags::{AudioFormat, AudioTag};
    use droppedneedle_providers::RequestPriority;
    use futures_util::future::BoxFuture;

    use super::{Outcome, identify};
    use crate::landing::ports::{
        ImportFailure, ImportReceipt, ImportRequest, LandingLibrary, OwnedCopy, OwnedTracks,
        VersionRow,
    };
    use crate::landing::probe::{LandedFile, Landing};
    use crate::reason::Reason;

    struct FakeLibrary {
        chosen: Option<String>,
        releases: HashMap<String, Release>,
    }

    impl LandingLibrary for FakeLibrary {
        fn search<'a>(
            &'a self,
            _title: &'a str,
            _artist: &'a str,
            _priority: RequestPriority,
        ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn release<'a>(
            &'a self,
            mbid: &'a str,
            _priority: RequestPriority,
        ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
            let found = self.releases.get(&mbid.to_ascii_lowercase()).cloned();
            Box::pin(async move { Ok(found) })
        }

        fn canonical_recording<'a>(
            &'a self,
            _mbid: &'a str,
            _priority: RequestPriority,
        ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
            Box::pin(async { Ok(None) })
        }

        fn chosen_edition<'a>(
            &'a self,
            _release_group_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Option<String>, DbError>> {
            let chosen = self.chosen.clone();
            Box::pin(async move { Ok(chosen) })
        }

        fn owned<'a>(
            &'a self,
            _release_group_mbid: &'a str,
            _album: Option<&'a str>,
        ) -> BoxFuture<'a, OwnedTracks> {
            Box::pin(async { OwnedTracks::default() })
        }

        fn held_tier<'a>(
            &'a self,
            _release_group_mbid: &'a str,
            _album: Option<&'a str>,
        ) -> BoxFuture<'a, Option<String>> {
            Box::pin(async { None })
        }

        fn owned_copies<'a>(
            &'a self,
            _release_group_mbid: &'a str,
            _album: Option<&'a str>,
            _release_mbid: &'a str,
            _release_track_mbid: &'a str,
            _recording_mbid: &'a str,
        ) -> BoxFuture<'a, Result<Vec<OwnedCopy>, DbError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn version_row<'a>(
            &'a self,
            _track_id: &'a str,
            _planned: &'a crate::downloads::plan::PlannedAlbum,
            _release: &'a Release,
        ) -> BoxFuture<'a, Result<Option<VersionRow>, DbError>> {
            Box::pin(async { Ok(None) })
        }

        fn fingerprints(
            &self,
            _files: Vec<(String, PathBuf)>,
            _priority: RequestPriority,
        ) -> BoxFuture<'_, HeardFiles> {
            Box::pin(async { Ok(HashMap::new()) })
        }

        fn library_dirs(&self) -> Vec<PathBuf> {
            Vec::new()
        }

        fn import(
            &self,
            _request: ImportRequest,
        ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
            Box::pin(async { Err(ImportFailure::LocalFault("unused".to_owned())) })
        }

        fn publish_settled<'a>(&'a self, _task_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
            Box::pin(async { Ok(true) })
        }

        fn placed_sources<'a>(
            &'a self,
            _staging: &'a str,
        ) -> BoxFuture<'a, Result<Option<HashSet<String>>, crate::landing::ports::JournalReadError>>
        {
            Box::pin(async { Ok(None) })
        }
    }

    fn make_release(id: &str, group: &str, tracks: &[(&str, &str, u64)]) -> Release {
        Release {
            id: id.to_owned(),
            release_group_id: group.to_owned(),
            title: "Rumours".to_owned(),
            artists: vec![CreditedArtist {
                id: "11111111-1111-4111-8111-111111111111".to_owned(),
                name: "Fleetwood Mac".to_owned(),
                sort_name: Some("Fleetwood Mac".to_owned()),
                join: String::new(),
                disambiguation: None,
            }],
            status: Some("Official".to_owned()),
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: tracks.len() as u32,
            }],
            tracks: tracks
                .iter()
                .enumerate()
                .map(|(i, (rec, title, len_ms))| ReleaseTrack {
                    id: format!("rt-{id}-{}", i + 1),
                    recording_id: (*rec).to_owned(),
                    title: (*title).to_owned(),
                    artists: Vec::new(),
                    disc: 1,
                    position: (i + 1) as u32,
                    absolute_position: (i + 1) as u32,
                    length_ms: Some(*len_ms),
                    isrcs: Vec::new(),
                    genres: Vec::new(),
                })
                .collect(),
            ..Release::default()
        }
    }

    #[tokio::test]
    async fn chosen_edition_enforces_pin_when_dropped_files_fit_sibling_release() {
        const GROUP: &str = "22222222-2222-4222-8222-222222222222";
        const CHOSEN: &str = "33333333-3333-4333-8333-333333333333";
        const SIBLING: &str = "44444444-4444-4444-8444-444444444444";

        let rel_chosen = make_release(
            CHOSEN,
            GROUP,
            &[
                ("rec-chosen-1", "Second Hand News", 163_000),
                ("rec-chosen-2", "Dreams", 254_000),
            ],
        );
        let rel_sibling = make_release(
            SIBLING,
            GROUP,
            &[
                ("rec-sib-1", "Silver Springs Live", 340_000),
                ("rec-sib-2", "Gold Dust Woman Acoustic", 360_000),
            ],
        );
        let library = FakeLibrary {
            chosen: Some(CHOSEN.to_owned()),
            releases: HashMap::from([
                (CHOSEN.to_owned(), rel_chosen),
                (SIBLING.to_owned(), rel_sibling),
            ]),
        };
        let landed = |idx: u32, title: &str, rec: &str, secs: f64| LandedFile {
            path: PathBuf::from(format!("/drop/Rumours/{idx:02} {title}.flac")),
            format: AudioFormat::Flac,
            size_bytes: 20_000_000,
            tag: AudioTag {
                title: title.to_owned(),
                artist: "Fleetwood Mac".to_owned(),
                album_artist: Some("Fleetwood Mac".to_owned()),
                album: "Rumours".to_owned(),
                track_number: idx,
                disc_number: 1,
                musicbrainz_release_group_id: Some(GROUP.to_owned()),
                musicbrainz_release_id: Some(SIBLING.to_owned()),
                musicbrainz_recording_id: Some(rec.to_owned()),
                ..AudioTag::default()
            },
            header: HeaderInfo {
                duration_seconds: Some(secs),
                bit_depth: Some(16),
                sample_rate: Some(44_100),
                ..HeaderInfo::default()
            },
        };
        let landing = Landing {
            audio: vec![
                landed(1, "Silver Springs Live", "rec-sib-1", 340.0),
                landed(2, "Gold Dust Woman Acoustic", "rec-sib-2", 360.0),
            ],
            ..Landing::default()
        };

        let outcome = identify(&library, &landing, "Fleetwood Mac - Rumours").await;
        assert!(
            matches!(
                outcome,
                Outcome::Review {
                    reason: Reason::NotChosenEdition,
                    ..
                }
            ),
            "dropped files matching a non-chosen sibling release must review as NotChosenEdition, got {outcome:?}"
        );
    }

    #[test]
    fn holds_another_album_guards_va_collabs_and_untagged_matched_tracks() {
        use super::holds_another_album;
        use crate::landing::matching::{FoundRelease, MatchState, MatchSummary, SiblingCheck};
        use droppedneedle_library::matching::distance::Distance;
        use droppedneedle_library::matching::model::VARIOUS_ARTISTS_MBID;
        use droppedneedle_library::matching::score::{ReleaseMatch, Support, TrackPair};

        let make_file =
            |idx: u32, album: &str, artist: &str, album_artist: Option<&str>| LandedFile {
                path: PathBuf::from(format!("/import/Mixed/{idx:02}.flac")),
                format: AudioFormat::Flac,
                size_bytes: 1_000_000,
                tag: AudioTag {
                    title: format!("Track {idx}"),
                    artist: artist.to_owned(),
                    album_artist: album_artist.map(str::to_owned),
                    album: album.to_owned(),
                    track_number: idx,
                    disc_number: 1,
                    ..AudioTag::default()
                },
                header: HeaderInfo::default(),
            };

        let summary_for = |release: Release, paired: &[usize]| -> MatchSummary {
            let pairs = paired
                .iter()
                .enumerate()
                .map(|(track, &local)| TrackPair {
                    local,
                    track,
                    distance: 0.0,
                    support: Support::Description,
                })
                .collect();
            let scored = ReleaseMatch {
                distance: Distance::default(),
                pairs,
                unmatched: Vec::new(),
                missing: Vec::new(),
                conflicts: Vec::new(),
                names_agree: true,
                disputed: Vec::new(),
                overruled: Vec::new(),
            };
            MatchSummary {
                state: MatchState::Matched,
                found: Some(FoundRelease { release, scored }),
                considered: Vec::new(),
                owned: OwnedTracks::default(),
                album_copies: HashMap::new(),
                set_aside: HashMap::new(),
                other_album: None,
                preferred_group: None,
                sibling_check: SiblingCheck::None,
                single_from_parent: None,
            }
        };

        let base_release = make_release(
            "rel-1",
            "grp-1",
            &[("rec-1", "Track 1", 180_000), ("rec-2", "Track 2", 180_000)],
        );

        // Same title + distinct explicit ALBUMARTIST on non-VA release MUST trigger split.
        let distinct_aa = Landing {
            audio: vec![
                make_file(1, "Rumours", "Fleetwood Mac", Some("Fleetwood Mac")),
                make_file(2, "Rumours", "Other Band", Some("Other Band")),
            ],
            ..Landing::default()
        };
        assert!(
            holds_another_album(&distinct_aa, &summary_for(base_release.clone(), &[0])),
            "unpaired file with same album title but distinct explicit album artist must split"
        );

        // Collaboration bonus track ("Fleetwood Mac & Guest") must NOT trigger split.
        let collab_bonus = Landing {
            audio: vec![
                make_file(1, "Rumours", "Fleetwood Mac", Some("Fleetwood Mac")),
                make_file(
                    2,
                    "Rumours",
                    "Fleetwood Mac & Guest",
                    Some("Fleetwood Mac & Guest"),
                ),
            ],
            ..Landing::default()
        };
        assert!(
            !holds_another_album(&collab_bonus, &summary_for(base_release.clone(), &[0])),
            "collaboration bonus track must not split matched album"
        );

        // Various Artists release must NOT split on per-track/bonus album artist.
        let mut va_release = base_release.clone();
        va_release.artists = vec![CreditedArtist {
            id: VARIOUS_ARTISTS_MBID.to_owned(),
            name: "Various Artists".to_owned(),
            sort_name: Some("Various Artists".to_owned()),
            join: String::new(),
            disambiguation: None,
        }];
        assert!(
            !holds_another_album(&distinct_aa, &summary_for(va_release, &[0])),
            "Various Artists release must not split on differing bonus artist"
        );

        // Matched tracks lacking an album tag must NOT split (prevents matched
        // untagged files from falling into held rest).
        let untagged_matched = Landing {
            audio: vec![
                make_file(1, "", "Fleetwood Mac", Some("Fleetwood Mac")),
                make_file(2, "Other Album", "Other Band", Some("Other Band")),
            ],
            ..Landing::default()
        };
        assert!(
            !holds_another_album(&untagged_matched, &summary_for(base_release, &[0])),
            "matched folder with untagged matched tracks must not split"
        );
    }

    #[test]
    fn parts_by_album_guards_unreadable_samples_and_compilations() {
        use super::parts_by_album;

        let make_file = |name: &str,
                         album: &str,
                         artist: &str,
                         album_artist: Option<&str>,
                         compilation: bool| {
            LandedFile {
                path: PathBuf::from(format!("/import/Folder/{name}")),
                format: AudioFormat::Flac,
                size_bytes: 1_000_000,
                tag: AudioTag {
                    title: name.to_owned(),
                    artist: artist.to_owned(),
                    album_artist: album_artist.map(str::to_owned),
                    album: album.to_owned(),
                    compilation,
                    track_number: 1,
                    disc_number: 1,
                    ..AudioTag::default()
                },
                header: HeaderInfo::default(),
            }
        };

        // Single album + unreadable + sample must NOT spuriously split.
        let one_with_junk = Landing {
            audio: vec![make_file(
                "01.flac",
                "Dummy",
                "Portishead",
                Some("Portishead"),
                false,
            )],
            unreadable: vec![PathBuf::from("/import/Folder/broken.flac")],
            samples: vec![PathBuf::from("/import/Folder/sample.flac")],
            ..Landing::default()
        };
        assert!(
            parts_by_album(&one_with_junk).is_none(),
            "1-album folder with unreadable/sample must not split"
        );

        // Two albums + unreadable + sample splits into 2 tagged parts + rest carrying junk.
        let two_with_junk = Landing {
            audio: vec![
                make_file("01.flac", "Alpha", "Portishead", Some("Portishead"), false),
                make_file("02.flac", "Beta", "Portishead", Some("Portishead"), false),
            ],
            unreadable: vec![PathBuf::from("/import/Folder/broken.flac")],
            samples: vec![PathBuf::from("/import/Folder/sample.flac")],
            ..Landing::default()
        };
        let parts = parts_by_album(&two_with_junk).expect("2-album folder splits");
        assert_eq!(parts.tagged.len(), 2);
        assert_eq!(
            parts
                .rest
                .expect("rest retains unreadable and samples")
                .len(),
            2
        );

        // Unmatched compilation lacking ALBUMARTIST/TCMP=1 stays intact (None).
        let unmatched_comp = Landing {
            audio: vec![
                make_file("01.flac", "Summer Hits", "Singer A", None, false),
                make_file("02.flac", "Summer Hits", "Singer B", None, false),
            ],
            ..Landing::default()
        };
        assert!(
            parts_by_album(&unmatched_comp).is_none(),
            "unmatched compilation without album_artist/compilation flag must not shatter"
        );

        // Same title where one has compilation=true and another has explicit album_artist splits.
        let comp_vs_solo = Landing {
            audio: vec![
                make_file("01.flac", "Hits", "Singer A", None, true),
                make_file("02.flac", "Hits", "Solo Band", Some("Solo Band"), false),
            ],
            ..Landing::default()
        };
        let parts =
            parts_by_album(&comp_vs_solo).expect("compilation vs explicit album_artist splits");
        assert_eq!(parts.tagged.len(), 2);
        assert!(parts.rest.is_none());

        // Truncated probes (>MAX_FILES) must not split so unprobed paths are never dropped.
        let truncated_multi = Landing {
            truncated: true,
            ..comp_vs_solo
        };
        assert!(
            parts_by_album(&truncated_multi).is_none(),
            "truncated landing must not split"
        );
    }
}
