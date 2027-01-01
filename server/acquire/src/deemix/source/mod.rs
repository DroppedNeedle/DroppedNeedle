//! Deezer, through the user's Deemix, behind the download source seam.
//!
//! A pick finds the Deezer album that is the task's edition via Deemix's
//! album search, each candidate's tracklist judged by [`pick::fit`]. It is queued at the best
//! bitrate the account and the quality settings allow, as the whole album,
//! or as one track for a song or a one-track album. One Deezer item is
//! fetched by one task at a time: while another task's attempt holds it,
//! nothing adds, removes or lands it. An item already in Deemix's queue is
//! taken over (unfinished: attached, and left there when given up;
//! finished: removed and added fresh, which "Overwrite files: Yes" makes
//! safe).
//!
//! Polls read one `getQueue` answer per pass, shared by every Deezer
//! attempt. A finished item lands its files, mapped from Deemix's folder
//! onto the downloads folder DroppedNeedle sees and stored on the attempt,
//! so a later import reads the same files. Some endings are worked out
//! inside the attempt and spend no fail-over: account errors re-add the
//! item once after a fresh sign-in, an album Deezer has no file for at the
//! bitrate asked is added again one step lower, and an item Deemix left
//! waiting with nothing downloading is added again once the session is
//! signed in.
//!
//! Sign-ins only ever go through [`sign_in_if_needed`], whose limits hold
//! across every Deezer client. No text from a Deemix answer reaches an
//! error a person reads.

mod download;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use super::client::{Bitrate, DeemixClient, DeemixError, ItemKind, QueueTarget, QueueUuid, Route};
use super::models::{
    Connect, DeezerAvailable, ErrorCause, ErrorKind, ItemStatus, Overwrite, Queue, QueueItem,
    Tracklist,
};
use super::pick::{self, AccountFlags, AddFor, Mode};
use super::session::{NotNow, SignIn, sign_in_if_needed};
use crate::dispatch::DispatchOrigin;
use crate::downloads::journal::Journal;
use crate::downloads::source_tag::SourceTag;
use crate::downloads::sources::{SourceError, TransferProgress};
use crate::downloads::store::{StoreError, TaskRow};
use crate::folder_overlap::folder_clear;
use crate::reason::Reason;
use crate::search_jobs::JobCandidatePlan;
use crate::search_jobs::candidates::Pin;
use crate::sources::{automatic_blocklist, tried_releases};
use crate::target::{SearchTarget, Targets};
use crate::usenet::policy::UsenetPolicy;
use droppedneedle_kernel::beneath::{RootLinks, open_file_beneath};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::DownloadPolicy;
use droppedneedle_library::matching::strings::{string_dist, strip_edition_words};

/// How long one `/connect` or `getQueue` answer serves every caller.
const MEMO_MS: i64 = 1_000;

/// Album hits asked of Deemix's search.
const SEARCH_HITS: u32 = 20;

/// Search hits whose tracklists are read, the closest by name.
const CLOSEST_HITS: usize = 6;

/// An item waiting with nothing downloading is judged stranded once two
/// polls this far apart saw it so.
const STRANDED_MS: i64 = 60_000;

/// How long an item this source placed for a task counts as that task's
/// until its attempt shows in the journal, which the worker writes only
/// after the add answers.
const PLACED_MS: i64 = 60_000;

/// Adds of one item that queued nothing and are tried again; the next one
/// gives the item up for the task.
const EMPTY_ADDS_WAITED: u32 = 2;
/// How long an in-memory Deemix tracklist answer is reused.
const TRACKLIST_CACHE_TTL_MS: i64 = 5 * 60 * 1_000;
/// Maximum entries kept in the in-memory tracklist cache.
const TRACKLIST_CACHE_CAP: usize = 256;

const LOST: &str = "Deemix lost its Deezer sign-in. Sign in on Deemix's page.";
const NOT_SIGNED_IN: &str = "Deemix is not signed in to Deezer.";
const HELD: &str = "Another download is fetching this Deezer item.";
const MOUNT_UNUSABLE: &str = "Deemix's downloads folder is missing or not writable.";
const DEEMIX_FAULT: &str = "Deemix could not finish downloads: check its disk and network.";

/// The folders Deemix's downloads folder must stay clear of, read on each
/// use: what each set is ("library folder", "recycle bin" and the like) and
/// its folders. Deemix's own entry is left out of the download folders.
/// `None` when a setting the sets come from does not read.
pub type MountNeighbours = Arc<dyn Fn() -> Option<Vec<(&'static str, Vec<PathBuf>)>> + Send + Sync>;

/// What a [`DeemixSource`] is built from.
pub struct DeemixParts {
    /// The client for the configured Deemix, on the one shared session.
    pub client: DeemixClient,
    pub journal: Arc<Journal>,
    pub targets: Arc<Targets>,
    /// The quality settings the bitrate is chosen against.
    pub policy: Live<DownloadPolicy>,
    /// Deemix's downloads folder as DroppedNeedle sees it.
    pub downloads_mount: PathBuf,
    pub neighbours: MountNeighbours,
    pub clock: Arc<dyn Clock>,
    /// What every source built for this Deemix remembers between calls.
    pub memory: Arc<SourceMemory>,
}

/// Deezer through Deemix.
pub struct DeemixSource {
    pub(super) parts: DeemixParts,
    connect: Memo<Connect>,
    queue: Memo<Queue>,
    tracklists: Mutex<HashMap<u64, (i64, Option<Tracklist>)>>,
    shape_warned: AtomicBool,
    /// Held while an add is decided and sent, so two songs on one Deezer
    /// item never both pass the holder check. Keeps the items placed in
    /// the last [`PLACED_MS`]: task, queue uuid and time.
    placing: tokio::sync::Mutex<HashMap<QueueTarget, (String, QueueUuid, i64)>>,
}

/// What the Deezer source remembers between calls, kept once beside the
/// clients so a rebuild after a settings save keeps it. It is lost on a
/// restart, which costs at most one more try of each. The second lock is
/// held while a landing stores its files and while a discard removes
/// them, so neither reads the other half done.
#[derive(Default)]
pub struct SourceMemory(Mutex<Memory>, pub(super) tokio::sync::Mutex<()>);

#[derive(Default)]
struct Memory {
    /// Adds that queued nothing, by task and item.
    empty_adds: HashMap<(String, QueueTarget), u32>,
    /// Items seen waiting with nothing current, by job name.
    stranded: HashMap<String, Stranded>,
    /// The one re-add an item gets after an ending inside the attempt,
    /// by job name.
    once: HashMap<String, Once>,
    /// Re-adds whose item was removed and not added back yet, by job name.
    pending: HashMap<String, (QueueTarget, Bitrate)>,
}

#[derive(Debug, Clone, Copy)]
struct Stranded {
    since_ms: i64,
    signed_in: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Once {
    /// The session was dropped and waits for a sign-in.
    SigningIn,
    /// Signed in for the re-add, which has not been sent yet.
    SignedIn,
    /// The item was removed to be added again: no second try.
    ReAdded,
}

/// One answer shared for [`MEMO_MS`].
struct Memo<T>(Mutex<Option<(i64, Arc<T>)>>);

impl<T> Default for Memo<T> {
    fn default() -> Self {
        Memo(Mutex::new(None))
    }
}

impl<T> Memo<T> {
    fn lock(&self) -> MutexGuard<'_, Option<(i64, Arc<T>)>> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn get(&self, now_ms: i64) -> Option<Arc<T>> {
        self.lock()
            .as_ref()
            .filter(|(at, _)| (0..MEMO_MS).contains(&(now_ms - at)))
            .map(|(_, value)| Arc::clone(value))
    }

    fn put(&self, now_ms: i64, value: T) -> Arc<T> {
        let value = Arc::new(value);
        *self.lock() = Some((now_ms, Arc::clone(&value)));
        value
    }

    fn clear(&self) {
        *self.lock() = None;
    }
}

/// What a sign-in found.
enum Signed {
    /// Signed in, as this `/connect` answer shows.
    In(Arc<Connect>),
    Lost,
    NotNow(NotNow),
}

/// How a finished item with failed tracks ends.
#[derive(Debug, PartialEq, Eq)]
enum Ending {
    /// Every failed track was refused for the account.
    AccountErrors,
    /// Every failed track had no file at the bitrate asked.
    WrongBitrate,
    /// Every failed track failed in Deemix itself (its network or disk):
    /// such an error names no cause.
    DeemixFault,
    Other,
}

/// How an item ends, by the causes of its failed tracks. A failure Deemix
/// names no cause for is a class of its own, never left out.
fn ending(item: &QueueItem) -> Ending {
    let causes: Vec<Option<ErrorCause>> = item
        .errors
        .iter()
        .flatten()
        .filter(|error| error.kind == ErrorKind::Track)
        .map(|error| error.errid.map(|id| id.cause))
        .collect();
    let all = |test: fn(Option<ErrorCause>) -> bool| {
        !causes.is_empty() && causes.iter().all(|cause| test(*cause))
    };
    if all(|cause| {
        matches!(
            cause,
            Some(ErrorCause::NotLoggedIn | ErrorCause::WrongLicense)
        )
    }) {
        Ending::AccountErrors
    } else if all(|cause| cause == Some(ErrorCause::WrongBitrate)) {
        Ending::WrongBitrate
    } else if all(|cause| cause.is_none()) {
        Ending::DeemixFault
    } else {
        Ending::Other
    }
}

/// A Deemix failure as the worker sees it: Deemix is unavailable, with a
/// fixed sentence.
fn said(error: &DeemixError) -> &'static str {
    match error {
        DeemixError::BadUrl => "The Deemix URL is not a usable address.",
        DeemixError::InvalidRequest(_) => "Deemix was not asked: the request was not valid.",
        DeemixError::Unavailable(_) | DeemixError::Status { .. } => "Deemix is not answering.",
        DeemixError::NotDeemix { .. } => "This address isn't Deemix.",
        DeemixError::Shape { .. } => "Deemix answered in a shape this version doesn't read.",
        DeemixError::TooLarge { .. } => "Clear finished downloads in Deemix.",
        DeemixError::NotSignedIn => NOT_SIGNED_IN,
        DeemixError::CantStream => "Your Deezer account can't download at that quality.",
        DeemixError::Refused { .. } => "Deemix refused the request.",
    }
}

pub(super) fn unavailable(text: &str) -> SourceError {
    SourceError::Unavailable(text.to_owned())
}

pub(super) fn local(error: StoreError) -> SourceError {
    SourceError::LocalFault(error.to_string())
}

fn not_now(why: NotNow) -> &'static str {
    match why {
        NotNow::NoArlOffered => "Not signed in to Deezer. Sign in on Deemix's page.",
        NotNow::DeezerUnavailable => "Deemix can't reach Deezer: restart it.",
        NotNow::Waiting => "Waiting a few minutes to sign in to Deezer again.",
        NotNow::DidNotTake => "Deemix did not take the Deezer sign-in.",
    }
}

fn flags(connect: &Connect) -> AccountFlags {
    AccountFlags {
        can_stream_lossless: connect.can_stream_lossless(),
        can_stream_hq: connect.can_stream_hq(),
    }
}

/// The tier name the account's settings card line uses.
fn tier_name(bitrate: Bitrate) -> &'static str {
    match bitrate {
        Bitrate::Flac => "FLAC 16-bit",
        Bitrate::Mp3At320 => "MP3 320",
        Bitrate::Mp3At128 => "MP3 128",
    }
}

/// The job name an attempt journals: Deemix's uuid, the task and the
/// source's attempt index.
fn job_name(uuid: &QueueUuid, task_id: &str, index: &str) -> String {
    format!("{}:{task_id}:{index}", uuid.as_str())
}

/// A job name's uuid, task and index.
fn parse_job(job: &str) -> Option<(QueueUuid, &str, &str)> {
    let (uuid, rest) = job.split_once(':')?;
    let (task_id, index) = rest.rsplit_once(':')?;
    Some((QueueUuid::parse(uuid)?, task_id, index))
}

fn bad_job() -> SourceError {
    SourceError::rejected(Reason::ClientDropped, "not a Deemix job name")
}

/// The item and bitrate a uuid names.
fn item_of(uuid: &QueueUuid) -> Option<(QueueTarget, Bitrate)> {
    let mut parts = uuid.as_str().split('_');
    let kind = parts.next()?;
    let id: u64 = parts.next()?.parse().ok()?;
    let bitrate = Bitrate::try_from(parts.next()?.parse::<u8>().ok()?).ok()?;
    let target = match kind {
        "album" => QueueTarget::album(id),
        _ => QueueTarget::track(id),
    };
    Some((target.ok()?, bitrate))
}

fn kind_name(target: QueueTarget) -> &'static str {
    match target.kind() {
        ItemKind::Album => "album",
        ItemKind::Track => "track",
    }
}

/// What a failover blocklists and the tried set holds.
fn identity(target: QueueTarget) -> String {
    format!("deezer:{}:{}", kind_name(target), target.id())
}

/// The job names of every bitrate of one item start with this.
fn holder_prefix(target: QueueTarget) -> String {
    format!("{}_{}_", kind_name(target), target.id())
}

/// The album a Deezer candidate's pin names.
fn album_of(identity: &str) -> Option<u64> {
    identity.strip_prefix("deezer:album:")?.parse().ok()
}

fn unfinished(status: ItemStatus) -> bool {
    matches!(status, ItemStatus::InQueue | ItemStatus::Downloading)
}

/// What an add of `album` queues for `target`: the wanted track for a
/// song, the one track of a one-track album, else the album.
fn queue_target(target: &SearchTarget, album: &Tracklist) -> Option<QueueTarget> {
    if Mode::of(target) == Mode::Song {
        let wanted = pick::paired_track(target, album, *target.wanted.first()?)?;
        return QueueTarget::track(wanted.id).ok();
    }
    if target.wanted.len() == 1
        && let Some(wanted) = target
            .wanted
            .first()
            .and_then(|pos| pick::paired_track(target, album, *pos))
    {
        return QueueTarget::track(wanted.id).ok();
    }
    match album.tracks.as_slice() {
        [only] => QueueTarget::track(only.id).ok(),
        _ => QueueTarget::album(album.id).ok(),
    }
}

/// The downloads folder's real path, when it is there, writable and clear
/// of every other folder. Blocking.
fn check_mount(mount: &Path, neighbours: &MountNeighbours) -> Result<PathBuf, String> {
    let real = std::fs::canonicalize(mount)
        .ok()
        .filter(|real| real.is_dir() && crate::library_ready::writable(real))
        .ok_or_else(|| MOUNT_UNUSABLE.to_owned())?;
    let sets = neighbours().ok_or_else(|| {
        "The folder settings can't be read, so Deemix's folder isn't checked.".to_owned()
    })?;
    folder_clear(&real, sets)
        .map_err(|(kind, _)| format!("Deemix's downloads folder overlaps a {kind}."))?;
    Ok(real)
}

/// Bytes on disk of `paths` below `mount`; a file not there yet counts 0.
/// Blocking.
fn bytes_on_disk(mount: &Path, paths: &[PathBuf]) -> u64 {
    paths
        .iter()
        .filter_map(|path| open_file_beneath(mount, path, RootLinks::Follow).ok())
        .filter_map(|file| file.metadata().ok())
        .map(|meta| meta.len())
        .sum()
}

fn waiting(item: &QueueItem) -> TransferProgress {
    TransferProgress {
        queued_at_client: true,
        files_total: item.size,
        ..TransferProgress::default()
    }
}

fn finished(item: &QueueItem, succeeded: bool) -> TransferProgress {
    let files = item.files.as_deref().unwrap_or_default();
    TransferProgress {
        all_terminal: true,
        all_succeeded: succeeded,
        succeeded_filenames: files.iter().map(|file| file.filename.clone()).collect(),
        files_total: item.size,
        files_completed: u32::try_from(files.len()).unwrap_or(u32::MAX),
        files_failed: item.failed.unwrap_or_default(),
        ..TransferProgress::default()
    }
}

impl DeemixSource {
    #[must_use]
    pub fn new(parts: DeemixParts) -> Self {
        DeemixSource {
            parts,
            connect: Memo::default(),
            queue: Memo::default(),
            tracklists: Mutex::new(HashMap::new()),
            shape_warned: AtomicBool::new(false),
            placing: tokio::sync::Mutex::new(HashMap::new()),
        }
    }

    fn now(&self) -> i64 {
        self.parts.clock.now_ms()
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.parts
            .memory
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A Deemix failure as `Unavailable`. A shape this version does not
    /// read is logged once: polls would repeat it every pass.
    pub(super) fn failed(&self, error: &DeemixError) -> SourceError {
        if matches!(error, DeemixError::Shape { .. })
            && !self.shape_warned.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(%error, "Deemix answered in a shape this version does not read");
        }
        unavailable(said(error))
    }

    /// An item state this version does not read.
    fn unknown_state(&self) -> SourceError {
        self.failed(&DeemixError::Shape {
            route: Route::GetQueue,
            detail: "an item state this version does not read".to_owned(),
        })
    }

    /// Forget the session, so the next call opens one and reads fresh
    /// account flags.
    fn forget_session(&self) {
        self.parts.client.session().drop_cookie();
        self.connect.clear();
    }

    /// `/connect`, shared for [`MEMO_MS`]. The offered sign-in is never
    /// kept.
    pub(super) async fn connect_now(&self) -> Result<Arc<Connect>, DeemixError> {
        if let Some(connect) = self.connect.get(self.now()) {
            return Ok(connect);
        }
        let mut connect = self.parts.client.connect().await?;
        drop(connect.take_arl());
        Ok(self.connect.put(self.now(), connect))
    }

    /// `getQueue`, shared for [`MEMO_MS`].
    pub(super) async fn queue_now(&self) -> Result<Arc<Queue>, DeemixError> {
        if let Some(queue) = self.queue.get(self.now()) {
            return Ok(queue);
        }
        let queue = self.parts.client.queue().await?;
        Ok(self.queue.put(self.now(), queue))
    }

    /// Sign the session in when it needs it, under the session's limits.
    /// A signed-in answer is kept as the `/connect` answer.
    async fn try_sign_in(&self) -> Result<Signed, SourceError> {
        let signed = sign_in_if_needed(&self.parts.client, self.parts.clock.as_ref())
            .await
            .map_err(|error| self.failed(&error))?;
        Ok(match signed {
            SignIn::SignedIn(connect) => Signed::In(self.connect.put(self.now(), *connect)),
            SignIn::Lost => Signed::Lost,
            SignIn::NotNow(why) => Signed::NotNow(why),
        })
    }

    /// As [`Self::try_sign_in`], a session that stays signed out being
    /// `Unavailable`.
    async fn sign_in(&self) -> Result<AccountFlags, SourceError> {
        match self.try_sign_in().await? {
            Signed::In(connect) => Ok(flags(&connect)),
            Signed::Lost => Err(unavailable(LOST)),
            Signed::NotNow(why) => Err(unavailable(not_now(why))),
        }
    }

    /// The account's flags for an add: Deemix reaches Deezer, overwrites
    /// files, and its session is signed in (signing it in when needed).
    async fn account(&self) -> Result<AccountFlags, SourceError> {
        let connect = self.connect_now().await.map_err(|e| self.failed(&e))?;
        if connect.deezer_available != DeezerAvailable::Yes {
            return Err(unavailable(not_now(NotNow::DeezerUnavailable)));
        }
        if connect.settings().overwrite_file != Overwrite::Yes {
            return Err(unavailable("Set Overwrite files to Yes in Deemix."));
        }
        if connect.signed_in() {
            return Ok(flags(&connect));
        }
        self.sign_in().await
    }

    fn quality(&self) -> Result<UsenetPolicy, SourceError> {
        self.parts
            .policy
            .read()
            .map(|policy| UsenetPolicy::from_saved(&policy))
            .ok_or_else(|| unavailable("The download settings don't read."))
    }

    pub(super) async fn mount(&self) -> Result<PathBuf, String> {
        let mount = self.parts.downloads_mount.clone();
        let neighbours = Arc::clone(&self.parts.neighbours);
        tokio::task::spawn_blocking(move || check_mount(&mount, &neighbours))
            .await
            .unwrap_or_else(|_| Err(MOUNT_UNUSABLE.to_owned()))
    }

    async fn task(&self, task_id: &str) -> Result<TaskRow, SourceError> {
        self.parts
            .journal
            .read_task(task_id)
            .await
            .map_err(local)?
            .ok_or_else(|| {
                SourceError::rejected(Reason::NoSource, format!("unknown download task {task_id}"))
            })
    }

    /// What an add for `task` is for. A waiver covers only the pick a
    /// person confirmed (`pinned`).
    async fn add_for(&self, task: &TaskRow, pinned: bool) -> Result<AddFor, SourceError> {
        let task_id = task.id.clone();
        // Read the task row and plan in one snapshot so a newly persisted
        // release_group_mbid (from single-track resolution) and planned_album agree.
        let (fresh_task, plan) = self
            .parts
            .journal
            .read("deemix.plan", move |store| {
                Ok((store.get_task(&task_id)?, store.task_plan(&task_id)?))
            })
            .await
            .map_err(local)?;
        let upgrade = task.origin == DispatchOrigin::Upgrade;
        let group_mbid = fresh_task
            .as_ref()
            .map(|row| row.release_group_mbid.as_str())
            .filter(|mbid| !mbid.is_empty())
            .unwrap_or(task.release_group_mbid.as_str());
        let held_tier = if upgrade && !group_mbid.is_empty() {
            crate::landing::library::held_tier_for_group(
                self.parts.journal.db().db(),
                group_mbid,
                plan.planned_album.as_ref().map(|a| a.album_id.as_str()),
            )
            .await
        } else {
            None
        };
        Ok(AddFor {
            waived: pinned && plan.quality_waived,
            upgrade,
            held_tier,
        })
    }

    /// Whether another task's attempt holds `item`.
    async fn held(&self, task_id: &str, item: QueueTarget) -> Result<bool, SourceError> {
        let holders = self
            .parts
            .journal
            .read_item_holders(&SourceTag::Deezer, &holder_prefix(item), task_id)
            .await
            .map_err(local)?;
        Ok(!holders.is_empty())
    }

    async fn tracklist(&self, id: u64) -> Result<Option<Tracklist>, SourceError> {
        let now = self.now();
        {
            let guard = self
                .tracklists
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((fetched_at, cached)) = guard.get(&id)
                && now - *fetched_at < TRACKLIST_CACHE_TTL_MS
            {
                return Ok(cached.clone());
            }
        }
        let fetched = self
            .parts
            .client
            .album_tracklist(id)
            .await
            .map_err(|error| self.failed(&error))?;
        let now = self.now();
        let mut guard = self
            .tracklists
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|_, (fetched_at, _)| now - *fetched_at < TRACKLIST_CACHE_TTL_MS);
        if !guard.contains_key(&id)
            && guard.len() >= TRACKLIST_CACHE_CAP
            && let Some(oldest_id) = guard
                .iter()
                .min_by_key(|(_, (fetched_at, _))| *fetched_at)
                .map(|(album_id, _)| *album_id)
        {
            guard.remove(&oldest_id);
        }
        guard.insert(id, (now, fetched.clone()));
        Ok(fetched)
    }

    /// The albums that may be `target`'s edition from Deemix's search hits.
    async fn candidates(&self, target: &SearchTarget) -> Result<Vec<Tracklist>, SourceError> {
        let primary = crate::slskd::query::primary_artist(&target.artist).trim();
        let term = if primary.is_empty() {
            target.album_title.clone()
        } else {
            format!("{primary} {}", target.album_title)
        };
        let mut hits = self
            .parts
            .client
            .search_albums(&term, SEARCH_HITS)
            .await
            .map_err(|error| self.failed(&error))?;
        let stripped_target = strip_edition_words(&target.album_title);
        let has_plausible = |hits: &[super::models::SearchAlbum]| {
            hits.iter().any(|hit| {
                pick::artists_agree(&hit.artist.name, &target.artist)
                    && string_dist(&strip_edition_words(&hit.title), &stripped_target)
                        <= pick::TITLE_BOUND
            })
        };
        let stripped_differs = !stripped_target.is_empty()
            && stripped_target != target.album_title.trim().to_lowercase();
        if !has_plausible(&hits) && !primary.is_empty() && stripped_differs {
            let stripped_term = format!("{primary} {stripped_target}");
            match self
                .parts
                .client
                .search_albums(&stripped_term, SEARCH_HITS)
                .await
            {
                Ok(extra) => {
                    for hit in extra {
                        if !hits.iter().any(|seen| seen.id == hit.id) {
                            hits.push(hit);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "Deemix stripped-title fallback search failed; continuing with primary hits"
                    );
                }
            }
        }
        if !has_plausible(&hits)
            && !target.artist.trim().is_empty()
            && !target.album_title.trim().is_empty()
        {
            let title_term = if stripped_differs {
                stripped_target.as_str()
            } else {
                target.album_title.as_str()
            };
            match self
                .parts
                .client
                .search_albums(title_term, SEARCH_HITS)
                .await
            {
                Ok(extra) => {
                    for hit in extra {
                        if pick::artists_agree(&hit.artist.name, &target.artist)
                            && !hits.iter().any(|seen| seen.id == hit.id)
                        {
                            hits.push(hit);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "Deemix title-only fallback search failed; judging primary hits alone"
                    );
                }
            }
        }
        let mut ranked: Vec<(f64, u64)> = hits
            .iter()
            .map(|hit| {
                let title_dist = string_dist(&hit.title, &target.album_title)
                    .min(string_dist(&strip_edition_words(&hit.title), &stripped_target) + 0.02);
                let artist_dist = if pick::artists_agree(&hit.artist.name, &target.artist) {
                    string_dist(&hit.artist.name, &target.artist).min(0.05)
                } else {
                    string_dist(&hit.artist.name, &target.artist)
                };
                let track_penalty = match (hit.nb_tracks, target.tracklist.len()) {
                    (Some(have), want) if want > 0 => {
                        let diff = (have as usize).abs_diff(want);
                        (diff as f64 / want as f64).min(1.0) * 0.25
                    }
                    _ => 0.0,
                };
                (title_dist + artist_dist + track_penalty, hit.id)
            })
            .collect();
        ranked.sort_by(|left, right| left.0.total_cmp(&right.0));
        let mut albums = Vec::new();
        for (_, id) in ranked.into_iter().take(CLOSEST_HITS) {
            if let Some(album) = self.tracklist(id).await? {
                albums.push(album);
            }
        }
        Ok(albums)
    }

    /// The album to queue for `task` and whether it is the pinned pick.
    async fn choose(
        &self,
        task: &TaskRow,
        target: &SearchTarget,
        plan: JobCandidatePlan,
        person: bool,
    ) -> Result<(Tracklist, bool), SourceError> {
        let automatic = automatic_blocklist(&self.parts.journal, task, &SourceTag::Deezer).await?;
        let tried = tried_releases(&self.parts.journal, &task.id, &SourceTag::Deezer).await?;
        let usable = |album: &Tracklist| {
            queue_target(target, album).is_some_and(|item| {
                let identity = identity(item);
                let given_up = self
                    .memory()
                    .empty_adds
                    .get(&(task.id.clone(), item))
                    .is_some_and(|count| *count > EMPTY_ADDS_WAITED);
                !automatic.blocks(&identity) && !tried.contains(&identity) && !given_up
            })
        };
        match plan {
            JobCandidatePlan::Pinned {
                pin: Pin::Release { identity },
                tail,
            } => {
                if let Some(id) = album_of(&identity) {
                    match self.tracklist(id).await? {
                        // A person's pick is taken as they saw it.
                        Some(album) if person => return Ok((album, true)),
                        // The search review's pick still has to fit, and to be one
                        // an automatic pick may take.
                        Some(album) if pick::fit(target, &album).is_ok() && usable(&album) => {
                            return Ok((album, true));
                        }
                        None if person => {
                            return Err(SourceError::rejected(
                                Reason::NoSource,
                                "The Deezer album you picked is no longer there.",
                            ));
                        }
                        _ => {}
                    }
                }
                if !person {
                    for candidate in tail {
                        if let Pin::Release { identity } = candidate.pin
                            && let Some(id) = album_of(&identity)
                            && let Some(album) = self.tracklist(id).await?
                            && usable(&album)
                            && pick::fit(target, &album).is_ok()
                        {
                            return Ok((album, false));
                        }
                    }
                }
            }
            JobCandidatePlan::CachedFailover(candidates) => {
                for candidate in candidates {
                    if let Pin::Release { identity } = candidate.pin
                        && let Some(id) = album_of(&identity)
                        && let Some(album) = self.tracklist(id).await?
                        && usable(&album)
                        && pick::fit(target, &album).is_ok()
                    {
                        return Ok((album, false));
                    }
                }
            }
            JobCandidatePlan::Pinned {
                pin: Pin::Soulseek { .. },
                ..
            }
            | JobCandidatePlan::LiveSearch => {}
        }
        let albums: Vec<Tracklist> = self
            .candidates(target)
            .await?
            .into_iter()
            .filter(usable)
            .collect();
        pick::best_fit(target, &albums)
            .map(|(album, _)| (album.clone(), false))
            .ok_or_else(|| {
                SourceError::rejected(Reason::NoSource, "No Deezer album fits this edition.")
            })
    }
}
