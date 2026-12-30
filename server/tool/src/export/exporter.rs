//! The v2 exporter: one instance in, one sealed envelope out.
//!
//! The exporter reads a v2 instance read-only (key file, config, database,
//! plugin manifests) from the folders its request names
//! ([`V2Dirs`]), resolves every secret through v2 `decrypt()` semantics
//! (Fernet or legacy-plaintext passthrough), seals each secret under the
//! operator passphrase, and assembles the envelope. The JSON carries
//! accounts, settings, follows and sealed per-user connections; the rest of
//! the carried user data goes in the bundle beside it
//! ([`crate::export::bundle`]). Everything else stays behind and is listed
//! in the document's `left_behind`: tables and files with counts, settings
//! by name.
//!
//! Two v2 plaintext-at-rest bugs close here: the AudioDB key and
//! secret-flagged plugin settings were stored unencrypted in v2, so they
//! seal straight from their stored form (never through Fernet first, which
//! could mangle a value that happens to parse as a token). Dropped sections
//! and fields never enter the file at all.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value, json};

use crate::allowlist::{SECRETS, Sealing, advanced_exported, exported_whole, internal_exported};
use crate::export::envelope::{
    ApprovalRecord, Attachment, BUNDLE_ROLE, ConnectionRecord, EventCityRecord, EventSeenRecord,
    ExportDoc, FollowRecord, LeftBehind, SealedValue, UserRecord, derive_hash_scheme,
};
use crate::export::error::ExportError;
use crate::export::fernet::FernetKey;
use crate::export::scratch::ScratchFolder;
use crate::export::seal::Sealer;
use crate::export::sql::{
    APP_PASSWORDS, APPROVALS, CONNECTIONS, Checkpoint, EVENT_CITIES, EVENT_SEEN, FOLLOWS,
    PROVIDERS, RECOVERY_CODES, TABLE_COUNT, TABLE_EXISTS, USERS, WAL_CHECKPOINT,
};
use crate::export::v2dir::V2Dirs;
use crate::export::{EXPORT_FORMAT, FORMAT_VERSION};
use droppedneedle_kernel::db::backup::{WalState, wal_path, wal_state};
use droppedneedle_kernel::http_client::DEFAULT_CONTACT_EMAIL;
use droppedneedle_kernel::runtime_config::Secret;

/// The address v2 writes to every new `config.json`, so finding it says
/// nobody chose one. v3 defaults to the same address.
const V2_DEFAULT_JELLYFIN_URL: &str = "http://jellyfin:8096";

/// v2's default contact address before the project was renamed. An install
/// from then still holds it, and nobody chose it.
const V2_OLD_DEFAULT_CONTACT: &str = "contact@musicseerr.com";

/// A web address with no sign-in in it. A password in an address must not
/// land in the export, and anything but http or https is not a server v3 can
/// reach.
fn is_plain_web_address(address: &str) -> bool {
    let Some(rest) = address
        .strip_prefix("http://")
        .or_else(|| address.strip_prefix("https://"))
    else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !host.is_empty() && !host.contains('@')
}

/// `download_policy` read-only projection metadata. v2 itself strips these
/// before save; they must not cross into the export.
const DOWNLOAD_POLICY_DROPPED: &[&str] = &["quality_recipe_status", "quality_recipe_error"];

/// `musicbrainz_settings` keep-list (transient proposal and quarantine
/// state stays behind).
const MUSICBRAINZ_KEPT: &[&str] = &[
    "source_mode",
    "api_url",
    "rate_limit",
    "concurrent_searches",
    "community_acknowledged",
    "selected_source_mode",
    "source_id",
    "generation",
    "active_brainzmash",
];

/// Marker key on a sealed plugin setting whose v2 manifest was missing.
pub const UNKNOWN_FLAG_KEY: &str = "flag";
/// Marker value: nobody knew whether the setting is a secret.
pub const UNKNOWN_FLAG: &str = "unknown";

/// One export run's inputs. Everything is borrowed or owned plainly; the
/// passphrase stays inside [`Secret`] so a debug print cannot leak it.
#[derive(Debug)]
pub struct ExportRequest {
    /// Where the v2 instance keeps its config, cache and plugins.
    pub v2: V2Dirs,
    /// Database override; defaults to `library.db` in the v2 cache folder.
    pub db_path: Option<PathBuf>,
    /// Operator passphrase sealing every secret in the file.
    pub passphrase: Secret,
    /// Export timestamp override (tests pin this); defaults to now in UTC.
    pub exported_at: Option<String>,
    /// Best-effort v2 provenance, carried when known.
    pub v2_commit: Option<String>,
}

/// Current UTC time as RFC 3339 (`2026-09-28T12:00:00Z`).
pub fn utc_now_rfc3339() -> Result<String, ExportError> {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|_| ExportError::Timestamp)
}

/// Export one v2 instance into a sealed envelope document, writing its
/// data bundle to `bundle_path` (which must not exist yet). The document
/// names the bundle by its file name, so keep the two side by side.
///
/// Order matters: the v2 key check refuses first (a missing key must
/// never silently re-key ciphertext), then config, users, connections,
/// follows and settings assemble, and only then is the bundle built, so a
/// refusal leaves no bundle behind. See [`export_v2_to_file`] for the
/// atomic file form.
pub fn export_v2(request: &ExportRequest, bundle_path: &Path) -> Result<ExportDoc, ExportError> {
    let name = bundle_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ExportError::ExportWrite {
            reason: format!("{} has no file name", bundle_path.display()),
        })?
        .to_owned();
    build_doc(request, bundle_path, &name)
}

fn build_doc(
    request: &ExportRequest,
    bundle_path: &Path,
    bundle_name: &str,
) -> Result<ExportDoc, ExportError> {
    let key = crate::export::v2dir::read_data_enc_key(&request.v2.config_dir)?;
    let config = crate::export::v2dir::read_config(&request.v2.config_dir)?;
    let instance_id = config
        .get("instance_id")
        .and_then(Value::as_str)
        .ok_or(ExportError::InstanceIdMissing)?
        .to_owned();
    let sealer = Sealer::generate(request.passphrase.expose())?;
    let v2_db =
        crate::export::v2dir::resolve_db_path(&request.v2.cache_dir, request.db_path.as_deref());
    let snapshot = V2Snapshot::take(&v2_db, bundle_path.parent().unwrap_or(Path::new(".")))?;
    let db_path = snapshot.path();
    let db = open_v2_db(db_path)?;
    let mut users = read_users(&db)?;
    attach_user_rows(&db, &mut users, &key, &sealer)?;
    let user_connections = read_connections(&db, &key, &sealer)?;
    let follows = read_follows(&db)?;
    let approvals = read_approvals(&db)?;
    let event_cities = read_event_cities(&db)?;
    let event_seen = read_event_seen(&db)?;
    let plugin_flags = crate::export::v2dir::plugin_setting_flags(&request.v2.plugins_dir);
    let mut settings = build_settings(&config, &key, &sealer, &plugin_flags)?;
    let jellyfin_carried = carry_jellyfin_address(&config, &mut settings);
    let exported_at = request
        .exported_at
        .clone()
        .map_or_else(utc_now_rfc3339, Ok)?;

    let now = time::OffsetDateTime::now_utc();
    let built = bundle_with_inventory(
        &db,
        db_path,
        &request.v2.cache_dir,
        bundle_path,
        bundle_name,
        unix_seconds(now),
    );
    let (attachment, mut left_behind, mut notes) = match built {
        Ok(built) => built,
        Err(error) => {
            let _ = std::fs::remove_file(bundle_path);
            return Err(error);
        }
    };
    left_behind.extend(crate::export::inventory::left_behind_settings(
        &config, &settings,
    ));
    if jellyfin_carried {
        notes.push(
            "Jellyfin address: v2 kept it only in an older setting, so it moved to \
             Settings > Services, Jellyfin. Check it there."
                .to_owned(),
        );
    }
    notes.extend(contact_email_note(&config));

    let mut doc = ExportDoc {
        format: EXPORT_FORMAT.to_owned(),
        format_version: FORMAT_VERSION,
        exported_at,
        v2_commit: request.v2_commit.clone(),
        instance_id,
        secret_envelope: sealer.secret_envelope(),
        users,
        settings,
        follows,
        approvals,
        event_cities,
        event_seen,
        user_connections,
        attachments: vec![attachment],
        left_behind,
        notes,
        content_hmac: String::new(),
    };
    let value = serde_json::to_value(&doc).map_err(|error| ExportError::InvalidEnvelope {
        reason: format!("cannot serialize export document: {error}"),
    })?;
    doc.content_hmac = sealer.digest(&value)?;
    Ok(doc)
}

/// Move v2's top-level Jellyfin address into the section when the section
/// has none, and say whether it did. v2 reads the section first and falls
/// back to this key, so an install can hold its address only here.
fn carry_jellyfin_address(config: &Map<String, Value>, settings: &mut Map<String, Value>) -> bool {
    let Some(address) = config
        .get("jellyfin_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|address| *address != V2_DEFAULT_JELLYFIN_URL && is_plain_web_address(address))
    else {
        return false;
    };
    let section = settings
        .entry("jellyfin_settings")
        .or_insert_with(|| json!({}));
    let Some(section) = section.as_object_mut() else {
        return false;
    };
    let has_one = section
        .get("jellyfin_url")
        .and_then(Value::as_str)
        .is_some_and(|held| !held.trim().is_empty());
    if has_one {
        return false;
    }
    section.insert("jellyfin_url".to_owned(), json!(address));
    true
}

/// What to do about a contact address of the person's own: v3 reads it only
/// from the environment. The check is the one v3 makes at start, where a
/// value it refuses would stop the server.
fn contact_email_note(config: &Map<String, Value>) -> Option<String> {
    let address = config.get("contact_email")?.as_str()?.trim();
    if address.is_empty() || address == DEFAULT_CONTACT_EMAIL || address == V2_OLD_DEFAULT_CONTACT {
        return None;
    }
    Some(if address.chars().all(|ch| ch.is_ascii_graphic()) {
        format!("Set CONTACT_EMAIL={address} in your environment: v3 reads it from there.")
    } else {
        format!(
            "Set CONTACT_EMAIL in your environment: v3 reads it from there. v2's address \
             {address:?} has spaces or other characters v3 refuses, so use a plain one."
        )
    })
}

/// Build the bundle, hash it, and list everything the export leaves
/// behind (rows the sections skipped plus every other non-empty table).
fn bundle_with_inventory(
    db: &Connection,
    db_path: &Path,
    v2_cache: &Path,
    bundle_path: &Path,
    bundle_name: &str,
    now: f64,
) -> Result<(Attachment, Vec<LeftBehind>, Vec<String>), ExportError> {
    let bundle = crate::export::bundle::write_bundle(db_path, v2_cache, bundle_path, now)?;
    let (sha256, bytes) =
        crate::export::bundle::file_sha256(bundle_path).map_err(|error| ExportError::Bundle {
            reason: error.to_string(),
        })?;
    let mut carried: HashSet<&str> = JSON_TABLES.iter().copied().collect();
    carried.extend(bundle.read_tables.iter().copied());
    let mut left_behind = bundle.left_behind;
    left_behind.extend(crate::export::inventory::left_behind_tables(db, &carried)?);
    let attachment = Attachment {
        role: BUNDLE_ROLE.to_owned(),
        name: bundle_name.to_owned(),
        sha256,
        bytes,
        sections: bundle.sections,
    };
    Ok((attachment, left_behind, bundle.notes))
}

/// Seconds since the epoch, as the catalog's `REAL` time columns hold them.
fn unix_seconds(at: time::OffsetDateTime) -> f64 {
    let millis = at.unix_timestamp_nanos() / 1_000_000;
    i64::try_from(millis).map_or(0.0, |millis| millis as f64 / 1000.0)
}

/// v2 tables the export JSON carries (the bundle reports its own).
const JSON_TABLES: &[&str] = &[
    "auth_users",
    "auth_providers",
    "connect_app_passwords",
    "auth_password_recovery_codes",
    "user_followed_artists",
    "auto_download_approvals",
    "user_connections",
    "user_event_cities",
    "user_event_seen",
];

/// The bundle file written beside an export file: `export.json` gets
/// `export.bundle.sqlite`.
#[must_use]
pub fn bundle_path_for(out_path: &Path) -> PathBuf {
    let stem = out_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export".to_owned());
    out_path.with_file_name(format!("{stem}.bundle.sqlite"))
}

/// Export one v2 instance straight to a file plus its bundle beside it
/// ([`bundle_path_for`]). Both are built under temporary names and renamed
/// into place once complete, the bundle first, so a refusal or crash never
/// leaves an export file pointing at a missing bundle.
pub fn export_v2_to_file(request: &ExportRequest, out_path: &Path) -> Result<(), ExportError> {
    let write_error = |error: std::io::Error| ExportError::ExportWrite {
        reason: error.to_string(),
    };
    let parent = out_path.parent().filter(|dir| !dir.as_os_str().is_empty());
    if let Some(dir) = parent {
        std::fs::create_dir_all(dir).map_err(write_error)?;
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let bundle_path = bundle_path_for(out_path);
    let bundle_name = bundle_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let bundle_tmp = bundle_path.with_extension(format!("sqlite.tmp-{stamp}"));
    let tmp_path = out_path.with_extension(format!("tmp-{stamp}"));
    let cleanup = || {
        let _ = std::fs::remove_file(&bundle_tmp);
        let _ = std::fs::remove_file(&tmp_path);
    };
    let outcome = (|| {
        let doc = build_doc(request, &bundle_tmp, &bundle_name)?;
        let text = doc.to_json_string()?;
        write_private(&tmp_path, text.as_bytes()).map_err(write_error)?;
        std::fs::rename(&bundle_tmp, &bundle_path).map_err(write_error)?;
        std::fs::rename(&tmp_path, out_path).map_err(write_error)
    })();
    if outcome.is_err() {
        cleanup();
    }
    outcome
}

/// Write `bytes` to a new owner-only file and flush it to disk. The export
/// holds password and recovery hashes.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// The start of the name of each private folder a recovered copy of the
/// v2 database is made in.
pub const V2_COPY_PREFIX: &str = "droppedneedle-v2-copy-";

/// The v2 database as the export reads it.
///
/// An immutable read leaves out the `-wal` file, and v2 leaves committed
/// writes there even after a clean stop. So a database whose `-wal` holds
/// anything is read from a copy: the database and its `-wal`, never the
/// `-shm`, copied byte for byte into a private folder, opened read-write so
/// SQLite recovers the log the way v2's next start would (a torn or
/// uncommitted tail is dropped), then checkpointed into the copy. v2's own
/// files are only read. Without a `-wal`, or with an empty one, the
/// database is read where it is. The copy goes when this is dropped.
#[derive(Debug)]
pub struct V2Snapshot {
    path: PathBuf,
    copy_dir: Option<ScratchFolder>,
}

impl V2Snapshot {
    /// The database at `db_path` as the export reads it. A copy is made in
    /// a new folder inside `scratch`, which must exist.
    pub fn take(db_path: &Path, scratch: &Path) -> Result<Self, ExportError> {
        match wal_state(db_path) {
            WalState::Absent | WalState::Empty => {
                return Ok(Self {
                    path: db_path.to_owned(),
                    copy_dir: None,
                });
            }
            WalState::HoldsData(_) => {}
            WalState::Unreadable(error) => return Err(unreadable_wal(db_path, &error)),
        }
        let copy_dir = ScratchFolder::create(scratch, V2_COPY_PREFIX)
            .map_err(|error| copy_error(scratch, &error))?;
        // From here on a failure drops the snapshot, which removes the copy.
        let snapshot = Self {
            path: copy_dir.path().join("library.db"),
            copy_dir: Some(copy_dir),
        };
        let database = std::fs::File::open(db_path).map_err(|error| ExportError::V2Database {
            table: "database".to_owned(),
            detail: format!("cannot read {}: {error}", db_path.display()),
        })?;
        let wal = std::fs::File::open(wal_path(db_path))
            .map_err(|error| unreadable_wal(db_path, &error))?;
        copy_private(database, &snapshot.path)?;
        copy_private(wal, &wal_path(&snapshot.path))?;
        recover(&snapshot.path)?;
        Ok(snapshot)
    }

    /// The database file to read.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Ensure this snapshot points at a private scratch copy rather than the
    /// caller's backup file. No-op when WAL recovery already made a copy.
    pub fn ensure_writable_copy(&mut self, scratch: &Path) -> Result<&Path, ExportError> {
        if self.copy_dir.is_some() {
            return Ok(&self.path);
        }
        let database =
            std::fs::File::open(&self.path).map_err(|error| ExportError::V2Database {
                table: "database".to_owned(),
                detail: format!("cannot read {}: {error}", self.path.display()),
            })?;
        let copy_dir = ScratchFolder::create(scratch, V2_COPY_PREFIX)
            .map_err(|error| copy_error(scratch, &error))?;
        let copy_path = copy_dir.path().join("library.db");
        if let Err(error) = copy_private(database, &copy_path) {
            if let Err(rm_err) = copy_dir.remove() {
                tracing::warn!(%rm_err, "cannot remove failed scratch copy of the v2 database");
            }
            return Err(error);
        }
        self.path = copy_path;
        self.copy_dir = Some(copy_dir);
        Ok(&self.path)
    }
}

impl Drop for V2Snapshot {
    fn drop(&mut self) {
        if let Some(dir) = self.copy_dir.take() {
            let shown = dir.path().display().to_string();
            if let Err(error) = dir.remove() {
                tracing::warn!(%error, dir = %shown, "cannot remove the copy of the v2 database");
            }
        }
    }
}

fn unreadable_wal(db_path: &Path, error: &std::io::Error) -> ExportError {
    ExportError::V2WalUnreadable {
        path: wal_path(db_path),
        reason: error.to_string(),
    }
}

/// Copy `from` byte for byte into a new owner-only file at `to`, writable
/// whatever the mode of the original.
fn copy_private(mut from: std::fs::File, to: &Path) -> Result<(), ExportError> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut copy = options.open(to).map_err(|error| copy_error(to, &error))?;
    std::io::copy(&mut from, &mut copy).map_err(|error| copy_error(to, &error))?;
    Ok(())
}

fn copy_error(path: &Path, error: &std::io::Error) -> ExportError {
    ExportError::ExportWrite {
        reason: format!("cannot copy the v2 database to {}: {error}", path.display()),
    }
}

/// Let SQLite recover the copy's `-wal` file, move what it committed into
/// the copy, and close it, which removes the log.
fn recover(copy: &Path) -> Result<(), ExportError> {
    let failed = |detail: String| ExportError::V2Database {
        table: "database".to_owned(),
        detail: format!("cannot recover the writes in its -wal file: {detail}"),
    };
    let db = Connection::open_with_flags(copy, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|error| failed(error.to_string()))?;
    let checkpoint = db
        .query_row(WAL_CHECKPOINT.text(), [], Checkpoint::read)
        .map_err(|error| failed(error.to_string()))?;
    if checkpoint.busy != 0 || checkpoint.checkpointed != checkpoint.log {
        return Err(failed(format!(
            "{} of {} frames moved",
            checkpoint.checkpointed, checkpoint.log
        )));
    }
    db.close().map_err(|(_, error)| failed(error.to_string()))?;
    match wal_state(copy) {
        WalState::Absent | WalState::Empty => Ok(()),
        WalState::HoldsData(bytes) => Err(failed(format!("{bytes} bytes still in the log"))),
        WalState::Unreadable(error) => Err(failed(error.to_string())),
    }
}

/// Open the v2 database at `path` read-only and immutable, so the export
/// works from a read-only mount and no side file is created or changed.
/// `path` is a [`V2Snapshot`]'s, which leaves nothing in the `-wal` file
/// for an immutable read to miss.
pub(crate) fn open_v2_db(path: &Path) -> Result<Connection, ExportError> {
    if !path.is_file() {
        return Err(ExportError::V2Database {
            table: "database".to_owned(),
            detail: format!("{} is not a file", path.display()),
        });
    }
    // An immutable read leaves out what a -wal file holds. A snapshot's
    // copy never has one, so a path that does was not taken as a snapshot.
    if let WalState::HoldsData(_) = wal_state(path) {
        return Err(ExportError::V2Database {
            table: "database".to_owned(),
            detail: format!("{} holds writes", wal_path(path).display()),
        });
    }
    let uri = format!(
        "file:{}?immutable=1",
        droppedneedle_kernel::db::factory::sqlite_uri_path(path)
    );
    Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|error| ExportError::V2Database {
        table: "database".to_owned(),
        detail: error.to_string(),
    })
}

/// True when the v2 database holds `table`. Older instances may lack the
/// newer user tables; those sections are simply empty.
pub(crate) fn table_exists(db: &Connection, table: &str) -> Result<bool, ExportError> {
    db.query_row(TABLE_EXISTS.text(), [table], |row| row.get::<_, bool>(0))
        .map_err(|error| db_error(table, error))
}

/// Resolve one stored v2 secret, refusing a token the key cannot open.
fn decrypt_v2(key: &FernetKey, stored: &str, field: &str) -> Result<String, ExportError> {
    key.decrypt_legacy(stored)
        .map(|(plaintext, _legacy)| plaintext)
        .map_err(|_| ExportError::V2KeyMismatch {
            field: field.to_owned(),
        })
}

fn db_error(table: &str, error: rusqlite::Error) -> ExportError {
    ExportError::V2Database {
        table: table.to_owned(),
        detail: error.to_string(),
    }
}

fn read_users(db: &Connection) -> Result<Vec<UserRecord>, ExportError> {
    let mut stmt = db
        .prepare(USERS.text())
        .map_err(|error| db_error("auth_users", error))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(UserRecord {
                id: row.get(0)?,
                display_name: row.get(1)?,
                email: row.get(2)?,
                avatar_url: row.get(3)?,
                role: row.get(4)?,
                created_at: row.get(5)?,
                last_login_at: row.get(6)?,
                username: row.get(7)?,
                username_display: row.get(8)?,
                providers: Vec::new(),
                app_passwords: Vec::new(),
                recovery_code: None,
            })
        })
        .map_err(|error| db_error("auth_users", error))?;
    let mut users = Vec::new();
    for row in rows {
        users.push(row.map_err(|error| db_error("auth_users", error))?);
    }
    Ok(users)
}

/// Attach providers, app passwords, and recovery codes to their users.
/// v2 foreign keys make orphans impossible; anything unmatched is skipped
/// rather than inventing an account.
fn attach_user_rows(
    db: &Connection,
    users: &mut [UserRecord],
    key: &FernetKey,
    sealer: &Sealer,
) -> Result<(), ExportError> {
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for (index, user) in users.iter().enumerate() {
        by_id.insert(user.id.clone(), index);
    }

    let mut stmt = db
        .prepare(PROVIDERS.text())
        .map_err(|error| db_error("auth_providers", error))?;
    let rows = stmt
        .query_map([], |row| {
            let user_id: String = row.get(0)?;
            let provider: String = row.get(1)?;
            let provider_uid: String = row.get(2)?;
            let provider_data: Option<String> = row.get(3)?;
            let created_at: String = row.get(4)?;
            Ok((user_id, provider, provider_uid, provider_data, created_at))
        })
        .map_err(|error| db_error("auth_providers", error))?;
    for row in rows {
        let (user_id, provider, provider_uid, provider_data, created_at) =
            row.map_err(|error| db_error("auth_providers", error))?;
        if let Some(&index) = by_id.get(user_id.as_str()) {
            let hash_scheme = derive_hash_scheme(&provider, provider_data.as_deref());
            users[index]
                .providers
                .push(crate::export::envelope::ProviderRecord {
                    provider,
                    provider_uid,
                    provider_data,
                    hash_scheme,
                    created_at,
                });
        }
    }

    let mut stmt = db
        .prepare(APP_PASSWORDS.text())
        .map_err(|error| db_error("connect_app_passwords", error))?;
    let rows = stmt
        .query_map([], |row| {
            let user_id: String = row.get(0)?;
            let name: String = row.get(1)?;
            let secret_encrypted: String = row.get(2)?;
            let created_at: String = row.get(3)?;
            let last_used_at: Option<String> = row.get(4)?;
            let last_client: Option<String> = row.get(5)?;
            let revoked: i64 = row.get(6)?;
            Ok((
                user_id,
                name,
                secret_encrypted,
                created_at,
                last_used_at,
                last_client,
                revoked,
            ))
        })
        .map_err(|error| db_error("connect_app_passwords", error))?;
    for row in rows {
        let (user_id, name, secret_encrypted, created_at, last_used_at, last_client, revoked) =
            row.map_err(|error| db_error("connect_app_passwords", error))?;
        if let Some(&index) = by_id.get(user_id.as_str()) {
            let plaintext = decrypt_v2(key, &secret_encrypted, "connect_app_passwords")?;
            let sealed = sealer.seal(&plaintext)?;
            users[index]
                .app_passwords
                .push(crate::export::envelope::AppPasswordRecord {
                    name,
                    secret: SealedValue { sealed },
                    created_at,
                    last_used_at,
                    last_client,
                    revoked: revoked != 0,
                });
        }
    }

    let mut stmt = db
        .prepare(RECOVERY_CODES.text())
        .map_err(|error| db_error("auth_password_recovery_codes", error))?;
    let rows = stmt
        .query_map([], |row| {
            let user_id: String = row.get(0)?;
            let code_hash: String = row.get(1)?;
            let created_at: String = row.get(2)?;
            let expires_at: String = row.get(3)?;
            Ok((user_id, code_hash, created_at, expires_at))
        })
        .map_err(|error| db_error("auth_password_recovery_codes", error))?;
    for row in rows {
        let (user_id, code_hash, created_at, expires_at) =
            row.map_err(|error| db_error("auth_password_recovery_codes", error))?;
        if let Some(&index) = by_id.get(user_id.as_str()) {
            users[index].recovery_code = Some(crate::export::envelope::RecoveryCode {
                code_hash,
                created_at,
                expires_at,
            });
        }
    }
    Ok(())
}

/// Per-user service links. v2 stored each as Fernet-encrypted JSON; the
/// plaintext is sealed whole and reshaped for v3 at import. A row the v2
/// key cannot open refuses the export like any other v2 secret.
fn read_connections(
    db: &Connection,
    key: &FernetKey,
    sealer: &Sealer,
) -> Result<Vec<ConnectionRecord>, ExportError> {
    if !table_exists(db, "user_connections")? {
        return Ok(Vec::new());
    }
    let mut stmt = db
        .prepare(CONNECTIONS.text())
        .map_err(|error| db_error("user_connections", error))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(|error| db_error("user_connections", error))?;
    let mut connections = Vec::new();
    for row in rows {
        let (user_id, service, stored, enabled, created_at, updated_at) =
            row.map_err(|error| db_error("user_connections", error))?;
        let plaintext = decrypt_v2(key, &stored, "user_connections")?;
        connections.push(ConnectionRecord {
            user_id,
            service,
            enabled: enabled != 0,
            created_at,
            updated_at,
            data: SealedValue {
                sealed: sealer.seal(&plaintext)?,
            },
        });
    }
    Ok(connections)
}

fn read_follows(db: &Connection) -> Result<Vec<FollowRecord>, ExportError> {
    let mut stmt = db
        .prepare(FOLLOWS.text())
        .map_err(|error| db_error("user_followed_artists", error))?;
    let rows = stmt
        .query_map([], |row| {
            let auto_download: i64 = row.get(3)?;
            Ok(FollowRecord {
                user_id: row.get(0)?,
                artist_mbid: row.get(1)?,
                artist_name: row.get(2)?,
                auto_download: auto_download != 0,
                followed_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })
        .map_err(|error| db_error("user_followed_artists", error))?;
    let mut follows = Vec::new();
    for row in rows {
        follows.push(row.map_err(|error| db_error("user_followed_artists", error))?);
    }
    Ok(follows)
}

fn read_approvals(db: &Connection) -> Result<Vec<ApprovalRecord>, ExportError> {
    let mut stmt = db
        .prepare(APPROVALS.text())
        .map_err(|error| db_error("auto_download_approvals", error))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(ApprovalRecord {
                user_id: row.get(0)?,
                artist_mbid: row.get(1)?,
                artist_name: row.get(2)?,
                state: row.get(3)?,
                requested_at: row.get(4)?,
                reviewed_by_id: row.get(5)?,
                reviewed_by_name: row.get(6)?,
                reviewed_at: row.get(7)?,
                batch_id: row.get(8)?,
                source: row.get(9)?,
            })
        })
        .map_err(|error| db_error("auto_download_approvals", error))?;
    let mut approvals = Vec::new();
    for row in rows {
        approvals.push(row.map_err(|error| db_error("auto_download_approvals", error))?);
    }
    Ok(approvals)
}

/// Whether the v2 database has `table`. The concerts tables only exist once
/// a v2 server with the feature has started, so their absence is empty.
fn has_table(db: &Connection, table: &str) -> Result<bool, ExportError> {
    db.query_row(TABLE_COUNT.text(), [table], |row| row.get::<_, i64>(0))
        .map(|count| count > 0)
        .map_err(|error| db_error(table, error))
}

fn read_event_cities(db: &Connection) -> Result<Vec<EventCityRecord>, ExportError> {
    if !has_table(db, "user_event_cities")? {
        return Ok(Vec::new());
    }
    let mut stmt = db
        .prepare(EVENT_CITIES.text())
        .map_err(|error| db_error("user_event_cities", error))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(EventCityRecord {
                user_id: row.get(0)?,
                city_name: row.get(1)?,
                country_code: row.get(2)?,
                latitude: row.get(3)?,
                longitude: row.get(4)?,
                radius_km: row.get(5)?,
                position: row.get(6)?,
            })
        })
        .map_err(|error| db_error("user_event_cities", error))?;
    rows.collect::<Result<_, _>>()
        .map_err(|error| db_error("user_event_cities", error))
}

fn read_event_seen(db: &Connection) -> Result<Vec<EventSeenRecord>, ExportError> {
    if !has_table(db, "user_event_seen")? {
        return Ok(Vec::new());
    }
    let mut stmt = db
        .prepare(EVENT_SEEN.text())
        .map_err(|error| db_error("user_event_seen", error))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(EventSeenRecord {
                user_id: row.get(0)?,
                seen_at: row.get(1)?,
            })
        })
        .map_err(|error| db_error("user_event_seen", error))?;
    rows.collect::<Result<_, _>>()
        .map_err(|error| db_error("user_event_seen", error))
}

/// Replace one stored string with its sealed object, resolving through v2
/// Fernet semantics first (legacy plaintext seals as-is). Absent or
/// non-string values pass through for the validator to judge.
fn seal_v2_field(
    section: &mut Map<String, Value>,
    field: &str,
    key: &FernetKey,
    sealer: &Sealer,
) -> Result<(), ExportError> {
    let stored = section.get(field).and_then(Value::as_str);
    let Some(stored) = stored else {
        return Ok(());
    };
    let plaintext = decrypt_v2(key, stored, field)?;
    let sealed = sealer.seal(&plaintext)?;
    section.insert(field.to_owned(), json!({ "$sealed": sealed }));
    Ok(())
}

/// Seal one plaintext-at-rest string (AudioDB, plugin secrets) straight
/// from its stored form: these were never Fernet-encrypted, so running
/// Fernet first could mangle a value that happens to parse as a token.
fn seal_plaintext_field(
    section: &mut Map<String, Value>,
    field: &str,
    sealer: &Sealer,
) -> Result<(), ExportError> {
    let stored = section.get(field).and_then(Value::as_str);
    let Some(stored) = stored else {
        return Ok(());
    };
    let sealed = sealer.seal(stored)?;
    section.insert(field.to_owned(), json!({ "$sealed": sealed }));
    Ok(())
}

fn export_plugins(
    value: &Value,
    sealer: &Sealer,
    plugin_flags: &HashMap<String, HashMap<String, bool>>,
) -> Result<Value, ExportError> {
    let Some(entries) = value.as_object() else {
        return Ok(value.clone());
    };
    let mut out = Map::new();
    for (name, entry) in entries {
        let Some(entry) = entry.as_object() else {
            out.insert(name.clone(), entry.clone());
            continue;
        };
        let mut kept = Map::new();
        if let Some(enabled) = entry.get("enabled") {
            kept.insert("enabled".to_owned(), enabled.clone());
        }
        if let Some(settings) = entry.get("settings") {
            let Some(settings) = settings.as_object() else {
                kept.insert("settings".to_owned(), settings.clone());
                out.insert(name.clone(), Value::Object(kept));
                continue;
            };
            let declared = plugin_flags.get(name);
            let mut sealed_settings = Map::new();
            for (setting_key, setting_value) in settings {
                let Some(stored) = setting_value.as_str() else {
                    sealed_settings.insert(setting_key.clone(), setting_value.clone());
                    continue;
                };
                let flag = declared.and_then(|flags| flags.get(setting_key));
                match flag {
                    Some(false) => {
                        sealed_settings.insert(setting_key.clone(), setting_value.clone());
                    }
                    Some(true) => {
                        let sealed = sealer.seal(stored)?;
                        sealed_settings.insert(setting_key.clone(), json!({ "$sealed": sealed }));
                    }
                    // No manifest says whether this is a secret: seal it to
                    // be safe and mark it, so the import can say so and v3
                    // can still read it if its manifest calls it plain.
                    None => {
                        let sealed = sealer.seal(stored)?;
                        sealed_settings.insert(
                            setting_key.clone(),
                            json!({ "$sealed": sealed, (UNKNOWN_FLAG_KEY): UNKNOWN_FLAG }),
                        );
                    }
                }
            }
            kept.insert("settings".to_owned(), Value::Object(sealed_settings));
        }
        out.insert(name.clone(), Value::Object(kept));
    }
    Ok(Value::Object(out))
}

#[allow(clippy::too_many_lines)]
fn build_settings(
    config: &Map<String, Value>,
    key: &FernetKey,
    sealer: &Sealer,
    plugin_flags: &HashMap<String, HashMap<String, bool>>,
) -> Result<Map<String, Value>, ExportError> {
    let mut settings = Map::new();
    for section in exported_whole() {
        if let Some(value) = config.get(section) {
            settings.insert(section.to_owned(), value.clone());
        }
    }

    for (section, field, sealing) in SECRETS {
        if *sealing == Sealing::FieldOfSection
            && let Some(Value::Object(map)) = settings.get_mut(*section)
        {
            seal_v2_field(map, field, key, sealer)?;
        }
    }

    if let Some(Value::Object(clients)) = settings.get_mut("download_clients")
        && let Some(Value::Object(sabnzbd)) = clients.get_mut("sabnzbd")
    {
        seal_v2_field(sabnzbd, "api_key", key, sealer)?;
    }
    if let Some(Value::Array(indexers)) = settings.get_mut("indexers") {
        for indexer in indexers {
            if let Value::Object(map) = indexer {
                seal_v2_field(map, "api_key", key, sealer)?;
            }
        }
    }

    if let Some(value) = config.get("advanced_settings") {
        let mut filtered = Map::new();
        if let Some(map) = value.as_object() {
            for (field, field_value) in map {
                if advanced_exported(field) {
                    filtered.insert(field.clone(), field_value.clone());
                }
            }
            seal_plaintext_field(&mut filtered, "audiodb_api_key", sealer)?;
            settings.insert("advanced_settings".to_owned(), Value::Object(filtered));
        } else {
            settings.insert("advanced_settings".to_owned(), value.clone());
        }
    }
    if let Some(value) = config.get("download_policy") {
        if let Some(map) = value.as_object() {
            let mut filtered = map.clone();
            for field in DOWNLOAD_POLICY_DROPPED {
                filtered.remove(*field);
            }
            settings.insert("download_policy".to_owned(), Value::Object(filtered));
        } else {
            settings.insert("download_policy".to_owned(), value.clone());
        }
    }
    if let Some(value) = config.get("musicbrainz_settings") {
        if let Some(map) = value.as_object() {
            let mut filtered = Map::new();
            for (field, field_value) in map {
                if MUSICBRAINZ_KEPT.contains(&field.as_str()) {
                    filtered.insert(field.clone(), field_value.clone());
                }
            }
            settings.insert("musicbrainz_settings".to_owned(), Value::Object(filtered));
        } else {
            settings.insert("musicbrainz_settings".to_owned(), value.clone());
        }
    }
    if let Some(value) = config.get("plugins") {
        settings.insert(
            "plugins".to_owned(),
            export_plugins(value, sealer, plugin_flags)?,
        );
    }
    if let Some(value) = config.get("_internal") {
        if let Some(map) = value.as_object() {
            let mut filtered = Map::new();
            for (field, field_value) in map {
                if internal_exported(field) {
                    filtered.insert(field.clone(), field_value.clone());
                }
            }
            settings.insert("_internal".to_owned(), Value::Object(filtered));
        } else {
            settings.insert("_internal".to_owned(), value.clone());
        }
    }
    Ok(settings)
}
