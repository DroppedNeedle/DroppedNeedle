//! Search review: what the automatic downloader does with a search's
//! candidates before it grabs one.
//!
//! The worker searches every source for
//! the album, ranks the results the way a manual search does, and then:
//! takes the first recommended candidate in source order (the album looks
//! complete and in an accepted quality), or, when nothing is recommended,
//! parks the download on that search and waits for its owner to pick one
//! or turn them all down. The setting can also park every album, or turn
//! the look off so the worker grabs its best guess as before.

use std::collections::{BTreeSet, HashMap};

use droppedneedle_providers::RequestPriority;

use super::candidates::{Candidate, CandidateNoteCode, CandidateTier};
use crate::downloads::plan::ExpectedTrack;
use crate::downloads::source_tag::SourceTag;
use crate::edition::EditionMode;
use crate::target::Targets;

/// Cached edition tracklists checked before spending network budget.
pub const MAX_CACHED_EDITION_CHECKS: usize = 12;

/// Tracklists read over MusicBrainz for other editions of an album, at most,
/// whatever they answer.
pub const MAX_EDITION_READS: usize = 4;

/// A Soulseek folder or Deezer album recommended for another edition of the album.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fitted {
    /// Its place among the candidates after re-ranking and re-numbering.
    pub index: usize,
    /// The edition it holds whole.
    pub release_mbid: String,
    /// That edition's audio tracks.
    pub tracks: usize,
}

/// `download_policy.search_review`: wait for a pick on every album.
pub const ALWAYS: &str = "always";
/// `download_policy.search_review`: never wait, grab the best guess.
pub const OFF: &str = "off";

/// When the automatic downloader waits for a person to pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewMode {
    /// Never: each source grabs its own best guess.
    Off,
    /// Only when no candidate is recommended.
    #[default]
    WhenUnsure,
    /// Always.
    Always,
}

impl ReviewMode {
    /// The mode for a stored setting; anything unknown reads as the
    /// default.
    pub fn from_setting(value: &str) -> Self {
        match value {
            OFF => Self::Off,
            ALWAYS => Self::Always,
            _ => Self::WhenUnsure,
        }
    }
}

/// What to do with one search's candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Download the candidate at this index.
    Take(usize),
    /// Wait for a person to pick.
    Park,
    /// Nothing was found; the normal search reports why.
    Nothing,
}

/// Judge the candidates, listed source by source in try order with each
/// source's best first. The first recommended one wins, so an earlier
/// source's good copy beats a later source's.
/// Candidates outside the download settings, or larger than their album can
/// be, count for nothing: when only those were found, the download searches
/// as usual rather than waiting for a person. So do folders that hold none of
/// the release's tracks: a pick between copies of other albums is no choice
/// worth asking for.
pub fn verdict(mode: ReviewMode, candidates: &[Candidate]) -> Verdict {
    if candidates
        .iter()
        .all(|candidate| candidate.is_refused() || candidate.holds_nothing())
    {
        return Verdict::Nothing;
    }
    if mode == ReviewMode::WhenUnsure
        && let Some(index) = candidates
            .iter()
            .position(|candidate| candidate.view.tier == CandidateTier::Recommended)
    {
        return Verdict::Take(index);
    }
    Verdict::Park
}

struct BestEditionFit {
    best_quality: usize,
    minor_drift: bool,
    best_pos: usize,
    release_mbid: String,
    tracks: usize,
    fitted: Vec<(usize, usize, Candidate)>,
}

fn score_edition(
    candidates: &[Candidate],
    unfit_positions: &[usize],
    release_mbid: String,
    tracklist: &[ExpectedTrack],
) -> Option<BestEditionFit> {
    let mut fitted: Vec<(usize, usize, Candidate)> = Vec::new();
    let mut best_key: Option<(usize, bool, usize)> = None;
    for &pos in unfit_positions {
        let mut clone = candidates[pos].clone();
        if let Some(quality) = clone.fit_edition(tracklist, EditionMode::AnyOfGroup) {
            let minor_drift = clone.view.note.code == CandidateNoteCode::MinorLengthDrift;
            let key = (quality, minor_drift, pos);
            if best_key.is_none_or(|current| key < current) {
                best_key = Some(key);
            }
            fitted.push((pos, quality, clone));
        }
    }
    let (best_quality, minor_drift, best_pos) = best_key?;
    Some(BestEditionFit {
        best_quality,
        minor_drift,
        best_pos,
        release_mbid,
        tracks: tracklist.len(),
        fitted,
    })
}

/// For an album whose edition is `AnyOfGroup` and that no candidate fits:
/// look for a Soulseek folder or Deezer album that holds another edition of
/// the album whole. Checks cached tracklists first (0 MB calls, up to
/// `MAX_CACHED_EDITION_CHECKS`), then up to `MAX_EDITION_READS`
/// preference-sorted uncached editions, scoring clones across editions to
/// prefer the best quality step and early-exiting on top recipe quality
/// (`quality == 0`). Re-sorts any matched source group and re-numbers
/// `candidate_index` sequentially when a winning edition is found.
pub async fn fit_other_edition(
    targets: &Targets,
    release_group_mbid: &str,
    edition_mode: EditionMode,
    exclude_release: impl Fn(&str) -> bool,
    priority: RequestPriority,
    candidates: &mut [Candidate],
) -> Option<Fitted> {
    let group = release_group_mbid.trim();
    if edition_mode != EditionMode::AnyOfGroup
        || group.is_empty()
        || candidates
            .iter()
            .any(|candidate| candidate.view.tier == CandidateTier::Recommended)
    {
        return None;
    }
    let unfit_positions: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| candidate.unfit_for_its_edition())
        .map(|(pos, _)| pos)
        .collect();
    let counts: BTreeSet<usize> = unfit_positions
        .iter()
        .map(|&pos| candidates[pos].listed_audio())
        .filter(|count| *count > 0)
        .collect();
    if counts.is_empty() {
        return None;
    }
    let editions = match targets.group_editions_at(group, priority).await {
        Ok(editions) => editions,
        Err(error) => {
            tracing::info!(
                release_group_mbid = %group,
                %error,
                "search review: the album's editions could not be read; no other edition tried"
            );
            return None;
        }
    };
    let matching_editions: Vec<(String, usize)> = editions
        .into_iter()
        .filter(|(release, count)| {
            *count > 0 && counts.contains(count) && !exclude_release(release)
        })
        .collect();
    if matching_editions.is_empty() {
        return None;
    }

    let mut cached_editions: Vec<(String, Vec<ExpectedTrack>)> = Vec::new();
    let mut uncached_ids: Vec<String> = Vec::new();
    for (release, _) in matching_editions {
        if cached_editions.len() == MAX_CACHED_EDITION_CHECKS
            && uncached_ids.len() == MAX_EDITION_READS
        {
            break;
        }
        if let Some(tracklist) = targets.cached_catalog_tracklist(&release).await {
            if !tracklist.is_empty() && cached_editions.len() < MAX_CACHED_EDITION_CHECKS {
                cached_editions.push((release, tracklist));
            }
        } else if uncached_ids.len() < MAX_EDITION_READS {
            uncached_ids.push(release);
        }
    }

    fn pick_better(best: &mut Option<BestEditionFit>, fit: BestEditionFit) {
        let better = match best {
            None => true,
            Some(current) => {
                (fit.best_quality, fit.minor_drift, fit.best_pos)
                    < (current.best_quality, current.minor_drift, current.best_pos)
            }
        };
        if better {
            *best = Some(fit);
        }
    }

    let mut best: Option<BestEditionFit> = None;

    for (release, tracklist) in cached_editions {
        if let Some(fit) = score_edition(candidates, &unfit_positions, release, &tracklist) {
            pick_better(&mut best, fit);
            if best
                .as_ref()
                .is_some_and(|b| b.best_quality == 0 && !b.minor_drift)
            {
                break;
            }
        }
    }

    if !best.as_ref().is_some_and(|b| b.best_quality == 0) {
        for release in uncached_ids {
            let tracklist = match targets.catalog_tracklist_at(&release, priority).await {
                Ok(Some(tracklist)) if !tracklist.is_empty() => tracklist,
                Ok(_) => continue,
                Err(error) => {
                    tracing::info!(
                        release_group_mbid = %group,
                        release_mbid = %release,
                        %error,
                        "search review: another edition's tracklist could not be read; no further edition tried"
                    );
                    break;
                }
            };
            if let Some(fit) = score_edition(candidates, &unfit_positions, release, &tracklist) {
                pick_better(&mut best, fit);
                if best.as_ref().is_some_and(|b| b.best_quality == 0) {
                    break;
                }
            }
        }
    }

    let winner = best?;
    let mut quality_by_pos: HashMap<usize, usize> = HashMap::with_capacity(winner.fitted.len());
    for (pos, quality, fitted_candidate) in winner.fitted {
        candidates[pos] = fitted_candidate;
        quality_by_pos.insert(pos, quality);
    }

    for tag in [SourceTag::Soulseek, SourceTag::Deezer] {
        let Some(start) = candidates
            .iter()
            .position(|candidate| tag == candidate.view.source)
        else {
            continue;
        };
        let end = start
            + candidates[start..]
                .iter()
                .take_while(|candidate| tag == candidate.view.source)
                .count();
        if !(start..end).any(|pos| quality_by_pos.contains_key(&pos)) {
            continue;
        }
        let mut ranked: Vec<((u8, usize, bool, usize), Candidate)> = (start..end)
            .map(|pos| {
                let candidate = candidates[pos].clone();
                let key = match quality_by_pos.get(&pos) {
                    Some(&quality) => (
                        0u8,
                        quality,
                        candidate.view.note.code == CandidateNoteCode::MinorLengthDrift,
                        pos,
                    ),
                    None => (1u8, usize::MAX, false, pos),
                };
                (key, candidate)
            })
            .collect();
        ranked.sort_by_key(|(key, _)| *key);
        for (slot, (_, candidate)) in candidates[start..end].iter_mut().zip(ranked) {
            *slot = candidate;
        }
    }

    for (index, candidate) in candidates.iter_mut().enumerate() {
        candidate.view.candidate_index = index;
    }

    let first_recommended = candidates
        .iter()
        .position(|candidate| candidate.view.tier == CandidateTier::Recommended)
        .unwrap_or(0);

    tracing::info!(
        release_group_mbid = %group,
        release_mbid = %winner.release_mbid,
        "search review: a candidate holds another edition of the album whole"
    );
    Some(Fitted {
        index: first_recommended,
        release_mbid: winner.release_mbid,
        tracks: winner.tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::downloads::plan::ExpectedTrack;
    use crate::slskd::folders::{RankRequest, rank_listing};
    use crate::slskd::{DownloadPolicy, SearchResult};

    fn hit(user: &str, name: &str, seconds: f64) -> SearchResult {
        SearchResult {
            username: user.to_owned(),
            filename: format!("Music\\Album\\{name}"),
            parent_directory: String::new(),
            size: 1,
            extension: "flac".to_owned(),
            bitrate: None,
            bit_depth: Some(16),
            sample_rate: Some(44_100),
            duration: Some(seconds),
            has_free_slot: true,
            upload_speed: 1,
            queue_length: 0,
        }
    }

    fn track(number: i64, title: &str, seconds: f64) -> ExpectedTrack {
        ExpectedTrack {
            track_number: number,
            disc_number: 1,
            duration_seconds: Some(seconds),
            recording_mbid: None,
            title: Some(title.to_owned()),
            release_track_mbid: None,
            isrcs: Vec::new(),
        }
    }

    fn candidates(hits: &[SearchResult]) -> Vec<Candidate> {
        let tracklist = vec![track(1, "Alpha", 200.0), track(2, "Beta", 210.0)];
        let no_cooldown = std::collections::HashSet::new();
        let request = RankRequest {
            tracklist: &tracklist,
            wanted: &[],
            single_track: false,
            artist_name: "Artist",
            album_title: "Album",
            edition_mode: EditionMode::Pinned,
            cooled_down_peers: &no_cooldown,
            held_tier: None,
        };
        rank_listing(hits, request, &DownloadPolicy::default())
            .into_iter()
            .map(Candidate::from_folder)
            .collect()
    }

    /// Folders that hold none of the release's tracks leave nothing to review,
    /// whatever the review mode.
    #[test]
    fn folders_holding_no_track_do_not_wait_for_a_pick() {
        let only_strangers = candidates(&[hit("stranger", "Unrelated Song.flac", 500.0)]);
        assert!(only_strangers[0].holds_nothing());
        for mode in [ReviewMode::WhenUnsure, ReviewMode::Always, ReviewMode::Off] {
            assert_eq!(verdict(mode, &only_strangers), Verdict::Nothing, "{mode:?}");
        }
    }
}
