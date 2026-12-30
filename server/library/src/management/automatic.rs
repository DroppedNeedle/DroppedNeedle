//! Automatic management: once an imported or newly identified album is
//! ready, run its library folder's profile on it without asking, after a scan
//! or an import. It only runs for folders whose
//! automatic switch is on and whose dry run is still current, never for
//! an album whose match is unconfirmed (unless "Also manage unconfirmed
//! matches" is on), and always from the album's chosen edition: a new
//! edition re-tags and re-paths the files. A run with a blocked file
//! waits on the operations page with its reasons.
//!
//! Albums wait in `library_management_automatic_queue`. The worker looks
//! at one only a moment after it was last queued and its identification
//! last landed, while no identification of it is queued, running or
//! deferred (so its own writes have settled, and never right after a
//! start), and while no scan runs.
//! Changes to other albums never hold it back. An album it skips for a
//! reason the person can act on stays listed with that reason until it is
//! queued again.

use droppedneedle_kernel::db::Lane;
use rusqlite::{Connection, OptionalExtension as _, params};

use super::models::{JobIntent, JobMode, ManagementError, Origin, Selection, SelectionKind};
use super::organized::{self, AppliedScripts, FileAt, OrganizedPins};
use super::reasons::{self, ItemReason};
use super::service::{JobSpec, Management};
use super::sql::{AlbumFile, AutomaticDueRow, SkippedRow};
use super::{planner, profile, store, takeover};
use crate::edition::status;
use crate::identify::models::AlbumIdentity;
use crate::jobs::{ManagementPhase, OperationState};
use crate::management::settings::{
    activation_is_current_for_root, migration_carry_applies_for_root,
};
use crate::publish::Sandbox;
use crate::publish::snapshots::sha256_hex;
use crate::scan::sqlite_store::{holds_new_files, judge_remembered, remembered};
use droppedneedle_kernel::runtime_config::sections::{
    LibraryManagement, LibraryManagementRootAssignment, UnmatchedAlbumsPolicy,
};

/// How long after it was last queued automatic management looks at an
/// album.
pub const SETTLE_SECONDS: f64 = 30.0;
/// Shown in the skipped list for a waiting album a live identification
/// job holds back; never stored.
const IDENTIFYING: &str = "IDENTIFYING";
/// How many times an album that is not ready yet is looked at again.
const MAX_ATTEMPTS: i64 = 8;
/// First wait before looking again; it doubles each time, up to six hours.
const FIRST_RETRY_SECONDS: f64 = 60.0;
/// `not_before_at` of an album skipped until something changes.
pub(super) const PARKED: i64 = 1_000_000_000_000_000_000;
/// Skip code of an album with files a scan found in a folder it holds
/// back.
pub const SCAN_HELD_BACK: &str = "SCAN_HELD_BACK";
/// Skip code of an album whose last automatic run could not read a
/// source (genres, lyrics, a cover, AcoustID): it is run again by itself.
pub const SOURCES_DEFERRED: &str = "SOURCES_DEFERRED";
/// How long after a run that missed a source each retry comes: about an
/// hour, six hours and a day. After the last one the album is left until
/// something changes.
const SOURCES_RETRY_SECONDS: [f64; 3] = [3600.0, 6.0 * 3600.0, 24.0 * 3600.0];

/// The wait before the retry after `retries`, the last one's once they are
/// used.
fn retry_delay(retries: i64) -> f64 {
    usize::try_from(retries)
        .ok()
        .and_then(|retries| SOURCES_RETRY_SECONDS.get(retries))
        .copied()
        .unwrap_or(SOURCES_RETRY_SECONDS[2])
}

/// An album that waits for MusicBrainz or AcoustID before it is planned.
/// A retry of missed sources waits as one, so it keeps its count and its
/// reason, and is looked at again after the first retry's wait.
fn source_wait(retry: Option<i64>, code: &'static str, now: f64) -> Verdict {
    match retry {
        Some(_) => Verdict::RetryAt(SOURCES_DEFERRED, now + SOURCES_RETRY_SECONDS[0]),
        None => Verdict::Wait(code),
    }
}

/// When the worker first looked, so the first looks after a start wait.
#[derive(Debug, Clone, Default)]
pub struct Settle {
    started_at: Option<f64>,
    /// The library was switched off at the last look, so the pause and
    /// the resume are each logged once.
    library_off: bool,
}

/// Whether the app writes an album's files by itself, and whether it is
/// still to do so.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutomaticWrites {
    pub by_itself: bool,
    pub pending: bool,
}

/// The first checks of a look at an album: whether automatic management
/// would write it at all as things stand.
enum Gate {
    /// Never written by itself until something changes.
    Closed(Verdict),
    /// A scan followed a retag made outside the app: the album is marked
    /// taken over, then parked.
    Follow,
    /// Not ready yet; looked at again later.
    NotYet(Verdict),
    /// A lifted hold let some of the album's files go before the album was
    /// judged as a retag: it is judged now, then the gate is passed again.
    /// `writes` says whether the folder writes the album by itself.
    Judge { writes: bool },
    /// The rest of the look goes on.
    Open(Box<Opened>),
}

/// What the rest of a look needs once the gate is open.
struct Opened {
    files: Vec<AlbumFile>,
    stored: LibraryManagement,
    assignment: LibraryManagementRootAssignment,
    origin: Origin,
    policy: String,
    identity: Option<AlbumIdentity>,
    /// Each file and the revision of the track match it is written from.
    mapping: Vec<(String, u64)>,
}

/// What automatic management decided for one album.
enum Verdict {
    /// A run was queued.
    Started(String),
    /// A retry of the sources the album's last run missed was queued: the
    /// album's retries so far, this one counted.
    Retried(String, i64),
    /// Nothing to do; nothing to tell anyone.
    Done(&'static str),
    /// Skipped until something changes; the reason is shown.
    Park(&'static str),
    /// Not ready yet; look again later (then park).
    Wait(&'static str),
    /// Look again at this time without counting an attempt.
    RetryAt(&'static str, f64),
}

/// An album automatic management skipped, and why.
#[derive(Debug, Clone)]
pub struct SkippedAlbum {
    pub album_id: String,
    pub album_title: String,
    pub artist_name: Option<String>,
    pub reason: ItemReason,
    pub attempts: i64,
    pub updated_at: f64,
}

fn reason(code: &str, message: &str, action: &str) -> ItemReason {
    ItemReason {
        code: code.to_owned(),
        message: message.to_owned(),
        action: action.to_owned(),
    }
}

/// A skip code in words, with what to do about it.
pub fn skip_reason(code: &str) -> ItemReason {
    match code {
        "ACTIVATION_STALE" => reason(
            code,
            "The library folder's dry run is out of date, so automatic management is paused for it.",
            "Run and confirm a new dry run on the Automation tab of Library Management.",
        ),
        "RESTORED" => reason(
            code,
            "You put this album back to its original files, so automatic management leaves it alone.",
            "Make a preview by hand if you want it managed again.",
        ),
        "EXCLUDED" => reason(
            code,
            "This album is kept out of file organizing.",
            "Use \"Manage it again\" on the album page.",
        ),
        code if code == reasons::KEEPS_OWN_TAGS.code => reasons::keeps_own_tags(),
        takeover::TAKEN_OVER => reason(
            code,
            "This album's files were changed outside DroppedNeedle, so it is left unmanaged.",
            "Choose \"Manage it again\" on the album page to have DroppedNeedle retag and rename it from its edition.",
        ),
        "SPANS_FOLDERS" => reason(
            code,
            "This album's files are in more than one library folder.",
            "Move them into one folder, or manage the album with a preview by hand.",
        ),
        "PREVIEW_BLOCKED" => reason(
            code,
            "The last automatic run for this album has files that can't be managed.",
            "Open it on the operations page; each file says why. Automatic management leaves it alone until the album, its match, or its profile changes.",
        ),
        "RELEASE_NOT_SELECTED" => reasons::release_not_selected(),
        "CUSTOM_EDITION" => reason(
            code,
            "This album is a custom edition, and the library folder does not manage custom editions automatically.",
            "Turn on \"Include Custom editions\" for the folder on the Automation tab of Library Management, or manage the album with a preview by hand.",
        ),
        "METADATA_UNAVAILABLE" => reason(
            code,
            "MusicBrainz credits for this album could not be read, so it waits.",
            "Nothing to do: it is looked at again by itself, at least every six hours.",
        ),
        "ACOUSTID_UNAVAILABLE" => reason(
            code,
            "AcoustID could not be reached for this album's AcoustID IDs, so it waits.",
            "Nothing to do: it is looked at again by itself, at least every six hours.",
        ),
        SOURCES_DEFERRED => reason(
            code,
            "Genres, lyrics, a cover or AcoustID IDs could not be read when this album was last written.",
            "Nothing to do: it is run again by itself about an hour, six hours and a day later. After that, preview it by hand to try again.",
        ),
        IDENTIFYING => reason(
            code,
            "This album is being identified, so it waits.",
            "Nothing to do: it goes ahead once identification finishes.",
        ),
        "UNCONFIRMED_MATCH" => reasons::unconfirmed_match(),
        "IDENTITY_NOT_ACCEPTED" => reasons::identity_not_accepted(),
        "TRACK_NOT_MAPPED" => reasons::track_not_mapped(),
        SCAN_HELD_BACK => reason(
            code,
            "The last scan of this album's library folder found most of its files gone at once, and this album's files arrived after that. DroppedNeedle leaves them alone in case they are your own retag.",
            "Usually nothing to do: the next full scan of the folder lets the album go ahead. If a drive or share is not mounted, mount it and scan again. If you deleted files there on purpose, the scan holds the folder until you remove the albums they belonged to from the library. To have this album written now, preview it by itself.",
        ),
        _ => reason(
            "MANAGEMENT_FAILED",
            "Automatic management could not look at this album.",
            "It tries again when the album changes; the server log has the details.",
        ),
    }
}

/// Queue one album for automatic management (an import landed, its
/// identification settled, or its edition changed). A queued album is
/// looked at again from the start.
pub fn queue(conn: &Connection, album_id: &str, now: f64) -> rusqlite::Result<()> {
    conn.execute(
        crate::management::sql::QUEUE.text(),
        params![album_id, crate::clock::ms(now), SOURCES_DEFERRED],
    )?;
    Ok(())
}

/// Drop any unstamped automatic-management queue row for `album_id`,
/// preserving rows stamped as retagged by hand.
pub(crate) fn drop_unstamped(conn: &Connection, album_id: &str) -> rusqlite::Result<()> {
    conn.prepare_cached(crate::management::sql::DROP_UNSTAMPED_AUTOMATIC_QUEUE_ROW.text())?
        .execute(params![album_id])?;
    Ok(())
}

/// After an automatic run of the album: when it missed a source, it waits
/// for its next retry (or, once the retries are used, until something
/// changes); when it missed none, any retry it waited for is done with.
pub(super) fn after_run(
    conn: &Connection,
    album_id: &str,
    missed_sources: bool,
    now: f64,
) -> rusqlite::Result<()> {
    if !missed_sources {
        conn.execute(
            crate::management::sql::DROP_SOURCES_RETRY.text(),
            params![album_id, SOURCES_DEFERRED],
        )?;
        return Ok(());
    }
    let [first, second, third] = SOURCES_RETRY_SECONDS.map(|delay| crate::clock::ms(now + delay));
    conn.execute(
        crate::management::sql::QUEUE_SOURCES_RETRY.text(),
        params![
            album_id,
            crate::clock::ms(now),
            SOURCES_DEFERRED,
            first,
            second,
            third,
            PARKED
        ],
    )?;
    Ok(())
}

/// Queue an album a scan followed across a retag, with the stamp that
/// makes automatic management leave it unmanaged before it plans anything
/// (`retag_followed_at`, in milliseconds). Only for an album with an
/// edition someone chose and no file the app has a record of: the app
/// would otherwise write the edition's old name over the retag. [`queue`]
/// keeps the stamp; marking the album or handing it back clears it.
/// Returns whether a queue row was stamped (`false` when the album is gone
/// or carries a person's decline).
pub(crate) fn stamp_retag_followed(
    conn: &Connection,
    album_id: &str,
    now: f64,
) -> rusqlite::Result<bool> {
    queue(conn, album_id, now)?;
    let updated = conn.execute(
        crate::management::sql::STAMP_RETAG_FOLLOWED.text(),
        params![album_id, crate::clock::ms(now)],
    )?;
    Ok(updated > 0)
}

/// Whether a person asked for the album's taken-over mark to be lifted and
/// the worker has yet to do it.
fn hand_back_stamped(conn: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .query_row(
            crate::management::sql::HAND_BACK_STAMPED.text(),
            params![album_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Whether the album waits with a scan's retag stamp.
fn retag_followed(conn: &Connection, album_id: &str) -> rusqlite::Result<bool> {
    Ok(conn
        .query_row(
            crate::management::sql::RETAG_FOLLOWED.text(),
            params![album_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// Look again at the skipped albums whose reason may have gone (`None`
/// wakes every one).
pub fn wake(conn: &Connection, code: Option<&str>, now: f64) -> rusqlite::Result<usize> {
    let changed = conn.execute(
        crate::management::sql::WAKE.text(),
        params![crate::clock::ms(now), code],
    )?;
    if changed > 0 {
        droppedneedle_kernel::db::notify_on_commit(crate::jobs::MANAGEMENT_WAKEUP);
    }
    Ok(changed)
}

/// A file's place and stat signature computed from an already-opened [`FileStat`].
/// Matches [`path_revision`] identically for all non-negative unix timestamps.
pub fn path_revision_from_stat(
    root_id: &str,
    relative_path: &str,
    stat: crate::publish::paths::FileStat,
) -> String {
    let ctime_sec = stat.ctime_ns.div_euclid(1_000_000_000);
    let ctime_nsec = stat.ctime_ns.rem_euclid(1_000_000_000);
    sha256_hex(
        format!(
            "{root_id}\u{0}{relative_path}\u{0}{}\u{0}{}\u{0}{ctime_sec}.{ctime_nsec}",
            stat.size, stat.mtime_ns
        )
        .as_bytes(),
    )
}

/// A file's place and stat signature: changes when the file is moved,
/// rewritten or touched, without hashing its bytes. The change time is
/// in it so a rewrite that put the modified time back still counts.
pub fn path_revision(sandbox: &Sandbox, root_id: &str, relative_path: &str) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;
    let path = sandbox.resolve_no_symlink(root_id, relative_path).ok()?;
    let meta = std::fs::symlink_metadata(&path).ok()?;
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let changed = (meta.ctime(), meta.ctime_nsec());
    Some(sha256_hex(
        format!(
            "{root_id}\u{0}{relative_path}\u{0}{}\u{0}{modified}\u{0}{}.{}",
            meta.len(),
            changed.0,
            changed.1
        )
        .as_bytes(),
    ))
}

/// Queue an album for automatic management. A failure only logs: the
/// album is then managed by hand, never left half done. Blocking.
pub(crate) fn queue_automatic_management(
    db: &droppedneedle_kernel::db::Db,
    clock: &dyn droppedneedle_kernel::clock::Clock,
    album_id: &str,
) {
    let queued = db.write_blocking(Lane::Background, "management.queue_automatic", |tx| {
        Ok::<_, droppedneedle_kernel::db::DbError>(queue(tx, album_id, clock.now_secs())?)
    });
    if let Err(error) = queued {
        tracing::warn!(%error, album_id, "album not queued for automatic management");
    }
}

/// One indexed file of an album.
pub(super) fn album_files(conn: &Connection, album_id: &str) -> rusqlite::Result<Vec<AlbumFile>> {
    let mut statement = conn.prepare_cached(crate::management::sql::ALBUM_FILES.text())?;
    let rows = statement.query_map(params![album_id], AlbumFile::read)?;
    rows.collect()
}

/// How the album came in, when its folder manages albums that came in
/// that way without asking. `None` when it does not.
fn automatic_origin(
    assignment: &droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment,
    files: &[AlbumFile],
) -> Option<Origin> {
    let origin = if files.iter().any(|file| file.ingest_source == "download") {
        Origin::Acquisition
    } else if files
        .iter()
        .any(|file| file.ingest_source.starts_with("drop"))
    {
        Origin::DropImport
    } else {
        Origin::ScanDiscovered
    };
    let triggered = match origin {
        Origin::Acquisition => assignment.automatic_acquisitions,
        Origin::DropImport => assignment.automatic_drop_imports,
        _ => assignment.automatic_scan_discovered,
    };
    (assignment.enabled && triggered).then_some(origin)
}

impl Management {
    /// Whether the album sits in one folder that manages it without
    /// asking: the test automatic management makes before it looks.
    pub(super) fn managed_automatically(&self, album_id: &str) -> Result<bool, ManagementError> {
        let files = self
            .parts
            .db
            .read_blocking("management.managed_automatically", |conn| {
                Ok::<_, ManagementError>(album_files(conn, album_id)?)
            })?;
        let Some(first) = files.first() else {
            return Ok(false);
        };
        if files.iter().any(|file| file.root_id != first.root_id) {
            return Ok(false);
        }
        let assignment = profile::root_assignment(&self.settings()?, &first.root_id);
        Ok(automatic_origin(&assignment, &files).is_some())
    }

    /// Whether the app writes the album's files by itself (the first
    /// checks of a look would let it through, a stamped hand-back counting
    /// as done), and whether such a write is still to come: an automatic
    /// run for the album is open, or its queue row is neither parked nor
    /// waiting on a blocked preview. Blocking.
    pub fn writes_by_itself(&self, album_id: &str) -> Result<AutomaticWrites, ManagementError> {
        let open = match self.automatic_gate(album_id, true)? {
            Gate::Closed(_) | Gate::Follow | Gate::Judge { writes: false } => false,
            // A file with no track to map to stays so once the album's files
            // are placed and matched (a file the chosen edition has no track
            // for), and the look parks: only a placing or a matching still
            // to come can map it.
            Gate::NotYet(Verdict::Wait("TRACK_NOT_MAPPED")) => {
                self.parts
                    .db
                    .read_blocking("management.placing_attempts", |conn| {
                        Ok::<_, ManagementError>(
                            status::placing_attempts(conn, album_id)?.is_some()
                                || status::identifying(conn, album_id)?,
                        )
                    })?
            }
            Gate::NotYet(_) | Gate::Judge { writes: true } | Gate::Open(_) => true,
        };
        if !open {
            return Ok(AutomaticWrites::default());
        }
        let pending = self
            .parts
            .db
            .read_blocking("management.pending_writes", |conn| {
                Ok::<_, ManagementError>(conn.query_row(
                    crate::management::sql::WRITES_BY_ITSELF.text(),
                    params![
                        album_id,
                        PARKED,
                        store::KIND,
                        OperationState::Queued,
                        OperationState::Running,
                        OperationState::Paused,
                    ],
                    |row| row.get(0),
                )?)
            })?;
        Ok(AutomaticWrites {
            by_itself: true,
            pending,
        })
    }

    /// Whether an indexed file of the album sits in a folder that keeps
    /// its own tags, by the live folder settings. Blocking.
    pub fn keeps_own_tags(&self, album_id: &str) -> Result<bool, ManagementError> {
        let files = self
            .parts
            .db
            .read_blocking("management.album_files", |conn| {
                Ok::<_, ManagementError>(album_files(conn, album_id)?)
            })?;
        let registry = self.parts.core.live_registry();
        Ok(files
            .iter()
            .any(|file| planner::keeps_own_tags(&registry, &file.root_id, &file.relative_path)))
    }

    /// Look at the next waiting album that has settled, while no scan
    /// runs. True when one was looked at or handed back. Blocking.
    pub fn automatic_step(&self, settle: &mut Settle) -> Result<bool, ManagementError> {
        self.step_at(settle, self.parts.clock.now_secs())
    }

    /// [`Self::automatic_step`] at `now` (unix seconds). Blocking.
    pub(crate) fn step_at(&self, settle: &mut Settle, now: f64) -> Result<bool, ManagementError> {
        // Albums a person handed back all at once come first, one a step.
        // That writes no music file, so it waits for neither a scan nor a
        // settled album.
        if let Some(album_id) = self
            .parts
            .db
            .read_blocking("management.next_stamped", |conn| {
                Ok::<_, ManagementError>(takeover::next_stamped(conn, now)?)
            })?
        {
            return match takeover::hand_back(&self.parts.publishing, &album_id, None) {
                Ok(_) => Ok(true),
                // Not a try that failed: the loop waits and it goes again.
                Err(error @ ManagementError::Busy(_)) => Err(error),
                Err(error) => {
                    // It waits before its next try; the loop pauses too.
                    tracing::warn!(%error, album_id, "album not handed back; tried again later");
                    self.parts.db.write_blocking(
                        Lane::Background,
                        "management.hand_back_failed",
                        |tx| {
                            Ok::<_, ManagementError>(takeover::hand_back_failed(
                                tx, &album_id, now,
                            )?)
                        },
                    )?;
                    Ok(false)
                }
            };
        }
        if !self.parts.coordinator.current().is_empty() {
            return Ok(false);
        }
        // The first looks after a start wait the settle window too, so a
        // boot-time scan or import can begin first.
        let started_at = *settle.started_at.get_or_insert(now);
        if now - started_at < SETTLE_SECONDS {
            return Ok(false);
        }
        // While the library is switched off nothing new is planned: the
        // albums wait in the queue for the first look after it is back on.
        let off = self.library_off();
        if off != settle.library_off {
            settle.library_off = off;
            if off {
                tracing::info!("automatic management paused: the library is switched off");
            } else {
                tracing::info!("automatic management resumed: the library is switched on");
            }
        }
        if off {
            return Ok(false);
        }
        if planner::manage_unconfirmed(&self.parts) {
            self.parts
                .db
                .write_blocking(Lane::Background, "management.wake", |conn| {
                    Ok::<_, ManagementError>(wake(conn, Some("UNCONFIRMED_MATCH"), now)?)
                })?;
        }
        self.look_at_due(now, Some(now - SETTLE_SECONDS))
    }

    /// Look at the next album due at `now`. With `settled_before`, only
    /// one queued by then whose identification is not live and has not
    /// landed since. A busy read
    /// is an error, never an empty queue. Blocking.
    pub(crate) fn look_at_due(
        &self,
        now: f64,
        settled_before: Option<f64>,
    ) -> Result<bool, ManagementError> {
        if self.library_off() {
            return Ok(false);
        }
        let due = self
            .parts
            .db
            .read_blocking("management.automatic_due", |conn| {
                Ok::<_, ManagementError>(
                    conn.query_row(
                        super::sql::AUTOMATIC_DUE.text(),
                        params![crate::clock::ms(now), settled_before.map(crate::clock::ms)],
                        AutomaticDueRow::read,
                    )
                    .optional()?,
                )
            })?;
        let Some(AutomaticDueRow {
            local_album_id: album_id,
            attempts,
            last_reason_code,
        }) = due
        else {
            return Ok(false);
        };
        let retries = (last_reason_code.as_deref() == Some(SOURCES_DEFERRED)).then_some(attempts);
        let verdict = match self.automatic_verdict(&album_id, retries, now) {
            Ok(verdict) => verdict,
            // A busy database says nothing about the album: it stays due,
            // the try is not counted, and the loop waits before the next.
            Err(error @ ManagementError::Busy(_)) => return Err(error),
            Err(error) => {
                tracing::warn!(%error, album_id, "automatic management could not look at an album");
                Verdict::Wait("MANAGEMENT_FAILED")
            }
        };
        // (next look, attempts added, reason shown); `None` drops the row.
        let next: Option<(i64, i64, &str)> = match verdict {
            Verdict::Started(job_id) => {
                tracing::info!(album_id, job_id, "automatic management started");
                None
            }
            // The row keeps the count. The run's end sets when the next
            // retry comes; this time stands only if it never ends.
            Verdict::Retried(job_id, retry) => {
                tracing::info!(
                    album_id,
                    job_id,
                    retry,
                    "automatic management retries the sources an album missed"
                );
                let fallback = usize::try_from(retry)
                    .ok()
                    .and_then(|retry| SOURCES_RETRY_SECONDS.get(retry))
                    .map_or(PARKED, |delay| crate::clock::ms(now + delay));
                Some((fallback, 1, SOURCES_DEFERRED))
            }
            Verdict::Done(code) => {
                tracing::debug!(album_id, code, "automatic management has nothing to do");
                None
            }
            Verdict::Park(code) => {
                tracing::info!(album_id, code, "automatic management skipped an album");
                Some((PARKED, 0, code))
            }
            // MusicBrainz or AcoustID coming back is something the worker
            // sees by itself, so those waits never park.
            Verdict::Wait(code)
                if attempts + 1 >= MAX_ATTEMPTS
                    && !matches!(code, "METADATA_UNAVAILABLE" | "ACOUSTID_UNAVAILABLE") =>
            {
                tracing::info!(
                    album_id,
                    code,
                    "automatic management stopped waiting for an album"
                );
                Some((PARKED, 1, code))
            }
            Verdict::Wait(code) => {
                let delay = (FIRST_RETRY_SECONDS * 2f64.powi(attempts as i32)).min(6.0 * 3600.0);
                Some((crate::clock::ms(now + delay), 1, code))
            }
            Verdict::RetryAt(code, at) => {
                Some((crate::clock::ms(at.max(now + FIRST_RETRY_SECONDS)), 0, code))
            }
        };
        self.parts
            .db
            .write_blocking(Lane::Background, "management.automatic_settle", |conn| {
                match next {
                    None => conn.execute(
                        crate::management::sql::DROP_AUTOMATIC_QUEUE_ROW.text(),
                        params![album_id],
                    )?,
                    Some((at, added, code)) => conn.execute(
                        crate::management::sql::PUT_OFF_AUTOMATIC_ALBUM.text(),
                        params![album_id, added, at, code, SOURCES_DEFERRED],
                    )?,
                };
                Ok::<_, ManagementError>(())
            })?;
        Ok(true)
    }

    /// Albums automatic management skipped, newest first. Blocking.
    pub fn automatic_skipped(&self, limit: i64) -> Result<Vec<SkippedAlbum>, ManagementError> {
        self.parts
            .db
            .read_blocking("management.automatic_skipped", |conn| {
                let mut statement =
                    conn.prepare_cached(crate::management::sql::AUTOMATIC_SKIPPED.text())?;
                let rows = statement
                    .query_map(params![limit.clamp(1, 200), IDENTIFYING], SkippedRow::read)?;
                Ok(rows
                    .map(|row| {
                        row.map(|row| SkippedAlbum {
                            album_id: row.local_album_id,
                            album_title: row.title,
                            artist_name: row.album_artist_name,
                            reason: skip_reason(&row.reason_code),
                            attempts: row.attempts,
                            updated_at: crate::clock::at_secs(row.queued_at),
                        })
                    })
                    .collect::<rusqlite::Result<_>>()?)
            })
    }

    /// The first checks of a look, which write nothing. `passing_hand_back`
    /// lets a taken-over album whose hand-back is stamped through, as the
    /// worker lifts its mark before it looks again.
    fn automatic_gate(
        &self,
        album_id: &str,
        passing_hand_back: bool,
    ) -> Result<Gate, ManagementError> {
        let files = self
            .parts
            .db
            .read_blocking("management.album_files", |conn| {
                Ok::<_, ManagementError>(album_files(conn, album_id)?)
            })?;
        let Some(first) = files.first() else {
            return Ok(Gate::Closed(Verdict::Done("ALBUM_GONE")));
        };
        if files.iter().any(|file| file.root_id != first.root_id) {
            return Ok(Gate::Closed(Verdict::Park("SPANS_FOLDERS")));
        }
        let stored = self.settings()?;
        let assignment = profile::root_assignment(&stored, &first.root_id);
        let Some(origin) = automatic_origin(&assignment, &files) else {
            // A followed retag keeps its stamp while the folder can still
            // write the album by itself some other way (an acquisition into
            // it, say): it is marked rather than dropped.
            let writes_some = assignment.enabled
                && (assignment.automatic_acquisitions
                    || assignment.automatic_drop_imports
                    || assignment.automatic_scan_discovered);
            if writes_some
                && self
                    .parts
                    .db
                    .read_blocking("management.retag_followed", |conn| {
                        Ok::<_, ManagementError>(retag_followed(conn, album_id)?)
                    })?
            {
                return Ok(Gate::Follow);
            }
            // A held album let go before it was judged is judged here too,
            // once its match would be written, so a preview of many albums
            // cannot write it over a retag.
            if self.judged_by_hand(album_id)? {
                return Ok(Gate::Judge { writes: false });
            }
            return Ok(Gate::Closed(Verdict::Done("NOT_AUTOMATIC")));
        };
        let registry = self.parts.core.live_registry();
        let policy = registry.fingerprint().to_owned();
        let pinned_policy = self.activation_policy_revision()?;
        let root_policy = registry
            .resolve(&first.root_id)
            .map(crate::policy::scan_root_revision);
        if !activation_is_current_for_root(
            &stored,
            &assignment,
            root_policy.as_deref(),
            &pinned_policy,
        ) && !migration_carry_applies_for_root(
            &stored,
            &assignment,
            root_policy.as_deref(),
            &pinned_policy,
        ) {
            return Ok(Gate::Closed(Verdict::Park("ACTIVATION_STALE")));
        }
        let activated_at = assignment.activation_confirmed_at.unwrap_or(0.0);
        let manage_unconfirmed = planner::manage_unconfirmed(&self.parts);
        let (
            states,
            excluded,
            held,
            retag_is_followed,
            custom_active,
            match_gate,
            settled_unmatched,
            identifying,
        ) = self
            .parts
            .db
            .read_blocking("management.automatic_gate", |conn| {
                let mut states = Vec::with_capacity(files.len());
                for file in &files {
                    states.push(store::track_state(conn, &file.id)?);
                }
                let excluded = conn
                    .query_row(
                        crate::management::sql::AUTOMATIC_GATE.text(),
                        params![album_id],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                let held = takeover::is_marked(conn, album_id)?
                    && !(passing_hand_back && hand_back_stamped(conn, album_id)?);
                let retag_is_followed = retag_followed(conn, album_id)?;
                let custom_active = super::custom::active(conn, album_id)?.is_some();
                let match_gate = planner::match_gate(conn, album_id, manage_unconfirmed)?;
                let declined: bool = conn
                    .prepare_cached(crate::management::sql::ALBUM_DECLINED.text())?
                    .query_row(params![album_id], |row| row.get(0))?;
                let settled_unmatched = !declined
                    && planner::match_gate(conn, album_id, false)?
                        .is_some_and(|reason| reason.code == "UNMATCHED_ALBUM");
                let identifying = status::identifying(conn, album_id)?;
                Ok::<_, ManagementError>((
                    states,
                    excluded,
                    held,
                    retag_is_followed,
                    custom_active,
                    match_gate,
                    settled_unmatched,
                    identifying,
                ))
            })?;
        let restored = states
            .iter()
            .flatten()
            .any(|state| state.restored() && state.managed_at.is_none_or(|at| at >= activated_at));
        if restored {
            return Ok(Gate::Closed(Verdict::Park("RESTORED")));
        }
        if excluded {
            return Ok(Gate::Closed(Verdict::Park("EXCLUDED")));
        }
        if files
            .iter()
            .any(|file| planner::keeps_own_tags(&registry, &file.root_id, &file.relative_path))
        {
            return Ok(Gate::Closed(Verdict::Park(reasons::KEEPS_OWN_TAGS.code)));
        }
        // The only place an automatic file write starts: an album the app
        // stepped back from waits here until a person hands it back.
        if held {
            return Ok(Gate::Closed(Verdict::Park(takeover::TAKEN_OVER)));
        }
        // A scan followed the album across a retag made outside the app,
        // over an edition someone chose. A record the app wrote since does
        // not cancel it: that write took the retagged bytes as they were.
        if retag_is_followed {
            return Ok(Gate::Follow);
        }
        let pinned_profile = profile::pin_assignment(&stored, &assignment)?;
        let local_tags_enabled =
            pinned_profile.profile.identity.unmatched_albums == UnmatchedAlbumsPolicy::LocalTags;
        let (identity, mapping) = match self.parts.identify_store.album_identity(album_id)? {
            None => {
                if !local_tags_enabled {
                    return Ok(Gate::NotYet(Verdict::Wait("IDENTITY_NOT_ACCEPTED")));
                }
                if identifying {
                    return Ok(Gate::NotYet(Verdict::Wait(IDENTIFYING)));
                }
                if !settled_unmatched {
                    return Ok(Gate::NotYet(Verdict::Wait("IDENTITY_NOT_ACCEPTED")));
                }
                let mapping = files.iter().map(|file| (file.id.clone(), 0)).collect();
                (None, mapping)
            }
            Some(identity) => {
                // A custom edition is managed automatically only where the folder
                // says so.
                let custom = identity.release_mbid.is_none()
                    && identity.release_group_mbid.is_some()
                    && custom_active;
                if custom && !assignment.automatic_custom_editions {
                    return Ok(Gate::Closed(Verdict::Park("CUSTOM_EDITION")));
                }
                let identities = &self.parts.identify_store;
                if !custom
                    && (identity.release_mbid.is_none() || identity.release_group_mbid.is_none())
                {
                    return Ok(Gate::Closed(Verdict::Park("RELEASE_NOT_SELECTED")));
                }
                let track_ids: Vec<String> = files.iter().map(|file| file.id.clone()).collect();
                let track_identities = identities.track_identities(&track_ids)?;
                let mut mapping = Vec::with_capacity(files.len());
                for (file, track_identity) in files.iter().zip(track_identities) {
                    match track_identity {
                        Some(track)
                            if track.recording_mbid.is_some()
                                && track.release_track_mbid.is_some() =>
                        {
                            mapping.push((file.id.clone(), track.row_revision));
                        }
                        // A custom edition's file may have no recording at all.
                        track if custom => {
                            mapping.push((
                                file.id.clone(),
                                track.map_or(0, |track| track.row_revision),
                            ));
                        }
                        _ => return Ok(Gate::NotYet(Verdict::Wait("TRACK_NOT_MAPPED"))),
                    }
                }
                if match_gate.is_some() {
                    // Confirming the match, or turning on "Also manage unconfirmed
                    // matches", looks at the album again.
                    return Ok(Gate::Closed(Verdict::Park("UNCONFIRMED_MATCH")));
                }
                (Some(identity), mapping)
            }
        };
        // Last, so it stops only a look that would write: new files in a
        // folder the scan holds back may be a person's retag the takeover
        // checks cannot see yet. The album goes ahead once a scan settles
        // the folder.
        if self
            .parts
            .db
            .read_blocking("management.holds_new_files", |conn| {
                Ok::<_, ManagementError>(holds_new_files(conn, album_id)?)
            })?
        {
            return Ok(Gate::NotYet(Verdict::Park(SCAN_HELD_BACK)));
        }
        // A held album let go before it could be judged as a retag is
        // judged on the edition about to be written, before the first write.
        if self
            .parts
            .db
            .read_blocking("management.remembered", |conn| {
                Ok::<_, ManagementError>(remembered(conn, album_id)?)
            })?
        {
            return Ok(Gate::Judge { writes: true });
        }
        Ok(Gate::Open(Box::new(Opened {
            files,
            stored,
            assignment,
            origin,
            policy,
            identity,
            mapping,
        })))
    }

    /// Whether an album in a folder that does not write it by itself is
    /// judged as a retag at its look: a lifted hold let some of its files
    /// go unjudged, and its match names a release the match gate lets
    /// through.
    fn judged_by_hand(&self, album_id: &str) -> Result<bool, ManagementError> {
        if !self
            .parts
            .db
            .read_blocking("management.judged_by_hand_remembered", |conn| {
                Ok::<_, ManagementError>(remembered(conn, album_id)?)
            })?
        {
            return Ok(false);
        }
        let names_release = self
            .parts
            .identify_store
            .album_identity(album_id)?
            .is_some_and(|identity| identity.release_mbid.is_some());
        if !names_release {
            return Ok(false);
        }
        let manage_unconfirmed = planner::manage_unconfirmed(&self.parts);
        Ok(self
            .parts
            .db
            .read_blocking("management.judged_by_hand_match_gate", |conn| {
                Ok::<_, ManagementError>(planner::match_gate(conn, album_id, manage_unconfirmed)?)
            })?
            .is_none())
    }

    /// `retries` is set for an album waiting to retry the sources its last
    /// run missed: how many retries it has had.
    fn automatic_verdict(
        &self,
        album_id: &str,
        retries: Option<i64>,
        now: f64,
    ) -> Result<Verdict, ManagementError> {
        let mut gate = self.automatic_gate(album_id, false)?;
        if let Gate::Judge { .. } = gate {
            if self.parts.db.write_blocking(
                Lane::Background,
                "management.judge_remembered",
                |tx| {
                    Ok::<_, ManagementError>(judge_remembered(
                        tx,
                        album_id,
                        self.parts.clock.now_secs(),
                    )?)
                },
            )? {
                return Ok(Verdict::Park(takeover::TAKEN_OVER));
            }
            // The album's remembered rows are gone, so the gate does not
            // ask again.
            gate = self.automatic_gate(album_id, false)?;
        }
        let opened = match gate {
            Gate::Closed(verdict) | Gate::NotYet(verdict) => return Ok(verdict),
            Gate::Follow => {
                self.parts.db.write_blocking(
                    Lane::Background,
                    "management.mark_followed",
                    |tx| {
                        Ok::<_, ManagementError>(takeover::mark_followed(
                            tx,
                            album_id,
                            self.parts.clock.now_secs(),
                        )?)
                    },
                )?;
                return Ok(Verdict::Park(takeover::TAKEN_OVER));
            }
            // Only a scan's end in between remembers rows again: looked at
            // again shortly.
            Gate::Judge { .. } => return Ok(Verdict::RetryAt(SCAN_HELD_BACK, 0.0)),
            Gate::Open(opened) => *opened,
        };
        let Opened {
            files,
            stored,
            assignment,
            origin,
            policy,
            identity,
            mapping,
        } = opened;
        let pinned = profile::pin_assignment(&stored, &assignment)?;
        let revisions = profile::revisions(&stored, &pinned, &policy);
        let sandbox = self.parts.publishing.publish_sandbox().ok();
        let at: Vec<FileAt<'_>> = files
            .iter()
            .map(|file| FileAt {
                track_id: &file.id,
                root_id: &file.root_id,
                relative_path: &file.relative_path,
            })
            .collect();
        let prefer_local_cover_art = self.parts.settings.prefer_local_cover_art();
        let embedded_enabled = pinned.profile.artwork.embedded_enabled;
        let organized_pins = OrganizedPins {
            profile_id: &pinned.profile.id,
            profile_revision: &revisions.profile,
            older_profile_revisions: profile::pre_migration_revisions(&pinned.profile),
            naming_revision: &revisions.naming,
            tagging_scripts: organized::script_pins(&pinned.tagging_scripts),
            expected_root: None,
            tracks_local_folder_artwork: embedded_enabled
                && !super::planner::uses_edition_cover(&pinned.profile)
                && prefer_local_cover_art,
            tracks_unmatched_folder_artwork: embedded_enabled,
        };
        // A library whose places cannot be read now has nothing organized.
        let managed = match sandbox.as_ref() {
            Some(sandbox) => self.already_organized(
                album_id,
                &at,
                &organized_pins,
                sandbox,
                &mut AppliedScripts::default(),
            )?,
            None => false,
        };
        if managed {
            return Ok(Verdict::Done("ALREADY_MANAGED"));
        }
        let key_material = format!(
            "{album_id}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}",
            identity
                .as_ref()
                .map_or(0, |identity| identity.row_revision),
            mapping
                .iter()
                .map(|(id, revision)| format!("{id}:{revision}"))
                .collect::<Vec<_>>()
                .join(","),
            files
                .iter()
                .map(|file| file.stat_revision.as_str())
                .collect::<Vec<_>>()
                .join(","),
            revisions.profile,
            revisions.settings,
            revisions.policy,
        );
        // An edited tagging script asks for a run of its own. Left out
        // when the profile runs none, so those keys stay as they were.
        let key_material = if pinned.tagging_scripts.is_empty() {
            key_material
        } else {
            let scripts: Vec<String> = pinned
                .tagging_scripts
                .iter()
                .map(|script| format!("{}:{}", script.id, script.revision))
                .collect();
            format!("{key_material}\u{0}scripts:{}", scripts.join(","))
        };
        // A hand-back asks for a fresh look, and a changed folder cover asks
        // for a fresh run when this profile embeds local folder art.
        let (hand_backs, folder_art_hash) =
            self.parts
                .db
                .read_blocking("management.automatic_key_inputs", |conn| {
                    let hand_backs = takeover::hand_backs(conn, album_id)?;
                    let release = organized::applied_release(conn, album_id, identity.as_ref())?;
                    let folder_art_hash =
                        if organized_pins.tracks_folder_artwork_for(release.as_deref()) {
                            store::album_folder_artwork(conn, album_id)?.map(|art| art.content_hash)
                        } else {
                            None
                        };
                    Ok::<_, ManagementError>((hand_backs, folder_art_hash))
                })?;
        let key_material = match hand_backs {
            0 => key_material,
            count => format!("{key_material}\u{0}handed-back:{count}"),
        };
        let key_material = match folder_art_hash {
            Some(hash) => format!("{key_material}\u{0}folder-art:{hash}"),
            None => key_material,
        };
        // Each retry of missed sources is a run of its own, even when
        // nothing else changed since the last.
        let key_for = |retry: Option<i64>| {
            let material = match retry {
                Some(retry) => format!("{key_material}\u{0}sources-retry:{retry}"),
                None => key_material.clone(),
            };
            format!("automatic:{}", sha256_hex(material.as_bytes()))
        };
        // An album whose last run missed a source, and that is unchanged
        // since but for that, runs again only once its next retry is due,
        // and is left when the retries are used.
        let mut retry = None;
        if let (Some(retries), Some(sandbox)) = (retries, sandbox.as_ref())
            && let Some(last_run) =
                self.organized_but_for_sources(album_id, &at, &organized_pins, sandbox)?
        {
            // The last retry's preview may still wait to be applied (the
            // database was busy, or the library was off when it was
            // planned): it is applied now, and spends no retry.
            if retries > 0
                && let Some(verdict) = self.pending_retry(&key_for(Some(retries)), retries, now)?
            {
                return Ok(verdict);
            }
            let Some(delay) = usize::try_from(retries)
                .ok()
                .and_then(|retries| SOURCES_RETRY_SECONDS.get(retries))
            else {
                return Ok(Verdict::Park(SOURCES_DEFERRED));
            };
            if last_run + delay > now {
                return Ok(Verdict::RetryAt(SOURCES_DEFERRED, last_run + delay));
            }
            retry = Some(retries + 1);
        }
        // Credits and artist names are fetched before the run starts: an
        // album whose credits or names cannot be read now waits and is
        // looked at again by itself, rather than being planned without
        // them.
        if let Some(release_mbid) = identity
            .as_ref()
            .and_then(|identity| identity.release_mbid.as_deref())
            && let Some(mut release) = self.parts.identify_store.release(release_mbid, None)?
            && super::enrich::ensure_release_extras(
                &*self.parts.enrichment,
                &self.parts.identify_store,
                &pinned,
                &mut release,
                true,
                super::enrich::PlanEnrichmentMode::LiveFetch,
                true,
            )
            .unavailable()
        {
            return Ok(source_wait(retry, "METADATA_UNAVAILABLE", now));
        }
        // AcoustID ids the same way: an album whose ids cannot be looked
        // up now waits, rather than being written without them and never
        // planned again. No key, or a key AcoustID refuses, goes ahead.
        // The answer is kept a while, so the plan reuses it.
        if let Some(sandbox) = sandbox.as_ref() {
            let track_ids: Vec<String> = files.iter().map(|file| file.id.clone()).collect();
            let saved = self
                .parts
                .db
                .read_blocking("management.overrides", |conn| {
                    Ok::<_, ManagementError>(store::load_overrides_for_album(
                        conn, album_id, &track_ids,
                    )?)
                })?;
            let subjects: Vec<planner::AcoustIdSubject<'_>> = files
                .iter()
                .zip(&saved)
                .map(|(file, overrides)| planner::AcoustIdSubject {
                    track_id: &file.id,
                    root_id: &file.root_id,
                    relative_path: &file.relative_path,
                    overrides,
                })
                .collect();
            let lookup = planner::acoustid_values(
                &self.parts,
                sandbox,
                &pinned.profile,
                &subjects,
                std::time::Instant::now() + planner::RUN_ANALYSIS_BUDGET,
                true,
                true,
                super::enrich::PlanEnrichmentMode::LiveFetch,
                &mut super::enrich::AlbumExtras::default(),
            );
            if lookup == planner::AcoustIdLookup::Unavailable {
                return Ok(source_wait(retry, "ACOUSTID_UNAVAILABLE", now));
            }
        }
        let mut key = key_for(retry);
        if let Some(existing) = self
            .parts
            .db
            .read_blocking("management.job_for_key", |conn| {
                Ok::<_, ManagementError>(store::job_for_key(conn, &key)?)
            })?
        {
            let snapshot = self.snapshot(&existing)?;
            let now = self.parts.clock.now_secs();
            let expires = snapshot.preview_expires_at.unwrap_or(0.0);
            match (snapshot.job.state, snapshot.phase) {
                // A run for exactly this is waiting or working.
                (OperationState::Queued | OperationState::Running | OperationState::Paused, _) => {
                    return Ok(Verdict::Done("ALREADY_QUEUED"));
                }
                // A preview with blockers parks under this state fingerprint
                // (even after it expires) so automatic management never loops
                // every preview expiry; any album/match/file/profile change
                // produces a new fingerprint key. A ready preview with no
                // blockers is still here only when the database was too busy
                // to start it: apply it now while it has not expired.
                (OperationState::Ready, ManagementPhase::Ready) => {
                    let summary = snapshot.summary();
                    if summary.blocked_count > 0 || summary.stale_count > 0 {
                        return Ok(Verdict::Park("PREVIEW_BLOCKED"));
                    }
                    if expires > now && self.apply_automatic(&existing, &summary)? {
                        return Ok(Verdict::Done("ALREADY_QUEUED"));
                    }
                    key = format!("{key}:{}", now as i64);
                }
                (OperationState::Succeeded, _) => return Ok(Verdict::Done("ALREADY_QUEUED")),
                // Expired, failed, stopped or discarded: try once more
                // under a new key.
                _ => key = format!("{key}:{}", now as i64),
            }
        }
        let selection = Selection {
            kind: SelectionKind::Albums,
            ids: vec![album_id.to_owned()],
            catalog_filter: None,
        };
        let handle = self.start_job(JobSpec {
            mode: JobMode::Preview,
            origin,
            actor: None,
            idempotency_key: Some(&key),
            revisions,
            selection_json: serde_json::to_string(&selection)?,
            pinned: &pinned,
            target_root_id: None,
            linked_job_id: None,
            intent: JobIntent::default(),
            proposed_settings_revision: None,
            retention_hours: stored.preview_retention_hours,
        })?;
        if handle.existing {
            return Ok(Verdict::Done("ALREADY_QUEUED"));
        }
        Ok(match retry {
            Some(retry) => Verdict::Retried(handle.job_id, retry),
            None => Verdict::Started(handle.job_id),
        })
    }

    /// The preview a retry of missed sources started under `key`, while it
    /// is still to be applied: a ready one is applied now. The album keeps
    /// its count of `retries`; `None` when there is no such preview.
    fn pending_retry(
        &self,
        key: &str,
        retries: i64,
        now: f64,
    ) -> Result<Option<Verdict>, ManagementError> {
        let Some(existing) = self
            .parts
            .db
            .read_blocking("management.retry_for_key", |conn| {
                Ok::<_, ManagementError>(store::job_for_key(conn, key)?)
            })?
        else {
            return Ok(None);
        };
        let snapshot = self.snapshot(&existing)?;
        let expires = snapshot.preview_expires_at.unwrap_or(0.0);
        // Looked at again once the run has had time to end; its end sets
        // when the next retry comes.
        let later = now + retry_delay(retries);
        Ok(match (snapshot.job.state, snapshot.phase) {
            (OperationState::Queued | OperationState::Running | OperationState::Paused, _) => {
                Some(Verdict::RetryAt(SOURCES_DEFERRED, later))
            }
            (OperationState::Ready, ManagementPhase::Ready) if expires > now => {
                if self.apply_automatic(&existing, &snapshot.summary())? {
                    Some(Verdict::RetryAt(SOURCES_DEFERRED, later))
                } else {
                    Some(Verdict::RetryAt(SOURCES_DEFERRED, expires))
                }
            }
            _ => None,
        })
    }
}
