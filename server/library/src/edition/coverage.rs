//! How many tracks of its edition each copy is missing, from what the
//! library holds: the Albums list's missing-tracks filter.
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

use rusqlite::Connection;

use super::{hand_match, plan};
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

/// The copies in `copies` missing tracks of their edition, by album id,
/// with how many. A copy is left out when its release document is not on
/// file, its edition has no audio tracks, or no file of it sits on an
/// audio track. `copies` come in release order, so copies of one edition
/// share one parsed document. No provider is called.
pub fn unowned_by_copy(
    conn: &Connection,
    copies: Vec<CopyOnEdition>,
) -> rusqlite::Result<HashMap<String, usize>> {
    let mut current = None;
    let mut edition = None;
    let mut missing = HashMap::new();
    for copy in copies {
        let CopyOnEdition {
            album_id: album,
            release_mbid: mbid,
            indexed_count,
        } = copy;
        if current.as_ref() != Some(&mbid) {
            edition = stored_release(conn, &mbid, 0.0)?.map(|release| {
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
            });
            current = Some(mbid);
        }
        let Some((release, audio, track_ids)) = edition.as_ref() else {
            continue;
        };
        if audio.is_empty() {
            continue;
        }

        let stored = hand_match::on_release(hand_match::stored_placements(conn, &album)?, release);
        let placed: HashSet<_> = stored
            .iter()
            .map(|row| row.release_track_mbid.to_ascii_lowercase())
            .filter(|track| track_ids.contains(track))
            .collect();
        let held_audio = audio.intersection(&placed).count();
        if track_ids.len() == release.tracks.len() {
            if held_audio == audio.len() {
                continue;
            }
            // Every indexed file has a track of its own: the plan seats
            // them all and has no file left to place or pair, so its count
            // is the audio tracks they leave free.
            if placed.len() == indexed_count {
                if held_audio != 0 {
                    missing.insert(album, audio.len() - held_audio);
                }
                continue;
            }
        }

        let Some(facts) = album_facts_on(conn, &album)? else {
            continue;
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
        let indexed = indexed_track_ids(conn, &album)?;
        let (plan, _) = plan::build(
            &facts,
            release,
            &candidate,
            &indexed,
            &stored,
            (Some(&release.id), None),
        );
        let count = plan.unowned().count();
        if count == 0
            || !plan
                .audio_tracks()
                .any(|track| track.local_track_id.is_some())
        {
            continue;
        }

        // A file the plan could not place whose recording the release does
        // not list may be one MusicBrainz merged into a track of it; the
        // page would ask, so the copy is left out rather than counted short.
        let unresolved = unknown_recordings(&local, releases);
        let uncertain = local.tracks.iter().any(|track| {
            track
                .recording_mbid
                .as_ref()
                .is_some_and(|id| unresolved.contains(id))
                && plan.files.iter().any(|file| {
                    file.local_track_id == track.id && file.fate == plan::FileFate::Extra
                })
        });
        if !uncertain {
            missing.insert(album, count);
        }
    }
    Ok(missing)
}
