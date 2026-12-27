//! Scan runs: requests, claims, transitions, control, counters, recovery.

use super::*;
use crate::activity::store::EventStream;
use crate::scan::models::transition;
use crate::scan::sql;
use droppedneedle_kernel::db::savepoint;
use droppedneedle_kernel::db::statement::Statement;
use droppedneedle_kernel::db::time::Millis;

/// Scan runs: requests, claims, state transitions, control, failures,
/// counters, and boot recovery.
impl SqliteScanStore {
    /// Record a scan request. A store failure is `Err`, never a
    /// conflict answer naming a run that was never written.
    pub fn request_run(
        &self,
        request: &ScanRequest,
        run_id: &str,
        requested_at: f64,
    ) -> Result<ScanRequestResult, ScanStoreError> {
        self.write_once(Lane::Foreground, "scan_request_run", |tx| {
            Ok(request_run_inner(tx, request, run_id, requested_at)?)
        })
    }

    /// Atomically verify every target is still held back, enqueue or coalesce
    /// the scan run, and record the confirmed scopes against that run.
    pub fn request_confirmed_run(
        &self,
        request: &ScanRequest,
        confirmed_scopes: &[(String, String)],
        confirmed_by_user_id: Option<&str>,
        run_id: &str,
        requested_at: f64,
    ) -> Result<ScanRequestResult, ScanStoreError> {
        self.write_once(Lane::Foreground, "scan_request_confirmed_run", |tx| {
            {
                let mut exists = tx.prepare_cached(sql::HELD_SCOPE_EXISTS.text())?;
                for (root_id, relative_path) in confirmed_scopes {
                    let still_held: bool =
                        exists.query_row(params![root_id, relative_path], |row| row.get(0))?;
                    if !still_held {
                        return Err(ScanStoreError::StaleRevision {
                            message: "One or more selected folders are no longer held back. \
                                      Refresh the page."
                                .to_owned(),
                        });
                    }
                }
            }
            let result = request_run_inner(tx, request, run_id, requested_at)?;
            if result.disposition == Disposition::Conflict {
                return Err(ScanStoreError::InvalidControl {
                    message: result.queued_reason.unwrap_or_else(|| {
                        "Another scan of a different kind is already queued. \
                         Wait for it to finish and try again."
                            .to_owned()
                    }),
                });
            }
            {
                let mut insert = tx.prepare_cached(sql::ADD_CONFIRMED_SCOPE.text())?;
                let now_ms = crate::clock::ms(requested_at);
                for (root_id, relative_path) in confirmed_scopes {
                    insert.execute(params![
                        result.run_id,
                        root_id,
                        relative_path,
                        confirmed_by_user_id,
                        now_ms,
                    ])?;
                }
            }
            Ok(result)
        })
    }

    /// Every folder currently held back by the mass-missing guard.
    pub fn list_held_scopes(&self) -> Result<Vec<HeldScopeRecord>, ScanStoreError> {
        self.read("scan_held_scopes", |conn| {
            let mut stmt = conn.prepare_cached(sql::LIST_HELD_SCOPES.text())?;
            let rows = stmt
                .query_map([], |row| {
                    let row = sql::HeldScopeRow::read(row)?;
                    Ok(HeldScopeRecord {
                        root_id: row.root_id,
                        relative_path: row.relative_path,
                        held_at: crate::clock::at_secs(row.held_at),
                        missing_count: row.missing_count.map(|count| count.max(0) as u64),
                        guard_total_count: row.guard_total_count.map(|count| count.max(0) as u64),
                        is_mount: row.is_mount,
                        indexed_count: row.indexed_count.max(0) as u64,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// Scopes explicitly confirmed as intentionally missing for `run_id`.
    pub fn confirmed_scopes(
        &self,
        stop: &RunStop,
        run_id: &str,
    ) -> Result<std::collections::BTreeSet<(String, String)>, ScanStoreError> {
        self.read_long(stop, "scan_confirmed_scopes", |conn| {
            let mut stmt = conn.prepare_cached(sql::CONFIRMED_SCOPES.text())?;
            let rows = stmt
                .query_map(params![run_id], |row| {
                    let row = sql::ConfirmedScopeRow::read(row)?;
                    Ok((row.root_id, row.relative_path))
                })?
                .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()?;
            Ok(rows)
        })
    }

    /// One run with its scopes, for the request path.
    pub fn get_run(
        &self,
        run_id: &str,
    ) -> Result<(ScanRun, Vec<ScanScope>, Counters), ScanStoreError> {
        self.read("scan_run", |conn| run_with_scopes(conn, run_id))
    }

    /// [`Self::get_run`] for the scan worker, on the long pool.
    pub fn reread_run(
        &self,
        stop: &RunStop,
        run_id: &str,
    ) -> Result<(ScanRun, Vec<ScanScope>, Counters), ScanStoreError> {
        self.read_long(stop, "scan_run", |conn| run_with_scopes(conn, run_id))
    }

    pub fn list_current(&self) -> Result<Vec<ScanRun>, ScanStoreError> {
        self.read("scan_current_runs", current_runs)
    }

    /// The runs work that must never run beside a scan waits for: the
    /// active and queued runs, then the ended runs that still owe their end
    /// passes, whose passes may yet merge or move albums. On the long pool,
    /// which waits for a connection instead of answering busy.
    pub fn list_current_waiting(&self, stop: &RunStop) -> Result<Vec<ScanRun>, ScanStoreError> {
        self.read_long(stop, "scan_current_runs", |conn| {
            let mut runs = current_runs(conn)?;
            let owing = conn
                .prepare_cached(sql::RUNS_OWING_END_PASSES.text())?
                .query_map([], map_run)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            runs.extend(owing);
            Ok(runs)
        })
    }

    /// Terminal runs, newest first. `before` is a `(terminal_at, run id)`
    /// keyset cursor: only runs strictly older are listed.
    pub fn list_history(
        &self,
        limit: usize,
        before: Option<(f64, &str)>,
    ) -> Result<Vec<ScanRun>, ScanStoreError> {
        let (before_at, before_id) = match before {
            Some((terminal_at, run_id)) => (Some(terminal_at), Some(run_id)),
            None => (None, None),
        };
        self.read("scan_history", |conn| {
            let mut stmt = conn.prepare_cached(crate::scan::sql::LIST_HISTORY.text())?;
            let runs = stmt
                .query_map(
                    params![
                        limit.max(1) as i64,
                        before_at.map(crate::clock::ms),
                        before_id
                    ],
                    map_run,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(runs)
        })
    }

    pub fn latest_filesystem_terminal(&self) -> Result<Option<ScanRun>, ScanStoreError> {
        let rows = self.read("scan_latest_terminal", |conn| {
            let mut stmt =
                conn.prepare_cached(crate::scan::sql::LATEST_FILESYSTEM_TERMINAL.text())?;
            let runs = stmt
                .query_map([], map_run)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(runs)
        })?;
        Ok(rows
            .into_iter()
            .find(|run| run.kind != ScanKind::PolicyReconcile || run.aggregate_scope == "all"))
    }

    pub fn claim_next(&self, stop: &RunStop, now: f64) -> Result<Option<ScanRun>, ScanStoreError> {
        self.write(stop, Lane::Background, "scan_claim_next", |tx| {
            claim_next_inner(tx, now)
        })
    }

    /// The started run the worker should take up again: one it was working
    /// on, or one whose pause or stop has yet to take effect.
    pub fn resumable(&self, stop: &RunStop) -> Result<Option<ScanRun>, ScanStoreError> {
        self.read_long(stop, "scan_resumable", |conn| {
            Ok(conn
                .query_row(crate::scan::sql::RESUMABLE.text(), [], map_run)
                .optional()?)
        })
    }

    /// Move a run by `event`, if it still has row revision
    /// `expected_revision`. A worker write: it waits out a busy database.
    pub fn transition(
        &self,
        stop: &RunStop,
        run_id: &str,
        expected_revision: u64,
        event: Event,
        now: f64,
        terminal_code: Option<FailureCode>,
    ) -> Result<ScanRun, ScanStoreError> {
        self.write(stop, Lane::Background, "scan_transition", |tx| {
            apply_event(
                tx,
                run_id,
                Some(expected_revision),
                event,
                now,
                terminal_code,
            )
        })
    }

    /// A pause, resume or stop asked for through the API. One that already
    /// took effect answers the run as it is; otherwise the run must still
    /// have row revision `expected_revision`. Returns the run and the scan
    /// stream revision.
    pub fn request_control(
        &self,
        run_id: &str,
        event: Event,
        expected_revision: u64,
        now: f64,
    ) -> Result<(ScanRun, u64), ScanStoreError> {
        self.write_once(Lane::Foreground, "scan_control", |tx| {
            let run = load_run(tx, run_id)?.ok_or_else(|| not_found(run_id))?;
            if !already_done(run.state, event) {
                apply_event(tx, run_id, Some(expected_revision), event, now, None)?;
            }
            let run = load_run(tx, run_id)?.ok_or_else(|| not_found(run_id))?;
            Ok((run, read_scan_stream(tx)?))
        })
    }

    /// Record failure rows: those of an index window or an inventory page,
    /// and the walk's and the guard's own.
    pub fn record_failures(
        &self,
        stop: &RunStop,
        run_id: &str,
        failures: &[ScanFailureRecord],
    ) -> Result<(), ScanStoreError> {
        if failures.is_empty() {
            return Ok(());
        }
        // Failure rows are run bookkeeping, not catalog content: they
        // leave the catalog revision (and every read cache) alone.
        self.write(stop, Lane::Bulk, "scan_failures", |tx| {
            let mut insert = tx.prepare_cached(sql::RECORD_FAILURE.text())?;
            for failure in failures {
                insert.execute(params![
                    run_id,
                    failure.root_id,
                    failure.relative_path,
                    failure.failure_code,
                    failure.failure_detail,
                    failure.phase.as_str(),
                    crate::clock::ms(failure.recorded_at),
                    failure.missing_count,
                    failure.indexed_count,
                ])?;
            }
            Ok(())
        })
    }

    pub fn failures(&self, run_id: &str) -> Result<Vec<ScanFailureRecord>, ScanStoreError> {
        self.read("scan_failures", |conn| {
            let mut stmt = conn.prepare_cached(sql::RUN_FAILURES.text())?;
            let rows = stmt
                .query_map(params![run_id], map_failure)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
    }

    /// One keyset page of a run's recorded failures, oldest first.
    /// `after` is the cursor the previous page handed back; the answer
    /// carries the next cursor while more rows remain.
    pub fn failures_page(
        &self,
        run_id: &str,
        limit: usize,
        after: Option<i64>,
    ) -> Result<(Vec<ScanFailureRecord>, Option<i64>), ScanStoreError> {
        let limit = limit.max(1);
        let mut rows = self.read("scan_failures_page", |conn| {
            let mut stmt = conn.prepare_cached(sql::RUN_FAILURES_PAGE.text())?;
            let rows = stmt
                .query_map(params![run_id, after, (limit + 1) as i64], |row| {
                    let row = sql::FailurePageRow::read(row)?;
                    Ok((
                        row.rowid,
                        ScanFailureRecord {
                            root_id: row.root_id,
                            relative_path: row.relative_path,
                            failure_code: row.failure_code,
                            recorded_at: crate::clock::at_secs(row.recorded_at),
                            failure_detail: row.failure_detail,
                            phase: row.phase,
                            missing_count: row.missing_count,
                            indexed_count: row.indexed_count,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })?;
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = if more {
            rows.last().map(|(rowid, _)| *rowid)
        } else {
            None
        };
        Ok((rows.into_iter().map(|(_, failure)| failure).collect(), next))
    }

    pub fn stream_revision(&self, kind: EventStream) -> Result<u64, ScanStoreError> {
        self.read("scan_stream_revision", |conn| {
            Ok(conn
                .query_row(
                    crate::scan::sql::STREAM_REVISION.text(),
                    params![kind],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .map(|value| value.max(0) as u64)
                .unwrap_or(0))
        })
    }

    /// Drop the classify snapshot when a run ends. It is a within-scan
    /// accelerator, so an idle scanner holds no catalog memory.
    pub fn drop_classify_snapshot(&self) {
        self.lock().catalog_cache.clear();
    }

    /// Boot recovery: every pause or stop asked for before the restart
    /// takes effect, then the runs still to drive are listed.
    pub fn recover(&self, stop: &RunStop, now: f64) -> Result<Vec<ScanRun>, ScanStoreError> {
        self.write(stop, Lane::Background, "scan_recover", |tx| {
            settle_all(tx, sql::RUNS_PAUSING_OR_STOPPING, now)?;
            let mut stmt = tx.prepare_cached(crate::scan::sql::RECOVER.text())?;
            let runs = stmt
                .query_map([], map_run)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(runs)
        })
    }

    /// Boot recovery while the library is off: every stop asked for before
    /// the restart takes effect. Returns the runs it ended.
    pub fn recover_stopping(
        &self,
        stop: &RunStop,
        now: f64,
    ) -> Result<Vec<ScanRun>, ScanStoreError> {
        self.write(stop, Lane::Background, "scan_recover_stopping", |tx| {
            settle_all(tx, sql::RUNS_STOPPING, now)
        })
    }

    /// Run the end passes every ended run still owes, in order, each in its
    /// own background turn after the run's state changed, so no pass keeps
    /// a run from ending. Each turn moves the run's note on to the next
    /// pass, so a stop or a crash resumes where it left off and no pass
    /// runs twice.
    ///
    /// A pass that runs out of time or finds the database busy is tried
    /// again at once; if that fails too it is put off by the clock
    /// ([`PUT_OFF_WAITS_SECS`]), and this call answers `false`, leaving it
    /// and every later run's passes until its wait is over. A pass that
    /// has used every wait, or that fails any other way, is logged and
    /// passed over: the library-wide passes (`join_replaced`,
    /// `place_scanned`, `continue_tracks`, `continue_moved`,
    /// `converge_artists`) run again at the end of every later run, and
    /// the run-keyed ones keep their own "next scan tries again" records
    /// where they have them.
    ///
    /// Answers whether every owed pass is settled.
    pub fn settle_ended_runs(&self, stop: &RunStop) -> Result<bool, ScanStoreError> {
        use super::commit::END_PASSES;
        let owed: Vec<(String, String, f64, i64, Option<f64>)> =
            self.read_long(stop, "scan_end_owed", |conn| {
                let rows = conn
                    .prepare_cached(sql::OWED_END_PASSES.text())?
                    .query_map([], |row| {
                        let row = sql::OwedEndPass::read(row)?;
                        Ok((
                            row.id,
                            row.next_end_pass,
                            crate::clock::at_secs(row.terminal_at),
                            row.end_pass_waits_used,
                            row.end_pass_retry_at.map(crate::clock::at_secs),
                        ))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })?;
        for (run_id, next, ended_at, used, retry_at) in owed {
            if retry_at.is_some_and(|at| still_waiting(self.clock.now_secs(), at)) {
                return Ok(false);
            }
            let mut waits_used = usize::try_from(used).unwrap_or(0);
            let Some(start) = END_PASSES
                .iter()
                .position(|pass| pass.name.as_str() == next)
            else {
                tracing::warn!(
                    run_id,
                    pass = next,
                    "a scan owes an end pass this release does not have; skipped"
                );
                self.write(stop, Lane::Background, "scan_end_passes_done", |tx| {
                    advance(tx, &run_id, END_PASSES.len())
                })?;
                continue;
            };
            for (at, pass) in END_PASSES.iter().enumerate().skip(start) {
                let mut ran = self.end_pass(stop, &run_id, ended_at, at, END_PASS_ALBUMS);
                if let Err(error) = &ran
                    && tried_again(error)
                {
                    tracing::warn!(run_id, pass = pass.name.as_str(), %error, "a scan's end pass is tried again");
                    Backoff::new().pause(stop, pass.name.as_str())?;
                    ran = self.end_pass(stop, &run_id, ended_at, at, 1);
                }
                match ran {
                    Ok(()) => {}
                    Err(
                        error @ (ScanStoreError::Stopped
                        | ScanStoreError::ReadCancelled { .. }
                        | ScanStoreError::LaneClosed),
                    ) => return Err(error),
                    Err(error) if tried_again(&error) && waits_used < PUT_OFF_WAITS_SECS.len() => {
                        let wait = PUT_OFF_WAITS_SECS[waits_used];
                        tracing::warn!(
                            run_id,
                            pass = pass.name.as_str(),
                            %error,
                            wait_secs = wait,
                            "a scan's end pass is put off; no new scan starts until it settles"
                        );
                        let retry_at = crate::clock::ms(self.clock.now_secs() + wait);
                        self.write(stop, Lane::Background, "scan_end_pass_put_off", |tx| {
                            tx.execute(
                                sql::PUT_OFF_END_PASS.text(),
                                params![run_id, (waits_used + 1) as i64, retry_at],
                            )?;
                            Ok(())
                        })?;
                        return Ok(false);
                    }
                    Err(error) => {
                        tracing::error!(
                            run_id,
                            pass = pass.name.as_str(),
                            %error,
                            "a scan's end pass failed and was passed over"
                        );
                        self.write(stop, Lane::Background, "scan_end_pass_over", |tx| {
                            advance(tx, &run_id, at + 1)
                        })?;
                    }
                }
                // The waits are the pass's own, and moving on cleared the
                // run's record of them.
                waits_used = 0;
            }
        }
        Ok(true)
    }

    /// Run end pass `at` of `run_id` once. Each pass discovers its work on
    /// the long read pool, writes it in bounded chunks off the writer lane,
    /// and moves the run's note on in one last small write, so an end that
    /// outlasts the write budget loses no committed prefix. A pass whose
    /// albums fail still tidies what the albums done so far left, and
    /// answers the failure.
    fn end_pass(
        &self,
        stop: &RunStop,
        run_id: &str,
        ended_at: f64,
        at: usize,
        albums: usize,
    ) -> Result<(), ScanStoreError> {
        use super::commit::END_PASSES;
        use crate::scan::models::EndPassName;
        let Some(pass) = END_PASSES.get(at) else {
            return Ok(());
        };
        let name = pass.name.as_str();
        let now = ended_at;
        let finish = |store: &Self| {
            store.write(stop, Lane::Background, name, |tx| {
                advance(tx, run_id, at + 1)
            })
        };
        match pass.name {
            EndPassName::JoinAcrossScans => {
                let weighed = self.read_long(stop, name, |conn| {
                    Ok(super::commit::join_across_scans_albums(conn, run_id)?)
                })?;
                if !weighed.is_empty() {
                    self.write_chunked_by(stop, name, &weighed, albums, |chunk, tx| {
                        let mut offered = 0i64;
                        for album_id in chunk {
                            offered +=
                                super::commit::join_across_scans_album(tx, run_id, album_id, now)?;
                        }
                        if offered > 0 {
                            tx.execute(
                                &crate::scan::sql::add_to_counter(Counter::IdentificationEnqueued),
                                params![offered, run_id],
                            )?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                finish(self)
            }
            EndPassName::CarryToFirstHalf => {
                let (failed, pairs) = self.read_long(stop, name, |conn| {
                    Ok(super::commit::carry_pairs(conn, run_id)?)
                })?;
                if !failed.is_empty() {
                    self.write_chunked_by(stop, name, &failed, albums, |chunk, tx| {
                        for (old, new) in chunk {
                            super::commit::carry_failed_pair(tx, run_id, old, new, now)?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                if !pairs.is_empty() {
                    self.write_chunked_by(stop, name, &pairs, albums, |chunk, tx| {
                        for (old, new) in chunk {
                            super::commit::carry_run_pair(tx, run_id, old, new, now)?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                finish(self)
            }
            EndPassName::JoinReplaced => {
                let olds = self.read_long(stop, name, |conn| {
                    Ok(crate::corrections::release_join::join_replaced_olds(conn)?)
                })?;
                if !olds.is_empty() {
                    self.write_chunked_by(stop, name, &olds, albums, |chunk, tx| {
                        for old in chunk {
                            crate::corrections::release_join::join_replaced_album(tx, old, now)?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                let releases = self.read_long(stop, name, |conn| {
                    Ok(crate::identity::split_releases(conn)?)
                })?;
                if !releases.is_empty() {
                    self.write_chunked_by(stop, name, &releases, albums, |chunk, tx| {
                        for release in chunk {
                            let _ = crate::corrections::copy_join::join_copies_for_release(
                                tx, release, now,
                            )?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                finish(self)
            }
            EndPassName::KeepDepartures => {
                let kept = self
                    .read_long(stop, name, |conn| {
                        Ok(super::commit::albums_left(conn, run_id)?)
                    })
                    .and_then(|left| {
                        self.write_chunked_by(stop, name, &left, albums, |chunk, tx| {
                            for album_id in chunk {
                                super::commit::keep_departures_of(tx, run_id, album_id, now)?;
                            }
                            Ok(chunk.len())
                        })
                    });
                match kept {
                    Ok(_) => self
                        .tidy_departures(stop, name, run_id, now)
                        .and_then(|()| finish(self)),
                    Err(
                        error @ (ScanStoreError::Stopped
                        | ScanStoreError::ReadCancelled { .. }
                        | ScanStoreError::LaneClosed),
                    ) => Err(error),
                    Err(error) => {
                        match self.tidy_departures(stop, name, run_id, now) {
                            Ok(()) => Err(error),
                            // A stop, or a tidy that is worth another try,
                            // says more than the albums' failure.
                            Err(tidy_error)
                                if !tried_again(&error)
                                    && (tried_again(&tidy_error)
                                        || matches!(
                                            tidy_error,
                                            ScanStoreError::Stopped
                                                | ScanStoreError::ReadCancelled { .. }
                                                | ScanStoreError::LaneClosed
                                        )) =>
                            {
                                tracing::error!(run_id, pass = name, %error, "a scan's end pass failed and its tidy did not finish");
                                Err(tidy_error)
                            }
                            Err(tidy_error) => {
                                tracing::error!(run_id, pass = name, error = %tidy_error, "a scan's end pass could not tidy after a failure");
                                Err(error)
                            }
                        }
                    }
                }
            }
            EndPassName::PlaceScanned => {
                let candidates = self.read_long(stop, name, |conn| {
                    Ok(crate::corrections::placement::placement_candidate_albums(
                        conn,
                    )?)
                })?;
                if !candidates.is_empty() {
                    self.write_chunked_by(stop, name, &candidates, albums, |chunk, tx| {
                        let mut placed_any = false;
                        for album_id in chunk {
                            placed_any |= crate::corrections::placement::place_album_scanned(
                                tx, album_id, now,
                            )?;
                        }
                        if placed_any {
                            crate::catalog_revision::bump_catalog(tx)?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                finish(self)
            }
            EndPassName::ContinueTracks => {
                self.write(stop, Lane::Background, name, |tx| {
                    crate::corrections::continuation::drop_live_aliases(tx)?;
                    Ok(())
                })?;
                let candidates = self.read_long(stop, name, |conn| {
                    Ok(crate::corrections::continuation::candidate_albums(conn)?)
                })?;
                if !candidates.is_empty() {
                    let retargeter = self.track_retargeter.as_ref();
                    self.write_chunked_by(stop, name, &candidates, albums, |chunk, tx| {
                        crate::corrections::continuation::continue_albums(
                            tx, chunk, now, retargeter,
                        )?;
                        Ok(chunk.len())
                    })?;
                }
                let aliases = self.read_long(stop, name, |conn| {
                    Ok(crate::corrections::continuation::holding_aliases(conn)?)
                })?;
                if !aliases.is_empty() {
                    let retargeter = self.track_retargeter.as_ref();
                    self.write_chunked_by(
                        stop,
                        name,
                        &aliases,
                        if albums == 1 { 1 } else { 100 },
                        |chunk, tx| {
                            crate::corrections::continuation::sweep_aliases(
                                tx, chunk, now, retargeter,
                            )?;
                            Ok(chunk.len())
                        },
                    )?;
                }
                finish(self)
            }
            EndPassName::ContinueMoved => {
                let gone = self.read_long(stop, name, |conn| {
                    Ok(super::commit::moved_track_candidates(conn, now)?)
                })?;
                if !gone.is_empty() {
                    let retargeter = self.track_retargeter.as_ref();
                    self.write_chunked_by(stop, name, &gone, albums, |chunk, tx| {
                        let mut pairs = Vec::new();
                        for old in chunk {
                            match savepoint(tx, "scan_end_continue_moved", || {
                                super::commit::moved_track_pair(tx, old, now)
                            })? {
                                Ok(Some(pair)) => pairs.push(pair),
                                Ok(None) => {}
                                Err(error) if super::is_interrupted(&error) => {
                                    return Err(error.into());
                                }
                                Err(error) => {
                                    tracing::warn!(
                                        %error,
                                        "a moved track was not continued; the next run end tries again"
                                    );
                                }
                            }
                        }
                        if !pairs.is_empty() {
                            crate::corrections::continuation::continue_moved_chunk(
                                tx, &pairs, now, retargeter,
                            )?;
                            crate::catalog_revision::bump_catalog(tx)?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                let groups = self.read_long(stop, name, |conn| {
                    Ok(crate::corrections::same_group_join::candidate_groups(conn)?)
                })?;
                if !groups.is_empty() {
                    let retargeter = self.track_retargeter.as_ref();
                    self.write_chunked_by(stop, name, &groups, albums, |chunk, tx| {
                        for group in chunk {
                            crate::corrections::same_group_join::join_group(
                                tx, group, now, retargeter,
                            )?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                finish(self)
            }
            EndPassName::ConvergeArtists => {
                let ids = self.read_long(stop, name, |conn| {
                    Ok(crate::corrections::artist_convergence::candidate_ids(conn)?)
                })?;
                if !ids.is_empty() {
                    self.write_chunked_by(
                        stop,
                        name,
                        &ids,
                        if albums == 1 { 1 } else { 25 },
                        |chunk, tx| {
                            crate::corrections::artist_convergence::settle_automatic(
                                tx, chunk, now,
                            )?;
                            crate::corrections::artist_convergence::converge_ids(tx, chunk, now)?;
                            Ok(chunk.len())
                        },
                    )?;
                }
                let waiting = self.read_long(stop, name, |conn| {
                    Ok(crate::corrections::artist_convergence::waiting_follows(
                        conn,
                    )?)
                })?;
                if !waiting.is_empty() {
                    self.write_chunked_by(stop, name, &waiting, albums, |chunk, tx| {
                        crate::corrections::artist_convergence::follow_waiting_rows(
                            tx, chunk, now,
                        )?;
                        Ok(chunk.len())
                    })?;
                }
                let names = self.read_long(stop, name, |conn| {
                    Ok(crate::corrections::artist_convergence::namesake_names(
                        conn,
                    )?)
                })?;
                if !names.is_empty() {
                    // The run end's whole budget, kept across chunks: a
                    // chunk whose commit was refused may spend a little of
                    // it again, so the bound holds and later chunks join
                    // fewer.
                    let mut joined = 0usize;
                    self.write_chunked_by(
                        stop,
                        name,
                        &names,
                        if albums == 1 { 1 } else { 25 },
                        |chunk, tx| {
                            if joined < JOINS_PER_RUN {
                                joined +=
                                    crate::corrections::artist_convergence::join_namesakes_of(
                                        tx,
                                        chunk,
                                        now,
                                        JOINS_PER_RUN.saturating_sub(joined),
                                    )?;
                            }
                            Ok(chunk.len())
                        },
                    )?;
                }
                finish(self)
            }
            EndPassName::HoldReplacements => {
                let plan = self.read_long(stop, name, |conn| {
                    Ok(super::hands_off::hold_replacements_plan(conn, run_id)?)
                })?;
                if let Some(plan) = plan
                    && !plan.candidates.is_empty()
                {
                    self.write_chunked_by(stop, name, &plan.candidates, albums, |chunk, tx| {
                        for album_id in chunk {
                            super::hands_off::settle_replacement(
                                tx,
                                &plan.lost,
                                album_id,
                                plan.started,
                                now,
                            )?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                finish(self)
            }
            EndPassName::OfferHeldBack => {
                let held_back = self.read_long(stop, name, |conn| {
                    Ok(super::commit::offer_held_back_albums(conn, run_id)?)
                })?;
                if !held_back.is_empty() {
                    self.write_chunked_by(stop, name, &held_back, albums, |chunk, tx| {
                        let mut enqueued = 0i64;
                        for album_id in chunk {
                            if super::commit::offer_held_back_album(tx, album_id, now)? {
                                enqueued += 1;
                            }
                        }
                        if enqueued > 0 {
                            tx.execute(
                                &crate::scan::sql::add_to_counter(Counter::IdentificationEnqueued),
                                params![enqueued, run_id],
                            )?;
                        }
                        Ok(chunk.len())
                    })?;
                }
                finish(self)
            }
            EndPassName::HeldScopes => {
                let found = self.read_long(stop, name, |conn| {
                    Ok(super::held_scopes::holding_replacements(conn, run_id)?)
                })?;
                let mut judged = true;
                if !found.is_empty() {
                    let found: Vec<_> = found.into_iter().collect();
                    self.write_chunked_by(stop, name, &found, albums, |chunk, tx| {
                        for (album_id, olds) in chunk {
                            match savepoint(tx, "mark_replacements", || {
                                super::held_scopes::judge_album(
                                    tx, run_id, album_id, olds, now,
                                )
                            })? {
                                Ok(()) => {}
                                Err(error) if super::is_interrupted(&error) => {
                                    return Err(error.into());
                                }
                                Err(error) => {
                                    judged = false;
                                    tracing::warn!(
                                        %error,
                                        run_id,
                                        album_id,
                                        "new albums in held folders were not judged; the folders stay held"
                                    );
                                }
                            }
                        }
                        Ok(chunk.len())
                    })?;
                }
                if judged {
                    let entries = self.read_long(stop, name, |conn| {
                        Ok(super::held_scopes::let_go_rows(conn, run_id, now)?)
                    })?;
                    if !entries.is_empty() {
                        self.write_chunked_by(stop, name, &entries, albums, |chunk, tx| {
                            match savepoint(tx, "mark_replacements", || {
                                super::held_scopes::remember_entries(tx, chunk)
                            })? {
                                Ok(()) => {}
                                Err(error) if super::is_interrupted(&error) => {
                                    return Err(error.into());
                                }
                                Err(error) => {
                                    judged = false;
                                    tracing::warn!(
                                        %error,
                                        run_id,
                                        "new albums in held folders were not remembered; the folders stay held"
                                    );
                                }
                            }
                            Ok(chunk.len())
                        })?;
                    }
                }
                let lifted = if judged {
                    self.read_long(stop, name, |conn| {
                        Ok(super::held_scopes::settled_hold_keys(conn, run_id, now)?)
                    })?
                } else {
                    Vec::new()
                };
                self.write(stop, Lane::Background, name, |tx| {
                    let mut lifted_count = 0usize;
                    for (root_id, relative_path) in &lifted {
                        lifted_count += tx.execute(
                            sql::DELETE_HELD_SCOPE.text(),
                            params![root_id, relative_path],
                        )?;
                    }
                    let settled = tx.execute(
                        sql::SETTLE.text(),
                        params![run_id, crate::clock::ms(now)],
                    )?;
                    if lifted_count > 0 || settled > 0 {
                        bump_scan_stream(tx)?;
                    }
                    if lifted_count > 0 {
                        crate::management::automatic::wake(
                            tx,
                            Some(crate::management::automatic::SCAN_HELD_BACK),
                            now,
                        )?;
                        tracing::info!(
                            run_id,
                            folders = lifted_count,
                            "scan found held-back folders as expected; their new files may be managed again"
                        );
                    }
                    advance(tx, run_id, at + 1)
                })
            }
        }
    }

    /// Clear finished runs' inventory and album moves, then prune history
    /// past the last [`HISTORY_KEPT`] runs. A run's failure rows stay until
    /// the run itself is pruned, so its history can list them. Every chunk
    /// is a complete change, so a stop or a crash leaves a valid prefix
    /// and the next call carries on from the rows still there.
    pub fn cleanup_terminal_inventory(&self, stop: &RunStop) -> Result<(), ScanStoreError> {
        loop {
            let target: Option<String> = self.read_long(stop, "scan_cleanup_target", |conn| {
                Ok(conn
                    .query_row(sql::CLEANUP_TARGET.text(), [], |row| row.get(0))
                    .optional()?)
            })?;
            let Some(target) = target else {
                break;
            };
            let (moves, rows) = self.read_long(stop, "scan_cleanup_rows", |conn| {
                let rowids = |statement: Statement| -> rusqlite::Result<Vec<i64>> {
                    conn.prepare_cached(statement.text())?
                        .query_map(params![target], |row| row.get(0))?
                        .collect()
                };
                Ok((
                    rowids(sql::ALBUM_MOVE_ROWIDS)?,
                    rowids(sql::INVENTORY_ROWIDS)?,
                ))
            })?;
            self.write_chunked(stop, "scan_cleanup_moves", &moves, |chunk, tx| {
                delete_rowids(tx, sql::DELETE_ALBUM_MOVE, &target, chunk)
            })?;
            self.write_chunked(stop, "scan_cleanup_inventory", &rows, |chunk, tx| {
                delete_rowids(tx, sql::DELETE_INVENTORY_ROW, &target, chunk)
            })?;
            self.write(stop, Lane::Background, "scan_cleanup_done", |tx| {
                tx.execute(sql::CLEANUP_DONE.text(), params![target])?;
                Ok(())
            })?;
        }
        let pruned: Vec<String> = self.read_long(stop, "scan_history_prune", |conn| {
            let ids = conn
                .prepare_cached(sql::PRUNED_RUNS.text())?
                .query_map(params![HISTORY_KEPT as i64], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(ids)
        })?;
        self.write_chunked(stop, "scan_history_prune", &pruned, |chunk, tx| {
            let mut delete = tx.prepare_cached(sql::DELETE_RUN.text())?;
            let mut deleted = 0;
            for run_id in chunk {
                deleted += delete.execute(params![run_id])?;
            }
            Ok(deleted)
        })?;
        self.write(stop, Lane::Background, "scan_compat_orphans", |tx| {
            Ok(prune_compat_orphans(tx)?)
        })
    }
}

/// Albums an end pass works through in one turn. One album's work reads
/// every move of the run, so a turn holds far fewer albums than rows. A
/// pass tried again after it ran out of time takes one album a turn.
const END_PASS_ALBUMS: usize = 50;

/// The most same-name artist groups one run end joins; the rest wait for
/// the next.
const JOINS_PER_RUN: usize = 200;

/// How long an end pass that keeps failing on time or a busy database
/// waits before each later try: about half an hour in all. A checkpoint, a
/// backup or swap pressure can hold the database for minutes, and passing
/// over a run-keyed pass can lose a hands-off mark, so the tries are spread
/// well past that. They end because new scans wait meanwhile, and a pass
/// that can never finish must not hold them for good.
const PUT_OFF_WAITS_SECS: [f64; 5] = [60.0, 120.0, 240.0, 480.0, 900.0];

/// Whether a pass put off until `retry_at` still waits at `now`. A retry
/// time further off than the longest wait means the clock moved back, and
/// the pass is due rather than holding new scans until the clock catches up.
fn still_waiting(now: f64, retry_at: f64) -> bool {
    let longest = PUT_OFF_WAITS_SECS.iter().copied().fold(0.0, f64::max);
    retry_at > now && retry_at - now <= longest
}

/// An end pass failure worth one more try: the database was busy, or the
/// turn ran out of time.
fn tried_again(error: &ScanStoreError) -> bool {
    matches!(
        error,
        ScanStoreError::Busy { .. } | ScanStoreError::TxTimeout { .. }
    )
}

/// Move run `run_id` on to the pass at `at`, or to none once none is left.
fn advance(tx: &Transaction<'_>, run_id: &str, at: usize) -> Result<(), ScanStoreError> {
    let next = super::commit::END_PASSES.get(at).map(|pass| pass.name);
    tx.execute(sql::NEXT_END_PASS.text(), params![run_id, next])?;
    Ok(())
}

/// Delete one chunk of a run's rows by rowid.
pub(super) fn delete_rowids(
    tx: &Transaction<'_>,
    statement: Statement,
    run_id: &str,
    rowids: &[i64],
) -> Result<usize, ScanStoreError> {
    let mut delete = tx.prepare_cached(statement.text())?;
    let mut deleted = 0;
    for rowid in rowids {
        deleted += delete.execute(params![rowid, run_id])?;
    }
    Ok(deleted)
}

/// The active and queued runs, the active one first.
fn current_runs(conn: &Connection) -> Result<Vec<ScanRun>, ScanStoreError> {
    let mut stmt = conn.prepare_cached(crate::scan::sql::CURRENT_RUNS.text())?;
    let runs = stmt
        .query_map([], map_run)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(runs)
}

/// One run and its scopes.
fn run_with_scopes(
    conn: &Connection,
    run_id: &str,
) -> Result<(ScanRun, Vec<ScanScope>, Counters), ScanStoreError> {
    let run = load_run(conn, run_id)?.ok_or_else(|| ScanStoreError::NotFound {
        run_id: run_id.to_owned(),
    })?;
    let scopes = load_scopes(conn, run_id)?;
    let counters = run.counters;
    Ok((run, scopes, counters))
}

/// Drop saved compat play queue entries and bookmarks whose track row is
/// gone, so clients never resume onto an id that can't play. A track that
/// is only missing keeps its rows: an unmounted share may come back. A
/// queue keeps its order, and its current entry moves to the next track
/// still there. Runs inside the caller's write.
fn prune_compat_orphans(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    let bookmarks = conn.execute(crate::scan::sql::DROP_ORPHAN_BOOKMARKS.text(), [])?;
    let users: Vec<String> = conn
        .prepare_cached(crate::scan::sql::USERS_WITH_ORPHAN_QUEUE_ITEMS.text())?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for user in &users {
        let current: Option<i64> = conn
            .query_row(
                crate::scan::sql::QUEUE_CURRENT_INDEX.text(),
                params![user],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let items: Vec<(i64, String, bool)> = conn
            .prepare_cached(crate::scan::sql::QUEUE_ITEMS_OF_USER.text())?
            .query_map(params![user], |row| {
                let row = crate::scan::sql::QueueItem::read(row)?;
                Ok((row.item_index, row.file_id, row.gone))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let kept: Vec<(i64, String)> = items
            .into_iter()
            .filter(|(_, _, gone)| !gone)
            .map(|(index, file_id, _)| (index, file_id))
            .collect();
        let new_current = current
            .and_then(|old| kept.iter().position(|(index, _)| *index >= old))
            .and_then(|position| i64::try_from(position).ok());
        conn.execute(crate::scan::sql::CLEAR_QUEUE_ITEMS.text(), params![user])?;
        for (position, (_, file_id)) in (0_i64..).zip(&kept) {
            conn.execute(
                crate::scan::sql::ADD_QUEUE_ITEM.text(),
                params![user, position, file_id],
            )?;
        }
        conn.execute(
            crate::scan::sql::SET_QUEUE_CURRENT_INDEX.text(),
            params![user, new_current],
        )?;
    }
    if bookmarks > 0 || !users.is_empty() {
        tracing::info!(
            bookmarks,
            queues = users.len(),
            "removed saved compat entries for tracks no longer in the library"
        );
    }
    Ok(())
}

fn not_found(run_id: &str) -> ScanStoreError {
    ScanStoreError::NotFound {
        run_id: run_id.to_owned(),
    }
}

/// True when `event` asks for what the run already did or is doing, so a
/// repeated request answers the run as it is.
fn already_done(state: RunState, event: Event) -> bool {
    use super::super::models::Outcome;
    match event {
        Event::Pause => matches!(state, RunState::Pausing(_) | RunState::Paused(_)),
        Event::Resume => matches!(state, RunState::Running(_)),
        Event::Stop => matches!(
            state,
            RunState::Stopping(_)
                | RunState::Ended {
                    outcome: Outcome::Cancelled,
                    ..
                }
        ),
        _ => false,
    }
}

/// Settle every run the statement `runs` lists, each by its own transition. Returns
/// the settled runs.
fn settle_all(
    tx: &Transaction<'_>,
    runs: Statement,
    now: f64,
) -> Result<Vec<ScanRun>, ScanStoreError> {
    let ids: Vec<String> = tx
        .prepare_cached(runs.text())?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    ids.iter()
        .map(|run_id| apply_event(tx, run_id, None, Event::Settle, now, None))
        .collect()
}

/// Move run `run_id` by `event` and write the state it reaches, in the
/// caller's transaction: the one place a run's state changes. With an
/// `expected_revision`, a run that moved on since is refused. A run that
/// ends takes `terminal_code` and owes its end passes. Each phase's time is
/// added up as the run leaves it.
fn apply_event(
    tx: &Transaction<'_>,
    run_id: &str,
    expected_revision: Option<u64>,
    event: Event,
    now: f64,
    terminal_code: Option<FailureCode>,
) -> Result<ScanRun, ScanStoreError> {
    let run = load_run(tx, run_id)?.ok_or_else(|| not_found(run_id))?;
    if expected_revision.is_some_and(|expected| expected != run.row_revision) {
        return Err(ScanStoreError::StaleRevision {
            message: "The scan run changed before the change was applied.".to_owned(),
        });
    }
    let next = transition(run.state, event).map_err(|refused| ScanStoreError::InvalidControl {
        message: match refused.event {
            Event::Pause => "This scan cannot be paused in its current state.",
            Event::Resume => "Only a paused scan can be resumed.",
            Event::Stop => "This scan cannot be stopped in its current state.",
            _ => "The scan run cannot make that change in its current state.",
        }
        .to_owned(),
    })?;
    let mut timings = run.phase_timings.clone();
    let mut phase_started_at: Option<f64> =
        tx.query_row(sql::PHASE_STARTED_AT.text(), params![run_id], |row| {
            Ok(row.get::<_, Option<Millis>>(0)?.map(crate::clock::at_secs))
        })?;
    if run.state.timed() != next.timed() {
        if let (Some(phase), Some(started)) = (run.state.timed(), phase_started_at) {
            *timings.entry(phase).or_default() += (now - started).max(0.0);
        }
        phase_started_at = next.timed().map(|_| now);
    }
    let timings = serde_json::to_string(&timings).map_err(|error| ScanStoreError::Internal {
        message: format!("scan phase timings not written: {error}"),
    })?;
    let ended = next.is_ended();
    tx.execute(
        sql::WRITE_RUN_STATE.text(),
        params![
            run_id,
            next.scan_state().as_str(),
            next.phase().as_str(),
            next.resume_phase().map(ScanPhase::as_str),
            next.requested_control().as_str(),
            (event == Event::Claim).then_some(crate::clock::ms(now)),
            ended.then_some(crate::clock::ms(now)),
            terminal_code.filter(|_| ended).map(FailureCode::as_str),
            phase_started_at.map(crate::clock::ms),
            timings,
            crate::clock::ms(now),
        ],
    )?;
    if ended {
        super::commit::owe_end_passes(tx, run_id)?;
    }
    bump_scan_stream(tx)?;
    load_run(tx, run_id)?.ok_or_else(|| not_found(run_id))
}

fn request_run_inner(
    conn: &Connection,
    request: &ScanRequest,
    run_id: &str,
    requested_at: f64,
) -> rusqlite::Result<ScanRequestResult> {
    let mut stmt = conn.prepare_cached(crate::scan::sql::OPEN_RUN_TO_JOIN.text())?;
    let current: Vec<ScanRun> = stmt
        .query_map([], map_run)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let has_active = current.iter().any(|run| run.state != RunState::Queued);
    let queued_id = current
        .iter()
        .find(|run| run.state == RunState::Queued)
        .map(|run| run.id.clone());

    let mut scopes_by_run: HashMap<String, Vec<ScanScope>> = HashMap::new();
    for run in &current {
        scopes_by_run.insert(run.id.clone(), load_scopes(conn, &run.id)?);
    }
    // Only a queued run may cover a request.
    let covering = current.iter().find(|run| {
        if run.state != RunState::Queued || run.kind != request.kind {
            return false;
        }
        let Some(scopes) = scopes_by_run.get(&run.id) else {
            return false;
        };
        if scopes.is_empty() {
            return false;
        }
        request.scopes.iter().all(|requested| {
            scopes
                .iter()
                .any(|existing| scope_covers(existing, &requested.root_id, requested))
        })
    });
    if let Some(covering) = covering {
        conn.execute(
            crate::scan::sql::COALESCE_RUN_REQUEST.text(),
            params![crate::clock::ms(requested_at), covering.id],
        )?;
        bump_scan_stream(conn)?;
        let revision: i64 = conn.query_row(
            crate::scan::sql::RUN_REVISION.text(),
            params![covering.id],
            |row| row.get(0),
        )?;
        return Ok(ScanRequestResult {
            run_id: covering.id.clone(),
            disposition: Disposition::Coalesced,
            state: ScanState::Queued,
            row_revision: revision as u64,
            queued_reason: None,
            conflicting_kind: None,
        });
    }

    if let Some(queued_id) = queued_id {
        let Some(queued) = current.iter().find(|run| run.id == queued_id) else {
            return fresh_run(conn, request, run_id, requested_at, has_active);
        };
        let queued_scopes = scopes_by_run.get(&queued_id).cloned().unwrap_or_default();
        let incompatible = queued.kind != request.kind
            || queued_scopes
                .iter()
                .any(|scope| scope.policy_revision != request.policy_revision);
        if incompatible {
            return Ok(ScanRequestResult {
                run_id: queued_id,
                disposition: Disposition::Conflict,
                state: ScanState::Queued,
                row_revision: queued.row_revision,
                queued_reason: Some(
                    "The follow-up slot already contains incompatible work.".to_owned(),
                ),
                conflicting_kind: Some(queued.kind),
            });
        }
        // Normalize the union; per root keep the broadest
        // ancestor and drop its descendants.
        let additions: Vec<ScanScope> = request
            .scopes
            .iter()
            .filter(|requested| {
                !queued_scopes.iter().any(|existing| {
                    existing.root_id == requested.root_id
                        && scope_covers_path(&existing.relative_path, &requested.relative_path)
                })
            })
            .cloned()
            .collect();
        let mut sequence: i64 = conn.query_row(
            crate::scan::sql::LAST_SCOPE_SEQUENCE.text(),
            params![queued_id],
            |row| row.get(0),
        )?;
        for existing in queued_scopes.iter().filter(|existing| {
            additions.iter().any(|addition| {
                existing.root_id == addition.root_id
                    && scope_covers_path(&addition.relative_path, &existing.relative_path)
                    && existing.relative_path != addition.relative_path
            })
        }) {
            conn.execute(
                crate::scan::sql::DROP_RUN_SCOPE.text(),
                params![queued_id, existing.root_id, existing.relative_path],
            )?;
        }
        for scope in &additions {
            sequence += 1;
            conn.execute(
                crate::scan::sql::ADD_RUN_SCOPE.text(),
                params![
                    queued_id,
                    sequence,
                    scope.root_id,
                    scope.scope_id,
                    scope.relative_path,
                    scope.root_path,
                    scope.effective_policy.as_str(),
                    scope.policy_revision,
                    scope.estimated_count,
                ],
            )?;
        }
        // Quirk (v2): aggregate_scope derives from the request alone.
        let aggregate = if request
            .scopes
            .iter()
            .any(|scope| scope.relative_path == ".")
        {
            "all"
        } else {
            "selected"
        };
        conn.execute(
            crate::scan::sql::SET_RUN_AGGREGATE_SCOPE.text(),
            params![aggregate, crate::clock::ms(requested_at), queued_id],
        )?;
        bump_scan_stream(conn)?;
        let revision: i64 = conn.query_row(
            crate::scan::sql::RUN_REVISION.text(),
            params![queued_id],
            |row| row.get(0),
        )?;
        return Ok(ScanRequestResult {
            run_id: queued_id,
            disposition: Disposition::Expanded,
            state: ScanState::Queued,
            row_revision: revision as u64,
            queued_reason: None,
            conflicting_kind: None,
        });
    }

    fresh_run(conn, request, run_id, requested_at, has_active)
}

fn fresh_run(
    conn: &Connection,
    request: &ScanRequest,
    run_id: &str,
    requested_at: f64,
    has_active: bool,
) -> rusqlite::Result<ScanRequestResult> {
    let aggregate = if request
        .scopes
        .iter()
        .any(|scope| scope.relative_path == ".")
    {
        "all"
    } else {
        "selected"
    };
    conn.execute(
        crate::scan::sql::ADD_RUN.text(),
        params![
            run_id,
            request.kind.as_str(),
            request.trigger.as_str(),
            request.requested_by_user_id,
            aggregate,
            crate::clock::ms(requested_at),
        ],
    )?;
    for (sequence, scope) in request.scopes.iter().enumerate() {
        conn.execute(
            crate::scan::sql::ADD_RUN_SCOPE.text(),
            params![
                run_id,
                sequence as i64,
                scope.root_id,
                scope.scope_id,
                scope.relative_path,
                scope.root_path,
                scope.effective_policy.as_str(),
                scope.policy_revision,
                scope.estimated_count,
            ],
        )?;
    }
    bump_scan_stream(conn)?;
    Ok(ScanRequestResult {
        run_id: run_id.to_owned(),
        disposition: if has_active {
            Disposition::Queued
        } else {
            Disposition::Started
        },
        state: ScanState::Queued,
        row_revision: 1,
        queued_reason: if has_active {
            Some("Another scan is active.".to_owned())
        } else {
            None
        },
        conflicting_kind: None,
    })
}

fn claim_next_inner(tx: &Transaction<'_>, now: f64) -> Result<Option<ScanRun>, ScanStoreError> {
    let blocked: i64 = tx.query_row(crate::scan::sql::ACTIVE_RUN_COUNT.text(), [], |row| {
        row.get(0)
    })?;
    if blocked > 0 {
        return Ok(None);
    }
    let candidate: Option<String> = tx
        .query_row(crate::scan::sql::NEXT_QUEUED_RUN.text(), [], |row| {
            row.get(0)
        })
        .optional()?;
    candidate
        .map(|candidate| apply_event(tx, &candidate, None, Event::Claim, now, None))
        .transpose()
}

#[cfg(test)]
mod tests;
