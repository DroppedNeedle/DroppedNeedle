//! How many tracks of its edition each copy is missing, from what the
//! library holds: the Albums list's missing-tracks filter, and whether the
//! copy an ask would join holds its edition whole ([`judge_copy`], the held
//! door's proof).
//!
//! A copy's count is the album page's own: the files scored against the
//! one release as the page scores it (edition preferences only order
//! several releases), then the same plan ([`plan::build`] over the same
//! indexed files and stored placements, counted by
//! [`plan::EditionPlan::unowned`]). It differs only where the page would
//! ask MusicBrainz. It reads the release document on file at any age,
//! where the page fetches a stale one again, and it cannot resolve merged
//! recordings, so a copy with an unplaced file whose recording the release
//! does not list is left out rather than counted short.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension};

use super::{hand_match, plan, sql};
use crate::identify::evidence::{candidate_evidence, local_album};
use crate::identify::sqlite::album_facts_on;
use crate::identity::reads::{indexed_track_ids, stored_release};
use crate::matching::decide::{EditionPrefs, decide_overruling_ids};
use crate::matching::match_release;
use crate::matching::score::unknown_recordings;
use crate::reidentify::candidates::candidate;

/// A copy on an accepted edition, as the caller read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOnEdition {
    pub album_id: String,
    /// The edition's release.
    pub release_mbid: String,
    /// How many indexed files the copy holds.
    pub indexed_count: usize,
}

/// What a copy proves about its edition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyCoverage {
    /// Every audio track of the edition: nothing planned is missing.
    Complete,
    /// This many audio tracks of the edition are missing.
    Missing(usize),
    /// Nothing is proven either way: no accepted edition, no release
    /// document on file, an edition with no audio tracks, no file on an
    /// audio track, or a file the page would ask MusicBrainz about.
    Unknown,
}

/// An edition's release document as [`judge`] reads it: the release, its
/// audio track ids and all its track ids, lowercased.
type Edition = (
    crate::matching::model::Release,
    HashSet<String>,
    HashSet<String>,
);

/// The release document of `release_mbid` on file, as [`judge`] reads it.
fn edition(conn: &Connection, release_mbid: &str) -> rusqlite::Result<Option<Edition>> {
    Ok(stored_release(conn, release_mbid, 0.0)?.map(|release| {
        let videos = plan::video_discs(&release);
        let audio: HashSet<_> = release
            .tracks
            .iter()
            .filter(|track| !videos.contains(&track.disc))
            .map(|track| track.id.to_ascii_lowercase())
            .collect();
        let track_ids: HashSet<_> = release
            .tracks
            .iter()
            .map(|track| track.id.to_ascii_lowercase())
            .collect();
        (release, audio, track_ids)
    }))
}

/// Album `album_id`, the one copy an ask would join, judged against its
/// edition: `Complete` only on proof, as the held door needs it. A copy
/// counts only on an accepted edition (no match to review, no custom
/// edition) while the server holds it. No provider is called.
pub fn judge_copy(conn: &Connection, album_id: &str) -> rusqlite::Result<CopyCoverage> {
    let Some(copy) = conn
        .prepare_cached(sql::ACCEPTED_COPY.text())?
        .query_row(rusqlite::params![album_id], sql::AcceptedCopy::read)
        .optional()?
    else {
        return Ok(CopyCoverage::Unknown);
    };
    let Some(edition) = edition(conn, &copy.release_mbid)? else {
        return Ok(CopyCoverage::Unknown);
    };
    judge(
        conn,
        album_id,
        usize::try_from(copy.indexed_count).unwrap_or(0),
        &edition,
    )
}

/// The copies in `copies` missing tracks of their edition, by album id,
/// with how many: each copy [`judge`]d `Missing`. `copies` come in release
/// order, so copies of one edition share one parsed document.
pub fn unowned_by_copy(
    conn: &Connection,
    copies: Vec<CopyOnEdition>,
) -> rusqlite::Result<HashMap<String, usize>> {
    let mut current = None;
    let mut parsed = None;
    let mut missing = HashMap::new();
    for copy in copies {
        if current.as_ref() != Some(&copy.release_mbid) {
            parsed = edition(conn, &copy.release_mbid)?;
            current = Some(copy.release_mbid.clone());
        }
        let Some(parsed) = parsed.as_ref() else {
            continue;
        };
        if let CopyCoverage::Missing(count) =
            judge(conn, &copy.album_id, copy.indexed_count, parsed)?
        {
            missing.insert(copy.album_id, count);
        }
    }
    Ok(missing)
}

/// Album `album`, holding `indexed_count` indexed files, against its
/// edition: the album page's plan, counted by
/// [`plan::EditionPlan::unowned`].
fn judge(
    conn: &Connection,
    album: &str,
    indexed_count: usize,
    (release, audio, track_ids): &Edition,
) -> rusqlite::Result<CopyCoverage> {
    if audio.is_empty() {
        return Ok(CopyCoverage::Unknown);
    }
    let stored = hand_match::on_release(hand_match::stored_placements(conn, album)?, release);
    let placed: HashSet<_> = stored
        .iter()
        .map(|row| row.release_track_mbid.to_ascii_lowercase())
        .filter(|track| track_ids.contains(track))
        .collect();
    let held_audio = audio.intersection(&placed).count();
    if track_ids.len() == release.tracks.len() {
        if held_audio == audio.len() {
            return Ok(CopyCoverage::Complete);
        }
        // Every indexed file has a track of its own: the plan seats them
        // all and has no file left to place or pair, so its count is the
        // audio tracks they leave free.
        if placed.len() == indexed_count {
            return Ok(if held_audio == 0 {
                CopyCoverage::Unknown
            } else {
                CopyCoverage::Missing(audio.len() - held_audio)
            });
        }
    }

    let Some(facts) = album_facts_on(conn, album)? else {
        return Ok(CopyCoverage::Unknown);
    };
    let local = local_album(&facts, &HashMap::new());
    let releases = std::slice::from_ref(release);
    let aliases = HashMap::new();
    let mut matches = vec![match_release(&local, release, &aliases)];
    let tagged = local.tagged_release();
    decide_overruling_ids(
        &local,
        releases,
        &mut matches,
        &aliases,
        EditionPrefs {
            tagged: tagged.as_deref(),
            ..EditionPrefs::default()
        },
    );
    let matched = &matches[0];
    let candidate = candidate(
        &facts,
        release,
        matched,
        candidate_evidence(&local, release, matched),
        false,
    );
    let indexed = indexed_track_ids(conn, album)?;
    let (plan, _) = plan::build(
        &facts,
        release,
        &candidate,
        &indexed,
        &stored,
        (Some(&release.id), None),
    );
    if !plan
        .audio_tracks()
        .any(|track| track.local_track_id.is_some())
    {
        return Ok(CopyCoverage::Unknown);
    }
    let count = plan.unowned().count();
    if count == 0 {
        return Ok(CopyCoverage::Complete);
    }

    // A file the plan could not place whose recording the release does not
    // list may be one MusicBrainz merged into a track of it; the page would
    // ask, so the copy proves nothing.
    let unresolved = unknown_recordings(&local, releases);
    let uncertain = local.tracks.iter().any(|track| {
        track
            .recording_mbid
            .as_ref()
            .is_some_and(|id| unresolved.contains(id))
            && plan
                .files
                .iter()
                .any(|file| file.local_track_id == track.id && file.fate == plan::FileFate::Extra)
    });
    Ok(if uncertain {
        CopyCoverage::Unknown
    } else {
        CopyCoverage::Missing(count)
    })
}
