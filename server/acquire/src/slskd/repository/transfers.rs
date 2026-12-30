//! slskd search response parsing, transfer matching, recency ordering, and status aggregation.

use std::collections::{HashMap, HashSet};

use droppedneedle_library::tags::format_for_extension;

use super::{ENDED_AT_ENQUEUE_SKEW_MS, EndingState, SearchResult, TaskHandle, TaskStatus};
use crate::slskd::models::{SlskdEnqueueResponse, SlskdTransfer, SlskdUserSearchResponse};
use crate::slskd::normalised_filename;

/// Translate peer responses to per-file hits.
/// Walks up past disc-pattern directories (`Disc N` / `CD N`)
/// so multi-disc albums group by the album-level folder. A peer can list a
/// file more than once; it is kept once, so the folder holds each file once
/// and an enqueue never names one twice.
pub fn parse_search_responses(responses: &[SlskdUserSearchResponse]) -> Vec<SearchResult> {
    let mut out = Vec::new();
    let mut seen: HashSet<(&str, &str)> = HashSet::new();
    for response in responses {
        for file in &response.files {
            if file.is_locked || file.size <= 0 {
                continue;
            }
            if !seen.insert((response.username.as_str(), file.filename.as_str())) {
                continue;
            }
            let parts: Vec<&str> = file.filename.split(['/', '\\']).collect();
            let mut parent = parts.get(parts.len().saturating_sub(2)).unwrap_or(&"");
            if !parent.is_empty() && is_disc_dir(parent) && parts.len() >= 3 {
                parent = &parts[parts.len() - 3];
            }
            out.push(SearchResult {
                username: response.username.clone(),
                filename: file.filename.clone(),
                parent_directory: (*parent).to_owned(),
                size: file.size,
                extension: extension_from_filename(&file.filename),
                bitrate: file.bit_rate,
                bit_depth: file.bit_depth,
                sample_rate: file.sample_rate,
                duration: file.length,
                has_free_slot: response.has_free_upload_slot,
                upload_speed: response.upload_speed.max(0),
                queue_length: response.queue_length,
            });
        }
    }
    out
}

fn is_disc_dir(name: &str) -> bool {
    crate::slskd::folders::is_whole_disc_dir(name)
}

/// Lowercase extension parsed from the filename (slskd's `extension`
/// field is unreliable).
#[must_use]
pub fn extension_from_filename(filename: &str) -> String {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match base.rfind('.') {
        Some(dot) if dot > 0 => base[dot + 1..].to_lowercase(),
        _ => String::new(),
    }
}

/// Lowercase comma-joined state flags.
#[must_use]
pub fn state_flags(state: &str) -> HashSet<String> {
    state
        .split(',')
        .map(str::trim)
        .filter(|flag| !flag.is_empty())
        .map(|flag| flag.to_lowercase())
        .collect()
}

pub(in crate::slskd) fn is_completed_succeeded(transfer: &SlskdTransfer) -> bool {
    let flags = state_flags(&transfer.state);
    if flags.contains("succeeded") {
        return transfer.size <= 0 || transfer.bytes_transferred >= transfer.size;
    }
    flags.contains("completed")
        && !flags.contains("errored")
        && !flags.contains("cancelled")
        && !flags.contains("failed")
        && !flags.contains("rejected")
        && !flags.contains("timedout")
        && !flags.contains("aborted")
        && transfer.size > 0
        && transfer.bytes_transferred >= transfer.size
}

/// Filenames slskd actually accepted.
/// Enqueued/Failed entries are untyped: extract filenames when present,
/// else requested-minus-failed, else the full requested set.
#[must_use]
pub fn accepted_filenames(result: &SlskdEnqueueResponse, requested: &[String]) -> Vec<String> {
    fn names(entries: &[serde_json::Value]) -> Vec<String> {
        let mut out = Vec::new();
        for entry in entries {
            if let Some(filename) = entry
                .get("filename")
                .or_else(|| entry.get("Filename"))
                .and_then(|value| value.as_str())
            {
                out.push(filename.to_owned());
            } else if let Some(text) = entry.as_str() {
                out.push(text.to_owned());
            }
        }
        out
    }

    let enqueued = names(&result.enqueued);
    if !enqueued.is_empty() {
        return enqueued;
    }
    let failed: HashSet<String> = names(&result.failed).into_iter().collect();
    if failed.is_empty() {
        return requested.to_vec();
    }
    requested
        .iter()
        .filter(|name| !failed.contains(*name))
        .cloned()
        .collect()
}

/// Transfer path key with separators normalised, but not Unicode.
pub(crate) fn exact_transfer_path(value: &str) -> String {
    value.replace('\\', "/")
}

/// Canonical comparison key for a path reported by slskd.
fn normalised_path(value: &str) -> String {
    normalised_filename(&exact_transfer_path(value))
}

/// Match transfer records to handle filenames without merging spellings.
/// Each handle filename claims all records with
/// its exact transfer path key; if no exact spelling is present, it may
/// claim the NFC-equivalent records only when those records have one
/// distinct exact spelling. A record is assigned only once when multiple
/// handle filenames overlap.
#[must_use]
pub fn match_transfers<'t>(
    handle: &TaskHandle,
    transfers: &'t [SlskdTransfer],
) -> Vec<&'t SlskdTransfer> {
    let mut exact: HashMap<String, Vec<usize>> = HashMap::new();
    let mut nfc: HashMap<String, HashMap<String, Vec<usize>>> = HashMap::new();
    for (index, transfer) in transfers.iter().enumerate() {
        let exact_key = exact_transfer_path(&transfer.filename);
        exact.entry(exact_key.clone()).or_default().push(index);
        nfc.entry(normalised_path(&transfer.filename))
            .or_default()
            .entry(exact_key)
            .or_default()
            .push(index);
    }

    let mut assigned: HashSet<usize> = HashSet::new();
    for filename in &handle.filenames {
        if let Some(matches) = exact.get(&exact_transfer_path(filename)) {
            assigned.extend(matches.iter().copied());
        }
    }
    for filename in &handle.filenames {
        if exact.contains_key(&exact_transfer_path(filename)) {
            continue;
        }
        if let Some(spellings) = nfc.get(&normalised_path(filename))
            && spellings.len() == 1
            && let Some(indices) = spellings.values().next()
        {
            assigned.extend(indices.iter().copied());
        }
    }

    transfers
        .iter()
        .enumerate()
        .filter(|(index, _)| assigned.contains(index))
        .map(|(_, transfer)| transfer)
        .collect()
}

/// Collapse records to the latest attempt per unique file
/// (issues #131/#253): slskd appends one record per
/// retry attempt, so raw counts double-count retried files and let a stale
/// Succeeded row shadow a newer TimedOut/Errored one (and vice versa).
/// Highest recency key wins; exact ties (including two
/// untimestamped/garbage-stamped records) fall through to list order, where
/// the later record wins. Winners keep their original input order.
#[must_use]
pub fn latest_transfer_per_file<'t>(transfers: &[&'t SlskdTransfer]) -> Vec<&'t SlskdTransfer> {
    let mut best: HashMap<String, ((i64, i64), usize, &SlskdTransfer)> = HashMap::new();
    for (index, transfer) in transfers.iter().enumerate() {
        let key = exact_transfer_path(&transfer.filename);
        let recency = transfer_recency(transfer);
        let replace = best
            .get(&key)
            .is_none_or(|incumbent| recency >= incumbent.0);
        if replace {
            best.insert(key, (recency, index, transfer));
        }
    }
    let mut winners: Vec<(usize, &SlskdTransfer)> = best
        .into_values()
        .map(|(_, index, transfer)| (index, transfer))
        .collect();
    winners.sort_by_key(|(index, _)| *index);
    winners.into_iter().map(|(_, transfer)| transfer).collect()
}

/// Best-effort timestamp in epoch milliseconds across slskd's transfer
/// timestamps (`endedAt`, `startedAt`, `enqueuedAt`, `requestedAt`).
pub(super) fn transfer_recency_ms(transfer: &SlskdTransfer) -> Option<i64> {
    [
        &transfer.ended_at,
        &transfer.started_at,
        &transfer.enqueued_at,
        &transfer.requested_at,
    ]
    .into_iter()
    .flatten()
    .filter_map(|text| parse_datetime(text))
    .max()
}

/// Best-effort recency key for one transfer record: latest sub-second
/// timestamp across slskd's fields, then `attempts` to break ties. Absent or
/// unparseable timestamps rank as the oldest possible instant; naive
/// timestamps read as UTC. slskd's `id` is a GUID, not monotonic, so it
/// carries no recency signal.
pub(in crate::slskd) fn transfer_recency(transfer: &SlskdTransfer) -> (i64, i64) {
    (
        transfer_recency_ms(transfer).unwrap_or(i64::MIN),
        transfer.attempts.unwrap_or(0),
    )
}

/// Parse the ISO-8601 timestamps slskd emits into epoch milliseconds. Naive
/// timestamps read as UTC. Returns `None` for unparseable values.
fn parse_datetime(text: &str) -> Option<i64> {
    let text = text.trim().replace('T', " ");
    let (date_part, time_part) = text.split_once(' ')?;
    let mut date = date_part.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    // Strip a trailing timezone: `Z` or `+HH:MM` / `+HHMM` / `+HH`.
    let mut time = time_part.trim();
    let mut offset_seconds: i64 = 0;
    if let Some(stripped) = time.strip_suffix(['Z', 'z']) {
        time = stripped;
    } else if let Some(pos) = time.rfind(['+', '-'])
        && pos > 0
    {
        let (head, tail) = time.split_at(pos);
        // Only treat it as a zone when the head still holds a clock.
        if head.contains(':') {
            let sign = if tail.starts_with('-') { -1 } else { 1 };
            let digits: String = tail[1..].chars().filter(|ch| ch.is_numeric()).collect();
            let hours: i64 = digits.get(0..2)?.parse().ok()?;
            let minutes: i64 = digits.get(2..4).unwrap_or("00").parse().ok()?;
            offset_seconds = sign * (hours * 3600 + minutes * 60);
            time = head;
        }
    }
    // Parse up to 3 fractional digits after `.` or `,`, right-padded with '0'.
    let (clock_part, frac_ms) = match time.split_once(['.', ',']) {
        Some((head, frac)) => {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let prefix = &frac[..frac.len().min(3)];
            let mut padded = [b'0'; 3];
            padded[..prefix.len()].copy_from_slice(prefix.as_bytes());
            let ms: i64 = std::str::from_utf8(&padded).ok()?.parse().ok()?;
            (head, ms)
        }
        None => (time, 0),
    };
    let mut clock = clock_part.split(':');
    let hour: i64 = clock.next()?.parse().ok()?;
    let minute: i64 = clock.next()?.parse().ok()?;
    let second: i64 = clock.next()?.parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    // A naive timestamp reads as UTC; a leap second (`:60`) is kept as given.
    let month = time::Month::try_from(u8::try_from(month).ok()?).ok()?;
    let date =
        time::Date::from_calendar_date(i32::try_from(year).ok()?, month, u8::try_from(day).ok()?)
            .ok()?;
    let midnight = date.midnight().assume_utc().unix_timestamp();
    let secs = midnight + hour * 3600 + minute * 60 + second - offset_seconds;
    secs.checked_mul(1_000)?.checked_add(frac_ms)
}

/// Per-file status from matched transfer records.
/// File-level verdicts and byte totals judge each file only by its latest
/// attempt. When `latest` is empty, byte totals remain 0 (never falling back
/// to `handle.sizes`) so unmaterialized batches still trip `MaterializeTimeout`.
/// When `files_total > 0` (audio tracks in the batch), batch completion and
/// `has_active_transfer` are driven by audio tracks alone so leftover sidecars
/// never stall or fail an otherwise complete audio download.
#[must_use]
pub fn aggregate_status(handle: &TaskHandle, transfers: &[&SlskdTransfer]) -> TaskStatus {
    let is_audio =
        |filename: &str| format_for_extension(&extension_from_filename(filename)).is_some();
    let file_count = handle.filenames.len();
    let files_total = handle
        .filenames
        .iter()
        .filter(|name| is_audio(name))
        .count();

    let mut completed = 0;
    let mut failed = 0;
    let mut audio_completed = 0;
    let mut audio_failed = 0;
    let mut audio_matched = 0;
    let mut succeeded_filenames = Vec::new();
    let mut has_active_transfer = false;
    let mut queue_positions: Vec<i64> = Vec::new();

    // Compute per-file `endedAt` attribution across ALL raw matched transfers
    // before `latest_transfer_per_file` collapses duplicates, so multi-record
    // collisions and stale pre-enqueue records fail closed at discard time.
    #[derive(PartialEq, Eq, Hash)]
    enum SucceededRecordKey<'a> {
        Id(&'a str),
        Ended(i64),
        Unnamed(usize),
    }
    #[derive(Default)]
    struct EndingAcc<'a> {
        in_window: HashMap<SucceededRecordKey<'a>, Option<i64>>,
        conflicting_id_end: bool,
        saw_stale: bool,
    }
    let enqueue_floor = handle
        .enqueued_at_ms
        .map(|enq| enq.saturating_sub(ENDED_AT_ENQUEUE_SKEW_MS));
    let mut ending_acc: HashMap<String, EndingAcc<'_>> = HashMap::new();
    for (index, transfer) in transfers.iter().enumerate() {
        if !is_completed_succeeded(transfer) {
            continue;
        }
        let key = exact_transfer_path(&transfer.filename);
        let acc = ending_acc.entry(key).or_default();
        let ended_at_ms = transfer
            .ended_at
            .as_deref()
            .and_then(parse_datetime)
            .filter(|ms| *ms > 0);
        if let (Some(floor), Some(ms)) = (enqueue_floor, ended_at_ms)
            && ms < floor
        {
            acc.saw_stale = true;
            continue;
        }
        let record_key = if !transfer.id.is_empty() {
            SucceededRecordKey::Id(&transfer.id)
        } else if let Some(ms) = ended_at_ms {
            SucceededRecordKey::Ended(ms)
        } else {
            SucceededRecordKey::Unnamed(index)
        };
        match acc.in_window.entry(record_key) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(ended_at_ms);
            }
            std::collections::hash_map::Entry::Occupied(slot) => {
                if *slot.get() != ended_at_ms {
                    acc.conflicting_id_end = true;
                }
            }
        }
    }
    let mut succeeded_endings: HashMap<String, EndingState> =
        HashMap::with_capacity(ending_acc.len());
    for (key, acc) in ending_acc {
        if acc.conflicting_id_end || acc.in_window.len() >= 2 {
            succeeded_endings.insert(key, EndingState::AmbiguousOrStale);
        } else if let Some(&Some(ms)) = acc.in_window.values().next() {
            succeeded_endings.insert(key, EndingState::Unique(ms));
        } else if acc.saw_stale {
            succeeded_endings.insert(key, EndingState::AmbiguousOrStale);
        }
    }

    let latest = latest_transfer_per_file(transfers);
    let (bytes_total, bytes_downloaded) = if latest.is_empty() {
        (0_i64, 0_i64)
    } else if !handle.filenames.is_empty() {
        let mut by_exact: HashMap<String, &SlskdTransfer> = HashMap::with_capacity(latest.len());
        let mut by_nfc: HashMap<String, Vec<&SlskdTransfer>> = HashMap::with_capacity(latest.len());
        for transfer in &latest {
            by_exact.insert(exact_transfer_path(&transfer.filename), *transfer);
            by_nfc
                .entry(normalised_path(&transfer.filename))
                .or_default()
                .push(*transfer);
        }
        let mut total = 0_i64;
        let mut downloaded = 0_i64;
        for (idx, filename) in handle.filenames.iter().enumerate() {
            let latest_t = by_exact
                .get(&exact_transfer_path(filename))
                .copied()
                .or_else(|| {
                    by_nfc
                        .get(&normalised_path(filename))
                        .filter(|list| list.len() == 1)
                        .and_then(|list| list.first().copied())
                });
            let size = latest_t
                .map(|t| t.size)
                .filter(|&s| s > 0)
                .or_else(|| handle.sizes.get(idx).copied().filter(|&s| s > 0))
                .unwrap_or(0);
            let moved = latest_t.map(|t| t.bytes_transferred.max(0)).unwrap_or(0);
            total = total.saturating_add(size);
            downloaded = downloaded.saturating_add(moved);
        }
        (total, downloaded)
    } else {
        let total = latest
            .iter()
            .map(|t| t.size.max(0))
            .fold(0_i64, i64::saturating_add);
        let downloaded = latest
            .iter()
            .map(|t| t.bytes_transferred.max(0))
            .fold(0_i64, i64::saturating_add);
        (total, downloaded)
    };

    for transfer in &latest {
        let transfer_is_audio = is_audio(&transfer.filename);
        let audio = usize::from(transfer_is_audio);
        audio_matched += audio;
        let active_counts = files_total == 0 || transfer_is_audio;
        let flags = state_flags(&transfer.state);
        if let Some(place) = transfer.place_in_queue
            && place >= 0
        {
            queue_positions.push(place);
        }
        if flags.contains("succeeded") {
            let size_known = transfer.size > 0;
            if size_known && transfer.bytes_transferred < transfer.size {
                // Truncated stub flagged succeeded: never importable. Still
                // active -> stay non-terminal; terminal -> fail over/retries.
                if flags.contains("inprogress") || flags.contains("initializing") {
                    if active_counts {
                        has_active_transfer = true;
                    }
                } else {
                    failed += 1;
                    audio_failed += audio;
                }
            } else {
                completed += 1;
                audio_completed += audio;
                succeeded_filenames.push(transfer.filename.clone());
            }
        } else if flags.contains("errored")
            || flags.contains("cancelled")
            || flags.contains("failed")
            || flags.contains("rejected")
            || flags.contains("timedout")
            || flags.contains("aborted")
        {
            // 'aborted' (a "Completed, Aborted" transfer) is
            // terminal-failed, not active: without it the file never reaches
            // a terminal count and the task waits out the full queued timeout
            // instead of failing over on the next poll.
            failed += 1;
            audio_failed += audio;
        } else if flags.contains("completed") {
            if transfer.size > 0 && transfer.bytes_transferred >= transfer.size {
                completed += 1;
                audio_completed += audio;
                succeeded_filenames.push(transfer.filename.clone());
            } else {
                failed += 1;
                audio_failed += audio;
            }
        } else if (flags.contains("inprogress") || flags.contains("initializing")) && active_counts
        {
            has_active_transfer = true;
        }
    }

    let progress = if bytes_total > 0 {
        bytes_downloaded as f64 / bytes_total as f64 * 100.0
    } else {
        0.0
    };

    let status = if files_total > 0 {
        let all_audio_terminal = !latest.is_empty()
            && (audio_completed + audio_failed) == audio_matched
            && audio_matched >= files_total;
        if all_audio_terminal && audio_failed == 0 && audio_completed == files_total {
            "completed"
        } else if all_audio_terminal && audio_completed > 0 {
            "partial"
        } else if all_audio_terminal {
            "failed"
        } else if audio_completed > 0 || bytes_downloaded > 0 {
            "downloading"
        } else {
            "queued"
        }
    } else {
        // Non-audio edge case: retain file_count-based terminal logic.
        let all_terminal = !transfers.is_empty()
            && (completed + failed) == latest.len()
            && (completed + failed) >= file_count
            && file_count > 0;
        if all_terminal && failed == 0 && completed == file_count {
            "completed"
        } else if all_terminal && completed > 0 {
            "partial"
        } else if all_terminal {
            "failed"
        } else if completed > 0 || bytes_downloaded > 0 {
            "downloading"
        } else {
            "queued"
        }
    }
    .to_owned();

    TaskStatus {
        status,
        files_total,
        files_completed: audio_completed,
        files_failed: audio_failed,
        bytes_total,
        bytes_downloaded,
        progress_percent: progress,
        succeeded_filenames,
        succeeded_endings,
        has_active_transfer,
        matched_transfers: transfers.len(),
        audio_matched,
        queue_position_start: queue_positions.iter().min().copied(),
        queue_position_end: queue_positions.iter().max().copied(),
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_datetime, parse_search_responses};
    use crate::slskd::models::SlskdUserSearchResponse;

    /// A peer that lists a file twice, in one response or in two, gives it
    /// once; another peer's copy of the same name stays.
    #[test]
    fn a_file_listed_twice_by_one_peer_is_kept_once() {
        let peer = |name: &str, files: &[&str]| -> SlskdUserSearchResponse {
            let files: Vec<serde_json::Value> = files
                .iter()
                .map(|file| serde_json::json!({"filename": file, "size": 10}))
                .collect();
            serde_json::from_value(serde_json::json!({"username": name, "files": files}))
                .expect("response decodes")
        };
        let found = parse_search_responses(&[
            peer("alice", &["A\\Album\\01 One.flac", "A\\Album\\01 One.flac"]),
            peer("bob", &["A\\Album\\01 One.flac"]),
            peer("alice", &["A\\Album\\01 One.flac", "A\\Album\\02 Two.flac"]),
        ]);
        let listed: Vec<(&str, &str)> = found
            .iter()
            .map(|hit| (hit.username.as_str(), hit.filename.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                ("alice", "A\\Album\\01 One.flac"),
                ("bob", "A\\Album\\01 One.flac"),
                ("alice", "A\\Album\\02 Two.flac"),
            ]
        );
    }

    /// slskd's timestamps read to unix milliseconds, naive ones as UTC, with an
    /// offset taken off and up to 3 fractional digits kept; a date that does not
    /// exist reads as nothing.
    #[test]
    fn slskd_timestamps_read_to_unix_milliseconds() {
        const AT_MS: i64 = 1_771_506_245_000;
        assert_eq!(parse_datetime("2026-02-19T13:04:05"), Some(AT_MS));
        assert_eq!(
            parse_datetime("2026-02-19T13:04:05.1234567Z"),
            Some(AT_MS + 123)
        );
        assert_eq!(parse_datetime("2026-02-19T13:04:05,5Z"), Some(AT_MS + 500));
        assert_eq!(
            parse_datetime("2026-02-19 13:04:05+02:00"),
            Some(AT_MS - 7_200_000)
        );
        assert_eq!(parse_datetime("2026-02-30T13:04:05"), None);
        assert_eq!(parse_datetime("not a date"), None);
    }
}
