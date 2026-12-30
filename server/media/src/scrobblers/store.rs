//! The scrobble servers store: admin CRUD, each person's links and roster,
//! the sends written with a counted play, and the job's snapshot reads.

use std::collections::HashMap;
use std::sync::Arc;

use droppedneedle_auth::times::ms_to_secs;
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::ids::IdGenerator;
use droppedneedle_kernel::jobs::queue::{JobCtx, JobError, JobQueue};
use droppedneedle_kernel::runtime_config::{Crypto, TargetOrigin};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::KIND;
use super::courier::ServerJobPayload;
use super::models::{MyScrobbleServer, ScrobbleServerView, ScrobblerProblem};
use super::sql;

/// Most admin-listed servers an install may hold.
pub const MAX_SERVERS: i64 = 10;
/// Sends one job claim reads at once.
pub const BATCH_LIMIT: usize = 25;

/// Why an admin write was refused.
#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    /// No server has that id.
    #[error("no scrobble server has that id")]
    NotFound,
    /// Another server already holds that name, case-insensitively.
    #[error("another scrobble server has that name")]
    NameTaken,
    /// The install already holds the maximum number of servers.
    #[error("the scrobble server limit has been reached")]
    Limit,
    /// The database refused the write.
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for AdminError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.into())
    }
}

/// Why a link write was refused.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// The server is missing or switched off.
    #[error("no scrobble server has that id")]
    NotFound,
    /// The server's address changed after the token was checked against it.
    #[error("the scrobble server's address changed")]
    AddressChanged,
    /// The token could not be sealed.
    #[error(transparent)]
    Seal(#[from] droppedneedle_kernel::runtime_config::crypto::CryptoError),
    /// The jobs table refused the write.
    #[error(transparent)]
    Job(#[from] JobError),
    /// The database refused the write.
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for LinkError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.into())
    }
}

/// The answer to one admin update.
pub struct AdminUpdate {
    /// The saved server.
    pub server: ScrobbleServerView,
    /// Links whose tokens the address change cleared.
    pub links_reset: u32,
    /// Whether the normalized address changed.
    pub address_changed: bool,
}

/// What a job's one read snapshot found.
pub(super) enum JobSnapshot {
    /// The server was deleted.
    ServerGone,
    /// The server is switched off.
    ServerOff,
    /// The caller has no link with a token to this server.
    NotLinked,
    /// The caller's link is switched off.
    ForwardingOff,
    /// The server's address, the link's token and its queued sends.
    Ready {
        base_url: String,
        sealed_token: String,
        rows: Vec<sql::BatchRow>,
    },
}

/// Scrobble servers and links over the database.
#[derive(Clone)]
pub struct ScrobblerStore {
    db: Db,
    crypto: Arc<Crypto>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    jobs: JobQueue,
}

impl ScrobblerStore {
    /// The store over `db`, sealing with `crypto`, dated by `clock`, with
    /// fresh ids from `ids` and jobs on `jobs`.
    pub fn new(
        db: Db,
        crypto: Arc<Crypto>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
        jobs: JobQueue,
    ) -> Self {
        Self {
            db,
            crypto,
            clock,
            ids,
            jobs,
        }
    }

    /// Every admin-listed server, named order.
    pub async fn list_admin(&self) -> Result<Vec<ScrobbleServerView>, DbError> {
        self.db
            .read("scrobblers-admin-list", |conn| {
                let rows = conn
                    .prepare_cached(sql::ADMIN_LIST.text())?
                    .query_map([], sql::AdminServerRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows.into_iter().map(admin_view).collect())
            })
            .await
    }

    /// Create one server, enforcing the cap and name uniqueness in the
    /// write.
    pub async fn create_server(
        &self,
        name: &str,
        base_url: &str,
        enabled: bool,
    ) -> Result<ScrobbleServerView, AdminError> {
        let id = self.ids.new_id();
        let now = self.clock.now_ms();
        let name = name.to_owned();
        let base_url = base_url.to_owned();
        self.db
            .write(Lane::Foreground, "scrobblers-create", move |tx| {
                let count: i64 = tx.query_row(sql::SERVER_COUNT.text(), [], |row| row.get(0))?;
                if count >= MAX_SERVERS {
                    return Err(AdminError::Limit);
                }
                let taken: bool =
                    tx.query_row(sql::SERVER_NAME_TAKEN.text(), [&name], |row| row.get(0))?;
                if taken {
                    return Err(AdminError::NameTaken);
                }
                tx.execute(
                    sql::INSERT_SERVER.text(),
                    params![&id, &name, &base_url, enabled, now],
                )?;
                Ok(ScrobbleServerView {
                    id,
                    name,
                    base_url,
                    enabled,
                    linked_users: 0,
                    last_sent_at: None,
                    updated_at: now,
                })
            })
            .await
    }

    /// Replace one server's fields. A changed address clears its links'
    /// tokens and drops their waiting sends; switching it off keeps links
    /// and tokens but drops waiting sends. Both run on the background lane
    /// because a server's sends can be many rows.
    pub async fn update_server(
        &self,
        id: &str,
        name: &str,
        base_url: &str,
        enabled: bool,
    ) -> Result<AdminUpdate, AdminError> {
        let id = id.to_owned();
        let name = name.to_owned();
        let base_url = base_url.to_owned();
        let now = self.clock.now_ms();
        self.db
            .write(Lane::Background, "scrobblers-update", move |tx| {
                let stored = tx
                    .query_row(sql::SERVER_STORED.text(), [&id], sql::StoredServerRow::read)
                    .optional()?;
                let Some(stored) = stored else {
                    return Err(AdminError::NotFound);
                };
                let taken: bool = tx.query_row(
                    sql::SERVER_NAME_TAKEN_OTHER.text(),
                    params![&name, &id],
                    |row| row.get(0),
                )?;
                if taken {
                    return Err(AdminError::NameTaken);
                }
                let origin_changed = match (
                    TargetOrigin::parse(&stored.base_url),
                    TargetOrigin::parse(&base_url),
                ) {
                    (Ok(old), Ok(new)) => old != new,
                    _ => true,
                };
                let address_changed = stored.base_url != base_url || origin_changed;
                tx.execute(
                    sql::UPDATE_SERVER.text(),
                    params![&id, &name, &base_url, enabled, now],
                )?;
                let mut links_reset = 0u32;
                if address_changed {
                    let changed =
                        tx.execute(sql::RESET_LINKS_FOR_ADDRESS.text(), params![&id, now])?;
                    links_reset = u32::try_from(changed).unwrap_or(u32::MAX);
                }
                if address_changed || !enabled {
                    tx.execute(sql::DELETE_SERVER_SENDS.text(), [&id])?;
                }
                let row =
                    tx.query_row(sql::ADMIN_SERVER.text(), [&id], sql::AdminServerRow::read)?;
                Ok(AdminUpdate {
                    server: admin_view(row),
                    links_reset,
                    address_changed,
                })
            })
            .await
    }

    /// Delete one server; its links and their sends cascade.
    pub async fn delete_server(&self, id: &str) -> Result<bool, DbError> {
        let id = id.to_owned();
        let deleted = self
            .db
            .write(Lane::Background, "scrobblers-delete", move |tx| {
                Ok::<_, DbError>(tx.execute(sql::DELETE_SERVER.text(), [&id])?)
            })
            .await?;
        Ok(deleted > 0)
    }

    /// One server's address and switch, before a token check.
    pub(super) async fn server_for_link(
        &self,
        id: &str,
    ) -> Result<Option<sql::ServerLinkRow>, DbError> {
        let id = id.to_owned();
        self.db
            .read("scrobblers-server", move |conn| {
                Ok(conn
                    .query_row(sql::SERVER_FOR_LINK.text(), [&id], sql::ServerLinkRow::read)
                    .optional()?)
            })
            .await
    }

    /// The caller's roster: enabled servers and disabled ones they linked.
    /// Tokens are opened outside the read closure, at most ten.
    pub async fn my_servers(&self, user_id: &str) -> Result<Vec<MyScrobbleServer>, DbError> {
        let user = user_id.to_owned();
        let (rows, waiting) = self
            .db
            .read("scrobblers-roster", move |conn| {
                // One snapshot, so the waiting counts belong to these links.
                let rows = conn
                    .prepare_cached(sql::MY_SERVERS.text())?
                    .query_map([&user], sql::MyServerRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                let waiting = conn
                    .prepare_cached(sql::WAITING_BY_SERVER.text())?
                    .query_map([&user], sql::WaitingByServerRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok::<_, DbError>((rows, waiting))
            })
            .await?;
        let waiting: HashMap<String, i64> = waiting
            .into_iter()
            .map(|row| (row.scrobbler_id, row.waiting))
            .collect();
        let crypto = &self.crypto;
        Ok(rows
            .into_iter()
            .map(|row| {
                let count = waiting.get(&row.id).copied().unwrap_or(0);
                build_my_server(row, count, crypto)
            })
            .collect())
    }

    /// Link or relink the caller's token to one enabled server. The address
    /// the token was checked against must still be the stored one.
    pub async fn save_link(
        &self,
        user_id: &str,
        scrobbler_id: &str,
        validated_base_url: &str,
        token: &str,
        confirmed: bool,
    ) -> Result<MyScrobbleServer, LinkError> {
        let sealed = self.crypto.encrypt(token)?;
        let now = self.clock.now_ms();
        let user = user_id.to_owned();
        let sid = scrobbler_id.to_owned();
        let validated = validated_base_url.to_owned();
        let jobs = self.jobs.clone();
        let (row, waiting) = self
            .db
            .write(Lane::Foreground, "scrobblers-link", move |tx| {
                let server = tx
                    .query_row(
                        sql::SERVER_FOR_LINK.text(),
                        [&sid],
                        sql::ServerLinkRow::read,
                    )
                    .optional()?;
                let Some(server) = server else {
                    return Err(LinkError::NotFound);
                };
                if !server.enabled {
                    return Err(LinkError::NotFound);
                }
                if server.base_url != validated {
                    return Err(LinkError::AddressChanged);
                }
                tx.execute(
                    sql::UPSERT_LINK.text(),
                    params![&user, &sid, &sealed, confirmed, now],
                )?;
                let has_sends: bool =
                    tx.query_row(sql::LINK_HAS_SENDS.text(), params![&user, &sid], |row| {
                        row.get(0)
                    })?;
                if has_sends {
                    let key = job_key(&sid, &user);
                    let payload = ServerJobPayload {
                        scrobbler_id: sid.clone(),
                        user_id: user.clone(),
                    };
                    jobs.enqueue(tx, KIND, &key, &payload)?;
                }
                let row = tx.query_row(
                    sql::MY_SERVER.text(),
                    params![&user, &sid],
                    sql::MyServerRow::read,
                )?;
                let waiting: i64 =
                    tx.query_row(sql::WAITING_ONE.text(), params![&user, &sid], |row| {
                        row.get(0)
                    })?;
                Ok::<_, LinkError>((row, waiting))
            })
            .await?;
        Ok(build_my_server(row, waiting, &self.crypto))
    }

    /// Switch one linked server on or off. Turning it off drops its waiting
    /// sends in the same write.
    pub async fn set_link_enabled(
        &self,
        user_id: &str,
        scrobbler_id: &str,
        scrobbling: bool,
    ) -> Result<MyScrobbleServer, LinkError> {
        let now = self.clock.now_ms();
        let user = user_id.to_owned();
        let sid = scrobbler_id.to_owned();
        let jobs = self.jobs.clone();
        let (row, waiting) = self
            .db
            .write(Lane::Foreground, "scrobblers-toggle", move |tx| {
                let changed = tx.execute(
                    sql::SET_LINK_ENABLED.text(),
                    params![&user, &sid, scrobbling, now],
                )?;
                if changed == 0 {
                    return Err(LinkError::NotFound);
                }
                if !scrobbling {
                    tx.execute(sql::DELETE_LINK_SENDS.text(), params![&user, &sid])?;
                } else {
                    let has_sends: bool =
                        tx.query_row(sql::LINK_HAS_SENDS.text(), params![&user, &sid], |row| {
                            row.get(0)
                        })?;
                    if has_sends {
                        let key = job_key(&sid, &user);
                        let payload = ServerJobPayload {
                            scrobbler_id: sid.clone(),
                            user_id: user.clone(),
                        };
                        jobs.enqueue(tx, KIND, &key, &payload)?;
                    }
                }
                let row = tx.query_row(
                    sql::MY_SERVER.text(),
                    params![&user, &sid],
                    sql::MyServerRow::read,
                )?;
                let waiting: i64 =
                    tx.query_row(sql::WAITING_ONE.text(), params![&user, &sid], |row| {
                        row.get(0)
                    })?;
                Ok::<_, LinkError>((row, waiting))
            })
            .await?;
        Ok(build_my_server(row, waiting, &self.crypto))
    }

    /// Delete one caller's link; its waiting sends cascade.
    pub async fn delete_link(&self, user_id: &str, scrobbler_id: &str) -> Result<bool, DbError> {
        let user = user_id.to_owned();
        let sid = scrobbler_id.to_owned();
        let deleted = self
            .db
            .write(Lane::Foreground, "scrobblers-unlink", move |tx| {
                Ok::<_, DbError>(tx.execute(sql::DELETE_LINK.text(), params![&user, &sid])?)
            })
            .await?;
        Ok(deleted > 0)
    }

    /// Open a sealed token; `None` when it cannot be opened or is empty.
    pub(super) fn open_token(&self, sealed: &str) -> Option<String> {
        open_token(&self.crypto, sealed)
    }

    /// Drop a token by compare-and-set and, only if it still matched, its
    /// waiting sends. False means the user relinked first.
    pub async fn drop_token(
        &self,
        user_id: &str,
        scrobbler_id: &str,
        snapshot: &str,
        problem: ScrobblerProblem,
        now_ms: i64,
    ) -> Result<bool, DbError> {
        let user = user_id.to_owned();
        let sid = scrobbler_id.to_owned();
        let snapshot = snapshot.to_owned();
        self.db
            .write(Lane::Background, "scrobblers-drop-token", move |tx| {
                let changed = tx.execute(
                    sql::DROP_TOKEN.text(),
                    params![&user, &sid, problem, now_ms, &snapshot],
                )?;
                if changed == 1 {
                    tx.execute(sql::DELETE_LINK_SENDS.text(), params![&user, &sid])?;
                }
                Ok::<_, DbError>(changed == 1)
            })
            .await
    }

    /// Record one delivered send: delete the row and update its link when
    /// the token snapshot still matches.
    pub async fn record_delivered(
        &self,
        user_id: &str,
        scrobbler_id: &str,
        played_at_ms: i64,
        play_id: &str,
        snapshot: &str,
        now_ms: i64,
    ) -> Result<(), DbError> {
        let user = user_id.to_owned();
        let sid = scrobbler_id.to_owned();
        let play_id = play_id.to_owned();
        let snapshot = snapshot.to_owned();
        self.db
            .write(Lane::Background, "scrobblers-delivered", move |tx| {
                tx.execute(
                    sql::DELETE_SEND.text(),
                    params![&user, &sid, played_at_ms, &play_id],
                )?;
                tx.execute(
                    sql::RECORD_DELIVERED.text(),
                    params![&user, &sid, now_ms, &snapshot],
                )?;
                Ok::<_, DbError>(())
            })
            .await
    }

    /// Record a link's delivery problem guarded by its token snapshot.
    pub(super) async fn record_problem(
        &self,
        user_id: &str,
        scrobbler_id: &str,
        problem: ScrobblerProblem,
        now_ms: i64,
        snapshot: &str,
    ) -> Result<(), DbError> {
        let user = user_id.to_owned();
        let sid = scrobbler_id.to_owned();
        let snapshot = snapshot.to_owned();
        self.db
            .write(Lane::Background, "scrobblers-problem", move |tx| {
                tx.execute(
                    sql::RECORD_PROBLEM.text(),
                    params![&user, &sid, problem, now_ms, &snapshot],
                )?;
                Ok::<_, DbError>(())
            })
            .await
    }

    /// Drop one refused listen only and record why.
    pub(super) async fn record_listen_refused(
        &self,
        user_id: &str,
        scrobbler_id: &str,
        played_at_ms: i64,
        play_id: &str,
        snapshot: &str,
        now_ms: i64,
    ) -> Result<(), DbError> {
        let user = user_id.to_owned();
        let sid = scrobbler_id.to_owned();
        let play_id = play_id.to_owned();
        let snapshot = snapshot.to_owned();
        self.db
            .write(Lane::Background, "scrobblers-listen-refused", move |tx| {
                tx.execute(
                    sql::DELETE_SEND.text(),
                    params![&user, &sid, played_at_ms, &play_id],
                )?;
                tx.execute(
                    sql::RECORD_PROBLEM.text(),
                    params![
                        &user,
                        &sid,
                        ScrobblerProblem::ListenRefused,
                        now_ms,
                        &snapshot
                    ],
                )?;
                Ok::<_, DbError>(())
            })
            .await
    }

    /// Prune one link's sends older than `cutoff_ms` and delete the given
    /// gone-play rows. One background write.
    pub(super) async fn prune_rows(
        &self,
        user_id: &str,
        scrobbler_id: &str,
        cutoff_ms: i64,
        gone: &[(i64, String)],
    ) -> Result<u32, DbError> {
        let user = user_id.to_owned();
        let sid = scrobbler_id.to_owned();
        let gone = gone.to_vec();
        self.db
            .write(Lane::Background, "scrobblers-prune", move |tx| {
                let mut removed =
                    tx.execute(sql::PRUNE_EXPIRED.text(), params![&user, &sid, cutoff_ms])?;
                for (played_at, play_id) in &gone {
                    removed += tx.execute(
                        sql::DELETE_SEND.text(),
                        params![&user, &sid, played_at, play_id],
                    )?;
                }
                Ok::<_, DbError>(u32::try_from(removed).unwrap_or(u32::MAX))
            })
            .await
    }

    /// One read snapshot of everything a job sends from: the server's
    /// address, the link's token and its queued sends must agree.
    pub(super) async fn job_snapshot(
        &self,
        user_id: &str,
        scrobbler_id: &str,
    ) -> Result<JobSnapshot, DbError> {
        let user = user_id.to_owned();
        let sid = scrobbler_id.to_owned();
        self.db
            .read("scrobblers-job", move |conn| {
                let server = conn
                    .query_row(
                        sql::SERVER_FOR_LINK.text(),
                        [&sid],
                        sql::ServerLinkRow::read,
                    )
                    .optional()?;
                let Some(server) = server else {
                    return Ok(JobSnapshot::ServerGone);
                };
                if !server.enabled {
                    return Ok(JobSnapshot::ServerOff);
                }
                let link = conn
                    .query_row(
                        sql::JOB_LINK.text(),
                        params![&user, &sid],
                        sql::JobLinkRow::read,
                    )
                    .optional()?;
                let Some(link) = link else {
                    return Ok(JobSnapshot::NotLinked);
                };
                let Some(sealed_token) = link.token_sealed else {
                    return Ok(JobSnapshot::NotLinked);
                };
                if !link.enabled {
                    return Ok(JobSnapshot::ForwardingOff);
                }
                let rows = conn
                    .prepare_cached(sql::BATCH.text())?
                    .query_map(params![&user, &sid], sql::BatchRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(JobSnapshot::Ready {
                    base_url: server.base_url,
                    sealed_token,
                    rows,
                })
            })
            .await
    }

    /// Every active link of a caller, for Now Playing. Sealed tokens are
    /// opened by the caller outside the read.
    pub(super) async fn active_links(
        &self,
        user_id: &str,
    ) -> Result<Vec<sql::ActiveLinkRow>, DbError> {
        let user = user_id.to_owned();
        self.db
            .read("scrobblers-active", move |conn| {
                let rows = conn
                    .prepare_cached(sql::ACTIVE_LINKS.text())?
                    .query_map([&user], sql::ActiveLinkRow::read)?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            })
            .await
    }

    /// Enqueue a fresh queued row for a link and finish the running job in
    /// one write, spending no attempt.
    pub(super) async fn continue_job(
        &self,
        job: JobCtx,
        payload: ServerJobPayload,
    ) -> Result<(), JobError> {
        let key = job_key(&payload.scrobbler_id, &payload.user_id);
        let jobs = self.jobs.clone();
        self.db
            .write(Lane::Background, "scrobblers-continue", move |tx| {
                jobs.enqueue(tx, KIND, &key, &payload)?;
                job.complete(tx)?;
                Ok::<_, JobError>(())
            })
            .await
    }
}

/// Queue one counted play for every active link of its owner, and enqueue
/// each link's job. Runs inside the play's write transaction.
pub(crate) fn queue_play(
    tx: &Transaction,
    jobs: &JobQueue,
    user_id: &str,
    play_id: &str,
    played_at_ms: i64,
) -> Result<(), JobError> {
    let targets: Vec<String> = tx
        .prepare_cached(sql::QUEUE_PLAY.text())?
        .query_map(params![user_id, played_at_ms, play_id], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for scrobbler_id in targets {
        let key = job_key(&scrobbler_id, user_id);
        let payload = ServerJobPayload {
            scrobbler_id,
            user_id: user_id.to_owned(),
        };
        jobs.enqueue(tx, KIND, &key, &payload)?;
    }
    Ok(())
}

/// Whether the caller has any active server link. Runs inside the
/// existing preferences read closure.
pub(crate) fn any_active(conn: &Connection, user_id: &str) -> Result<bool, DbError> {
    Ok(conn.query_row(sql::ANY_ACTIVE.text(), [user_id], |row| row.get(0))?)
}

/// The job key of one link.
pub(super) fn job_key(scrobbler_id: &str, user_id: &str) -> String {
    format!("{scrobbler_id}/{user_id}")
}

fn admin_view(row: sql::AdminServerRow) -> ScrobbleServerView {
    ScrobbleServerView {
        id: row.id,
        name: row.name,
        base_url: row.base_url,
        enabled: row.enabled,
        linked_users: u32::try_from(row.linked_users.max(0)).unwrap_or(u32::MAX),
        last_sent_at: row.last_sent_at.map(|at| ms_to_secs(at.0)),
        updated_at: row.updated_at.0,
    }
}

fn open_token(crypto: &Crypto, sealed: &str) -> Option<String> {
    crypto
        .decrypt(sealed)
        .ok()
        .filter(|token| !token.is_empty())
}

fn build_my_server(row: sql::MyServerRow, waiting: i64, crypto: &Crypto) -> MyScrobbleServer {
    let linked = row.has_link && row.token_sealed.is_some();
    let mut problem = row.problem;
    if let Some(sealed) = row.token_sealed.as_deref()
        && open_token(crypto, sealed).is_none()
    {
        problem = Some(ScrobblerProblem::TokenUnreadable);
    }
    MyScrobbleServer {
        id: row.id,
        name: row.name,
        server_on: row.server_on,
        linked,
        scrobbling: linked && row.link_enabled,
        confirmed: row.confirmed,
        last_sent_at: row.last_sent_at.map(|at| ms_to_secs(at.0)),
        problem,
        waiting: u32::try_from(waiting.max(0)).unwrap_or(u32::MAX),
    }
}
