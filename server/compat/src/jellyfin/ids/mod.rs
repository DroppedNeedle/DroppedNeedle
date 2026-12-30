//! Stored Jellyfin ids: the `compat_jellyfin_ids` table and the loop that
//! fills it.
//!
//! Album and artist ids are a MAC under the data key, so nobody without an
//! account can work one out; every other id is `sha256("kind:internal")`.
//! Every id handed out has a row, written by the fill loop
//! ([`JOB_NAME`]) after the catalog, playlists or saved smart playlists
//! change, never by a request, or carried from v2 by the upgrade. So an id an app cached before
//! a restart resolves with one read by primary key, and nothing on a request
//! path lists the catalog.
//!
//! A stored id is the id. The fill only adds rows for items that have
//! none, so a change of the data key (`reset-key`, or a backup restored
//! under another key) changes no stored album or artist id: only items
//! added afterwards get ids under the new key. A track or playlist v2 gave
//! another id keeps it the same way. The first pass of each process loads
//! the stored ids that differ from the computed ones into a map, and
//! until it has committed, [`JellyfinIds::ready`] is false and the Jellyfin
//! routes answer busy.
//!
//! While the Jellyfin API is off the fill reads nothing. Turned off, it
//! runs one last pass, so every id handed out just before is stored ahead
//! of any later data-key reset, then rests. Turned on again, the routes
//! answer busy until a full pass has committed. The map of differing ids
//! is kept while off: the data key changes only with the server stopped,
//! and the fill writes only computed ids, so it cannot go stale.
//!
//! Aliases (`current = 0`) keep resolving for signed-in callers: the old
//! unkeyed id of every album and artist, both ids of every album and artist
//! a merge retired, and the other ids v2 stored. The caller follows an alias
//! row to the item that holds it now.

pub mod sql;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::{Connection, Transaction, params, params_from_iter};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::jellyfin::builders::LIBRARY_INTERNAL_ID;
use crate::settings::LiveSettings;
use crate::subsonic::views::genre_slug;
use droppedneedle_kernel::db::statement::{ListLen, Statement};
use droppedneedle_kernel::db::{CancelFlag, ChunkedError, Db, DbError, topics};
use droppedneedle_kernel::jobs::{
    AlreadyRunning, Next, Schedule, Supervisor, Tick, TickCtx, TickError, TickResult, Wakeups,
};
use droppedneedle_kernel::runtime_config::Crypto;

/// The fill loop on the supervisor.
pub const JOB_NAME: &str = "compat-jellyfin-ids";

/// Longest a signed-in lookup that missed waits for the pass covering the
/// last commit.
pub const RESOLVE_WAIT: Duration = Duration::from_secs(3);

/// Shortest gap between two passes over the catalog: a scan commits many
/// times a second.
const CATALOG_PACE: Duration = Duration::from_secs(1);

/// Idle ceiling for the fill loop when no commits wake it.
const CATALOG_CEILING: Duration = Duration::from_secs(600);

/// Shortest gap between two passes.
const MIN_GAP: Duration = Duration::from_millis(250);

/// Items per chunked write; an album or artist is two rows.
const CHUNK_ITEMS: usize = 500;

/// Ids per lookup statement.
const LOOKUP_BATCH: usize = 500;

/// The data key's purpose for album and artist ids: nothing else the key
/// signs is a valid id, and an id signs nothing else.
const ITEM_ID_PURPOSE: &str = "jellyfin-item-id";

/// How long a pass the database was too busy for waits before it runs
/// again: the catalog's pace, so a busy host gets no more passes than an
/// idle one.
const BUSY_RETRY: Duration = CATALOG_PACE;

/// Row code of a pass that failed.
const FAILED: &str = "JELLYFIN_IDS_FAILED";

/// What a Jellyfin id names; the table's `kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdKind {
    Album,
    Artist,
    Track,
    Genre,
    Playlist,
    Library,
}

droppedneedle_kernel::spelled!(IdKind {
    Album => "album",
    Artist => "artist",
    Track => "track",
    Genre => "genre",
    Playlist => "playlist",
    Library => "library",
});

/// A read or write of the id table that did not complete.
#[derive(Debug)]
pub enum IdsError {
    /// The database was too busy; try again later.
    Busy,
    /// Anything else, with its cause for the log.
    Failed(String),
}

impl fmt::Display for IdsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => formatter.write_str("database busy"),
            Self::Failed(cause) => formatter.write_str(cause),
        }
    }
}

impl From<DbError> for IdsError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy { .. } => Self::Busy,
            other => Self::Failed(other.to_string()),
        }
    }
}

impl From<rusqlite::Error> for IdsError {
    fn from(error: rusqlite::Error) -> Self {
        DbError::from(error).into()
    }
}

/// One row to store.
#[derive(Debug, Clone)]
struct Row {
    jellyfin_id: String,
    kind: IdKind,
    internal: String,
    current: bool,
}

/// The rows of one item, written in one chunk so a current id never lands
/// without its alias.
type Item = Vec<Row>;

/// Current ids that differ from the computed one, by item: made under
/// another data key than today's, or carried from v2.
type Exceptions = HashMap<(IdKind, String), String>;

/// What the fill has done in this process.
#[derive(Debug, Default)]
struct Progress {
    /// The `(catalog, playlists)` topic revisions read at the start of the
    /// last pass that finished: everything committed up to them has its ids
    /// stored.
    covered: Option<(u64, u64)>,
    /// Loaded by the first pass; `None` until it has committed.
    exceptions: Option<Arc<Exceptions>>,
}

/// The stored ids (see module docs). Cloneable; clones share the progress
/// of the one fill loop.
#[derive(Clone)]
pub struct JellyfinIds {
    db: Db,
    crypto: Arc<Crypto>,
    wait: Duration,
    catalog_topic: watch::Receiver<u64>,
    playlists_topic: watch::Receiver<u64>,
    progress: Arc<watch::Sender<Progress>>,
}

impl JellyfinIds {
    /// Ids over compat's database, keyed with the data key. A signed-in
    /// lookup that missed waits up to `wait` for the fill; production
    /// passes [`RESOLVE_WAIT`].
    pub fn new(db: Db, crypto: Arc<Crypto>, wait: Duration) -> Self {
        let catalog_topic = db.topic(topics::CATALOG);
        let playlists_topic = db.topic(topics::PLAYLISTS);
        Self {
            db,
            crypto,
            wait,
            catalog_topic,
            playlists_topic,
            progress: Arc::new(watch::channel(Progress::default()).0),
        }
    }

    /// The unkeyed id: the first 32 hex characters of
    /// `sha256("kind:internal")`. Tracks, playlists, genres and the library
    /// keep it; for an album or artist it is the old id.
    pub fn derive(kind: &str, internal: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(kind.as_bytes());
        hasher.update(b":");
        hasher.update(internal.as_bytes());
        let digest = hasher.finalize();
        hex::encode(&digest[..16])
    }

    /// The id an item gets under today's data key. Album and artist ids
    /// are the first 32 hex characters of a MAC under the data key over
    /// `kind\0internal`.
    pub fn computed(&self, kind: &str, internal: &str) -> String {
        if kind != "album" && kind != "artist" {
            return Self::derive(kind, internal);
        }
        let message = [kind.as_bytes(), b"\0", internal.as_bytes()].concat();
        let mac = self.crypto.mac(ITEM_ID_PURPOSE, &message);
        hex::encode(&mac[..16])
    }

    /// Whether a full fill pass has committed since this process started
    /// or since the Jellyfin API was last turned on.
    pub fn ready(&self) -> bool {
        let progress = self.progress.borrow();
        progress.covered.is_some() && progress.exceptions.is_some()
    }

    /// The id handed out for an item: the stored one where it differs from
    /// the computed one, else the computed one. Reads nothing.
    pub fn handed_out(&self, kind: &str, internal: &str) -> String {
        let stored = IdKind::parse(kind).and_then(|named| {
            let progress = self.progress.borrow();
            let exceptions = progress.exceptions.as_ref()?;
            if exceptions.is_empty() {
                return None;
            }
            exceptions.get(&(named, internal.to_owned())).cloned()
        });
        stored.unwrap_or_else(|| self.computed(kind, internal))
    }

    /// The `(catalog, playlists)` topic revisions now.
    fn relevant_revision(&self) -> (u64, u64) {
        (*self.catalog_topic.borrow(), *self.playlists_topic.borrow())
    }

    /// Wait, up to the lookup wait, until a pass that started after every
    /// catalog or playlist commit made so far has finished. True once one has.
    pub async fn caught_up(&self) -> bool {
        let (seen_cat, seen_pl) = self.relevant_revision();
        let mut progress = self.progress.subscribe();
        let caught = |progress: &Progress| {
            progress
                .covered
                .is_some_and(|(cat, pl)| cat >= seen_cat && pl >= seen_pl)
        };
        if caught(&progress.borrow()) {
            return true;
        }
        matches!(
            tokio::time::timeout(self.wait, progress.wait_for(caught)).await,
            Ok(Ok(_))
        )
    }

    /// What each of `jf_ids` names, in order: `None` for an id not stored
    /// or not well formed. Dashes and case are ignored. A signed-in caller
    /// (`signed_in`) is answered aliases too, and when an id is missing,
    /// waits once for the fill to catch up with the last commit, then
    /// looks again. A caller who has not signed in gets current ids only
    /// and never waits.
    pub async fn resolve(
        &self,
        jf_ids: &[String],
        signed_in: bool,
    ) -> Result<Vec<Option<(IdKind, String)>>, IdsError> {
        let wanted: Vec<Option<String>> = jf_ids.iter().map(|id| normal(id)).collect();
        let mut asked: Vec<String> = wanted.iter().flatten().cloned().collect();
        asked.sort();
        asked.dedup();
        let mut found = self.lookup(&asked, !signed_in).await?;
        let missing: Vec<String> = asked
            .into_iter()
            .filter(|id| !found.contains_key(id))
            .collect();
        if signed_in && !missing.is_empty() {
            self.caught_up().await;
            found.extend(self.lookup(&missing, false).await?);
        }
        Ok(wanted
            .into_iter()
            .map(|id| id.and_then(|id| found.get(&id).cloned()))
            .collect())
    }

    /// The stored rows of `ids`, current ones only when `current_only`.
    async fn lookup(
        &self,
        ids: &[String],
        current_only: bool,
    ) -> Result<HashMap<String, (IdKind, String)>, IdsError> {
        let mut found = HashMap::with_capacity(ids.len());
        for chunk in ids.chunks(LOOKUP_BATCH) {
            let chunk = chunk.to_vec();
            let rows: Vec<(String, String, String, bool)> = self
                .db
                .read("compat.jellyfin_ids.lookup", move |conn| {
                    let mut statement =
                        conn.prepare_cached(&sql::lookup(ListLen::new(chunk.len())))?;
                    let rows = statement
                        .query_map(params_from_iter(chunk.iter()), |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                        })?
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok::<_, IdsError>(rows)
                })
                .await?;
            for (jellyfin_id, kind, internal, current) in rows {
                if current_only && !current {
                    continue;
                }
                match IdKind::parse(&kind) {
                    Some(kind) => {
                        found.insert(jellyfin_id, (kind, internal));
                    }
                    None => tracing::warn!(kind, "stored jellyfin id has an unknown kind"),
                }
            }
        }
        Ok(found)
    }

    /// Start the fill loop on `supervisor`. It runs at once, then after
    /// every catalog or playlist commit (paced), when Jellyfin settings change,
    /// and at least every ten minutes, while the Jellyfin API is on in
    /// `settings`, read as the router reads it.
    pub fn start(
        &self,
        supervisor: &Supervisor,
        settings: LiveSettings,
    ) -> Result<(), AlreadyRunning> {
        let mut catalog_wake = self.db.topic(topics::CATALOG);
        let playlists_wake = self.db.topic(topics::PLAYLISTS);
        let settings_wake = settings.connect_apps_subscribe();
        catalog_wake.mark_changed();
        supervisor.on_wakeups(
            JOB_NAME,
            Wakeups::new(vec![catalog_wake, playlists_wake], vec![settings_wake]),
            Schedule::new(CATALOG_CEILING)
                .with_min_delay(MIN_GAP)
                .with_jitter(Duration::from_secs(1))
                .with_backoff(Duration::from_secs(1), Duration::from_secs(60)),
            FillTick {
                fill: self.fill(),
                settings,
                was_on: false,
            },
        )
    }

    /// A fill of its own, for the loop or a test that runs passes itself.
    pub fn fill(&self) -> Fill {
        Fill {
            ids: self.clone(),
            done: None,
            playlists_done: None,
            catalog_at: None,
        }
    }
}

/// `jf_id` without dashes, trimmed and lower-cased, when it is 32 hex
/// characters; nothing else was ever handed out.
fn normal(jf_id: &str) -> Option<String> {
    let id = jf_id.replace('-', "").trim().to_lowercase();
    (id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(id)
}

/// The fill: one pass stores the ids of everything that has none (see
/// module docs).
pub struct Fill {
    ids: JellyfinIds,
    /// The catalog revision the last finished catalog pass read.
    done: Option<i64>,
    /// The playlists topic revision the last finished playlist pass covered.
    playlists_done: Option<u64>,
    /// When the last catalog pass started.
    catalog_at: Option<Instant>,
}

/// What one pass stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PassReport {
    /// Whether it looked over the catalog, not only the playlists.
    pub catalog: bool,
    /// Rows written, current ones and aliases.
    pub rows: usize,
}

impl Fill {
    /// Whether the catalog is due a look at `revision`: on the first pass, or
    /// whenever the catalog revision has moved since the last finished pass.
    fn catalog_due(&self, revision: i64) -> bool {
        self.done != Some(revision)
    }

    /// How long to wait before the next pass so passes over the catalog
    /// stay [`CATALOG_PACE`] apart; `None` when it can run now.
    pub async fn pace(&self) -> Result<Option<Duration>, IdsError> {
        let Some(at) = self.catalog_at else {
            return Ok(None);
        };
        if !self.catalog_due(self.revision().await?) {
            return Ok(None);
        }
        Ok(Some(CATALOG_PACE.saturating_sub(at.elapsed())).filter(|wait| !wait.is_zero()))
    }

    /// Forget what this fill covered, so its next pass is a full one and
    /// the routes answer busy until it commits. The map of differing ids
    /// stays.
    fn rest(&mut self) {
        self.done = None;
        self.playlists_done = None;
        self.catalog_at = None;
        self.ids
            .progress
            .send_modify(|progress| progress.covered = None);
    }

    async fn revision(&self) -> Result<i64, IdsError> {
        self.ids
            .db
            .read("compat.jellyfin_ids.revision", |conn| {
                Ok::<_, IdsError>(conn.query_row(sql::REVISION.text(), [], |row| row.get(0))?)
            })
            .await
    }

    /// One pass: store the ids of every item that has none. The catalog
    /// part runs on the first pass and whenever the catalog revision moved
    /// since the last pass that finished it; playlists run on the first pass
    /// and whenever the playlists topic moved. Marked covered only once every
    /// chunk has committed.
    pub async fn pass(&mut self) -> Result<PassReport, IdsError> {
        let (start_cat, start_pl) = self.ids.relevant_revision();
        let revision = self.revision().await?;
        let catalog = self.catalog_due(revision);
        let playlists = self.playlists_done != Some(start_pl);
        let begun = Instant::now();
        let (mut pictures, mut others, mut aliases) = (Vec::new(), Vec::new(), Vec::new());
        if catalog {
            self.catalog_items(&mut pictures, &mut others, &mut aliases)
                .await?;
        } else if playlists {
            for id in self.list(sql::NEW_PLAYLIST_FILES).await? {
                others.push(vec![self.current(IdKind::Track, id)]);
            }
        }
        if playlists {
            for statement in [sql::NEW_PLAYLISTS, sql::NEW_SMART_PLAYLISTS] {
                for id in self.list(statement).await? {
                    others.push(vec![self.current(IdKind::Playlist, id)]);
                }
            }
        }
        let mut rows = 0;
        for mut items in [pictures, others, aliases] {
            items.sort_by(|a, b| a[0].jellyfin_id.cmp(&b[0].jellyfin_id));
            rows += self.write(items).await?;
        }
        let loaded = self.ids.progress.borrow().exceptions.clone();
        let exceptions = match loaded {
            Some(exceptions) => exceptions,
            None => Arc::new(self.exceptions().await?),
        };
        if catalog {
            self.done = Some(revision);
            self.catalog_at = Some(begun);
        }
        if playlists {
            self.playlists_done = Some(start_pl);
        }
        self.ids.progress.send_modify(|progress| {
            progress.covered = Some(match progress.covered {
                Some((cat, pl)) => (cat.max(start_cat), pl.max(start_pl)),
                None => (start_cat, start_pl),
            });
            progress.exceptions = Some(exceptions);
        });
        Ok(PassReport { catalog, rows })
    }

    /// The items the catalog part finds: albums, artists and the library
    /// tile first, then tracks and genres, then the retired ids.
    async fn catalog_items(
        &self,
        pictures: &mut Vec<Item>,
        others: &mut Vec<Item>,
        aliases: &mut Vec<Item>,
    ) -> Result<(), IdsError> {
        for (kind, statement) in [
            (IdKind::Album, sql::NEW_ALBUMS),
            (IdKind::Artist, sql::NEW_ARTISTS),
        ] {
            for id in self.list(statement).await? {
                let old = alias(kind, unkeyed(kind, &id), &id);
                pictures.push(vec![self.current(kind, id), old]);
            }
        }
        let library = self.current(IdKind::Library, LIBRARY_INTERNAL_ID.to_owned());
        pictures.extend(self.unstored(vec![vec![library]]).await?);
        for statement in [sql::NEW_TRACKS, sql::NEW_PLAYLIST_FILES] {
            for id in self.list(statement).await? {
                others.push(vec![self.current(IdKind::Track, id)]);
            }
        }
        let slugs: HashSet<String> = self
            .list(sql::GENRE_NAMES)
            .await?
            .iter()
            .map(|name| genre_slug(name))
            .collect();
        let genres = slugs
            .into_iter()
            .map(|slug| vec![self.current(IdKind::Genre, slug)])
            .collect();
        others.extend(self.unstored(genres).await?);
        // A track alias is a track row of its own (its key references
        // `local_tracks`), so the tracks above cover it.
        let mut retired = Vec::new();
        for (kind, statement) in [
            (IdKind::Album, sql::RETIRED_ALBUMS),
            (IdKind::Artist, sql::RETIRED_ARTISTS),
        ] {
            for id in self.list(statement).await? {
                retired.push(vec![
                    alias(kind, self.ids.computed(kind.as_str(), &id), &id),
                    alias(kind, unkeyed(kind, &id), &id),
                ]);
            }
        }
        aliases.extend(self.unstored(retired).await?);
        Ok(())
    }

    fn current(&self, kind: IdKind, internal: String) -> Row {
        Row {
            jellyfin_id: self.ids.computed(kind.as_str(), &internal),
            kind,
            internal,
            current: true,
        }
    }

    /// The one column of every row `statement` answers, read on the long pool
    /// so full-catalog scans never contend with request-path reads.
    async fn list(&self, statement: Statement) -> Result<Vec<String>, IdsError> {
        self.ids
            .db
            .read_long_async("compat.jellyfin_ids.list", move |conn| {
                let mut prepared = conn.prepare_cached(statement.text())?;
                let ids = prepared
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, IdsError>(ids)
            })
            .await
    }

    /// The items with at least one row not stored yet.
    async fn unstored(&self, items: Vec<Item>) -> Result<Vec<Item>, IdsError> {
        let ids: Vec<String> = items
            .iter()
            .flatten()
            .map(|row| row.jellyfin_id.clone())
            .collect();
        let mut stored = HashSet::with_capacity(ids.len());
        for chunk in ids.chunks(LOOKUP_BATCH) {
            let chunk = chunk.to_vec();
            let found = self
                .ids
                .db
                .read_long_async("compat.jellyfin_ids.stored", move |conn| {
                    stored_of(conn, &chunk)
                })
                .await?;
            stored.extend(found);
        }
        Ok(items
            .into_iter()
            .filter(|item| item.iter().any(|row| !stored.contains(&row.jellyfin_id)))
            .collect())
    }

    /// Write `items` in chunks; the rows written.
    async fn write(&self, items: Vec<Item>) -> Result<usize, IdsError> {
        if items.is_empty() {
            return Ok(0);
        }
        let rows = items.iter().map(Vec::len).sum();
        let written = self
            .ids
            .db
            .write_chunked(
                "compat.jellyfin_ids.fill",
                items,
                CHUNK_ITEMS,
                &CancelFlag::never(),
                |chunk: &[Item], tx: &Transaction| store(chunk, tx),
            )
            .await;
        match written {
            Ok(_) => Ok(rows),
            Err(ChunkedError::Failed { error, .. }) => Err(error),
            Err(ChunkedError::Cancelled { .. }) => {
                Err(IdsError::Failed("the fill was cancelled".to_owned()))
            }
        }
    }

    /// The stored current ids that differ from the computed ones. Compared
    /// inside the read on the long pool, so the async thread hashes nothing.
    async fn exceptions(&self) -> Result<Exceptions, IdsError> {
        let ids = self.ids.clone();
        self.ids
            .db
            .read_long_async("compat.jellyfin_ids.exceptions", move |conn| {
                let mut statement = conn.prepare_cached(sql::CURRENT_CAN_DIFFER.text())?;
                let mut rows = statement.query([])?;
                let mut exceptions = Exceptions::new();
                while let Some(row) = rows.next()? {
                    let jellyfin_id: String = row.get(0)?;
                    let kind: String = row.get(1)?;
                    let internal: String = row.get(2)?;
                    if ids.computed(&kind, &internal) == jellyfin_id {
                        continue;
                    }
                    if let Some(kind) = IdKind::parse(&kind) {
                        exceptions.insert((kind, internal), jellyfin_id);
                    }
                }
                Ok::<_, IdsError>(exceptions)
            })
            .await
    }
}

/// The unkeyed id of an item.
fn unkeyed(kind: IdKind, internal: &str) -> String {
    JellyfinIds::derive(kind.as_str(), internal)
}

/// An alias row: `jellyfin_id` still names `internal`.
fn alias(kind: IdKind, jellyfin_id: String, internal: &str) -> Row {
    Row {
        jellyfin_id,
        kind,
        internal: internal.to_owned(),
        current: false,
    }
}

/// Which of `ids` are stored.
fn stored_of(conn: &Connection, ids: &[String]) -> Result<Vec<String>, IdsError> {
    let mut statement = conn.prepare_cached(&sql::stored(ListLen::new(ids.len())))?;
    let found = statement
        .query_map(params_from_iter(ids.iter()), |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(found)
}

/// Insert each row; a current row whose id is already stored as an alias
/// of the same item becomes its current id. Nothing stored changes else.
fn store(chunk: &[Item], tx: &Transaction) -> Result<(), IdsError> {
    let mut insert = tx.prepare_cached(sql::INSERT.text())?;
    let mut promote = tx.prepare_cached(sql::PROMOTE.text())?;
    for row in chunk.iter().flatten() {
        let values = params![
            row.jellyfin_id,
            row.kind.as_str(),
            row.internal,
            i64::from(row.current)
        ];
        if insert.execute(values)? == 0 && row.current {
            promote.execute(params![row.jellyfin_id, row.kind.as_str(), row.internal])?;
        }
    }
    Ok(())
}

/// One turn of the fill loop.
struct FillTick {
    fill: Fill,
    /// Where the Jellyfin API's switch is read.
    settings: LiveSettings,
    /// The switch was on and the last pass after it went off has not
    /// committed yet.
    was_on: bool,
}

impl FillTick {
    /// One pass after its pace; `None` when the loop stopped first.
    async fn paced_pass(&mut self, ctx: &TickCtx) -> Result<Option<PassReport>, IdsError> {
        if let Some(wait) = self.fill.pace().await?
            && !ctx.sleep(wait).await
        {
            return Ok(None);
        }
        self.fill.pass().await.map(Some)
    }
}

impl Tick for FillTick {
    /// A pass the database was too busy for is not a failure: it runs again
    /// after [`BUSY_RETRY`] within the same turn, so busy never grows the
    /// loop's backoff and a fresh id waits seconds, not a backoff. Only a
    /// real failure ends the turn as one.
    ///
    /// The switch is read first: while the Jellyfin API is off, and its
    /// last pass has committed, a turn reads nothing.
    async fn tick(&mut self, ctx: &TickCtx) -> TickResult {
        let on = self.settings.jellyfin().enabled;
        if !on && !self.was_on {
            return Ok(Next::Continue);
        }
        self.was_on = true;
        let mut busy = false;
        loop {
            match self.paced_pass(ctx).await {
                Ok(Some(_)) => {
                    if !on {
                        self.was_on = false;
                        self.fill.rest();
                    }
                    return Ok(Next::Continue);
                }
                Ok(None) => return Ok(Next::Finish),
                Err(IdsError::Busy) => {
                    if !busy {
                        tracing::info!(
                            loop_name = ctx.name(),
                            "jellyfin id fill found the database busy; trying again"
                        );
                        busy = true;
                    }
                    ctx.heartbeat();
                    if !ctx.sleep(BUSY_RETRY).await {
                        return Ok(Next::Finish);
                    }
                }
                Err(error) => return Err(TickError::new(FAILED, error)),
            }
        }
    }
}
