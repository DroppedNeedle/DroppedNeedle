//! What tests need from the tool and production never uses: the
//! statement registry, the builders its carry families are checked over,
//! and the v2 fixture tests upgrade.
//!
//! Compiled for this crate's tests and for the `test-support` feature only.

pub(crate) mod carry;
pub mod fixture;

use droppedneedle_kernel::db::statement::StatementFile;

/// Every `sql.rs` of this crate, one line each, for the schema test.
pub fn statement_files() -> Vec<StatementFile> {
    vec![
        crate::export::sql::registered(),
        crate::import::sql::registered(),
        crate::import::carry::sql::registered(),
        crate::tooling::sql::registered(),
    ]
}

/// Run an import, invoking `before_write_lock` with the target connection's
/// active `PRAGMA busy_timeout` (in milliseconds) after Argon2 key derivation
/// and `open_connection` complete and immediately before `BEGIN IMMEDIATE`.
/// Leaves SQLite's production `busy_timeout` untouched.
pub async fn run_import_around_write_lock(
    request: crate::import::apply::ImportRequest,
    before_write_lock: impl FnOnce(i64) + Send + 'static,
) -> crate::import::report::ImportReport {
    let provenance = crate::import::apply::lenient_provenance(&request.export_bytes);
    let for_task = provenance.clone();
    let dry_run = request.dry_run;
    tokio::task::spawn_blocking(move || {
        match crate::import::apply::prepare_import(request, for_task) {
            Ok((mut conn, prepared)) => {
                let busy_timeout_ms: i64 = conn
                    .pragma_query_value(None, "busy_timeout", |row| row.get(0))
                    .unwrap_or(0);
                before_write_lock(busy_timeout_ms);
                crate::import::apply::finish_import(&mut conn, prepared)
            }
            Err(report) => report,
        }
    })
    .await
    .unwrap_or_else(|_| {
        crate::import::report::ReportBuilder::new(dry_run, provenance).finish(
            crate::import::report::ExitCode::FailedInternal,
            "import test task panicked".to_owned(),
        )
    })
}
