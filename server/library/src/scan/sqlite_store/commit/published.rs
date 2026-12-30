//! Inline refresh of track and album rows after a publish wrote tags.

use super::*;

/// Comparable projection of one credit row (`position`, `local_artist_id`,
/// `role`, `credited_name`, `join_phrase`, `artist_mbid`) for diffing child
/// artist credit tables without triggering redundant delete+insert churn.
type CreditDiffRow = (i64, String, String, Option<String>, String, Option<String>);

/// How `commit_bundle` updates `local_tracks`'s stat columns for one published
/// non-adopted track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishedStatAction {
    /// Advance `(file_size_bytes, file_mtime_ns, stat_revision,
    /// stat_revision_kind='exact')` to the placed file's exact stat.
    Set(crate::publish::paths::FileStat),
    /// Keep existing stat columns intact (clean manual tag edit whose new
    /// stat does not collide with the DB row).
    Keep,
    /// Clear `stat_revision = ''` and set `stat_revision_kind = 'exact'` so
    /// the next scan classifies the placed file as changed and stale loudness
    /// and sound rows stop serving immediately.
    Invalidate,
}

/// Album-level facts captured while refreshing one published track inline, used
/// after Pass 2 of `commit_bundle` to keep `local_albums.grouping_key` and
/// display metadata aligned with `local_tracks` without waiting for a scan.
pub(crate) struct PublishedAlbumTrack {
    pub album_id: String,
    pub track_id: String,
    pub grouping_key: String,
    pub album_title: String,
    pub album_title_folded: String,
    pub album_artist: String,
    pub album_artist_folded: String,
    pub raw_album: String,
    pub raw_album_artist: String,
    pub album_artist_sort: Option<String>,
    pub year: Option<i32>,
    pub original_release_date: Option<String>,
    pub genre: Option<String>,
    pub compilation: bool,
    pub album_artists: Vec<AudioArtistCredit>,
    pub musicbrainz_album_artist_ids: Vec<String>,
    pub album_artists_listed: bool,
}

/// Inline refresh of an existing track row inside `publish::commit_bundle`
/// after a tag-editing write. Updates `local_tracks` without touching
/// `local_album_id`, `availability`, `file_format`, or `bit_depth`, guards
/// `genre`/`genre_folded` so unguarded genre-artwork triggers stay silent on
/// non-genre edits, and diffs `local_track_edition_tags`, `local_track_artists`,
/// and `local_track_genres` before modifying them.
///
/// Returns `Ok(None)` when `track_id` is not in the catalog, or
/// `Ok(Some(PublishedAlbumTrack))` when the row was updated.
#[allow(clippy::too_many_arguments)]
pub(crate) fn refresh_published_track(
    tx: &Connection,
    track_id: &str,
    root_id: &str,
    relative_path: &str,
    file_path: &str,
    path_hash: &str,
    stat_action: PublishedStatAction,
    tag: &crate::tags::AudioTag,
    header: &crate::tags::HeaderInfo,
    now: f64,
) -> rusqlite::Result<Option<PublishedAlbumTrack>> {
    let mut resolved = resolve_tags_for_path(relative_path, tag, false);
    let membership: Option<crate::scan::sql::TrackMembership> = tx
        .prepare_cached(crate::scan::sql::TRACK_MEMBERSHIP.text())?
        .query_row(params![track_id], crate::scan::sql::TrackMembership::read)
        .optional()?;
    if let Some(earlier) = resolved
        .earlier_album_artists
        .iter()
        .copied()
        .find(|earlier| {
            membership
                .as_ref()
                .is_some_and(|row| row.album_artist_folded == fold_text(earlier))
        })
    {
        resolved.album_artist = earlier.to_owned();
    }
    let Some(album_id): Option<String> = tx
        .prepare_cached(crate::scan::sql::ALBUM_OF_TRACK.text())?
        .query_row(params![track_id], |row| row.get(0))
        .optional()?
    else {
        return Ok(None);
    };
    let tag_rev = tag_revision(tag);
    let tags_read_ms = crate::clock::ms(now);
    let track_artist_folded = fold_text(&resolved.track_artist);
    let album_title_folded = fold_text(&resolved.album_title);
    let album_artist_folded = fold_text(&resolved.album_artist);
    let raw_album_artist = tag.album_artist.as_deref().unwrap_or("").trim();

    let updated = match stat_action {
        PublishedStatAction::Set(stat) => {
            let stat_rev = exact_stat_revision(stat.size, stat.mtime_ns);
            tx.prepare_cached(crate::scan::sql::REFRESH_PUBLISHED_TRACK.text())?
                .execute(params![
                    track_id,
                    root_id,
                    relative_path,
                    file_path,
                    path_hash,
                    stat.size as i64,
                    stat.mtime_ns,
                    stat_rev,
                    tag_rev,
                    tags_read_ms,
                    resolved.title,
                    resolved.title_folded,
                    resolved.track_artist,
                    track_artist_folded,
                    resolved.album_title,
                    album_title_folded,
                    resolved.album_artist,
                    album_artist_folded,
                    resolved.raw_album,
                    raw_album_artist,
                    resolved.disc_number,
                    i64::from(resolved.track_number),
                    resolved.year,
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
                    header.duration_measured,
                    header.bitrate_kbps,
                    header.sample_rate,
                    header.channels,
                    tag.replaygain_track_gain,
                    tag.replaygain_album_gain,
                    tag.replaygain_track_peak,
                    tag.replaygain_album_peak,
                    resolved.title_provenance,
                    resolved.album_title_provenance,
                    resolved.album_artist_provenance,
                ])?
        }
        PublishedStatAction::Keep | PublishedStatAction::Invalidate => {
            let statement = if matches!(stat_action, PublishedStatAction::Invalidate) {
                crate::scan::sql::REFRESH_PUBLISHED_TRACK_INVALIDATE_STAT.text()
            } else {
                crate::scan::sql::REFRESH_PUBLISHED_TRACK_NO_STAT.text()
            };
            tx.prepare_cached(statement)?.execute(params![
                track_id,
                root_id,
                relative_path,
                file_path,
                path_hash,
                tag_rev,
                tags_read_ms,
                resolved.title,
                resolved.title_folded,
                resolved.track_artist,
                track_artist_folded,
                resolved.album_title,
                album_title_folded,
                resolved.album_artist,
                album_artist_folded,
                resolved.raw_album,
                raw_album_artist,
                resolved.disc_number,
                i64::from(resolved.track_number),
                resolved.year,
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
                header.duration_measured,
                header.bitrate_kbps,
                header.sample_rate,
                header.channels,
                tag.replaygain_track_gain,
                tag.replaygain_album_gain,
                tag.replaygain_track_peak,
                tag.replaygain_album_peak,
                resolved.title_provenance,
                resolved.album_title_provenance,
                resolved.album_artist_provenance,
            ])?
        }
    };
    if updated != 1 {
        return Ok(None);
    }

    // Guarded genre scalar update: executes 0 row writes (and 0 triggers) when
    // genre and genre_folded did not change.
    let genre_folded = tag.genre.as_deref().map(fold_text);
    tx.prepare_cached(crate::scan::sql::REFRESH_PUBLISHED_TRACK_GENRE.text())?
        .execute(params![track_id, tag.genre, genre_folded])?;

    // Diff `local_track_edition_tags`.
    let edition = &tag.edition;
    let blank = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let desired_edition = (
        blank(&edition.media),
        blank(&edition.barcode),
        blank(&edition.catalog_number),
        blank(&edition.release_country),
        edition.total_discs.map(i64::from),
        edition.release_date.clone(),
        Some(i64::from(track_total(edition))),
        Some(edition.isrcs.join(",")),
    );
    let existing_edition = tx
        .prepare_cached(crate::scan::sql::READ_EDITION_TAGS.text())?
        .query_row(params![track_id], |row| {
            let row = crate::scan::sql::EditionTagsRow::read(row)?;
            Ok((
                row.media,
                row.barcode,
                row.catalog_number,
                row.release_country,
                row.total_discs,
                row.release_date,
                row.total_tracks,
                row.isrcs,
            ))
        })
        .optional()?;
    if existing_edition.as_ref() != Some(&desired_edition) {
        tx.prepare_cached(crate::scan::sql::WRITE_EDITION_TAGS.text())?
            .execute(params![
                track_id,
                desired_edition.0,
                desired_edition.1,
                desired_edition.2,
                desired_edition.3,
                edition.total_discs,
                desired_edition.5,
                track_total(edition),
                desired_edition.7,
            ])?;
    }

    // Diff `local_track_artists`.
    let track_credits = artists::credits(
        tx,
        &tag.artists,
        &tag.musicbrainz_artist_ids,
        tag.artists_listed,
        &resolved.track_artist,
        tag.artist_sort.as_deref(),
    )?;
    let (_, track_artist_ids) = artists::resolve(
        tx,
        &[],
        &track_credits,
        Own {
            run_id: None,
            track_id: Some(track_id),
            album_id: &album_id,
        },
        now,
    )?;
    let desired_credits: Vec<CreditDiffRow> = track_credits
        .iter()
        .zip(&track_artist_ids)
        .enumerate()
        .map(|(position, (credit, id))| {
            (
                position as i64,
                id.clone(),
                "main".to_owned(),
                Some(credit.credited_name.clone()),
                credit.join_phrase.clone(),
                credit.mbid.clone(),
            )
        })
        .collect();
    let existing_credits: Vec<CreditDiffRow> = {
        let mut stmt = tx.prepare_cached(crate::scan::sql::READ_TRACK_CREDITS.text())?;
        stmt.query_map(params![track_id], |row| {
            let row = crate::scan::sql::TrackCreditRow::read(row)?;
            Ok((
                row.position,
                row.local_artist_id,
                row.role,
                row.credited_name,
                row.join_phrase,
                row.artist_mbid,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    if existing_credits != desired_credits {
        let rows_before = credit_rows(tx, CreditSide::Track, track_id)?;
        tx.prepare_cached(crate::scan::sql::DROP_TRACK_CREDITS.text())?
            .execute(params![track_id])?;
        let mut stmt = tx.prepare_cached(crate::scan::sql::WRITE_TRACK_CREDIT.text())?;
        for (position, (credit, id)) in track_credits.iter().zip(&track_artist_ids).enumerate() {
            stmt.execute(params![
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
            mark_stale(tx, &album_id)?;
            record_moves(
                tx,
                CreditSide::Track,
                track_id,
                &rows_before,
                &rows_after,
                now,
            )?;
        }
    }

    // Diff `local_track_genres` (local source only, respecting non-local rows).
    let existing_all_genres: Vec<(i64, String, String, GenreSource)> = {
        let mut stmt = tx.prepare_cached(crate::scan::sql::READ_TRACK_GENRES.text())?;
        stmt.query_map(params![track_id], |row| {
            let row = crate::scan::sql::TrackGenreRow::read(row)?;
            Ok((row.position, row.name, row.folded_name, row.source))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let mut occupied_folded: HashSet<String> = existing_all_genres
        .iter()
        .filter(|(_, _, _, source)| *source != GenreSource::Local)
        .map(|(_, _, folded, _)| folded.clone())
        .collect();
    let existing_local_genres: Vec<(i64, String, String)> = existing_all_genres
        .into_iter()
        .filter(|(_, _, _, source)| *source == GenreSource::Local)
        .map(|(pos, name, folded, _)| (pos, name, folded))
        .collect();
    let raw_genres: Vec<&String> = if tag.genres.is_empty() {
        tag.genre.iter().collect()
    } else {
        tag.genres.iter().collect()
    };
    let mut desired_local_genres: Vec<(i64, String, String)> = Vec::new();
    for (position, genre) in raw_genres
        .iter()
        .copied()
        .filter(|genre| !genre.trim().is_empty())
        .enumerate()
    {
        let trimmed = genre.trim();
        let folded = fold_text(genre);
        if occupied_folded.insert(folded.clone()) {
            desired_local_genres.push((position as i64, trimmed.to_owned(), folded));
        }
    }
    if existing_local_genres != desired_local_genres {
        tx.prepare_cached(crate::scan::sql::DROP_LOCAL_GENRES.text())?
            .execute(params![track_id, GenreSource::Local])?;
        let mut stmt = tx.prepare_cached(crate::scan::sql::WRITE_LOCAL_GENRE.text())?;
        for (position, genre) in raw_genres
            .into_iter()
            .filter(|genre| !genre.trim().is_empty())
            .enumerate()
        {
            stmt.execute(params![
                track_id,
                position as i64,
                genre.trim(),
                fold_text(genre),
                tag_rev,
                GenreSource::Local,
            ])?;
        }
    }

    let from_tags = resolved.album_title_provenance == TagProvenance::Tag
        && resolved.album_artist_provenance == TagProvenance::Tag;
    let grouping_key = album_grouping_key(
        resolved.release_mbid,
        from_tags,
        &resolved.directory,
        &album_title_folded,
        &album_artist_folded,
    );

    Ok(Some(PublishedAlbumTrack {
        album_id,
        track_id: track_id.to_owned(),
        grouping_key,
        album_title: resolved.album_title,
        album_title_folded,
        album_artist: resolved.album_artist,
        album_artist_folded,
        raw_album: resolved.raw_album.to_owned(),
        raw_album_artist: raw_album_artist.to_owned(),
        album_artist_sort: tag.album_artist_sort.clone(),
        year: resolved.year,
        original_release_date: tag.original_release_date.clone(),
        genre: tag.genre.clone(),
        compilation: tag.compilation,
        album_artists: tag.album_artists.clone(),
        musicbrainz_album_artist_ids: tag.musicbrainz_album_artist_ids.clone(),
        album_artists_listed: tag.album_artists_listed,
    }))
}

/// Keep `local_albums` (`grouping_key`, title/artist/year, and `local_album_artists`)
/// aligned with inline-refreshed tracks when a `from_match` bundle updates all
/// indexed tracks of an unlocked automatic album to a shared grouping key.
/// Skips retired, locked, manual, and no-op refreshes so no extra triggers fire
/// when album-level fields did not change. When an unlocked automatic album
/// cannot sync inline (`other_indexed > 0` or tracks disagree on `grouping_key`)
/// and any refreshed track shifted `grouping_key` away from the album,
/// invalidates `local_tracks.stat_revision` on those tracks so the next scan
/// reconciles the album together without splitting.
pub(crate) fn sync_published_album_groupings(
    tx: &Connection,
    refreshed: &[PublishedAlbumTrack],
    now: f64,
) -> rusqlite::Result<()> {
    if refreshed.is_empty() {
        return Ok(());
    }
    let mut by_album: std::collections::BTreeMap<&str, Vec<&PublishedAlbumTrack>> =
        std::collections::BTreeMap::new();
    for track in refreshed {
        by_album
            .entry(track.album_id.as_str())
            .or_default()
            .push(track);
    }
    for (album_id, tracks) in by_album {
        let Some(first) = tracks.first() else {
            continue;
        };
        let Some(current) = tx
            .prepare_cached(crate::scan::sql::READ_ALBUM_FOR_PUBLISH_SYNC.text())?
            .query_row(
                params![album_id],
                crate::scan::sql::AlbumPublishSyncRow::read,
            )
            .optional()?
        else {
            continue;
        };
        if current.retired_into_album_id.is_some()
            || current.grouping_locked
            || current.grouping_source == GroupingSource::Manual
        {
            continue;
        }
        let all_agree = tracks
            .iter()
            .all(|track| track.grouping_key == first.grouping_key);
        let other_indexed: i64 = if all_agree {
            let track_ids_json = serde_json::to_string(
                &tracks
                    .iter()
                    .map(|track| track.track_id.as_str())
                    .collect::<Vec<_>>(),
            )
            .unwrap_or_else(|_| "[]".to_owned());
            tx.prepare_cached(crate::scan::sql::COUNT_OTHER_INDEXED_ALBUM_TRACKS.text())?
                .query_row(params![album_id, track_ids_json], |row| row.get(0))?
        } else {
            1
        };
        if !all_agree || other_indexed > 0 {
            if tracks
                .iter()
                .any(|track| track.grouping_key != current.grouping_key)
            {
                let mut invalidate =
                    tx.prepare_cached(crate::scan::sql::INVALIDATE_PUBLISHED_TRACK_STAT.text())?;
                for track in &tracks {
                    invalidate.execute(params![track.track_id])?;
                }
            }
            continue;
        }

        let album_credits = artists::credits(
            tx,
            &first.album_artists,
            &first.musicbrainz_album_artist_ids,
            first.album_artists_listed,
            &first.album_artist,
            first.album_artist_sort.as_deref(),
        )?;
        let (album_artist_ids, _) = artists::resolve(
            tx,
            &album_credits,
            &[],
            Own {
                run_id: None,
                track_id: None,
                album_id,
            },
            now,
        )?;
        let primary_artist = album_artist_ids
            .first()
            .cloned()
            .unwrap_or_else(|| UNKNOWN_ARTIST_ID.to_owned());

        let effective_year = first.year.or(current.year);
        let effective_orig_date = first
            .original_release_date
            .as_deref()
            .or(current.original_release_date.as_deref());
        let effective_genre = first.genre.as_deref().or(current.primary_genre.as_deref());
        let album_row_changed = current.grouping_key != first.grouping_key
            || current.title != first.album_title
            || current.album_artist_name.as_deref() != Some(first.album_artist.as_str())
            || current.tag_album_title.as_deref() != Some(first.raw_album.as_str())
            || current.tag_album_artist_name.as_deref() != Some(first.raw_album_artist.as_str())
            || current.album_artist_id.as_deref() != Some(primary_artist.as_str())
            || current.album_artist_sort_name != first.album_artist_sort
            || current.year != effective_year
            || current.original_release_date.as_deref() != effective_orig_date
            || current.primary_genre.as_deref() != effective_genre
            || current.is_compilation != first.compilation;
        if album_row_changed {
            tx.prepare_cached(crate::scan::sql::SYNC_PUBLISHED_ALBUM.text())?
                .execute(params![
                    album_id,
                    first.grouping_key,
                    first.album_title,
                    first.album_title_folded,
                    first.album_artist,
                    first.album_artist_folded,
                    first.raw_album,
                    first.raw_album_artist,
                    primary_artist,
                    first.album_artist_sort,
                    first.year,
                    first.original_release_date,
                    first.genre,
                    first.compilation,
                    crate::clock::ms(now),
                ])?;
        }

        let desired_album_credits: Vec<CreditDiffRow> = album_credits
            .iter()
            .zip(&album_artist_ids)
            .enumerate()
            .map(|(position, (credit, id))| {
                (
                    position as i64,
                    id.clone(),
                    "main".to_owned(),
                    Some(credit.credited_name.clone()),
                    credit.join_phrase.clone(),
                    credit.mbid.clone(),
                )
            })
            .collect();
        let existing_album_credits: Vec<CreditDiffRow> = {
            let mut stmt = tx.prepare_cached(crate::scan::sql::READ_ALBUM_CREDITS.text())?;
            stmt.query_map(params![album_id], |row| {
                let row = crate::scan::sql::AlbumCreditRow::read(row)?;
                Ok((
                    row.position,
                    row.local_artist_id,
                    row.role,
                    row.credited_name,
                    row.join_phrase,
                    row.artist_mbid,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?
        };
        if existing_album_credits != desired_album_credits {
            let rows_before = credit_rows(tx, CreditSide::Album, album_id)?;
            let mut stmt = tx.prepare_cached(crate::scan::sql::WRITE_ALBUM_CREDIT.text())?;
            let mut written = 0i64;
            for (position, (credit, id)) in album_credits.iter().zip(&album_artist_ids).enumerate()
            {
                stmt.execute(params![
                    album_id,
                    position as i64,
                    id,
                    credit.credited_name,
                    credit.join_phrase,
                    credit.mbid,
                ])?;
                written += 1;
            }
            tx.prepare_cached(crate::scan::sql::DROP_ALBUM_CREDITS_FROM.text())?
                .execute(params![album_id, written])?;
            let rows_after = credit_rows(tx, CreditSide::Album, album_id)?;
            if rows_after != rows_before {
                mark_stale(tx, album_id)?;
                record_moves(
                    tx,
                    CreditSide::Album,
                    album_id,
                    &rows_before,
                    &rows_after,
                    now,
                )?;
            }
        }
    }
    Ok(())
}
