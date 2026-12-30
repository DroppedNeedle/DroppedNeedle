//! The hidden folder a download import copies its files into, inside the
//! library root they are going to, and the removal of what is left there.
//!
//! The import names each copy as a publish source, so the publisher's
//! rename never crosses a filesystem. A folder stays while any publish
//! that took files from it waits on recovery.

use std::path::{Path, PathBuf};

use super::HIDDEN_PREFIX;
use super::planner::FileFingerprint;

/// The hidden folder, relative to its library root, that an import
/// staged under `name` copies its files into. Publish journal rows name
/// it as their source, which is how a download task's writes are found.
pub(crate) fn staging_rel(name: &str) -> String {
    format!("{HIDDEN_PREFIX}import/{}", safe_name(name))
}

/// A task id as one folder name.
fn safe_name(task_id: &str) -> String {
    let cleaned: String = task_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "_".to_owned()
    } else {
        cleaned
    }
}

/// Whether every publish that took files from the staging folder
/// `task_dir` is over, the question `Management::download_publish_settled`
/// asks for a download task: cleaned up, undone, committed with only its
/// own cleanup left, or closed by an administrator after needing
/// attention.
pub(crate) fn staging_settled(
    conn: &rusqlite::Connection,
    task_dir: &str,
) -> rusqlite::Result<bool> {
    let folder = format!("{task_dir}/");
    let unsettled: bool = conn.query_row(
        crate::publish::sql::STAGING_SETTLED.text(),
        [&folder],
        |row| row.get(0),
    )?;
    Ok(!unsettled)
}

/// Content hashes (lower-case hex SHA-256) of files staged under `task_dir`
/// that reached the library, once every publish from `task_dir` is settled;
/// `None` while any write from `task_dir` still waits on recovery or attention.
pub(crate) fn staging_placed_sources(
    conn: &rusqlite::Connection,
    task_dir: &str,
) -> rusqlite::Result<Option<std::collections::HashSet<String>>> {
    if !staging_settled(conn, task_dir)? {
        return Ok(None);
    }
    let base = task_dir.trim_end_matches('/');
    let lower = format!("{base}/");
    let upper = format!("{base}0");
    let mut stmt = conn.prepare_cached(crate::publish::sql::STAGING_PLACED_SOURCES.text())?;
    let hashes = stmt
        .query_map([&lower, &upper], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<std::collections::HashSet<String>>>()?;
    Ok(Some(hashes))
}

/// Whether a publish that took files from `task_dir` needs a person: it
/// needs attention and nobody has closed it yet.
pub(crate) fn staging_needs_attention(
    conn: &rusqlite::Connection,
    task_dir: &str,
) -> rusqlite::Result<bool> {
    let folder = format!("{task_dir}/");
    conn.query_row(
        crate::publish::sql::STAGING_NEEDS_ATTENTION.text(),
        [&folder],
        |row| row.get(0),
    )
}

/// Copy one landed file, opened by the caller, into the hidden import
/// folder, synced, hashing the bytes as they stream through.
pub(crate) fn copy_in(
    mut reader: std::fs::File,
    staged: &Path,
) -> std::io::Result<FileFingerprint> {
    use sha2::Digest as _;
    use std::io::{Read as _, Write as _};
    if let Some(parent) = staged.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut writer = std::fs::File::create(staged)?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = vec![0u8; 256 * 1024];
    let mut size = 0u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        writer.write_all(&buffer[..read])?;
        size += read as u64;
    }
    writer.sync_all()?;
    let sha256 = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(FileFingerprint {
        size,
        sha256,
        stat: None,
    })
}

/// Remove import folders a stopped process left behind, once no publish
/// is waiting on recovery (an unsettled bundle may still name one of
/// their copies). Blocking.
pub(crate) fn sweep_import_leftovers(roots: &[PathBuf], journal_settled: bool) {
    if !journal_settled {
        return;
    }
    for root in roots {
        let dir = root.join(format!("{HIDDEN_PREFIX}import"));
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() => {
                if let Err(error) = std::fs::remove_dir_all(&dir) {
                    tracing::warn!(dir = %dir.display(), %error, "import leftovers not removed");
                } else {
                    tracing::info!(dir = %dir.display(), "removed import leftovers");
                }
            }
            Ok(_) | Err(_) => {}
        }
    }
}

/// Remove the hidden import folder (and its parent when empty). The
/// publisher already removed the copies it published; anything left is a
/// copy of a failed import.
pub(crate) fn remove_staging(dir: &Path) {
    if let Err(error) = std::fs::remove_dir_all(dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(dir = %dir.display(), %error, "import staging folder not removed");
    }
    if let Some(parent) = dir.parent()
        && std::fs::remove_dir(parent).is_err()
    {
        tracing::debug!("import staging parent kept: other imports use it");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_placed_sources_enforces_exact_prefix_boundaries() {
        let dir = droppedneedle_kernel::test_support::ScratchDir::new("staging-placed").unwrap();
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();

        conn.execute(
            "INSERT INTO library_publish_operations (bundle_id, bundle_json, created_at) \
             VALUES ('b-1', '{}', 1000)",
            [],
        )
        .unwrap();
        let task_dir = staging_rel("task_1");
        let rows = [
            (
                "j-1",
                format!("{task_dir}/01.flac"),
                Some("sha-a"),
                "committed",
            ),
            (
                "j-2",
                format!("{task_dir}/sub/02.flac"),
                Some("sha-b"),
                "cleaned",
            ),
            (
                "j-3",
                format!("{task_dir}/03.flac"),
                Some("sha-c"),
                "cleanup_pending",
            ),
            // Sibling prefixes and exact dir without slash must NOT match.
            (
                "j-sib0",
                format!("{task_dir}0/01.flac"),
                Some("sha-sib0"),
                "cleaned",
            ),
            (
                "j-sib10",
                format!("{task_dir}_2/01.flac"),
                Some("sha-sib10"),
                "cleaned",
            ),
            (
                "j-sibdash",
                format!("{task_dir}-2/01.flac"),
                Some("sha-sibdash"),
                "cleaned",
            ),
            ("j-exact", task_dir.clone(), Some("sha-exact"), "cleaned"),
            // NULL hash and compensated state must NOT match.
            ("j-null", format!("{task_dir}/04.flac"), None, "cleaned"),
            (
                "j-comp",
                format!("{task_dir}/05.flac"),
                Some("sha-comp"),
                "compensated",
            ),
        ];
        for (id, source_rel, sha, state) in rows {
            conn.execute(
                "INSERT INTO library_publish_journal \
                 (id, bundle_id, seq, kind, source_root, source_rel, dest_root, dest_rel, \
                  staged, source_sha256, staged_sha256, state) \
                 VALUES (?1, 'b-1', 0, 'add', 'r1', ?2, 'r1', 'dst.flac', 'staged.flac', ?3, 'dst-sha', ?4)",
                rusqlite::params![id, source_rel, sha, state],
            )
            .unwrap();
        }

        // While j-1 is still 'committed', the staging folder is not yet settled,
        // so staging_placed_sources returns None while the index query itself
        // still includes committed rows.
        assert!(staging_placed_sources(&conn, &task_dir).unwrap().is_none());
        let direct_placed: std::collections::HashSet<String> = conn
            .prepare(crate::publish::sql::STAGING_PLACED_SOURCES.text())
            .unwrap()
            .query_map([format!("{task_dir}/"), format!("{task_dir}0")], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let expected: std::collections::HashSet<String> = ["sha-a", "sha-b", "sha-c"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert_eq!(direct_placed, expected);

        // Once j-1 moves to cleanup_pending, the staging folder is settled and
        // staging_placed_sources returns the exact same set, excluding sibling
        // prefixes, exact path without slash, NULL hashes, and compensated rows.
        conn.execute(
            "UPDATE library_publish_journal SET state = 'cleanup_pending' WHERE id = 'j-1'",
            [],
        )
        .unwrap();
        let placed = staging_placed_sources(&conn, &task_dir)
            .unwrap()
            .expect("bundle is settled");
        assert_eq!(placed, expected);
    }
}
