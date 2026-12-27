//! The track row at a file's path: continuing a moved file, other music
//! and new copies at a path, writing one file's rows, and imports adopting
//! a file.

use super::*;

/// What a newly seen file is matched on against tracks whose files went
/// away.
struct TrackKey<'a> {
    recording_mbid: Option<&'a str>,
    album_title_folded: &'a str,
    album_artist_folded: &'a str,
    /// The album artist the earlier rule gave a file with no album artist
    /// tag, when it differs.
    earlier_album_artist_folded: Option<&'a str>,
    title_folded: &'a str,
    disc_number: i64,
    track_number: i64,
    duration_seconds: Option<f64>,
}

/// Durations closer than this are the same recording.
pub(in crate::scan::sqlite_store) const DURATION_TOLERANCE_SECONDS: f64 = 1.0;

/// A file at a track's path whose length moved by more than this may be
/// other music. A retag or re-encode moves it by less than the tolerance
/// above; a re-rip by the gap between tracks the ripper put on one side or
/// the other, 2 seconds on most discs.
const OTHER_MUSIC_SECONDS: f64 = 5.0;

/// The row at a file's path, as read before the file is written.
struct AtPath {
    id: String,
    album_id: String,
    availability: Availability,
    duration_seconds: Option<f64>,
    recording_mbid: Option<String>,
    title_folded: String,
    title_provenance: TagProvenance,
    disc_number: i64,
    track_number: i64,
    sample_rate: Option<i64>,
    bit_depth: Option<i64>,
    channels: Option<i64>,
    tag_album_title: Option<String>,
    tag_album_artist_name: Option<String>,
    release_mbid: Option<String>,
    release_group_mbid: Option<String>,
    release_track_mbid: Option<String>,
    /// The row has an edition hints row; the hints below are its values.
    has_edition_tags: bool,
    media: Option<String>,
    barcode: Option<String>,
    catalog_number: Option<String>,
    release_country: Option<String>,
    total_discs: Option<i64>,
    /// The stored ISRCs, joined; `None` when the row was stored before
    /// they were read.
    isrcs: Option<String>,
}

/// A file's length and stream properties, as stored or as read.
#[derive(Clone, Copy)]
pub(super) struct Sound {
    seconds: Option<f64>,
    sample_rate: Option<i64>,
    bit_depth: Option<i64>,
    channels: Option<i64>,
}

impl Sound {
    fn of_row(row: &AtPath) -> Self {
        Self {
            seconds: row.duration_seconds,
            sample_rate: row.sample_rate,
            bit_depth: row.bit_depth,
            channels: row.channels,
        }
    }

    fn of_file(item: &CommitIndexedItem) -> Self {
        let header = &item.tags.header;
        Self {
            seconds: header.duration_seconds,
            sample_rate: header.sample_rate.map(i64::from),
            bit_depth: header.bit_depth.map(i64::from),
            channels: header.channels.map(i64::from),
        }
    }

    pub(super) fn json(self) -> serde_json::Value {
        serde_json::json!({
            "seconds": self.seconds,
            "sample_rate": self.sample_rate,
            "bit_depth": self.bit_depth,
            "channels": self.channels,
        })
    }
}

/// A track whose file was replaced by a new copy of its recording.
pub(super) struct NewCopy {
    pub(super) track_id: String,
    pub(super) album_id: String,
    pub(super) before: Sound,
    pub(super) after: Sound,
}

/// A track whose path now holds other music, and the track that took it.
pub(super) struct OtherMusic {
    pub(super) old_track_id: String,
    pub(super) old_album_id: String,
    pub(super) new_track_id: String,
    pub(super) old_seconds: Option<f64>,
    pub(super) new_seconds: Option<f64>,
}

/// What writing one file did.
pub(super) struct Written {
    pub(super) track_id: String,
    pub(super) album_id: String,
    /// The album the track left, if it changed albums.
    pub(super) moved_from: Option<String>,
    /// The track whose path the file took, when it is other music.
    pub(super) other_music: Option<OtherMusic>,
    /// The track whose record the scan forgot, when the file is a new
    /// copy of its recording.
    pub(super) new_copy: Option<NewCopy>,
    /// The row is locked to its album and its tags no longer give the
    /// album's key: the album's other files may have been retagged with it,
    /// so the album is tried as a follow even when none of them was read in
    /// this window.
    pub(super) locked_off_key: bool,
    /// The file changed and stayed on its album, its album title or album
    /// artist tag no longer the one it had: a retag that kept the album's
    /// key (its release id) renamed it, and no follow sees that.
    pub(super) renamed: bool,
    /// The file's tags no longer say what the row it continues said about
    /// the fields identification reads, or it continues no row.
    pub(super) reread_changed: bool,
    /// The unsettled album to look up again because this read stored the
    /// first edition hints of a file unchanged on disk, as the scan's
    /// fill of those hints does.
    pub(super) relook: Option<String>,
    /// The album whose files' ids ruled every candidate out, when this
    /// read of a file unchanged on disk stored its first ISRCs.
    pub(super) stuck: Option<String>,
}

/// Whether the file now at `row`'s path is other music, not the track the
/// row describes: the row is indexed or missing, both lengths are known and
/// differ by more than [`OTHER_MUSIC_SECONDS`], and the file contradicts the
/// row. It does when both carry a recording id and the ids differ, or, when
/// either has none, both titles came from tags and they differ. A title
/// read from a path or a file name is never a contradiction, and nothing
/// else counts: not album names, artists, numbers, format or a match.
fn other_music(row: &AtPath, item: &CommitIndexedItem) -> bool {
    if row.availability == Availability::Excluded {
        return false;
    }
    let lengths_apart = match (row.duration_seconds, item.tags.header.duration_seconds) {
        (Some(old), Some(new)) if old > 0.0 && new > 0.0 => (old - new).abs() > OTHER_MUSIC_SECONDS,
        _ => false,
    };
    if !lengths_apart {
        return false;
    }
    let recording = |mbid: Option<&str>| {
        mbid.map(|mbid| mbid.trim().to_lowercase())
            .filter(|mbid| !mbid.is_empty())
    };
    let tag = &item.tags.tag;
    match (
        recording(row.recording_mbid.as_deref()),
        recording(tag.musicbrainz_recording_id.as_deref()),
    ) {
        (Some(old), Some(new)) => old != new,
        _ => {
            let title = tag.title.trim();
            row.title_provenance == TagProvenance::Tag
                && !title.is_empty()
                && row.title_folded != fold_text(title)
        }
    }
}

/// Whether the file a scan just wrote over `row` is a new copy of the
/// row's recording, not a hand edit: the row was indexed or missing, the
/// file is a FLAC, it stayed on the row's album with the row's disc and
/// track number, it is the same recording, and its audio changed. The same
/// recording is the same recording id on both sides or, when either has
/// none, the same title read from both files' tags with lengths within
/// [`OTHER_MUSIC_SECONDS`] (other music's contradiction turned around).
/// The audio changed when the sample rate, bit depth or channel count is
/// known on both sides and differs, or the length moved by more than
/// [`DURATION_TOLERANCE_SECONDS`].
///
/// FLAC only: its length and stream properties come from STREAMINFO,
/// which every reader reads alike and no tag write touches. Verified
/// 2026-10-17 on lofty 0.25.4: the scan's reader gave 44100 Hz, 16 bits,
/// 2 channels and 0.3 s for copies of `management_full.flac` and
/// `flac_full_01.flac`, and the same four values after `save_tags` wrote a
/// title and a 783 KB front cover.
fn new_copy(
    row: &AtPath,
    item: &CommitIndexedItem,
    stored_album: &str,
    disc_number: i64,
    track_number: i64,
) -> bool {
    if row.availability == Availability::Excluded {
        return false;
    }
    let flac = matches!(
        crate::tags::format_for_path(std::path::Path::new(&item.relative_path)),
        Ok(crate::tags::AudioFormat::Flac)
    );
    if !flac
        || stored_album != row.album_id
        || disc_number != row.disc_number
        || track_number != row.track_number
    {
        return false;
    }
    let (old, new) = (Sound::of_row(row), Sound::of_file(item));
    let lengths = match (old.seconds, new.seconds) {
        (Some(old), Some(new)) if old > 0.0 && new > 0.0 => Some((old - new).abs()),
        _ => None,
    };
    let recording = |mbid: Option<&str>| {
        mbid.map(|mbid| mbid.trim().to_lowercase())
            .filter(|mbid| !mbid.is_empty())
    };
    let tag = &item.tags.tag;
    let same_recording = match (
        recording(row.recording_mbid.as_deref()),
        recording(tag.musicbrainz_recording_id.as_deref()),
    ) {
        (Some(old), Some(new)) => old == new,
        _ => {
            let title = tag.title.trim();
            row.title_provenance == TagProvenance::Tag
                && !title.is_empty()
                && row.title_folded == fold_text(title)
                && lengths.is_some_and(|apart| apart <= OTHER_MUSIC_SECONDS)
        }
    };
    if !same_recording {
        return false;
    }
    let differs = |old: Option<i64>, new: Option<i64>| match (old, new) {
        (Some(old), Some(new)) if old > 0 && new > 0 => old != new,
        _ => false,
    };
    differs(old.sample_rate, new.sample_rate)
        || differs(old.bit_depth, new.bit_depth)
        || differs(old.channels, new.channels)
        || lengths.is_some_and(|apart| apart > DURATION_TOLERANCE_SECONDS)
}

/// Retire the track whose path now holds other music. It is missing from
/// the file's read time, or keeps the time it went missing, and gives its
/// path up for the hidden name the publisher gives a row whose file is
/// gone (`gone/{id}/{path}`), so the file can take the real one. Its album,
/// matches, history and management record stay on it.
fn give_up_path(tx: &Connection, track_id: &str, item: &CommitIndexedItem) -> rusqlite::Result<()> {
    let hidden = format!("{HIDDEN_PREFIX}gone/{track_id}/{}", item.relative_path);
    let depth = std::path::Path::new(&item.relative_path)
        .components()
        .count();
    let root_dir = std::path::Path::new(&item.absolute_path)
        .ancestors()
        .nth(depth)
        .ok_or_else(|| rusqlite::Error::InvalidPath(item.absolute_path.clone().into()))?;
    let file_path = root_dir.join(&hidden).to_string_lossy().into_owned();
    tx.prepare_cached(crate::scan::sql::GIVE_UP_PATH.text())?
        .execute(params![
            track_id,
            crate::clock::ms(item.tags_read_at),
            hidden,
            file_path,
            sha256_hex(&hidden)
        ])?;
    Ok(())
}

/// The gone track a newly seen file continues, as (track id, album id):
/// the same album names, disc and track number, plus the same recording
/// MBID, or else the same title and duration. Only an unambiguous match
/// counts.
fn find_moved_track(
    tx: &Connection,
    run_id: &str,
    key: &TrackKey<'_>,
) -> rusqlite::Result<Option<(String, String)>> {
    struct Candidate {
        id: String,
        album_id: String,
        same_place: bool,
    }

    let sql = match key.recording_mbid {
        Some(_) => crate::scan::sql::FIND_MOVED_BY_RECORDING.text(),
        None => crate::scan::sql::FIND_MOVED_BY_TITLE.text(),
    };
    let first = key.recording_mbid.unwrap_or(key.title_folded);
    let mut candidates = Vec::new();
    let mut stmt = tx.prepare_cached(sql)?;
    let mut rows = stmt.query(params![
        run_id,
        first,
        key.album_title_folded,
        key.album_artist_folded,
        key.disc_number,
        key.track_number,
        key.earlier_album_artist_folded
    ])?;
    while let Some(row) = rows.next()? {
        let row = crate::scan::sql::MovedCandidate::read(row)?;
        let same_length = match (row.duration_seconds, key.duration_seconds) {
            (Some(old), Some(new)) => (old - new).abs() < DURATION_TOLERANCE_SECONDS,
            (None, None) => true,
            _ => false,
        };
        if key.recording_mbid.is_none() && !same_length {
            continue;
        }
        candidates.push(Candidate {
            id: row.id,
            album_id: row.local_album_id,
            same_place: row.same_place,
        });
    }
    // The same recording on another album (or disc, or track number) is
    // another release's track: its release-specific identity must not
    // follow, so it never matches.
    candidates.retain(|candidate| candidate.same_place);
    Ok(match candidates.as_slice() {
        [only] => Some((only.id.clone(), only.album_id.clone())),
        _ => None,
    })
}

/// How an import adds its file: the track id its plan pinned, and the
/// album it joins, if any.
pub(crate) struct Adopted<'a> {
    pub track_id: &'a str,
    /// The album the file was fetched for. The file joins it as it is:
    /// the album row keeps its own names and key.
    pub album_id: Option<&'a str>,
}

/// Existing track row matched at the path or relocated from a moved path.
struct PathReconciliation {
    previous: Option<(String, String)>,
    replaced: Option<AtPath>,
    continued: Option<AtPath>,
}

fn reconcile_track_at_path(
    tx: &Connection,
    run_id: Option<&str>,
    item: &CommitIndexedItem,
    adopted: Option<&Adopted<'_>>,
    names: &AlbumNames<'_>,
    earlier_names: &[AlbumNames<'_>],
    resolved: &ResolvedTags<'_>,
) -> rusqlite::Result<PathReconciliation> {
    let at_path: Option<AtPath> = tx
        .prepare_cached(crate::scan::sql::TRACK_AT_PATH_FACTS.text())?
        .query_row(params![item.root_id, item.relative_path], |row| {
            let row = crate::scan::sql::TrackFacts::read(row)?;
            Ok(AtPath {
                id: row.id,
                album_id: row.local_album_id,
                availability: row.availability,
                duration_seconds: row.duration_seconds,
                recording_mbid: row.embedded_recording_mbid,
                title_folded: row.title_folded,
                title_provenance: row.title_provenance,
                disc_number: row.disc_number,
                track_number: row.track_number,
                sample_rate: row.sample_rate,
                bit_depth: row.bit_depth,
                channels: row.channels,
                tag_album_title: row.tag_album_title,
                tag_album_artist_name: row.tag_album_artist_name,
                release_mbid: row.embedded_release_mbid,
                release_group_mbid: row.embedded_release_group_mbid,
                release_track_mbid: row.embedded_release_track_mbid,
                has_edition_tags: row.has_edition_tags,
                media: row.media,
                barcode: row.barcode,
                catalog_number: row.catalog_number,
                release_country: row.release_country,
                total_discs: row.total_discs,
                isrcs: row.isrcs,
            })
        })
        .optional()?;
    let mut replaced: Option<AtPath> = None;
    let mut continued: Option<AtPath> = None;
    let mut previous: Option<(String, String)> = match at_path {
        Some(row) if run_id.is_some() && adopted.is_none() && other_music(&row, item) => {
            give_up_path(tx, &row.id, item)?;
            replaced = Some(row);
            None
        }
        Some(row) => {
            let previous = Some((row.id.clone(), row.album_id.clone()));
            continued = Some(row);
            previous
        }
        None => None,
    };
    if previous.is_none()
        && let Some(run_id) = run_id
    {
        let recording = item
            .tags
            .tag
            .musicbrainz_recording_id
            .as_deref()
            .map(str::trim)
            .filter(|mbid| !mbid.is_empty());
        let mut moved = None;
        let candidates: Vec<Option<&str>> = if earlier_names.is_empty() {
            vec![None]
        } else {
            earlier_names
                .iter()
                .map(|earlier| Some(earlier.artist_folded.as_str()))
                .collect()
        };
        for earlier_artist in candidates {
            let key = TrackKey {
                recording_mbid: recording,
                album_title_folded: &names.title_folded,
                album_artist_folded: &names.artist_folded,
                earlier_album_artist_folded: earlier_artist,
                title_folded: &resolved.title_folded,
                disc_number: resolved.disc_number,
                track_number: i64::from(resolved.track_number),
                duration_seconds: item.tags.header.duration_seconds,
            };
            if let Some(found) = find_moved_track(tx, run_id, &key)? {
                moved = Some(found);
                break;
            }
        }
        if let Some((moved_id, moved_album)) = moved {
            tx.prepare_cached(crate::scan::sql::MOVE_TRACK_PATH.text())?
                .execute(params![
                    moved_id,
                    item.root_id,
                    item.relative_path,
                    sha256_hex(&item.relative_path),
                    item.absolute_path,
                ])?;
            previous = Some((moved_id, moved_album));
        }
    }
    Ok(PathReconciliation {
        previous,
        replaced,
        continued,
    })
}

fn allocate_track_id(
    tx: &Connection,
    item: &CommitIndexedItem,
    previous: Option<&(String, String)>,
    adopted: Option<&Adopted<'_>>,
) -> rusqlite::Result<String> {
    match (previous, adopted) {
        (Some((id, _)), _) => Ok(id.clone()),
        (None, Some(adopted)) => Ok(adopted.track_id.to_owned()),
        (None, None) => {
            let stable = stable_id(&format!("track:{}:{}", item.root_id, item.relative_path));
            let taken: bool = tx
                .prepare_cached(crate::scan::sql::TRACK_EXISTS.text())?
                .query_row(params![stable], |row| row.get(0))?;
            Ok(if taken {
                uuid::Uuid::new_v4().to_string()
            } else {
                stable
            })
        }
    }
}

fn upsert_track_row(
    tx: &Connection,
    item: &CommitIndexedItem,
    track_id: &str,
    album_id: &str,
    resolved: &ResolvedTags<'_>,
    tag_revision: &str,
) -> rusqlite::Result<(String, String)> {
    let tag = &item.tags.tag;
    let header = &item.tags.header;
    let file_format = crate::tags::format_for_path(std::path::Path::new(&item.relative_path))
        .map(|format| format.as_str().to_owned())
        .unwrap_or_else(|_| "unknown".to_owned());
    let policy = item.effective_policy.as_str();
    tx.prepare_cached(crate::scan::sql::WRITE_TRACK_ROW.text())?
        .execute(params![
            track_id,
            album_id,
            item.root_id,
            item.absolute_path,
            item.relative_path,
            sha256_hex(&item.relative_path),
            item.size_bytes as i64,
            item.mtime_ns,
            exact_stat_revision(item.size_bytes, item.mtime_ns),
            tag_revision,
            crate::clock::ms(item.tags_read_at),
            resolved.title,
            resolved.title_folded,
            resolved.track_artist,
            fold_text(&resolved.track_artist),
            resolved.album_title,
            fold_text(&resolved.album_title),
            resolved.album_artist,
            fold_text(&resolved.album_artist),
            resolved.raw_album,
            tag.album_artist.as_deref().unwrap_or("").trim(),
            resolved.disc_number,
            i64::from(resolved.track_number),
            resolved.year,
            tag.genre,
            tag.genre.as_deref().map(fold_text),
            tag.release_type,
            tag.title_sort,
            tag.artist_sort,
            tag.album_sort,
            tag.album_artist_sort,
            tag.disc_subtitle,
            tag.compilation,
            tag.musicbrainz_release_group_id,
            tag.musicbrainz_release_id,
            tag.musicbrainz_recording_id,
            tag.musicbrainz_release_track_id,
            tag.musicbrainz_artist_id,
            tag.musicbrainz_album_artist_id,
            header.duration_seconds,
            file_format,
            header.bitrate_kbps,
            header.sample_rate,
            header.bit_depth,
            header.channels,
            tag.replaygain_track_gain,
            tag.replaygain_album_gain,
            tag.replaygain_track_peak,
            tag.replaygain_album_peak,
            item.policy_revision,
            policy,
            resolved.title_provenance,
            resolved.album_title_provenance,
            resolved.album_artist_provenance,
            header.duration_measured,
        ])?;
    tx.prepare_cached(crate::scan::sql::TRACK_AND_ALBUM_AT_PATH.text())?
        .query_row(params![item.root_id, item.relative_path], |row| {
            let row = crate::scan::sql::TrackAndAlbum::read(row)?;
            Ok((row.id, row.local_album_id))
        })
}

struct RereadOutcome {
    new_copy: Option<NewCopy>,
    renamed: bool,
    reread_changed: bool,
    first_hints: bool,
    first_isrcs: bool,
    isrcs: String,
}

#[allow(clippy::too_many_arguments)]
fn evaluate_reread_and_copy(
    tx: &Connection,
    run_id: Option<&str>,
    item: &CommitIndexedItem,
    adopted: Option<&Adopted<'_>>,
    locked: bool,
    continued: Option<AtPath>,
    stored_album: &str,
    resolved: &ResolvedTags<'_>,
) -> rusqlite::Result<RereadOutcome> {
    let tag = &item.tags.tag;
    let retagged = |read: &str, stored: &Option<String>| {
        stored
            .as_deref()
            .map(str::trim)
            .is_some_and(|stored| !stored.is_empty() && fold_text(stored) != fold_text(read))
    };
    let read_album_artist = tag.album_artist.as_deref().unwrap_or("").trim();
    let retagged_tags = continued.as_ref().is_some_and(|row| {
        run_id.is_some()
            && adopted.is_none()
            && !locked
            && item.verdict_counter == Counter::Changed.column()
            && row.album_id == stored_album
            && (retagged(resolved.raw_album, &row.tag_album_title)
                || (!read_album_artist.is_empty()
                    && retagged(read_album_artist, &row.tag_album_artist_name)))
    });
    let id = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    };
    let edition = &tag.edition;
    let isrcs = edition.isrcs.join(",");
    let hints_differ = |row: &AtPath| {
        row.has_edition_tags
            && (id(&row.media) != id(&edition.media)
                || id(&row.barcode) != id(&edition.barcode)
                || id(&row.catalog_number) != id(&edition.catalog_number)
                || id(&row.release_country) != id(&edition.release_country)
                || row.total_discs != edition.total_discs.map(i64::from)
                || row.isrcs.as_deref().is_some_and(|stored| stored != isrcs))
    };
    let first_isrcs = continued
        .as_ref()
        .is_some_and(|row| row.has_edition_tags && row.isrcs.is_none())
        && run_id.is_some()
        && item.verdict_counter == Counter::Unchanged.column()
        && item.effective_policy == EffectivePolicy::Automatic
        && !edition.isrcs.is_empty();
    let first_hints = continued.as_ref().is_some_and(|row| !row.has_edition_tags)
        && run_id.is_some()
        && item.verdict_counter == Counter::Unchanged.column()
        && item.effective_policy == EffectivePolicy::Automatic
        && !EditionHints::of_file(
            edition.media.as_deref(),
            edition.barcode.as_deref(),
            edition.catalog_number.as_deref(),
            edition.release_country.as_deref(),
            edition.total_discs.filter(|total| *total >= 2),
            tag.disc_number,
        )
        .is_empty();
    let reread_changed = continued.as_ref().is_none_or(|row| {
        id(&row.recording_mbid) != id(&tag.musicbrainz_recording_id)
            || id(&row.release_mbid) != id(&tag.musicbrainz_release_id)
            || id(&row.release_group_mbid) != id(&tag.musicbrainz_release_group_id)
            || id(&row.release_track_mbid) != id(&tag.musicbrainz_release_track_id)
            || row.title_folded != resolved.title_folded
            || row.disc_number != resolved.disc_number
            || row.track_number != i64::from(resolved.track_number)
            || retagged(resolved.raw_album, &row.tag_album_title)
            || (!read_album_artist.is_empty()
                && retagged(read_album_artist, &row.tag_album_artist_name))
            || hints_differ(row)
    });
    let new_copy = match continued {
        Some(row)
            if run_id.is_some()
                && adopted.is_none()
                && new_copy(
                    &row,
                    item,
                    stored_album,
                    resolved.disc_number,
                    i64::from(resolved.track_number),
                )
                && crate::publish::record::record(tx, &row.id)?.exists()
                && !takeover::is_marked(tx, &row.album_id)?
                && crate::publish::record::forget(tx, &row.id)? =>
        {
            Some(NewCopy {
                before: Sound::of_row(&row),
                after: Sound::of_file(item),
                track_id: row.id,
                album_id: row.album_id,
            })
        }
        _ => None,
    };
    let renamed = retagged_tags && new_copy.is_none();
    Ok(RereadOutcome {
        new_copy,
        renamed,
        reread_changed,
        first_hints,
        first_isrcs,
        isrcs,
    })
}

#[allow(clippy::too_many_arguments)]
fn sync_edition_credits_and_genres(
    tx: &Connection,
    track_id: &str,
    tag: &crate::tags::AudioTag,
    track_credits: &[artists::Credit],
    track_artist_ids: &[String],
    tag_revision: &str,
    now: f64,
    reread: &RereadOutcome,
) -> rusqlite::Result<(Option<String>, Option<String>)> {
    let edition = &tag.edition;
    let blank = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    tx.prepare_cached(crate::scan::sql::WRITE_EDITION_TAGS.text())?
        .execute(params![
            track_id,
            blank(&edition.media),
            blank(&edition.barcode),
            blank(&edition.catalog_number),
            blank(&edition.release_country),
            edition.total_discs,
            edition.release_date,
            track_total(edition),
            reread.isrcs,
        ])?;
    let relook = if reread.first_hints {
        tx.prepare_cached(crate::scan::sql::UNSETTLED_ALBUM_OF_TRACK.text())?
            .query_row(params![track_id], |row| row.get::<_, String>(0))
            .optional()?
    } else {
        None
    };
    let stuck = if reread.first_isrcs {
        tx.prepare_cached(crate::scan::sql::STUCK_ALBUM_OF_TRACK.text())?
            .query_row(params![track_id], |row| row.get::<_, String>(0))
            .optional()?
    } else {
        None
    };
    let rows_before = credit_rows(tx, CreditSide::Track, track_id)?;
    tx.prepare_cached(crate::scan::sql::DROP_TRACK_CREDITS.text())?
        .execute(params![track_id])?;
    let mut track_artist_rows = tx.prepare_cached(crate::scan::sql::WRITE_TRACK_CREDIT.text())?;
    for (position, (credit, id)) in track_credits.iter().zip(track_artist_ids).enumerate() {
        track_artist_rows.execute(params![
            track_id,
            position as i64,
            id,
            credit.credited_name,
            credit.join_phrase,
            credit.mbid,
        ])?;
    }
    let rows_after = credit_rows(tx, CreditSide::Track, track_id)?;
    if rows_after != rows_before {
        let album: String = tx
            .prepare_cached(crate::scan::sql::ALBUM_OF_TRACK.text())?
            .query_row(params![track_id], |row| row.get(0))?;
        mark_stale(tx, &album)?;
        record_moves(
            tx,
            CreditSide::Track,
            track_id,
            &rows_before,
            &rows_after,
            now,
        )?;
    }
    tx.prepare_cached(crate::scan::sql::DROP_LOCAL_GENRES.text())?
        .execute(params![track_id, GenreSource::Local])?;
    let genres: Vec<&String> = if tag.genres.is_empty() {
        tag.genre.iter().collect()
    } else {
        tag.genres.iter().collect()
    };
    let mut genre_rows = tx.prepare_cached(crate::scan::sql::WRITE_LOCAL_GENRE.text())?;
    for (position, genre) in genres
        .into_iter()
        .filter(|genre| !genre.trim().is_empty())
        .enumerate()
    {
        genre_rows.execute(params![
            track_id,
            position as i64,
            genre.trim(),
            fold_text(genre),
            tag_revision,
            GenreSource::Local,
        ])?;
    }
    Ok((relook, stuck))
}

/// Write one file's catalog rows.
pub(super) fn write_item(
    tx: &Connection,
    run_id: Option<&str>,
    item: &CommitIndexedItem,
    adopted: Option<&Adopted<'_>>,
    inferred_compilation: bool,
) -> rusqlite::Result<Written> {
    let tag = &item.tags.tag;
    let header = &item.tags.header;
    let now = item.tags_read_at;
    let mut resolved = resolve_item_tags(item, inferred_compilation);

    let track_credits = artists::credits(
        tx,
        &tag.artists,
        &tag.musicbrainz_artist_ids,
        tag.artists_listed,
        &resolved.track_artist,
        tag.artist_sort.as_deref(),
    )?;

    fn names_by<'a>(artist: &str, resolved: &'a ResolvedTags<'a>) -> AlbumNames<'a> {
        AlbumNames {
            release_mbid: resolved.release_mbid,
            from_tags: resolved.album_title_provenance == TagProvenance::Tag
                && resolved.album_artist_provenance == TagProvenance::Tag,
            directory: &resolved.directory,
            title_folded: fold_text(&resolved.album_title),
            artist_folded: fold_text(artist),
        }
    }
    let names = names_by(&resolved.album_artist, &resolved);
    let earlier_names: Vec<AlbumNames<'_>> = resolved
        .earlier_album_artists
        .iter()
        .map(|artist| names_by(artist, &resolved))
        .collect();

    let PathReconciliation {
        previous,
        replaced,
        continued,
    } = reconcile_track_at_path(tx, run_id, item, adopted, &names, &earlier_names, &resolved)?;

    let membership: Option<crate::scan::sql::TrackMembership> = match &previous {
        Some((id, _)) => tx
            .prepare_cached(crate::scan::sql::TRACK_MEMBERSHIP.text())?
            .query_row(params![id], crate::scan::sql::TrackMembership::read)
            .optional()?,
        None => None,
    };
    let locked = membership
        .as_ref()
        .is_some_and(|row| row.locked || row.album_grouping_locked);
    let legacy = membership
        .as_ref()
        .is_some_and(|row| row.membership_source == GroupingSource::LegacyImport);
    let (names, earlier_names) = if let Some(pos) = earlier_names.iter().position(|earlier| {
        membership
            .as_ref()
            .is_some_and(|row| row.album_artist_folded == earlier.artist_folded)
    }) {
        let mut list = earlier_names;
        let chosen = list.swap_remove(pos);
        (chosen, Vec::new())
    } else {
        (names, earlier_names)
    };
    let joined = adopted.and_then(|adopted| adopted.album_id);
    let (album_id, names) = match (&previous, locked, joined) {
        (_, _, Some(joined)) => (joined.to_owned(), names),
        (Some((_, album)), true, None) => (album.clone(), names),
        _ => {
            let (album_id, by_earlier) = resolve_album(
                tx,
                &names,
                &Place::new(
                    run_id,
                    &item.root_id,
                    &resolved.directory,
                    &names,
                    &album_folder(&item.relative_path),
                ),
                previous.as_ref().map(|(_, album)| album.as_str()),
                legacy,
                &earlier_names,
            )?;
            match by_earlier {
                Some(index) => {
                    let mut list = earlier_names;
                    (album_id, list.swap_remove(index))
                }
                None => (album_id, names),
            }
        }
    };
    let grouping_key = names.key();
    let matched_earlier = resolved
        .earlier_album_artists
        .iter()
        .copied()
        .find(|earlier| names.artist_folded == fold_text(earlier))
        .map(str::to_owned);
    if let Some(earlier) = matched_earlier {
        resolved.album_artist = earlier;
    }

    let album_credits = artists::credits(
        tx,
        &tag.album_artists,
        &tag.musicbrainz_album_artist_ids,
        tag.album_artists_listed,
        &resolved.album_artist,
        tag.album_artist_sort.as_deref(),
    )?;
    let locked_off_key = locked
        && run_id.is_some()
        && adopted.is_none()
        && !tx
            .prepare_cached(crate::scan::sql::ALBUM_HAS_GROUPING_KEY.text())?
            .query_row(params![album_id, grouping_key], |row| row.get::<_, bool>(0))?;
    let (album_artist_ids, track_artist_ids) = artists::resolve(
        tx,
        &album_credits,
        &track_credits,
        Own {
            run_id,
            track_id: previous.as_ref().map(|(id, _)| id.as_str()),
            album_id: &album_id,
        },
        now,
    )?;
    if !locked && joined.is_none() {
        write_album(
            tx,
            &album_id,
            item,
            &album_credits,
            &album_artist_ids,
            &AlbumRow {
                grouping_key: &grouping_key,
                album_title: &resolved.album_title,
                album_artist: &resolved.album_artist,
                raw_album: resolved.raw_album,
                year: resolved.year,
                now,
            },
        )?;
    }

    let track_id = allocate_track_id(tx, item, previous.as_ref(), adopted)?;
    let tag_revision = tag_revision(tag);
    let (track_id, stored_album) =
        upsert_track_row(tx, item, &track_id, &album_id, &resolved, &tag_revision)?;
    let reread = evaluate_reread_and_copy(
        tx,
        run_id,
        item,
        adopted,
        locked,
        continued,
        &stored_album,
        &resolved,
    )?;
    let (relook, stuck) = sync_edition_credits_and_genres(
        tx,
        &track_id,
        tag,
        &track_credits,
        &track_artist_ids,
        &tag_revision,
        now,
        &reread,
    )?;

    let moved_from = previous
        .map(|(_, album)| album)
        .filter(|album| *album != stored_album);
    if let Some(left) = &moved_from
        && let Some(run_id) = run_id
    {
        tx.prepare_cached(crate::scan::sql::RECORD_ALBUM_MOVE.text())?
            .execute(params![
                run_id,
                item.root_id,
                item.relative_path,
                track_id,
                left
            ])?;
    }
    let other_music = replaced.map(|row| OtherMusic {
        old_track_id: row.id,
        old_album_id: row.album_id,
        new_track_id: track_id.clone(),
        old_seconds: row.duration_seconds,
        new_seconds: header.duration_seconds,
    });
    Ok(Written {
        track_id,
        album_id: stored_album,
        moved_from,
        other_music,
        new_copy: reread.new_copy,
        locked_off_key,
        renamed: reread.renamed,
        reread_changed: reread.reread_changed,
        relook,
        stuck,
    })
}

/// The track id a file imported to `(root, relative path)` will get: the
/// row already at that path (a track whose file went missing) when
/// `reuse` allows it, else the stable id a scan would give a new path.
/// `None` when that stable id is taken by another row: the row at the
/// path when it is not reused, otherwise only a hash collision.
pub(crate) fn adoptable_track_id(
    conn: &Connection,
    root_id: &str,
    relative_path: &str,
    reuse: bool,
) -> rusqlite::Result<Option<String>> {
    let existing: Option<String> = conn
        .query_row(
            crate::scan::sql::TRACK_ID_AT_PATH.text(),
            params![root_id, relative_path],
            |row| row.get(0),
        )
        .optional()?;
    if reuse && existing.is_some() {
        return Ok(existing);
    }
    let stable = stable_id(&format!("track:{root_id}:{relative_path}"));
    let taken: bool = conn.query_row(
        crate::scan::sql::TRACK_EXISTS.text(),
        params![stable],
        |row| row.get(0),
    )?;
    Ok((!taken).then_some(stable))
}

/// The track row and album row an adopted file landed on.
pub(crate) struct AdoptedFile {
    pub track_id: String,
    pub album_id: String,
}

/// Index one file an import just published, inside the publisher's
/// catalog transaction: the same rows a scan writes for a new file, so
/// the next scan finds nothing to change. A new row takes the id the plan
/// pinned; a row still at the path keeps its own, which the caller
/// checks. A file with a joined album goes there, not where its tags
/// point. Returns the track id and the album id it landed on.
pub(crate) fn adopt_file(
    tx: &Connection,
    item: &CommitIndexedItem,
    adopted: &Adopted<'_>,
) -> rusqlite::Result<AdoptedFile> {
    let written = write_item(tx, None, item, Some(adopted), false)?;
    if let Some(old) = written.moved_from.as_deref() {
        crate::holdings::follow_moved_albums(tx, [(old, written.album_id.as_str())])?;
    }
    Ok(AdoptedFile {
        track_id: written.track_id,
        album_id: written.album_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_moved_by_recording_matches_uppercase_embedded_mbid() {
        let dir = droppedneedle_kernel::test_support::ScratchDir::new("moved-rec-upper").unwrap();
        let path = dir.path().join("app.db");
        droppedneedle_kernel::test_support::template::copy_to(&path).unwrap();
        let conn = rusqlite::Connection::open(&path).unwrap();

        let rec_upper = "55555555-5555-4555-8555-EEEEEEEEEEEE";
        conn.execute_batch(&format!(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, album_artist_name, album_artist_name_folded, grouping_source,
               created_at, updated_at)
               VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'ar1', 'Artist', 'artist',
                 'automatic', 1, 1);
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path,
               path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
               album_title, album_title_folded, album_artist_name, album_artist_name_folded,
               disc_number, track_number, duration_seconds, file_format, bit_rate, ingest_source,
               imported_at, membership_source, availability, embedded_recording_mbid)
               VALUES ('tr-gone', 'al1', 'r1', '/m/old.flac', 'old.flac', 'h1', 1, 0, 's1',
                 'Song', 'song', 'Album', 'album', 'Artist', 'artist', 1, 1, 200.0, 'flac', 0,
                 'scan', 1, 'automatic', 'missing', '{rec_upper}');"
        ))
        .unwrap();

        let rec_lower = rec_upper.to_ascii_lowercase();
        let key = TrackKey {
            recording_mbid: Some(&rec_lower),
            title_folded: "song",
            album_title_folded: "album",
            album_artist_folded: "artist",
            earlier_album_artist_folded: Some("artist"),
            disc_number: 1,
            track_number: 1,
            duration_seconds: Some(200.0),
        };
        assert_eq!(
            find_moved_track(&conn, "run-1", &key).unwrap(),
            Some(("tr-gone".to_owned(), "al1".to_owned()))
        );
    }
}
