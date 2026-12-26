//! What one download task fetches: the release, its tracklist, and the
//! positions wanted from it.
//!
//! An album task fetches its chosen edition (see [`crate::edition`]);
//! its tracklist comes from MusicBrainz once and is kept in the task's
//! plan, so every source ranks candidates against it and the landing
//! verifies against the same release.
//!
//! A single-track task is fetched the way a person would search by hand:
//! the recording is resolved to an album ([`choose`]: the library's
//! edition of an album that carries it, else the release it was requested
//! from, else the best official release), the album is searched for, and
//! only the wanted track is taken from the best album folder. Lone-track
//! shares are a last resort, with the reason logged. The resolution is
//! written to the task row and its plan once, and every later attempt
//! reuses it.

pub mod choose;
pub mod lookup;
pub mod reasons;
pub mod releases;
pub mod soulseek;

use std::collections::HashMap;
use std::sync::Arc;

use droppedneedle_library::matching::decide::COMPLETE_TRACK;
use droppedneedle_library::matching::model::is_video_format;
use droppedneedle_library::matching::score::{NAME_GATE, SAME_MASTER_SECS};
use droppedneedle_library::matching::strings::{artist_dist, artist_subset, string_dist};

use self::lookup::{AlbumLookup, AlbumRelease, ReleaseCandidate};
use self::reasons::TrackReason;
use super::downloads::journal::Journal;
use super::downloads::plan::{ExpectedTrack, TaskPlan, TrackAlbum, TrackPosition};
use super::downloads::store::{TaskDetails, TaskRow, TrackAlbumColumns};
use super::edition::{ChosenEdition, EditionBasis, EditionMode, chosen_edition, library_holds};
use super::requests::ledger::{RequestRecord, WantedWatch};
use crate::dispatch::DispatchOrigin;
use crate::usenet::policy::QualityTier;
use droppedneedle_catalog::metadata::Catalog;
use droppedneedle_catalog::metadata::error::CatalogError;
use droppedneedle_providers::RequestPriority;

/// Release lookups tried for one recording before giving up on an album.
const MAX_RELEASES_TRIED: usize = 4;

/// Recordings heard in one loose song whose releases are read, at most.
const MAX_RECORDINGS_HEARD: usize = 3;

/// The single track a track task wants.
#[derive(Debug, Clone, PartialEq)]
pub struct TrackWant {
    /// Track artist.
    pub artist: String,
    /// Track title.
    pub title: String,
    /// Canonical length in seconds, when known.
    pub duration_seconds: Option<f64>,
    /// Why no album could be searched for, when none could.
    pub no_album: Option<TrackReason>,
}

/// What to search for and how to judge the results.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchTarget {
    /// Album artist to search with.
    pub artist: String,
    /// Album title to search for; empty when the track has no album.
    pub album_title: String,
    /// Release-group MBID of the album being searched, when known.
    pub release_group_mbid: String,
    /// Album year.
    pub year: Option<i32>,
    /// The release's audio tracks (empty when no release is known).
    pub tracklist: Vec<ExpectedTrack>,
    /// The release's barcode, when it has one and the plan kept it.
    pub barcode: Option<String>,
    /// Positions to fetch (empty for a whole album).
    pub wanted: Vec<TrackPosition>,
    /// Set for a single-track task.
    pub track: Option<TrackWant>,
    /// Whether this target accepts any edition in the group or is pinned to one release.
    pub edition_mode: EditionMode,
    /// MusicBrainz did not answer just now for the release's tracklist, or
    /// for the album page's edition of an album no edition was asked for,
    /// so candidates are judged on file counts. False when it answered,
    /// even that it knows no such release or edition.
    pub tracklist_unread: bool,
    /// Whether this target is upgrading an existing library copy.
    pub is_upgrade: bool,
    /// Worst quality tier currently held in the library for this release group,
    /// when upgrading.
    pub held_tier: Option<QualityTier>,
}

impl SearchTarget {
    /// Whether an album can be searched for.
    pub fn has_album(&self) -> bool {
        !self.album_title.trim().is_empty()
    }
}

/// Why a target could not be worked out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetError {
    /// Try later: MusicBrainz is down.
    Unavailable(TrackReason),
    /// Our side failed: the journal, or a plan that does not read.
    LocalFault(String),
}

/// A song no album names, as its tags and header give it.
#[derive(Debug, Clone, Copy)]
pub struct LooseSong<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    /// Its length when it was measured, never an estimate.
    pub seconds: Option<f64>,
}

impl LooseSong<'_> {
    /// Whether `release` is by the song's artist and lists one of the
    /// recordings `heard` in it under its title and at its length.
    fn is_on(&self, release: &AlbumRelease, heard: &[String]) -> bool {
        (artist_dist(self.artist, &release.artist) <= NAME_GATE
            || artist_subset(self.artist, &release.artist))
            && release.tracks.iter().any(|track| {
                heard.contains(&track.recording_mbid)
                    && string_dist(self.title, &track.title) <= COMPLETE_TRACK
                    && track.duration_seconds.is_none_or(|expected| {
                        self.seconds
                            .is_some_and(|seconds| (seconds - expected).abs() <= SAME_MASTER_SECS)
                    })
            })
    }
}

/// The album a loose song belongs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SongAlbum {
    pub release_group_mbid: String,
    pub title: String,
    /// The credited album artist.
    pub artist: String,
}

/// The album page's edition could not be read.
struct EditionUnread;

/// The album one target is for.
struct AlbumAsk<'a> {
    artist: &'a str,
    title: &'a str,
    /// Release-group MBID.
    group: &'a str,
    origin: DispatchOrigin,
    /// The task whose plan keeps what MusicBrainz answers, when one may.
    keep_on: Option<&'a str>,
}

/// Works out and remembers each task's target.
pub struct Targets {
    journal: Arc<Journal>,
    /// MusicBrainz reads.
    lookup: Arc<dyn AlbumLookup>,
    /// The album page's edition, preferred for an album no person picked
    /// an edition for.
    catalog: Catalog,
}

impl Targets {
    /// Targets over the shared journal, reading MusicBrainz through
    /// `lookup` and the album page's edition through `catalog`.
    pub fn new(journal: Arc<Journal>, lookup: Arc<dyn AlbumLookup>, catalog: Catalog) -> Self {
        Self {
            journal,
            lookup,
            catalog,
        }
    }

    /// The edition the album page shows for `group`, when only the
    /// server's edition preferences chose it: what a download no person
    /// picked an edition for prefers. `None` while the library holds the
    /// group (its copy decides, even one that names no release), while the
    /// preferences do not read, or when the lookup fails (logged; the next
    /// search asks again). MusicBrainz is asked at `priority`.
    pub async fn preferred_edition(
        &self,
        group: &str,
        priority: RequestPriority,
    ) -> Option<String> {
        self.album_page_edition(group, priority)
            .await
            .ok()
            .flatten()
    }

    /// [`Self::preferred_edition`], with a failed read of the album page's
    /// edition (logged) told apart from no preferred edition.
    async fn album_page_edition(
        &self,
        group: &str,
        priority: RequestPriority,
    ) -> Result<Option<String>, EditionUnread> {
        let group = group.trim().to_ascii_lowercase();
        if group.is_empty() {
            return Ok(None);
        }
        match library_holds(self.journal.db().db(), &group).await {
            Ok(false) => {}
            Ok(true) => return Ok(None),
            Err(error) => {
                tracing::warn!(release_group_mbid = %group, %error, "library holdings unreadable; no preferred edition");
                return Ok(None);
            }
        }
        match self.catalog.request_edition(&group, priority).await {
            Ok(edition) => Ok(edition.map(|mbid| mbid.trim().to_ascii_lowercase())),
            Err(error) => {
                tracing::warn!(release_group_mbid = %group, %error, "album page edition unavailable; no preferred edition");
                Err(EditionUnread)
            }
        }
    }

    /// The editions MusicBrainz lists for `group`, each with its track
    /// count across all media, in the album page's preference order. Empty when
    /// MusicBrainz does not know the group. Read from the catalog, asked at
    /// background priority for what its cache does not hold.
    pub async fn group_editions(&self, group: &str) -> Result<Vec<(String, usize)>, CatalogError> {
        self.group_editions_at(group, RequestPriority::BackgroundSync)
            .await
    }

    /// [`Self::group_editions`] asking MusicBrainz at `priority` on cache miss.
    pub async fn group_editions_at(
        &self,
        group: &str,
        priority: RequestPriority,
    ) -> Result<Vec<(String, usize)>, CatalogError> {
        match self.catalog.album_editions_at(group, priority).await {
            Ok(editions) => Ok(editions
                .items
                .into_iter()
                .map(|edition| {
                    let count = usize::try_from(edition.track_count).unwrap_or(usize::MAX);
                    (edition.release_mbid.to_ascii_lowercase(), count)
                })
                .collect()),
            Err(CatalogError::NotFound) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    /// One edition's audio tracklist already held in the catalog cache; never
    /// dials out.
    pub async fn cached_catalog_tracklist(&self, release_mbid: &str) -> Option<Vec<ExpectedTrack>> {
        let info = self.catalog.cached_edition_tracks(release_mbid).await?;
        Some(catalog_tracks_to_expected(info.tracks))
    }

    /// One edition's audio tracklist as the catalog reads it, to judge a
    /// folder against: `None` when MusicBrainz does not know the release.
    /// Asks MusicBrainz at `priority` for what the cache does not hold.
    pub async fn catalog_tracklist_at(
        &self,
        release_mbid: &str,
        priority: RequestPriority,
    ) -> Result<Option<Vec<ExpectedTrack>>, CatalogError> {
        let tracks = match self.catalog.edition_tracks_at(release_mbid, priority).await {
            Ok(info) => info.tracks,
            Err(CatalogError::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(Some(catalog_tracks_to_expected(tracks)))
    }

    /// The task's target, resolved now or read back from its plan. A plan
    /// that does not read is a local fault: the task waits, never runs
    /// without it.
    pub async fn target(&self, task: &TaskRow) -> Result<SearchTarget, TargetError> {
        let (details, mut plan) = {
            let task_id = task.id.clone();
            self.journal
                .read("downloads.target.details", move |store| {
                    Ok((store.task_details(&task_id)?, store.task_plan(&task_id)?))
                })
                .await
                .map_err(|error| {
                    tracing::warn!(task_id = %task.id, %error, "task details or plan unreadable");
                    TargetError::LocalFault(error.to_string())
                })?
        };
        if task.download_type == "track" {
            self.track_target(task, &details, &plan).await
        } else {
            let ask = AlbumAsk {
                artist: &task.artist_name,
                title: &task.album_title,
                group: &task.release_group_mbid,
                origin: task.origin,
                keep_on: Some(&task.id),
            };
            Ok(self.album_target(&ask, &details, &mut plan).await)
        }
    }

    /// What the download a find for `watch` would start searches for, and
    /// its plan. `request` names the edition, when a person chose one, and
    /// the album's last download. The tracklist that download kept stands
    /// for as long as it belongs to the same ask, so a check reads nothing
    /// from MusicBrainz; a download that kept none gets what is read here.
    pub async fn watched(
        &self,
        watch: &WantedWatch,
        request: Option<&RequestRecord>,
    ) -> (SearchTarget, TaskPlan) {
        let release = request
            .and_then(|request| request.release_mbid.as_deref())
            .map(|release| release.trim().to_ascii_lowercase())
            .filter(|release| !release.is_empty());
        let edition_mode = match release {
            Some(_) => EditionMode::Pinned,
            None => EditionMode::AnyOfGroup,
        };
        let mut last = None;
        if let Some(task_id) = request.and_then(|request| request.task_id.as_deref()) {
            let id = task_id.to_owned();
            match self
                .journal
                .read("downloads.target.last_plan", move |store| {
                    let mut plan = store.task_plan(&id)?;
                    // A download carried from v2 names its release on the
                    // row alone.
                    if plan.release_mbid.is_none() {
                        plan.release_mbid = store.task_details(&id)?.release_mbid;
                    }
                    Ok(plan)
                })
                .await
            {
                Ok(plan) => last = Some((task_id, plan)),
                Err(error) => {
                    tracing::warn!(task_id, %error, "wanted check: the last download's plan does not read; asking MusicBrainz");
                }
            }
        }
        let last = last.filter(|(_, plan)| match release.as_deref() {
            Some(release) => plan.is_for(release),
            None => plan.edition_mode(None) == EditionMode::AnyOfGroup,
        });
        let ask = AlbumAsk {
            artist: &watch.artist_name,
            title: &watch.album_title,
            group: &watch.key,
            origin: DispatchOrigin::Wanted,
            keep_on: last.as_ref().map(|(task_id, _)| *task_id),
        };
        let details = TaskDetails {
            release_mbid: release.clone(),
            ..TaskDetails::default()
        };
        let kept = last.map(|(_, plan)| plan).unwrap_or_default();
        let mut plan = TaskPlan {
            release_mbid: kept.release_mbid.or(release),
            redirected_from: kept.redirected_from,
            expected_tracks: kept.expected_tracks,
            barcode: kept.barcode,
            release_preferred: edition_mode == EditionMode::AnyOfGroup,
            edition_mode: Some(edition_mode),
            ..TaskPlan::default()
        };
        let target = self.album_target(&ask, &details, &mut plan).await;
        (target, plan)
    }

    /// When a release group first came out, as MusicBrainz dates it.
    /// `None` when MusicBrainz does not know or date the group, or the
    /// lookup failed (logged); nothing is guessed.
    pub async fn first_release_date(&self, release_group_mbid: &str) -> Option<String> {
        match self.lookup.first_release_date(release_group_mbid).await {
            Ok(date) => date,
            Err(error) => {
                tracing::warn!(release_group_mbid, %error, "release group date unavailable");
                None
            }
        }
    }

    /// One edition's audio tracklist and barcode, for ranking a manual
    /// search. Empty and `None` when MusicBrainz is down or does not know
    /// the release; folders are then judged on their file counts.
    pub async fn edition_tracklist(
        &self,
        release_mbid: &str,
    ) -> (Vec<ExpectedTrack>, Option<String>) {
        match self.lookup.release(release_mbid).await {
            Ok(Some(found)) => (expected_tracks(&found), found.barcode),
            Ok(None) => {
                tracing::warn!(
                    release_mbid,
                    "MusicBrainz does not know the searched edition"
                );
                (Vec::new(), None)
            }
            Err(error) => {
                tracing::warn!(release_mbid, %error, "edition tracklist unavailable for a manual search");
                (Vec::new(), None)
            }
        }
    }

    /// Log that a track came from a lone-track share, and why.
    pub fn record_lone_track(&self, task: &TaskRow, reason: TrackReason) {
        tracing::info!(
            task_id = %task.id,
            code = reason.code(),
            "single track taken from a lone-track share: {}",
            reason.message()
        );
    }

    /// The target of an album ask. A tracklist read from MusicBrainz joins
    /// `plan`, and is kept on the ask's task.
    async fn album_target(
        &self,
        ask: &AlbumAsk<'_>,
        details: &TaskDetails,
        plan: &mut TaskPlan,
    ) -> SearchTarget {
        let is_upgrade = ask.origin == DispatchOrigin::Upgrade;
        let mut release = details
            .release_mbid
            .clone()
            .or_else(|| plan.release_mbid.clone())
            .map(|mbid| mbid.trim().to_ascii_lowercase())
            .filter(|mbid| !mbid.is_empty());
        // With no edition asked for, the album page's edition is preferred
        // (never for an upgrade or a copy's missing tracks).
        let mut preferred = false;
        // MusicBrainz did not answer: no tracklist could be read.
        let mut tracklist_unread = false;
        if release.is_none() && plan.planned_album.is_none() && !is_upgrade {
            match self
                .album_page_edition(ask.group, RequestPriority::BackgroundSync)
                .await
            {
                Ok(Some(edition)) => {
                    release = Some(edition);
                    preferred = true;
                }
                Ok(None) => {}
                Err(EditionUnread) => tracklist_unread = true,
            }
        }
        let same_release = release
            .as_deref()
            .is_some_and(|release| plan.is_for(release));
        let edition_mode = if preferred {
            EditionMode::AnyOfGroup
        } else {
            plan.edition_mode(details.release_mbid.as_deref())
        };
        let (mut tracklist, mut barcode) = if same_release {
            (plan.expected_tracks.clone(), plan.barcode.clone())
        } else {
            (Vec::new(), None)
        };
        // "Get missing tracks" asks for some positions of the edition only.
        let wanted = if same_release {
            plan.album_wanted.clone()
        } else {
            Vec::new()
        };
        if tracklist.is_empty()
            && let Some(release_mbid) = release.as_deref()
        {
            // An album still downloads when MusicBrainz is down; it is only
            // ranked on file counts until the tracklist can be read.
            match self.lookup.release(release_mbid).await {
                Ok(Some(found)) => {
                    hold_release(plan, release_mbid, &found);
                    tracklist = plan.expected_tracks.clone();
                    barcode = plan.barcode.clone();
                    if let Some(task_id) = ask.keep_on {
                        if preferred {
                            self.keep_preference(task_id, release_mbid, found).await;
                        } else {
                            self.keep_tracklist(task_id, release_mbid, found).await;
                        }
                    }
                }
                Ok(None) => tracing::warn!(
                    task_id = ask.keep_on,
                    release_group_mbid = ask.group,
                    release_mbid,
                    "MusicBrainz does not know the chosen edition; ranking on file counts"
                ),
                Err(error) => {
                    tracing::warn!(
                        task_id = ask.keep_on,
                        release_group_mbid = ask.group,
                        release_mbid,
                        %error,
                        "edition tracklist unavailable; ranking on file counts"
                    );
                    tracklist_unread = true;
                }
            }
        }
        let held_tier = if is_upgrade && !ask.group.is_empty() {
            crate::landing::library::held_tier_for_group(
                self.journal.db().db(),
                ask.group,
                plan.planned_album.as_ref().map(|a| a.album_id.as_str()),
            )
            .await
        } else {
            None
        };
        SearchTarget {
            artist: ask.artist.to_owned(),
            album_title: ask.title.to_owned(),
            release_group_mbid: ask.group.to_owned(),
            year: details.year,
            // Without the tracklist the source matches these by file name.
            wanted,
            tracklist,
            barcode,
            track: None,
            edition_mode,
            tracklist_unread,
            is_upgrade,
            held_tier,
        }
    }

    /// Keep an album's tracklist and barcode in its plan, under the release
    /// MusicBrainz answered for `asked` (the one it redirected to, when it
    /// did). The copy fetched for stays only while it belongs to that
    /// release. A failed write is logged: the next attempt reads the
    /// tracklist again.
    async fn keep_tracklist(&self, task_id: &str, asked: &str, found: AlbumRelease) {
        let id = task_id.to_owned();
        let asked = asked.to_owned();
        let clock = self.journal.db().clock().clone();
        let kept = self
            .journal
            .run("downloads.target.tracklist", move |store| {
                let mut plan = store.task_plan(&id)?;
                if !(plan.is_for(&asked) || plan.is_for(&found.id)) {
                    plan.planned_album = None;
                    plan.edition_mode = Some(EditionMode::Pinned);
                    plan.release_preferred = false;
                }
                hold_release(&mut plan, &asked, &found);
                let now = crate::db::unix_secs_f64(clock.as_ref());
                store.set_task_plan(&id, &plan, now)
            })
            .await;
        if let Err(error) = kept {
            tracing::warn!(task_id, %error, "album tracklist not kept in the task plan");
        }
    }

    /// Keep the album page's edition as the task's preferred release, with
    /// its tracklist and barcode under the release MusicBrainz answered for
    /// `asked`. Only while the task still asks for no release: a release
    /// written meanwhile (in its details or its plan) stands. A failed
    /// write is logged: the next search fills it again.
    async fn keep_preference(&self, task_id: &str, asked: &str, found: AlbumRelease) {
        let id = task_id.to_owned();
        let asked = asked.to_owned();
        let release = found.id.clone();
        let clock = self.journal.db().clock().clone();
        let kept = self
            .journal
            .run("downloads.target.preference", move |store| {
                let mut plan = store.task_plan(&id)?;
                let asked_meanwhile = store
                    .task_details(&id)?
                    .release_mbid
                    .is_some_and(|release| !release.trim().is_empty());
                if asked_meanwhile || plan.release_mbid.is_some() || plan.planned_album.is_some() {
                    return Ok(false);
                }
                hold_release(&mut plan, &asked, &found);
                plan.edition_mode = Some(EditionMode::AnyOfGroup);
                plan.release_preferred = true;
                let now = crate::db::unix_secs_f64(clock.as_ref());
                store.set_task_plan(&id, &plan, now)?;
                Ok(true)
            })
            .await;
        match kept {
            Ok(true) => tracing::info!(
                task_id,
                release_mbid = %release,
                "album page edition preferred for the download"
            ),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(task_id, %error, "preferred edition not kept in the task plan");
            }
        }
    }

    async fn track_target(
        &self,
        task: &TaskRow,
        details: &TaskDetails,
        plan: &TaskPlan,
    ) -> Result<SearchTarget, TargetError> {
        let is_upgrade = task.origin == DispatchOrigin::Upgrade;
        let held_tier = if is_upgrade && !task.release_group_mbid.is_empty() {
            crate::landing::library::held_tier_for_group(
                self.journal.db().db(),
                &task.release_group_mbid,
                plan.planned_album.as_ref().map(|a| a.album_id.as_str()),
            )
            .await
        } else {
            None
        };
        let title = details
            .track_title
            .clone()
            .unwrap_or_else(|| task.album_title.clone());
        // Already resolved for this task: reuse it. The album's title and
        // year are on the row.
        if let Some(album) = plan.track_album.as_ref()
            && let Some(release) = plan.release_mbid.as_deref().filter(|id| !id.is_empty())
            && details
                .release_mbid
                .as_deref()
                .is_some_and(|asked| asked.eq_ignore_ascii_case(release))
        {
            let duration = album.wanted.first().and_then(|position| {
                plan.expected_tracks
                    .iter()
                    .find(|track| same_position(track, *position))
                    .and_then(|track| track.duration_seconds)
            });
            return Ok(SearchTarget {
                artist: album.album_artist.clone(),
                album_title: task.album_title.clone(),
                release_group_mbid: task.release_group_mbid.clone(),
                year: details.year,
                tracklist: plan.expected_tracks.clone(),
                barcode: plan.barcode.clone(),
                wanted: album.wanted.clone(),
                edition_mode: EditionMode::Pinned,
                tracklist_unread: false,
                is_upgrade,
                held_tier,
                track: Some(TrackWant {
                    artist: task.artist_name.clone(),
                    title,
                    duration_seconds: duration,
                    no_album: None,
                }),
            });
        }
        let lookup = &self.lookup;
        let recording = task
            .recording_mbid
            .as_deref()
            .map(|mbid| mbid.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let lone = |reason: TrackReason| SearchTarget {
            artist: task.artist_name.clone(),
            album_title: String::new(),
            release_group_mbid: String::new(),
            year: None,
            tracklist: vec![ExpectedTrack {
                track_number: 0,
                disc_number: 1,
                duration_seconds: None,
                recording_mbid: Some(recording.clone()),
                title: Some(title.clone()),
                release_track_mbid: None,
                isrcs: Vec::new(),
            }],
            barcode: None,
            wanted: vec![TrackPosition { disc: 1, track: 0 }],
            edition_mode: EditionMode::Pinned,
            tracklist_unread: false,
            is_upgrade,
            held_tier,
            track: Some(TrackWant {
                artist: task.artist_name.clone(),
                title: title.clone(),
                duration_seconds: None,
                no_album: Some(reason),
            }),
        };
        let unavailable = |error: lookup::LookupError| {
            tracing::warn!(task_id = %task.id, %error, "track album lookup failed");
            TargetError::Unavailable(TrackReason::AlbumLookupUnavailable)
        };
        let candidates = match lookup
            .recording_releases(&recording)
            .await
            .map_err(unavailable)?
        {
            None => return Ok(lone(TrackReason::RecordingUnknown)),
            Some(candidates) => candidates,
        };
        let library = self.library_editions(&candidates).await?;
        let order = choose::release_order(&candidates, &library, details.release_mbid.as_deref());
        for (release_mbid, basis) in order.into_iter().take(MAX_RELEASES_TRIED) {
            let Some(release) = lookup.release(&release_mbid).await.map_err(unavailable)? else {
                continue;
            };
            let wanted: Vec<TrackPosition> = release
                .tracks
                .iter()
                .filter(|track| track.recording_mbid == recording)
                .map(|track| TrackPosition {
                    disc: track.disc,
                    track: track.position,
                })
                .take(1)
                .collect();
            if wanted.is_empty() {
                continue;
            }
            return self
                .remember(task, &release, basis, wanted, title.clone())
                .await;
        }
        Ok(lone(TrackReason::NoAlbumForRecording))
    }

    /// The editions the library keeps of the albums `candidates` are on.
    async fn library_editions(
        &self,
        candidates: &[ReleaseCandidate],
    ) -> Result<HashMap<String, ChosenEdition>, TargetError> {
        let mut library = HashMap::new();
        for group in choose::groups_to_check(candidates) {
            match chosen_edition(self.journal.db().db(), &group).await {
                Ok(Some(edition)) => {
                    library.insert(group, edition);
                }
                Ok(None) => {}
                Err(error) => {
                    return Err(TargetError::LocalFault(format!(
                        "read the library edition: {error}"
                    )));
                }
            }
        }
        Ok(library)
    }

    /// The album `song` belongs on when only its sound names it, `heard`
    /// being the recordings AcoustID hears in it: the album a request for
    /// it would take, an edition the library keeps first, else the artist's
    /// own ([`choose::own_releases`]). It must list one of the recordings
    /// under the song's own title and at its length, and be by its artist:
    /// the tags and the sound prove it together, never one alone.
    pub async fn album_of_song(
        &self,
        heard: &[String],
        song: &LooseSong<'_>,
    ) -> Result<Option<SongAlbum>, TargetError> {
        let unavailable = |error: lookup::LookupError| {
            tracing::warn!(%error, "loose song album lookup failed");
            TargetError::Unavailable(TrackReason::AlbumLookupUnavailable)
        };
        let heard: Vec<String> = heard
            .iter()
            .take(MAX_RECORDINGS_HEARD)
            .map(|recording| recording.trim().to_ascii_lowercase())
            .collect();
        let mut candidates = Vec::new();
        for recording in &heard {
            let releases = self.lookup.recording_releases(recording).await;
            candidates.extend(releases.map_err(unavailable)?.unwrap_or_default());
        }
        let library = self.library_editions(&candidates).await?;
        let own = choose::own_releases(&candidates);
        let order = choose::release_order(&candidates, &library, None)
            .into_iter()
            .filter(|(id, basis)| *basis != EditionBasis::BestOfficial || own.contains(id.as_str()))
            .take(MAX_RELEASES_TRIED);
        for (release_mbid, _) in order {
            let found = self.lookup.release(&release_mbid).await;
            let Some(release) = found.map_err(unavailable)? else {
                continue;
            };
            if song.is_on(&release, &heard) {
                return Ok(Some(SongAlbum {
                    release_group_mbid: release.release_group_mbid,
                    title: release.title,
                    artist: release.artist,
                }));
            }
        }
        Ok(None)
    }

    /// Write a track's album to the task row and its plan in one
    /// transaction, and answer the target it gives.
    async fn remember(
        &self,
        task: &TaskRow,
        release: &AlbumRelease,
        basis: EditionBasis,
        wanted: Vec<TrackPosition>,
        title: String,
    ) -> Result<SearchTarget, TargetError> {
        let wanted_track = release.tracks.iter().find(|track| {
            wanted
                .first()
                .is_some_and(|p| p.disc == track.disc && p.track == track.position)
        });
        let album_artist = if release.various_artists || release.artist.is_empty() {
            task.artist_name.clone()
        } else {
            release.artist.clone()
        };
        let columns = TrackAlbumColumns {
            release_group_mbid: release.release_group_mbid.clone(),
            release_mbid: release.id.clone(),
            album_title: release.title.clone(),
            release_track_mbid: wanted_track.map(|track| track.release_track_mbid.clone()),
            track_number: wanted_track.map_or(0, |track| i64::from(track.position)),
            disc_number: wanted_track.map_or(1, |track| i64::from(track.disc)),
            track_count: i64::try_from(release.tracks.len()).unwrap_or(0),
            duration_seconds: wanted_track.and_then(|track| track.duration_seconds),
            year: release.year,
        };
        let tracklist = expected_tracks(release);
        let planned_album_id = {
            let task_id = task.id.clone();
            let clock = self.journal.db().clock().clone();
            let release_mbid = release.id.clone();
            let track_album = TrackAlbum {
                album_artist: album_artist.clone(),
                basis,
                wanted: wanted.clone(),
            };
            let tracks = tracklist.clone();
            let barcode = release.barcode.clone();
            self.journal
                .run("downloads.target.track_album", move |store| {
                    let now = crate::db::unix_secs_f64(clock.as_ref());
                    store.set_track_album(&task_id, &columns, now)?;
                    let mut plan = store.task_plan(&task_id)?;
                    let planned_album_id = plan.planned_album.as_ref().map(|a| a.album_id.clone());
                    plan.release_mbid = Some(release_mbid);
                    plan.redirected_from = None;
                    plan.expected_tracks = tracks;
                    plan.barcode = barcode;
                    plan.track_album = Some(track_album);
                    store.set_task_plan(&task_id, &plan, now)?;
                    Ok(planned_album_id)
                })
                .await
                .map_err(|error| TargetError::LocalFault(error.to_string()))?
        };
        let is_upgrade = task.origin == DispatchOrigin::Upgrade;
        let group_mbid = if !release.release_group_mbid.is_empty() {
            release.release_group_mbid.as_str()
        } else {
            task.release_group_mbid.as_str()
        };
        let held_tier = if is_upgrade && !group_mbid.is_empty() {
            crate::landing::library::held_tier_for_group(
                self.journal.db().db(),
                group_mbid,
                planned_album_id.as_deref(),
            )
            .await
        } else {
            None
        };
        tracing::info!(
            task_id = %task.id,
            release_mbid = %release.id,
            basis = basis.as_str(),
            "single track resolved to its album"
        );
        Ok(SearchTarget {
            artist: album_artist,
            album_title: release.title.clone(),
            release_group_mbid: group_mbid.to_owned(),
            year: release.year,
            tracklist,
            barcode: release.barcode.clone(),
            wanted,
            edition_mode: EditionMode::Pinned,
            tracklist_unread: false,
            is_upgrade,
            held_tier,
            track: Some(TrackWant {
                artist: task.artist_name.clone(),
                title,
                duration_seconds: wanted_track.and_then(|track| track.duration_seconds),
                no_album: None,
            }),
        })
    }
}

/// Put `found`'s tracklist and barcode in `plan`, under the release
/// MusicBrainz answered for `asked` (the one it redirected to, when it did).
fn hold_release(plan: &mut TaskPlan, asked: &str, found: &AlbumRelease) {
    plan.redirected_from = (!asked.eq_ignore_ascii_case(&found.id)).then(|| asked.to_owned());
    plan.release_mbid = Some(found.id.clone());
    plan.expected_tracks = expected_tracks(found);
    plan.barcode = found.barcode.clone();
}

fn same_position(track: &ExpectedTrack, position: TrackPosition) -> bool {
    track.disc_number == i64::from(position.disc) && track.track_number == i64::from(position.track)
}

fn catalog_tracks_to_expected(
    tracks: Vec<droppedneedle_catalog::metadata::models::AlbumTrack>,
) -> Vec<ExpectedTrack> {
    tracks
        .into_iter()
        .filter(|track| !track.media_format.as_deref().is_some_and(is_video_format))
        .map(|track| ExpectedTrack {
            track_number: i64::from(track.position),
            disc_number: i64::from(track.disc_number),
            duration_seconds: track.length.map(|ms| ms as f64 / 1000.0),
            recording_mbid: track.recording_id,
            title: Some(track.title),
            release_track_mbid: track.release_track_id,
            isrcs: Vec::new(),
        })
        .collect()
}

/// The release's tracks as the plan's tracklist.
pub fn expected_tracks(release: &AlbumRelease) -> Vec<ExpectedTrack> {
    release
        .tracks
        .iter()
        .map(|track| ExpectedTrack {
            track_number: i64::from(track.position),
            disc_number: i64::from(track.disc),
            duration_seconds: track.duration_seconds,
            recording_mbid: Some(track.recording_mbid.clone()),
            title: Some(track.title.clone()),
            release_track_mbid: Some(track.release_track_mbid.clone()),
            isrcs: track.isrcs.clone(),
        })
        .collect()
}
