//! Read the current edition's unowned tracks from local evidence only.

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;

use super::{hand_match, plan};
use crate::identify::evidence::{candidate_evidence, local_album};
use crate::identify::sqlite::album_facts_on;
use crate::identity::reads::stored_release;
use crate::matching::decide::{EditionPrefs, decide_overruling_ids};
use crate::matching::match_release;
use crate::matching::score::unknown_recordings;
use crate::reidentify::candidates::candidate;

/// Count demonstrably unowned tracks for copies with a known edition. The
/// caller supplies their exact release IDs ordered by release so copies can
/// share one parsed document. No provider is called.
pub fn unowned_by_copy(
    conn: &Connection,
    copies: Vec<(String, String)>,
) -> rusqlite::Result<HashMap<String, usize>> {
    let mut current = None;
    let mut release = None;
    let mut missing = HashMap::new();
    for (album, mbid) in copies {
        if current.as_ref() != Some(&mbid) {
            release = stored_release(conn, &mbid, 0.0)?;
            current = Some(mbid);
        }
        let Some(release) = release
            .as_ref()
            .filter(|release| !release.tracks.is_empty())
        else {
            continue;
        };

        let stored = hand_match::on_release(hand_match::stored_placements(conn, &album)?, release);
        let placed: HashSet<_> = stored
            .iter()
            .map(|row| row.release_track_mbid.to_ascii_lowercase())
            .collect();
        if release
            .tracks
            .iter()
            .all(|track| placed.contains(&track.id.to_ascii_lowercase()))
        {
            continue;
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
        let indexed = facts
            .tracks
            .iter()
            .map(|track| track.local_track_id.clone())
            .collect::<Vec<_>>();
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

        // An unplaced file with an unresolved recording ID may fill the
        // gap once MusicBrainz resolves a merge. Leave that copy out until
        // the local evidence can account for the file.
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
