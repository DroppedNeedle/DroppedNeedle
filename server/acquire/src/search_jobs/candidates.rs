//! What a manual search found, as the person sees it and as the worker
//! fetches it.
//!
//! Each source ranks its own results the way the automatic path does
//! (Soulseek folders against the edition's tracklist, Usenet releases by
//! title and file count, plugin releases by the plugin's score) and turns
//! them into [`Candidate`]s. A candidate carries a view for the page and a
//! [`Pin`] that tells the source exactly what to fetch once it is picked.
//! Usenet and plugin pins hold the release identity, not the NZB URL, so
//! no indexer key is ever written to the database.
//!
//! A candidate outside the download settings (quality band, size cap,
//! terms, minimum score), or a Usenet release larger than its album can be
//! in any format, is still listed, with every reason it is refused and tier
//! [`CandidateTier::Refused`], after every candidate that is not. Automatic
//! picks never take one; a person may, after confirming.
//! What cannot be fetched at all (blocklisted, password-protected, past
//! retention, nothing importable) is never listed.

use std::collections::HashSet;

use droppedneedle_library::tags::format_for_extension;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::deemix::client::Bitrate;
use crate::deemix::models::Tracklist;
use crate::deemix::pick::{Misfit, Score};
use crate::downloads::plan::{ExpectedTrack, TrackPosition};
use crate::downloads::quarantine::RejectedCopies;
use crate::downloads::source_tag::SourceTag;
use crate::edition::EditionMode;
use crate::landing::specs::EditionMarkerSeverity;
use crate::plugin_source::{Band, ScoredRelease, release_identity};
use crate::reason::Reason;
use crate::slskd::folders::{FolderPick, RankRequest, rank_listing};
use crate::slskd::{DownloadPolicy, SearchResult};
use crate::target::SearchTarget;
use crate::target::releases::release_fit;
use crate::usenet::newznab::{IndexerResult, usenet_identity};
use crate::usenet::policy::QualityTier;
use crate::usenet::policy::{UsenetPolicy, infer_usenet_quality};

/// Candidates kept per source, at most.
pub const MAX_PER_SOURCE: usize = 25;

/// How strongly a candidate is recommended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CandidateTier {
    /// Looks like the whole edition, in a quality the settings accept.
    Recommended,
    /// Usable, with the caveat its note gives.
    Possible,
    /// Outside the download settings: picked only after a confirm.
    Refused,
}

/// Why an automatic pick never takes a candidate: it is outside the download
/// settings, or larger than its album can be. Declared in the order the page
/// names them: the first that applies is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CandidateRefusal {
    /// Its format or quality is outside what the settings list.
    QualityOutsideRange,
    /// It is bigger than the size cap.
    OverSizeCap,
    /// It is larger than its album can be in any format (Usenet only).
    TooLargeForAlbum,
    /// Its title holds an ignored term.
    IgnoredTerm,
    /// Its title lacks a required term.
    RequiredTermMissing,
    /// The source scores it below the manual minimum.
    BelowMinimumScore,
}

impl CandidateRefusal {
    /// The reason, as the end of a sentence.
    pub fn text(self) -> &'static str {
        match self {
            Self::QualityOutsideRange => "its format or quality isn't in your settings",
            Self::OverSizeCap => "it is over your size limit",
            Self::TooLargeForAlbum => "it is larger than the album can be in any format",
            Self::IgnoredTerm => "its title has a term you ignore",
            Self::RequiredTermMissing => "its title lacks a term you require",
            Self::BelowMinimumScore => "the source scores it below your minimum",
        }
    }
}

/// The stable code of a [`CandidateNote`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CandidateNoteCode {
    /// The folder holds the whole edition.
    Complete,
    /// The folder misses some of the edition's tracks.
    Incomplete,
    /// The folder holds the whole edition, but a file's name gives another
    /// title than the track it fills.
    TitleConflict,
    /// Some track lengths are off the edition's.
    Lengths,
    /// The folder holds the whole edition, with minor length drift on a
    /// sparse track within the album-level tolerance band.
    MinorLengthDrift,
    /// The search does not show the quality of some files.
    Quality,
    /// The edition's tracklist could not be read.
    NoTracklist,
    /// The release title names the album and artist.
    NamesAlbum,
    /// The release title does not clearly name the album.
    TitleUnclear,
    /// The source rates it a strong match.
    Strong,
    /// The source rates it a weak match.
    Weak,
    /// A download of this copy for the album was turned down before.
    TurnedDownBefore,
}

/// Why a candidate sits where it does: one stable code and one sentence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CandidateNote {
    /// Stable code.
    pub code: CandidateNoteCode,
    /// What the candidate looks like, in one sentence.
    pub text: String,
}

impl CandidateNote {
    fn new(code: CandidateNoteCode, text: String) -> Self {
        Self { code, text }
    }
}

/// One file a candidate would fetch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CandidateFile {
    /// File path as the source names it.
    pub filename: String,
    /// Size in bytes, 0 when unknown.
    pub size: i64,
    /// Lowercase extension.
    pub extension: String,
    /// Bitrate in kbps for lossy files.
    pub bitrate: Option<i32>,
    /// Advertised length in seconds.
    pub duration_seconds: Option<f64>,
}

/// One candidate as the search page shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SearchCandidateView {
    /// Position in the job's list; send it back to pick this one.
    pub candidate_index: usize,
    /// `soulseek`, `usenet` or `plugin:<name>`.
    pub source: String,
    /// Folder name or release title.
    pub title: String,
    /// How strongly it is recommended.
    pub tier: CandidateTier,
    /// Why, in one sentence.
    pub note: CandidateNote,
    /// Every reason an automatic pick never takes it, the one to show
    /// first. Empty when there is none.
    #[serde(default)]
    pub refusal: Vec<CandidateRefusal>,
    /// Soulseek peer or plugin account, when there is one.
    pub username: Option<String>,
    /// Files it would fetch, when the source lists them.
    pub files: Vec<CandidateFile>,
    /// Files in the candidate (0 when the source does not say).
    pub file_count: usize,
    /// Total size in bytes (0 when unknown).
    pub size_bytes: u64,
    /// Edition tracks it holds (Soulseek, when the tracklist is known).
    pub tracks_matched: Option<usize>,
    /// Soulseek: held tracks whose length is unknown or off the edition's,
    /// when the tracklist is known.
    pub length_misses: Option<usize>,
    /// Tracks on the edition, when known.
    pub tracks_total: Option<usize>,
    /// Format label (`FLAC 24-bit`, `MP3 320`, `lossless`), when known.
    pub format: Option<String>,
    /// Soulseek: the peer has a free upload slot.
    pub has_free_slot: Option<bool>,
    /// Soulseek: files waiting in the peer's upload queue.
    pub queue_length: Option<i64>,
    /// Soulseek: the peer's upload speed in bytes per second.
    pub upload_speed: Option<i64>,
    /// Usenet: the indexer that listed it.
    pub indexer: Option<String>,
    /// Usenet: when it was posted (unix seconds).
    pub posted_at: Option<f64>,
    /// Usenet: how often it was grabbed, when the indexer says.
    pub grabs: Option<i64>,
    /// Plugin: the plugin's own score for it, from 0 to 1.
    pub score: Option<f64>,
}

/// One file of a pinned Soulseek folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedFile {
    /// Path on the peer.
    pub filename: String,
    /// Advertised size.
    pub size: i64,
    /// The requested track position this file fills, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<TrackPosition>,
}

/// What the source fetches once a candidate is picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Pin {
    /// These files from this peer.
    Soulseek {
        /// Peer.
        username: String,
        /// Folder on the peer.
        folder: String,
        /// Files to enqueue.
        files: Vec<PinnedFile>,
    },
    /// The release with this identity, found again at enqueue time.
    Release {
        /// Usenet: normalised title plus size; plugins: their identity.
        identity: String,
    },
}

/// One stored candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    /// What the page shows.
    pub view: SearchCandidateView,
    /// What the worker fetches.
    pub pin: Pin,
    /// A Soulseek folder's or Deezer album's source data while the search
    /// that found it is running: the search review judges it against another
    /// edition with it. Never stored.
    #[serde(skip)]
    listed: Option<ListedCandidate>,
}

/// Source data retained in memory while a search runs so `fit_other_edition`
/// can judge unfit Soulseek folders and Deezer albums against another edition.
#[derive(Debug, Clone, PartialEq)]
enum ListedCandidate {
    Soulseek(ListedFolder),
    Deezer(ListedDeezer),
}

/// What a Soulseek folder was ranked from, retained in memory while the
/// search runs so `fit_other_edition` always sees every file in the peer
/// folder even when `only_paired` trimmed `pick.files`.
#[derive(Debug, Clone, PartialEq)]
struct ListedFolder {
    /// Complete raw hits from the peer folder (unfiltered by `only_paired`).
    hits: Vec<SearchResult>,
    policy: DownloadPolicy,
    artist_name: String,
    album_title: String,
    single_track: bool,
    held_tier: Option<QualityTier>,
    wanted: Vec<TrackPosition>,
}

/// What a Deezer album was judged from, retained in memory while the search
/// runs so `fit_other_edition` can refit it against another edition.
#[derive(Debug, Clone, PartialEq)]
struct ListedDeezer {
    album: Tracklist,
    artist: String,
    album_title: String,
    bitrate: Bitrate,
    /// Recipe step for `bitrate`, so `fit_other_edition` can compare quality
    /// across Soulseek and Deezer and early-exit at `quality == 0`.
    quality_step: Option<usize>,
    refused: bool,
    /// Stored directly so `unfit_for_its_edition` never reads a reason back
    /// out of display text.
    misfit: Option<Misfit>,
}

/// Mark each candidate a landing turned down for this album before: still
/// listed for a person to judge, no longer recommended, with a note saying
/// why. Automatic picks skip these copies at enqueue.
pub fn mark_turned_down(candidates: &mut [Candidate], turned_down: &RejectedCopies) {
    for candidate in candidates {
        let identities = match &candidate.pin {
            Pin::Soulseek {
                username, files, ..
            } => RejectedCopies::soulseek_identities(
                username,
                files.iter().map(|file| file.filename.as_str()),
            ),
            Pin::Release { identity } => vec![identity.clone()],
        };
        let Some(why) = turned_down.reason(&candidate.view.source, &identities) else {
            continue;
        };
        let text = match why {
            Reason::WrongTrack => "The wrong track last time.",
            Reason::SuspectTranscode => "Flagged as a lossy transcode last time.",
            Reason::LowerDynamicRange => "Lower dynamic range than your copy last time.",
            Reason::Corrupt => "Failed integrity verification last time.",
            _ => "Not better than yours last time.",
        };
        if candidate.view.tier == CandidateTier::Recommended {
            candidate.view.tier = CandidateTier::Possible;
        }
        candidate.view.note =
            CandidateNote::new(CandidateNoteCode::TurnedDownBefore, text.to_owned());
    }
}

impl Candidate {
    /// Automatic picks never take it.
    pub fn is_refused(&self) -> bool {
        !self.view.refusal.is_empty()
    }

    /// A folder that holds none of the release's tracks: it shows the
    /// tracklist and matched none of it, so it is not a copy of the album.
    /// Sources that do not count tracks never report this.
    pub fn holds_nothing(&self) -> bool {
        self.view.tracks_total.is_some_and(|total| total > 0) && self.view.tracks_matched == Some(0)
    }

    /// Whether it holds at least half of the release's tracks, or its source
    /// doesn't say: a compilation or a live album shares a song or two.
    pub fn holds_half(&self) -> bool {
        let view = &self.view;
        view.tracks_matched
            .zip(view.tracks_total)
            .is_none_or(|(held, total)| held * 2 >= total)
    }

    /// A copy of the album that an automatic pick may take or a person may
    /// be asked about: not refused, and holding some of it.
    pub fn is_copy(&self) -> bool {
        !self.is_refused() && !self.holds_nothing()
    }

    /// The reason the page names first, when it is refused.
    pub fn first_refusal(&self) -> Option<CandidateRefusal> {
        self.view.refusal.first().copied()
    }

    /// Whether a confirmed pick of it keeps files the settings do not list.
    pub fn waives_quality(&self) -> bool {
        self.view
            .refusal
            .contains(&CandidateRefusal::QualityOutsideRange)
    }

    /// Record why it is refused; any reason makes its tier `refused`.
    fn refused(mut self, mut reasons: Vec<CandidateRefusal>) -> Self {
        reasons.sort();
        reasons.dedup();
        if !reasons.is_empty() {
            self.view.tier = CandidateTier::Refused;
        }
        self.view.refusal = reasons;
        self
    }

    /// The identity the wanted watcher remembers this candidate by. A
    /// Soulseek copy goes by what is in its folder, not by who shares it:
    /// peers come and go, and the same files from another are no new find.
    pub fn seen_identity(&self) -> String {
        let view = &self.view;
        match &self.pin {
            Pin::Soulseek { .. } => format!(
                "{}/{}/{}",
                view.title.to_lowercase(),
                view.file_count,
                view.size_bytes
            ),
            Pin::Release { identity } => identity.clone(),
        }
    }

    /// [`Self::from_folder`] for a folder a search ranked under `policy`,
    /// keeping its full raw folder hits while the search runs so
    /// `fit_other_edition` can judge it against another edition
    /// ([`Self::fit_edition`]).
    pub fn from_listed_folder(
        pick: FolderPick,
        policy: &DownloadPolicy,
        artist_name: &str,
        album_title: &str,
        single_track: bool,
        held_tier: Option<QualityTier>,
    ) -> Self {
        let listed = ListedFolder {
            hits: pick.folder_hits.clone(),
            policy: policy.clone(),
            artist_name: artist_name.to_owned(),
            album_title: album_title.to_owned(),
            single_track,
            held_tier,
            wanted: pick.wanted.clone(),
        };
        Self {
            listed: Some(ListedCandidate::Soulseek(listed)),
            ..Self::from_folder(pick)
        }
    }

    /// [`Self::from_deezer`] for a Deezer album a search judged, keeping its
    /// tracklist, quality step and misfit while the search runs so
    /// `fit_other_edition` can judge it against another edition
    /// ([`Self::fit_edition`]).
    pub fn from_listed_deezer(
        album: &Tracklist,
        fit: Result<Score, Misfit>,
        held: usize,
        target: &SearchTarget,
        bitrate: Bitrate,
        quality_step: Option<usize>,
        refused: bool,
    ) -> Self {
        let misfit = fit.err();
        let listed = ListedDeezer {
            album: album.clone(),
            artist: target.artist.clone(),
            album_title: target.album_title.clone(),
            bitrate,
            quality_step,
            refused,
            misfit,
        };
        Self {
            listed: Some(ListedCandidate::Deezer(listed)),
            ..Self::from_deezer(album, fit, held, target, bitrate, refused)
        }
    }

    /// A Soulseek folder or Deezer album that is possible only because of how
    /// it fits the edition it was judged against: it misses tracks, has a
    /// title conflict, a length is off, the tracklist could not be read, or
    /// Deezer tracks differed in count, discs or ISRCs. One possible for its
    /// quality, unreadable on Deezer, or refused never is.
    pub fn unfit_for_its_edition(&self) -> bool {
        match self.listed.as_ref() {
            Some(ListedCandidate::Soulseek(_)) => {
                self.view.tier == CandidateTier::Possible
                    && matches!(
                        self.view.note.code,
                        CandidateNoteCode::Incomplete
                            | CandidateNoteCode::TitleConflict
                            | CandidateNoteCode::Lengths
                            | CandidateNoteCode::NoTracklist
                    )
            }
            Some(ListedCandidate::Deezer(d)) => {
                !d.refused
                    && self.view.tier == CandidateTier::Possible
                    && matches!(
                        d.misfit,
                        Some(
                            Misfit::TargetTrackUnpaired
                                | Misfit::ExtraTracks
                                | Misfit::DiscCount
                                | Misfit::IsrcMismatch
                                | Misfit::NothingToGoOn
                        )
                    )
            }
            None => false,
        }
    }

    /// The audio tracks of a Soulseek folder or Deezer album whose source data
    /// is kept (for Soulseek, the full folder count, never truncated by
    /// `only_paired`).
    pub fn listed_audio(&self) -> usize {
        match self.listed.as_ref() {
            Some(ListedCandidate::Soulseek(listed)) => listed
                .hits
                .iter()
                .filter(|hit| format_for_extension(&hit.extension.to_ascii_lowercase()).is_some())
                .count(),
            Some(ListedCandidate::Deezer(d)) => d.album.tracks.len(),
            None => 0,
        }
    }

    /// Judge a Soulseek folder or Deezer album against another edition's
    /// `tracklist`: when it would be recommended for that edition, rebuild
    /// this candidate and return its recipe quality step. Any other candidate
    /// is left as it is.
    pub fn fit_edition(
        &mut self,
        tracklist: &[ExpectedTrack],
        edition_mode: EditionMode,
    ) -> Option<usize> {
        let index = self.view.candidate_index;
        match self.listed.as_ref()? {
            ListedCandidate::Soulseek(listed) => {
                let no_cooldown = HashSet::new();
                let request = RankRequest {
                    tracklist,
                    wanted: if tracklist.is_empty() {
                        &[]
                    } else {
                        &listed.wanted
                    },
                    single_track: listed.single_track,
                    artist_name: &listed.artist_name,
                    album_title: &listed.album_title,
                    edition_mode,
                    cooled_down_peers: &no_cooldown,
                    held_tier: listed.held_tier,
                };
                let mut picks = rank_listing(&listed.hits, request, &listed.policy);
                if picks.len() != 1 {
                    return None;
                }
                let pick = picks.remove(0);
                let (tier, _) = folder_note(&pick);
                if pick.out_of_band
                    || pick.not_an_upgrade
                    || !pick.refusals.is_empty()
                    || tier != CandidateTier::Recommended
                {
                    return None;
                }
                let quality = pick.quality;
                let kept_listed = self.listed.take();
                let mut rebuilt = Self::from_folder(pick);
                rebuilt.listed = kept_listed;
                rebuilt.view.candidate_index = index;
                *self = rebuilt;
                Some(quality)
            }
            ListedCandidate::Deezer(d) => {
                if d.refused {
                    return None;
                }
                let alt = SearchTarget {
                    artist: d.artist.clone(),
                    album_title: d.album_title.clone(),
                    release_group_mbid: String::new(),
                    year: None,
                    tracklist: tracklist.to_vec(),
                    barcode: None,
                    wanted: Vec::new(),
                    track: None,
                    edition_mode,
                    tracklist_unread: false,
                    is_upgrade: false,
                    held_tier: None,
                };
                let score = crate::deemix::pick::fit(&alt, &d.album).ok()?;
                let quality = d.quality_step.unwrap_or(usize::MAX);
                let mut rebuilt = Self::from_deezer(
                    &d.album,
                    Ok(score),
                    tracklist.len(),
                    &alt,
                    d.bitrate,
                    d.refused,
                );
                if let Some(ListedCandidate::Deezer(mut kept)) = self.listed.take() {
                    kept.misfit = None;
                    rebuilt.listed = Some(ListedCandidate::Deezer(kept));
                }
                rebuilt.view.candidate_index = index;
                *self = rebuilt;
                Some(quality)
            }
        }
    }

    /// A ranked Soulseek folder; one that fails quality, size, or term policy
    /// rules is refused.
    pub fn from_folder(pick: FolderPick) -> Self {
        let has_free_slot = pick.files.iter().any(|file| file.has_free_slot);
        let queue_length = pick.files.iter().map(|file| file.queue_length).min();
        let upload_speed = pick.files.iter().map(|file| file.upload_speed).max();
        let (tier, note) = folder_note(&pick);
        let title = pick
            .folder
            .rsplit(['\\', '/'])
            .find(|part| !part.is_empty())
            .unwrap_or(&pick.folder)
            .to_owned();
        let size_bytes = pick
            .files
            .iter()
            .map(|file| u64::try_from(file.size.max(0)).unwrap_or(0))
            .fold(0_u64, u64::saturating_add);
        let format = soulseek_format(&pick.files);
        let files: Vec<CandidateFile> = pick
            .files
            .iter()
            .map(|file| CandidateFile {
                filename: file.filename.clone(),
                size: file.size,
                extension: file.extension.clone(),
                bitrate: file.bitrate,
                duration_seconds: file.duration,
            })
            .collect();
        let pin = Pin::Soulseek {
            username: pick.username.clone(),
            folder: pick.folder.clone(),
            files: pick
                .files
                .iter()
                .zip(pick.file_positions.iter())
                .map(|(file, position)| PinnedFile {
                    filename: file.filename.clone(),
                    size: file.size,
                    position: *position,
                })
                .collect(),
        };
        let known = pick.total > 0;
        let refusal = pick.refusals;
        Self {
            view: SearchCandidateView {
                candidate_index: 0,
                source: SourceTag::Soulseek.to_string(),
                title,
                tier,
                note,
                refusal: Vec::new(),
                username: Some(pick.username),
                file_count: files.len(),
                files,
                size_bytes,
                tracks_matched: known.then_some(pick.coverage),
                length_misses: known.then_some(pick.duration_misses),
                tracks_total: known.then_some(pick.total),
                format,
                has_free_slot: Some(has_free_slot),
                queue_length,
                upload_speed,
                indexer: None,
                posted_at: None,
                grabs: None,
                score: None,
            },
            pin,
            listed: None,
        }
        .refused(refusal)
    }

    /// A Usenet release, judged on its title, edition markers, recipe fit and
    /// file count, outside the download settings for each reason in `refusal`.
    pub fn from_release(
        hit: &IndexerResult,
        target: &SearchTarget,
        policy: &UsenetPolicy,
        refusal: Vec<CandidateRefusal>,
    ) -> Self {
        let fit = release_fit(hit, target, policy);
        let (tier, note) = if fit.edition_rank == 2 {
            (
                CandidateTier::Possible,
                CandidateNote::new(
                    CandidateNoteCode::TitleUnclear,
                    "The release title looks like a different edition or pack.".to_owned(),
                ),
            )
        } else {
            match fit.names {
                0 => (
                    CandidateTier::Recommended,
                    CandidateNote::new(
                        CandidateNoteCode::NamesAlbum,
                        "The release title names this album and artist.".to_owned(),
                    ),
                ),
                1 => (
                    CandidateTier::Possible,
                    CandidateNote::new(
                        CandidateNoteCode::TitleUnclear,
                        "The release title names this album but not the artist.".to_owned(),
                    ),
                ),
                _ => (
                    CandidateTier::Possible,
                    CandidateNote::new(
                        CandidateNoteCode::TitleUnclear,
                        "The release title does not clearly name this album.".to_owned(),
                    ),
                ),
            }
        };
        let release = &hit.usenet;
        let names = [target.artist.as_str(), target.album_title.as_str()];
        Self {
            view: SearchCandidateView {
                candidate_index: 0,
                source: SourceTag::Usenet.to_string(),
                title: release.title.clone(),
                tier,
                note,
                refusal: Vec::new(),
                username: None,
                files: Vec::new(),
                file_count: release
                    .files
                    .and_then(|files| usize::try_from(files).ok())
                    .unwrap_or(0),
                size_bytes: release.size_bytes,
                tracks_matched: None,
                length_misses: None,
                tracks_total: (!target.tracklist.is_empty()).then_some(target.tracklist.len()),
                format: usenet_format(&release.category_ids, &release.title, &names),
                has_free_slot: None,
                queue_length: None,
                upload_speed: None,
                indexer: Some(release.indexer_name.clone()),
                posted_at: release.usenet_date,
                grabs: release.grabs,
                score: None,
            },
            pin: Pin::Release {
                identity: usenet_identity(&release.title, release.size_bytes),
            },
            listed: None,
        }
        .refused(refusal)
    }

    /// A Deezer album, judged by how its tracklist fits the edition
    /// (`fit`, with `held` of the edition's tracks found on it). It would
    /// be fetched at `bitrate`, which is outside the download settings when
    /// `refused`.
    pub fn from_deezer(
        album: &Tracklist,
        fit: Result<Score, Misfit>,
        held: usize,
        target: &SearchTarget,
        bitrate: Bitrate,
        refused: bool,
    ) -> Self {
        let total = target.tracklist.len();
        let note = |code: CandidateNoteCode, text: &str| {
            (
                CandidateTier::Possible,
                CandidateNote::new(code, text.to_owned()),
            )
        };
        let (tier, note) = match fit {
            Ok(_) if target.track.is_some() => (
                CandidateTier::Recommended,
                CandidateNote::new(CandidateNoteCode::Complete, "Has this song.".to_owned()),
            ),
            Ok(_) => (
                CandidateTier::Recommended,
                CandidateNote::new(
                    CandidateNoteCode::Complete,
                    format!("Holds all {total} tracks of this edition."),
                ),
            ),
            Err(Misfit::TargetTrackUnpaired | Misfit::WantedUnpaired | Misfit::NoTargetTracks) => (
                CandidateTier::Possible,
                CandidateNote::new(
                    CandidateNoteCode::Incomplete,
                    format!("Holds {held} of the {total} tracks on this edition."),
                ),
            ),
            Err(Misfit::Unreadable) => note(
                CandidateNoteCode::Incomplete,
                "Deezer can't serve some of its tracks where Deemix runs.",
            ),
            Err(Misfit::ExtraTracks) => note(
                CandidateNoteCode::Weak,
                "It has tracks this edition doesn't.",
            ),
            Err(Misfit::DiscCount) => note(
                CandidateNoteCode::Weak,
                "Its discs don't match this edition's.",
            ),
            Err(Misfit::IsrcMismatch) => note(
                CandidateNoteCode::Weak,
                "Its recordings differ from this edition's.",
            ),
            Err(Misfit::NothingToGoOn) => note(
                CandidateNoteCode::Weak,
                "Its track lengths can't be compared with this edition's.",
            ),
        };
        let format = match bitrate {
            Bitrate::Flac => "FLAC 16-bit",
            Bitrate::Mp3At320 => "MP3 320",
            Bitrate::Mp3At128 => "MP3 128",
        };
        let refusal = if refused {
            vec![CandidateRefusal::QualityOutsideRange]
        } else {
            Vec::new()
        };
        Self {
            view: SearchCandidateView {
                candidate_index: 0,
                source: SourceTag::Deezer.to_string(),
                title: format!("{} - {}", album.artist.name, album.title),
                tier,
                note,
                refusal: Vec::new(),
                username: None,
                files: Vec::new(),
                file_count: album.tracks.len(),
                size_bytes: 0,
                tracks_matched: Some(held),
                length_misses: None,
                tracks_total: (total > 0).then_some(total),
                format: Some(format.to_owned()),
                has_free_slot: None,
                queue_length: None,
                upload_speed: None,
                indexer: None,
                posted_at: None,
                grabs: None,
                score: None,
            },
            pin: Pin::Release {
                identity: format!("deezer:album:{}", album.id),
            },
            listed: None,
        }
        .refused(refusal)
    }

    /// A plugin release, judged by the plugin's own score.
    pub fn from_plugin(source: &SourceTag, scored: ScoredRelease) -> Self {
        let (tier, note) = if scored.band == Band::Auto {
            (
                CandidateTier::Recommended,
                CandidateNote::new(
                    CandidateNoteCode::Strong,
                    "The source rates this a strong match.".to_owned(),
                ),
            )
        } else {
            (
                CandidateTier::Possible,
                CandidateNote::new(
                    CandidateNoteCode::Weak,
                    "The source rates this a weak match. Check the title before picking."
                        .to_owned(),
                ),
            )
        };
        let ScoredRelease {
            release,
            score,
            refusal,
            ..
        } = scored;
        let username = release
            .files
            .first()
            .map(|file| file.username.clone())
            .filter(|name| !name.is_empty());
        let files: Vec<CandidateFile> = release
            .files
            .iter()
            .map(|file| CandidateFile {
                filename: file.filename.clone(),
                size: file.size,
                extension: extension_of(&file.filename),
                bitrate: None,
                duration_seconds: None,
            })
            .collect();
        Self {
            pin: Pin::Release {
                identity: release_identity(&release),
            },
            view: SearchCandidateView {
                candidate_index: 0,
                source: source.to_string(),
                title: release.title.clone(),
                tier,
                note,
                refusal: Vec::new(),
                username,
                file_count: files.len(),
                files,
                size_bytes: u64::try_from(release.size_bytes.max(0)).unwrap_or(0),
                tracks_matched: None,
                length_misses: None,
                tracks_total: None,
                format: (!release.quality_tier.is_empty()).then(|| release.quality_tier.clone()),
                has_free_slot: None,
                queue_length: None,
                upload_speed: None,
                indexer: None,
                posted_at: release.usenet_date,
                grabs: None,
                score: Some(score),
            },
            listed: None,
        }
        .refused(refusal)
    }
}

/// Tier and note for one folder: the first thing wrong with it, or that
/// it looks complete.
fn folder_note(pick: &FolderPick) -> (CandidateTier, CandidateNote) {
    let possible = |code: CandidateNoteCode, text: String| {
        (CandidateTier::Possible, CandidateNote::new(code, text))
    };
    if let Some(EditionMarkerSeverity::Hard(marker)) = pick.edition_marker {
        return possible(
            CandidateNoteCode::TitleUnclear,
            format!("Folder name looks like a {marker} copy."),
        );
    }
    if pick.total == 0 {
        return possible(
            CandidateNoteCode::NoTracklist,
            format!(
                "{} audio files. The edition's tracklist could not be read to compare them.",
                pick.coverage
            ),
        );
    }
    if pick.wanted_total > 0 && pick.wanted_matched < pick.wanted_total {
        return possible(
            CandidateNoteCode::Incomplete,
            format!(
                "Holds {} of the {} requested tracks.",
                pick.wanted_matched, pick.wanted_total
            ),
        );
    }
    if pick.coverage < pick.total
        && !(pick.wanted_total > 0 && pick.wanted_matched == pick.wanted_total)
    {
        return possible(
            CandidateNoteCode::Incomplete,
            format!(
                "Holds {} of the {} tracks on this edition.",
                pick.coverage, pick.total
            ),
        );
    }
    match pick.title_conflicts.as_slice() {
        [] => {}
        [one] => {
            return possible(
                CandidateNoteCode::TitleConflict,
                format!(
                    "Holds all {} tracks of this edition, but \"{}\" fills \"{}\" under another title.",
                    pick.total, one.file, one.title
                ),
            );
        }
        [first, ..] => {
            return possible(
                CandidateNoteCode::TitleConflict,
                format!(
                    "Holds all {} tracks of this edition, but {} files fill tracks under other titles, such as \"{}\" for \"{}\".",
                    pick.total,
                    pick.title_conflicts.len(),
                    first.file,
                    first.title
                ),
            );
        }
    }
    if pick.duration_misses > 0 {
        let text = if pick.duration_misses == 1 {
            "1 track length does not match this edition.".to_owned()
        } else {
            format!(
                "{} track lengths do not match this edition.",
                pick.duration_misses
            )
        };
        return possible(CandidateNoteCode::Lengths, text);
    }
    if pick.unknown_quality {
        return possible(
            CandidateNoteCode::Quality,
            "The search does not show the quality of some files.".to_owned(),
        );
    }
    if pick.soft_duration_drifts > 0 {
        let text = if pick.soft_duration_drifts == 1 {
            format!(
                "Holds all {} tracks; 1 track length differs slightly.",
                pick.total
            )
        } else {
            format!(
                "Holds all {} tracks; {} track lengths differ slightly.",
                pick.total, pick.soft_duration_drifts
            )
        };
        return (
            CandidateTier::Recommended,
            CandidateNote::new(CandidateNoteCode::MinorLengthDrift, text),
        );
    }
    (
        CandidateTier::Recommended,
        CandidateNote::new(
            CandidateNoteCode::Complete,
            format!("Holds all {} tracks of this edition.", pick.total),
        ),
    )
}

/// Use the lowest bitrate of lossy tracks or the highest bit depth of
/// lossless tracks. When formats differ, list the formats.
fn soulseek_format(files: &[SearchResult]) -> Option<String> {
    let audio = files.iter().filter_map(|file| {
        format_for_extension(&file.extension).map(|format| (format.as_str(), file))
    });
    let mut formats: Vec<_> = audio.clone().map(|(format, _)| format).collect();
    formats.sort_unstable();
    formats.dedup();
    let format = *formats.first()?;
    if formats.len() > 1 {
        return Some(formats.join(" / ").to_ascii_uppercase());
    }
    let label = format.to_ascii_uppercase();
    if matches!(format, "flac" | "wav") {
        let depth = audio.filter_map(|(_, file)| file.bit_depth).max();
        return Some(match depth {
            Some(depth) if depth > 0 => format!("{label} {depth}-bit"),
            _ => label,
        });
    }
    let bitrate = audio.filter_map(|(_, file)| file.bitrate).min();
    Some(match bitrate {
        Some(bitrate) if bitrate > 0 => format!("{label} {bitrate}"),
        _ => label,
    })
}

/// Format label from the Newznab category and title words (excluding the
/// requested artist and album names).
fn usenet_format(categories: &[i32], title: &str, names: &[&str]) -> Option<String> {
    let quality = infer_usenet_quality(categories, title, names);
    if quality.other_format_only {
        return None;
    }
    if quality.is_flac_like() {
        return Some(
            if quality.bit_depth.is_some_and(|depth| depth >= 24) || quality.hi_res_claimed {
                "FLAC 24-bit".to_owned()
            } else {
                "FLAC".to_owned()
            },
        );
    }
    if quality.format == Some("mp3") {
        if quality.is_v0 {
            return Some("MP3 V0".to_owned());
        }
        return Some(match quality.bitrate_kbps {
            Some(rate) => format!("MP3 {rate}"),
            None => "MP3".to_owned(),
        });
    }
    None
}

fn extension_of(filename: &str) -> String {
    filename
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .filter(|extension| extension.len() <= 5 && !extension.contains(['/', '\\']))
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "candidates_tests.rs"]
mod tests;
