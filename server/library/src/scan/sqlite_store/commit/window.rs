//! Committing one index window: its items, inventory marks, counters,
//! fences and fills, and splitting or giving up a window that fails.

use super::*;

/// Inventory and counter part of a window: specific marks for the rows
/// the window wrote or failed, then every other pending row in the
/// window's key range marks skipped. Counter deltas land with the marks.
fn mark_window(
    tx: &Connection,
    window: &IndexWindow,
    indexed: &[(String, String, String)],
    failed: &[(String, String, InventoryState)],
    extra_counters: &[(Counter, i64)],
) -> rusqlite::Result<()> {
    let mut mark_indexed = tx.prepare_cached(crate::scan::sql::MARK_INVENTORY_INDEXED.text())?;
    for (root, path, track_id) in indexed {
        mark_indexed.execute(params![window.run_id, root, path, track_id])?;
    }
    let mut mark_failed = tx.prepare_cached(crate::scan::sql::MARK_INVENTORY_STATE.text())?;
    for (root, path, state) in failed {
        mark_failed.execute(params![window.run_id, root, path, state])?;
    }
    let (after_root, after_path) = window
        .after
        .as_ref()
        .map(|(root, path)| (root.as_str(), path.as_str()))
        .unwrap_or(("", ""));
    tx.prepare_cached(crate::scan::sql::SKIP_PENDING_INVENTORY.text())?
        .execute(params![
            window.run_id,
            after_root,
            after_path,
            window.through.0,
            window.through.1
        ])?;
    let mut summed: HashMap<Counter, i64> = HashMap::new();
    let window_counters = window
        .counters
        .iter()
        .map(|(_, counter, delta)| (counter, delta));
    for (counter, delta) in window_counters.chain(
        extra_counters
            .iter()
            .map(|(counter, delta)| (counter, delta)),
    ) {
        *summed.entry(*counter).or_insert(0) += delta;
    }
    for (counter, delta) in summed {
        if delta != 0 {
            tx.execute(
                &crate::scan::sql::add_to_counter(counter),
                params![delta, window.run_id],
            )?;
        }
    }
    Ok(())
}

/// Record the tracks of one album whose paths now hold other music: one
/// audit action naming each old track and the new track at its path, and
/// one log line.
fn record_other_music(
    tx: &rusqlite::Transaction<'_>,
    album_id: &str,
    pairs: &[OtherMusic],
    now: f64,
) -> rusqlite::Result<()> {
    let listed: Vec<serde_json::Value> = pairs
        .iter()
        .map(|pair| {
            serde_json::json!({
                "old_track_id": pair.old_track_id,
                "new_track_id": pair.new_track_id,
                "old_seconds": pair.old_seconds,
                "new_seconds": pair.new_seconds,
            })
        })
        .collect();
    record_action(
        tx,
        CatalogAction {
            actor: "system",
            kind: ActionKind::OtherMusicAtPath,
            album_id,
            job_id: None,
            before: serde_json::json!({}),
            after: serde_json::json!({ "pairs": listed }),
            reason: "OTHER_MUSIC_AT_PATH",
        },
        now,
    )?;
    tracing::info!(
        album_id,
        tracks = pairs.len(),
        "other music took the paths of an album's tracks; they stay on it as missing"
    );
    Ok(())
}

/// Record the tracks of one album whose files were replaced by new copies
/// of the same recordings: one audit action naming each track with its
/// length and stream before and after, and one log line.
fn record_new_copies(
    tx: &rusqlite::Transaction<'_>,
    album_id: &str,
    copies: &[NewCopy],
    now: f64,
) -> rusqlite::Result<()> {
    let listed: Vec<serde_json::Value> = copies
        .iter()
        .map(|copy| {
            serde_json::json!({
                "track_id": copy.track_id,
                "before": copy.before.json(),
                "after": copy.after.json(),
            })
        })
        .collect();
    record_action(
        tx,
        CatalogAction {
            actor: "system",
            kind: ActionKind::NewCopyAtPath,
            album_id,
            job_id: None,
            before: serde_json::json!({}),
            after: serde_json::json!({ "tracks": listed }),
            reason: "NEW_COPY_AT_PATH",
        },
        now,
    )?;
    tracing::info!(
        album_id,
        tracks = copies.len(),
        "new copies of the same recordings replaced files the app wrote; it forgot its record of them"
    );
    Ok(())
}

/// Whether a changed file the window read is exactly as a profile run last
/// placed it from the album's match, with the app's record still those
/// bytes. Its tags are what the app wrote from the match over the file as
/// it was, so its album is not offered to identification for it.
fn as_the_app_placed_it(
    tx: &Connection,
    track_id: &str,
    item: &CommitIndexedItem,
) -> rusqlite::Result<bool> {
    tx.prepare_cached(crate::scan::sql::AS_THE_APP_PLACED_IT.text())?
        .query_row(
            params![
                track_id,
                exact_stat_revision(item.size_bytes, item.mtime_ns)
            ],
            |row| row.get(0),
        )
}

fn fenced_paths(tx: &Connection, run_id: &str) -> rusqlite::Result<HashSet<(String, String)>> {
    let mut statement = tx.prepare_cached(crate::scan::sql::FENCED_PATHS.text())?;
    let rows = statement.query_map(params![run_id], |row| {
        let row = crate::scan::sql::FencedPath::read(row)?;
        Ok((row.root_id, row.relative_path))
    })?;
    rows.collect()
}

/// Write items, offer albums, and mark the window. With `isolate`, each
/// item runs in its own savepoint and a failing one is reported instead of
/// failing the window.
///
/// A file at a fenced path (`fenced_paths`) is left as it is: no row is
/// written for it, its inventory row ends `skipped`, and it counts as
/// inspected only, neither indexed nor errored. The next scan reads it
/// again. `inferred_compilations` are the folders the compilation pre-pass
/// read before the write.
fn write_window(
    tx: &rusqlite::Transaction<'_>,
    window: &IndexWindow,
    isolate: bool,
    inferred_compilations: &HashSet<(String, String)>,
) -> rusqlite::Result<WindowOutcome> {
    // The write reads the fences itself and is the only authority on them:
    // a publish may fence a path after the pre-pass read, and its row must
    // not be written over. The pre-pass's own copy only shaped a guess.
    let fenced = if window.items.is_empty()
        && window.edition_fills.is_empty()
        && window.length_fills.is_empty()
    {
        HashSet::new()
    } else {
        fenced_paths(tx, &window.run_id)?
    };
    let is_fenced = |root: &str, path: &str| fenced.contains(&(root.to_owned(), path.to_owned()));
    let mut outcome = WindowOutcome::default();
    let mut indexed: Vec<(String, String, String)> = Vec::new();
    let mut failed: Vec<(String, String, InventoryState)> = window
        .failed
        .iter()
        .map(|(root, path, state)| (root.clone(), path.clone(), *state))
        .collect();
    let mut adjust: Vec<(Counter, i64)> = Vec::new();
    let mut offered: Vec<String> = Vec::new();
    let mut relooked: Vec<String> = Vec::new();
    let mut stuck_read: Vec<String> = Vec::new();
    // Albums with a changed file the app has a record of: automatic
    // management looks at them soon, to see who changed it.
    let mut changed: Vec<String> = Vec::new();
    let mut emptied: Vec<String> = Vec::new();
    let mut moved_albums: Vec<(String, String)> = Vec::new();
    // Albums a retag renamed without moving a file.
    let mut renamed: Vec<String> = Vec::new();
    let mut other_music: BTreeMap<String, Vec<OtherMusic>> = BTreeMap::new();
    let mut new_copies: BTreeMap<String, Vec<NewCopy>> = BTreeMap::new();
    for item in &window.items {
        if is_fenced(&item.root_id, &item.relative_path) {
            // The coordinator counted this file as indexed; it was not.
            adjust.push((Counter::Indexed, -1));
            adjust.extend(Counter::parse(item.verdict_counter).map(|verdict| (verdict, -1)));
            continue;
        }
        let inferred_compilation = inferred_compilations.contains(&(
            item.root_id.clone(),
            grouping_directory(&item.relative_path),
        ));
        let written = if isolate {
            savepoint(tx, "item", || {
                write_item(tx, Some(&window.run_id), item, None, inferred_compilation)
            })?
        } else {
            write_item(tx, Some(&window.run_id), item, None, inferred_compilation)
        };
        match written {
            Ok(Written {
                track_id,
                album_id,
                moved_from,
                other_music: replaced,
                new_copy,
                locked_off_key,
                renamed: renamed_by_retag,
                reread_changed,
                relook: first_hints,
                stuck: first_isrcs,
            }) => {
                let changed_on_record = item.verdict_counter == Counter::Changed.column()
                    && takeover::has_record(tx, &track_id)?;
                // Other music on the album of a track the app wrote: the
                // album's files changed, as when the file itself changed.
                let replaced_on_record = match &replaced {
                    Some(old) => {
                        old.old_album_id == album_id && takeover::has_record(tx, &old.old_track_id)?
                    }
                    None => false,
                };
                if changed_on_record || replaced_on_record {
                    changed.push(album_id.clone());
                }
                if let Some(old) = replaced {
                    other_music
                        .entry(old.old_album_id.clone())
                        .or_default()
                        .push(old);
                }
                if let Some(copy) = new_copy {
                    new_copies
                        .entry(copy.album_id.clone())
                        .or_default()
                        .push(copy);
                }
                // A file as the app placed it is not offered, even when its
                // new tags moved it to another album: an album that took it
                // is offered at the run's end, unless the album it left
                // follows it back. A file read again unchanged on disk (a
                // rescan) is offered only when what its tags say changed.
                let offer = item.effective_policy == EffectivePolicy::Automatic
                    && (item.verdict_counter != Counter::Unchanged.column()
                        || reread_changed
                        || moved_from.is_some())
                    && !(item.verdict_counter == Counter::Changed.column()
                        && as_the_app_placed_it(tx, &track_id, item)?);
                indexed.push((item.root_id.clone(), item.relative_path.clone(), track_id));
                if locked_off_key {
                    emptied.push(album_id.clone());
                }
                if renamed_by_retag {
                    renamed.push(album_id.clone());
                }
                if let Some(left) = moved_from {
                    moved_albums.push((left.clone(), album_id.clone()));
                    emptied.push(left);
                }
                if offer {
                    offered.push(album_id);
                }
                relooked.extend(first_hints);
                stuck_read.extend(first_isrcs);
                outcome.committed += 1;
            }
            Err(error) if isolate => {
                // The coordinator counted this file as indexed; it was not.
                adjust.push((Counter::Indexed, -1));
                adjust.extend(Counter::parse(item.verdict_counter).map(|verdict| (verdict, -1)));
                adjust.push((Counter::Errored, 1));
                failed.push((
                    item.root_id.clone(),
                    item.relative_path.clone(),
                    InventoryState::Failed,
                ));
                outcome.failed.push((
                    item.root_id.clone(),
                    item.relative_path.clone(),
                    error.to_string(),
                ));
            }
            Err(error) => return Err(error),
        }
    }
    // Written before the follow below, so it and the join at the run end
    // read the same marker (`waits_for_the_rest`).
    for (album_id, pairs) in &other_music {
        record_other_music(tx, album_id, pairs, window.now)?;
    }
    // The record that would have queued these albums is gone.
    for (album_id, copies) in new_copies {
        record_new_copies(tx, &album_id, &copies, window.now)?;
        changed.push(album_id);
    }
    // Carry each person's `added` rows in file order before emptied albums may
    // be dropped below, skipping only consecutive duplicates.
    moved_albums.dedup();
    crate::holdings::follow_moved_albums(tx, moved_albums)?;
    emptied.sort();
    emptied.dedup();
    for album_id in emptied {
        for (old, new) in retag_pairs::end_dismissed_returned(tx, &window.run_id, &album_id)? {
            record_action(
                tx,
                CatalogAction {
                    actor: "system",
                    kind: ActionKind::RetagDismissalEnded,
                    album_id: &old,
                    job_id: None,
                    before: serde_json::json!({ "from_album_id": new }),
                    after: serde_json::json!({}),
                    reason: "RETAG_DISMISSAL_ENDED",
                },
                window.now,
            )?;
        }
        match follow_regrouped(tx, &window.run_id, &album_id, window.now)? {
            Some(gone) => {
                for offer in offered
                    .iter_mut()
                    .chain(changed.iter_mut())
                    .chain(renamed.iter_mut())
                    .filter(|offer| **offer == gone)
                {
                    offer.clone_from(&album_id);
                }
            }
            None => {
                drop_if_empty(tx, &album_id)?;
                offered.extend(released_by(tx, &window.run_id, &album_id)?);
            }
        }
    }
    // Stamped on the first file renamed, as the first half of a retag
    // that moved files is.
    renamed.sort();
    renamed.dedup();
    for album_id in &renamed {
        stamp_if_retagged_by_hand(tx, album_id, album_id, window.now)?;
    }
    offered.sort();
    offered.dedup();
    let now_ms = (window.now * 1000.0) as i64;
    for album_id in &offered {
        if !held_back(tx, &window.run_id, album_id)? && offer_album(tx, album_id, now_ms)? {
            outcome.enqueued += 1;
        }
    }
    let edition_fills: Vec<EditionFill> = window
        .edition_fills
        .iter()
        .filter(|fill| !is_fenced(&fill.root_id, &fill.relative_path))
        .cloned()
        .collect();
    let length_fills: Vec<LengthFill> = window
        .length_fills
        .iter()
        .filter(|fill| !is_fenced(&fill.root_id, &fill.relative_path))
        .cloned()
        .collect();
    let EditionFilled {
        filled,
        mut relook,
        mut stuck,
    } = fill_edition_tags(tx, &edition_fills)?;
    stuck.append(&mut stuck_read);
    stuck.sort();
    stuck.dedup();
    relook.append(&mut relooked);
    relook.sort();
    relook.dedup();
    let measured = fill_length_measured(tx, &length_fills)?;
    for album_id in &relook {
        if !held_back(tx, &window.run_id, album_id)? && offer_again(tx, album_id, now_ms)? {
            outcome.enqueued += 1;
        }
    }
    // A stuck album whose files' ISRCs were just read takes one of the
    // day's backlog looks; past the day's limit the look-again sweep
    // reaches it. The day is counted only when an album is stuck.
    let mut room = if stuck.is_empty() {
        0
    } else {
        backlog_room(tx, now_ms)?
    };
    for album_id in stuck.iter().filter(|album_id| !relook.contains(album_id)) {
        if room <= 0 {
            break;
        }
        if !held_back(tx, &window.run_id, album_id)? && offer_again(tx, album_id, now_ms)? {
            room -= 1;
            outcome.enqueued += 1;
        }
    }
    adjust.push((Counter::IdentificationEnqueued, outcome.enqueued as i64));
    // Every file the catalog did not take is on the run's failure list
    // with the window that gave it up, so a stop cannot lose the row.
    outcome.failed.extend(window.refused.iter().cloned());
    let mut record = tx.prepare_cached(crate::scan::sql::RECORD_FAILURE.text())?;
    for (root, path, error) in &outcome.failed {
        record.execute(params![
            window.run_id,
            root,
            path,
            FailureCode::CatalogCommitFailed,
            format!("The catalog could not store this file: {error}"),
            Phase::Indexing,
            crate::clock::ms(window.now),
            None::<i64>,
            None::<i64>,
        ])?;
    }
    changed.sort();
    changed.dedup();
    for album_id in &changed {
        automatic::queue(tx, album_id, window.now)?;
    }
    // New music shows as the scan goes: a window that wrote a catalog row
    // moves the revision with it.
    if outcome.committed > 0 || filled > 0 || measured > 0 {
        bump_catalog(tx)?;
    }
    mark_window(tx, window, &indexed, &failed, &adjust)?;
    Ok(outcome)
}

/// Commit one window: all rows in one bulk turn, or, when that fails on
/// a row, row by row so one bad file costs that file only. A turn the
/// database was too busy for is tried again until the run is asked to
/// stop. The compilation pre-pass reads first, on a read connection, so
/// the write reads no folder; one snapshot serves every folder of the
/// window, the state the write then builds on. A publish into a folder
/// between the two lands the same as a publish just after the write.
pub(in crate::scan::sqlite_store) fn commit_window(
    db: &Db,
    stop: &RunStop,
    window: &IndexWindow,
) -> Result<WindowOutcome, ScanStoreError> {
    let inferred = if window.items.is_empty() {
        HashSet::new()
    } else {
        db.read_long("scan_window_compilations", stop.flag(), |conn| {
            let fenced = fenced_paths(conn, &window.run_id)?;
            Ok::<_, ScanStoreError>(infer_compilation_directories(conn, &window.items, &fenced)?)
        })?
    };
    let write = |isolate: bool, name: &'static str| {
        retry_busy(stop, name, || {
            db.write_blocking(Lane::Bulk, name, |tx| {
                Ok::<_, ScanStoreError>(write_window(tx, window, isolate, &inferred)?)
            })
        })
    };
    match write(false, "scan_index_window") {
        Err(ScanStoreError::Internal { message }) => {
            tracing::warn!(
                error = message,
                "index window failed whole; committing row by row"
            );
            write(true, "scan_index_window_rows")
        }
        other => other,
    }
}

/// The track total an edition row stores: the file's, or 0 for a file read
/// that names none, so a row from before totals were kept (NULL) is told
/// apart and filled once.
pub(super) fn track_total(edition: &crate::tags::read::EditionTags) -> u32 {
    edition.total_tracks.unwrap_or(0)
}

/// What [`fill_edition_tags`] stored.
struct EditionFilled {
    /// How many writes stored something.
    filled: usize,
    /// Albums without a settled match that gained a hint, which
    /// identification looks at again.
    relook: Vec<String>,
    /// Albums whose files' ids ruled every candidate out that gained a
    /// file's ISRCs, which identification looks at again within the day's
    /// backlog looks.
    stuck: Vec<String>,
}

/// Store the edition hints read from unchanged files whose rows held none,
/// or held no track total or no ISRCs.
/// Only those rows are written: the rest of a carried row stays as it is.
fn fill_edition_tags(tx: &Connection, fills: &[EditionFill]) -> rusqlite::Result<EditionFilled> {
    let blank = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let mut filled = 0;
    let mut relook: Vec<String> = Vec::new();
    let mut stuck: Vec<String> = Vec::new();
    for fill in fills {
        let edition = &fill.edition;
        let isrcs = edition.isrcs.join(",");
        let (media, barcode, catalog_number, release_country) = (
            blank(&edition.media),
            blank(&edition.barcode),
            blank(&edition.catalog_number),
            blank(&edition.release_country),
        );
        let stored = tx
            .prepare_cached(crate::scan::sql::FILL_EDITION_TAGS.text())?
            .execute(params![
                fill.track_id,
                fill.stat_revision,
                media,
                barcode,
                catalog_number,
                release_country,
                edition.total_discs,
                edition.release_date,
                track_total(edition),
                isrcs,
            ])?;
        filled += stored;
        let mut isrcs_stored = stored;
        if stored == 0 {
            filled += tx
                .prepare_cached(crate::scan::sql::FILL_TRACK_TOTAL.text())?
                .execute(params![
                    fill.track_id,
                    fill.stat_revision,
                    track_total(edition)
                ])?;
            isrcs_stored = tx
                .prepare_cached(crate::scan::sql::FILL_ISRCS.text())?
                .execute(params![fill.track_id, fill.stat_revision, isrcs])?;
            filled += isrcs_stored;
        }
        if isrcs_stored > 0
            && !edition.isrcs.is_empty()
            && fill.effective_policy == EffectivePolicy::Automatic
            && let Some(album_id) = tx
                .prepare_cached(crate::scan::sql::STUCK_ALBUM_OF_TRACK.text())?
                .query_row(params![fill.track_id], |row| row.get::<_, String>(0))
                .optional()?
        {
            stuck.push(album_id);
        }
        // Only what edition matching reads counts: it takes no release
        // date, and a disc total only when there is more than one disc.
        let hinted = !EditionHints::of_file(
            media.as_deref(),
            barcode.as_deref(),
            catalog_number.as_deref(),
            release_country.as_deref(),
            edition.total_discs.filter(|total| *total >= 2),
            fill.disc_number,
        )
        .is_empty();
        if stored == 0 || !hinted || fill.effective_policy != EffectivePolicy::Automatic {
            continue;
        }
        if let Some(album_id) = tx
            .prepare_cached(crate::scan::sql::UNSETTLED_ALBUM_OF_TRACK.text())?
            .query_row(params![fill.track_id], |row| row.get::<_, String>(0))
            .optional()?
        {
            relook.push(album_id);
        }
    }
    relook.sort();
    relook.dedup();
    stuck.sort();
    stuck.dedup();
    Ok(EditionFilled {
        filled,
        relook,
        stuck,
    })
}

/// Record whether each unchanged file's length was measured, on rows
/// that did not say. Nothing is offered to identification for it: the
/// flag only takes an estimated length out of the rules that settle on a
/// length alone. Returns how many rows were written.
fn fill_length_measured(tx: &Connection, fills: &[LengthFill]) -> rusqlite::Result<usize> {
    let mut fill_row = tx.prepare_cached(crate::scan::sql::FILL_LENGTH_MEASURED.text())?;
    let mut filled = 0;
    for fill in fills {
        filled += fill_row.execute(params![fill.track_id, fill.stat_revision, fill.measured])?;
    }
    Ok(filled)
}

/// The two halves of a window, split by path: each carries only its own
/// rows, their items, failed marks and counters, and its own range. `None`
/// for a window of one row.
pub(in crate::scan::sqlite_store) fn split_window(
    window: &IndexWindow,
) -> Option<(IndexWindow, IndexWindow)> {
    let mut rows: Vec<&(String, String)> = window.counters.iter().map(|(row, _, _)| row).collect();
    rows.sort_unstable();
    rows.dedup();
    if rows.len() < 2 {
        return None;
    }
    let mid = rows.len() / 2;
    let split_index = (1..rows.len())
        .filter(|&i| {
            rows[i - 1].0 != rows[i].0
                || grouping_directory(&rows[i - 1].1) != grouping_directory(&rows[i].1)
        })
        .min_by_key(|&i| i.abs_diff(mid))
        .unwrap_or(mid);
    let middle = rows[split_index - 1].clone();
    let first_half = |root: &String, path: &String| (root, path) <= (&middle.0, &middle.1);
    let half = |first: bool| IndexWindow {
        run_id: window.run_id.clone(),
        after: if first {
            window.after.clone()
        } else {
            Some(middle.clone())
        },
        through: if first {
            middle.clone()
        } else {
            window.through.clone()
        },
        items: window
            .items
            .iter()
            .filter(|item| first_half(&item.root_id, &item.relative_path) == first)
            .cloned()
            .collect(),
        failed: window
            .failed
            .iter()
            .filter(|(root, path, _)| first_half(root, path) == first)
            .cloned()
            .collect(),
        refused: window
            .refused
            .iter()
            .filter(|(root, path, _)| first_half(root, path) == first)
            .cloned()
            .collect(),
        counters: window
            .counters
            .iter()
            .filter(|((root, path), _, _)| first_half(root, path) == first)
            .cloned()
            .collect(),
        edition_fills: window
            .edition_fills
            .iter()
            .filter(|fill| first_half(&fill.root_id, &fill.relative_path) == first)
            .cloned()
            .collect(),
        length_fills: window
            .length_fills
            .iter()
            .filter(|fill| first_half(&fill.root_id, &fill.relative_path) == first)
            .cloned()
            .collect(),
        now: window.now,
    };
    Some((half(true), half(false)))
}

/// A window of one file whose catalog write ran out of time, given up:
/// it writes no catalog row, marks the file's inventory row failed and
/// moves its counts from indexed to errored, as a refused row does.
/// `None` when the window holds no file to give up.
pub(in crate::scan::sqlite_store) fn give_up_window(window: &IndexWindow) -> Option<IndexWindow> {
    let item = window.items.first()?;
    let row = (item.root_id.clone(), item.relative_path.clone());
    let mut given_up = IndexWindow {
        items: Vec::new(),
        ..window.clone()
    };
    given_up
        .failed
        .push((row.0.clone(), row.1.clone(), InventoryState::Failed));
    given_up.refused.push((
        row.0.clone(),
        row.1.clone(),
        "the catalog write ran past its time budget".to_owned(),
    ));
    given_up.counters.push((row.clone(), Counter::Indexed, -1));
    if let Some(verdict) = Counter::parse(item.verdict_counter) {
        given_up.counters.push((row.clone(), verdict, -1));
    }
    given_up.counters.push((row, Counter::Errored, 1));
    Some(given_up)
}
