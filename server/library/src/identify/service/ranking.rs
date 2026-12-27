//! Candidate recall, background document/artist passes, and edition ranking.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::Lane;
use droppedneedle_providers::RequestPriority;

use super::{DocumentPass, IdentifyService, lock};
use crate::edition_prefs::Preferences;
use crate::identify::evidence::{candidate_evidence, edition_ids, local_album, named_group};
use crate::identify::models::{
    AlbumIdentity, CandidateEvidence, DecisionSource, IdentificationOutcome, LocalAlbumFacts,
    RecallResult,
};
use crate::identify::providers::{Scored, TAGGED_RELEASE_UNREADABLE};
use crate::identify::sources::ReleaseAnswer;
use crate::identify::stores::{StoreError, keep_releases};
use crate::matching::decide::{
    EDITION_COHORT, IdStance, candidate_order, eligible, hint_misses, id_stance, named_in_tie,
};
use crate::matching::score::heard_on_candidates;
use crate::matching::{
    EditionHints, EditionPrefs, LocalAlbum, Release, ReleaseMatch, ReviewReason, Verdict,
    decide_overruling_ids, match_release,
};

impl IdentifyService {
    /// Recall candidates for one album outside the queue: every release
    /// the usual recall finds, or only `exact_release` when an
    /// administrator named one. MusicBrainz is asked at the caller's
    /// `priority`. Fetched documents stay on file, as for a queued
    /// attempt, written on the caller's lane.
    pub async fn recall(
        &self,
        facts: &LocalAlbumFacts,
        exact_release: Option<&str>,
        lane: Lane,
        priority: RequestPriority,
    ) -> Result<RecallResult, StoreError> {
        let outcome = match exact_release {
            Some(mbid) => {
                self.deps
                    .providers
                    .recall_release(facts, mbid, priority)
                    .await
            }
            None => {
                let current = self.deps.store.album_identity(&facts.local_album_id)?;
                let named = named_group(facts, current.as_ref());
                self.deps
                    .providers
                    .recall_candidates(facts, named.as_deref(), priority)
                    .await
            }
        };
        if !outcome.result.provider_deferred {
            keep_releases(&self.deps.store, outcome.result.releases.clone(), lane).await?;
        }
        Ok(outcome.result)
    }

    /// Ask MusicBrainz about up to `limit` artist ids waiting for an
    /// answer, newest first, and write each answer in its own transaction.
    /// A lookup that gets no answer stops the batch and holds lookups back
    /// for the `Retry-After` it gave, else 5 minutes doubling to an hour,
    /// each with up to 20% more; that id is asked last in the next batch,
    /// so it does not hold up the others. Returns how many ids were
    /// answered. An answer that cannot be written holds lookups back too,
    /// and only a written answer ends a hold.
    pub async fn resolve_merged_artist_ids(&self, limit: usize) -> Result<usize, StoreError> {
        if lock(&self.artist_hold).held() {
            return Ok(0);
        }
        let mut answered = 0;
        let mut pending = self.deps.store.pending_artist_ids(limit)?;
        let stuck = lock(&self.artist_hold).stuck.clone();
        if let Some(stuck) = stuck
            && let Some(at) = pending.iter().position(|mbid| *mbid == stuck)
        {
            let id = pending.remove(at);
            pending.push(id);
        }
        for mbid in pending {
            match self.deps.providers.canonical_artist(&mbid).await {
                Ok(answer) => {
                    if let Err(error) = self.deps.store.answer_artist_id(&mbid, &answer) {
                        lock(&self.artist_hold).hold(None);
                        return Err(error);
                    }
                    lock(&self.artist_hold).clear();
                    answered += 1;
                }
                Err(unanswered) => {
                    let mut hold = lock(&self.artist_hold);
                    hold.hold(unanswered.retry_after_secs);
                    hold.stuck = Some(mbid.clone());
                    drop(hold);
                    tracing::debug!(
                        artist_mbid = mbid,
                        error = unanswered.error.0,
                        "MusicBrainz could not answer about an artist id; lookups wait"
                    );
                    break;
                }
            }
        }
        Ok(answered)
    }

    /// Fetch up to `limit` release documents that albums with an accepted
    /// match wait for (an upgrade carries matches but no documents), the
    /// longest wait first, and keep each one, which sends its albums
    /// through the next artist link sweep. A release MusicBrainz does not
    /// have, or refuses in a way asking again will not change, is recorded
    /// on its albums so it is not asked for again, and the pass goes on; an
    /// album whose release is gone is offered for identification again. A
    /// lookup that gets no answer stops the pass and holds these lookups
    /// back the way artist id lookups are held. A busy database stops the
    /// pass and the next one tries again.
    pub async fn fetch_waiting_documents(&self, limit: usize) -> Result<DocumentPass, StoreError> {
        let mut pass = DocumentPass::default();
        if lock(&self.document_hold).held() {
            return Ok(pass);
        }
        let waiting = match self.deps.store.releases_waiting_for_documents(limit) {
            Ok(waiting) => waiting,
            Err(StoreError::Busy(_)) => return Ok(pass),
            Err(error) => return Err(error),
        };
        for mbid in waiting {
            match self.deps.providers.release_document(&mbid).await {
                Ok(answer) => {
                    lock(&self.document_hold).clear();
                    let kept = match answer {
                        ReleaseAnswer::Found(release) => {
                            keep_releases(&self.deps.store, vec![*release], Lane::Background)
                                .await
                                .map(|()| pass.fetched += 1)
                        }
                        ReleaseAnswer::Missing => self
                            .deps
                            .store
                            .release_not_found(&mbid)
                            .map(|_| pass.not_found += 1),
                        ReleaseAnswer::Refused(reason) => {
                            tracing::info!(
                                release_mbid = mbid,
                                reason,
                                "MusicBrainz refused a release document; its albums stop asking"
                            );
                            self.deps
                                .store
                                .release_refused(&mbid)
                                .map(|_| pass.refused += 1)
                        }
                    };
                    match kept {
                        Ok(()) => {}
                        Err(StoreError::Busy(_)) => return Ok(pass),
                        Err(error) => {
                            lock(&self.document_hold).hold(None);
                            return Err(error);
                        }
                    }
                }
                Err(unanswered) => {
                    lock(&self.document_hold).hold(unanswered.retry_after_secs);
                    tracing::debug!(
                        release_mbid = mbid,
                        error = unanswered.error.0,
                        "MusicBrainz could not answer about a release; document lookups wait"
                    );
                    break;
                }
            }
        }
        Ok(pass)
    }

    /// Score every recalled release and decide, the way a queued attempt
    /// does, weighing what the album already holds, without sealing
    /// anything. `None` while the edition preferences or the album's
    /// identity do not read.
    pub fn rank(&self, facts: &LocalAlbumFacts, recall: &RecallResult) -> Option<Ranking> {
        let preferences = self.preferences()?;
        let held = self
            .deps
            .store
            .album_identity(&facts.local_album_id)
            .and_then(|current| {
                self.held(
                    &facts.local_album_id,
                    current.as_ref(),
                    recall.provider_deferred,
                )
            });
        let held = match held {
            Ok(held) => held,
            Err(error) => {
                tracing::warn!(
                    %error,
                    album = facts.local_album_id,
                    "album identity unreadable; candidates not ranked"
                );
                return None;
            }
        };
        let siblings = if recall.releases.len() > 1 {
            let groups = sibling_groups(&recall.releases, recall.named_group.as_deref());
            match self
                .deps
                .store
                .sibling_copies(&facts.local_album_id, &groups)
            {
                Ok(siblings) => siblings,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        album = facts.local_album_id,
                        "sibling copies unreadable; candidates not ranked"
                    );
                    return None;
                }
            }
        } else {
            Vec::new()
        };
        let (ranking, _) = self.ranked(
            facts,
            recall,
            Scored::default(),
            &held,
            &preferences,
            &siblings,
        );
        Some(ranking)
    }

    /// What the album already holds that a pass weighs: its edition (none
    /// when recall was deferred), the group of an automatic guess sealed
    /// because the files named another group, and whether it may move to
    /// the edition its files' barcode or catalog number names.
    pub(super) fn held(
        &self,
        album: &str,
        current: Option<&AlbumIdentity>,
        deferred: bool,
    ) -> Result<Held, StoreError> {
        let release = current
            .and_then(|row| row.release_mbid.clone())
            .filter(|_| !deferred);
        // A guess sealed because the files named another group stays a
        // guess while nothing names a group.
        let doubted_group = match current {
            Some(row) if row.decision_source == DecisionSource::Automatic => self
                .deps
                .store
                .match_flag(album)?
                .filter(|flag| flag.reason_code == NAMED_GROUP_DIFFERS)
                .and(row.release_group_mbid.clone()),
            _ => None,
        };
        // An administrator who undid an automatic edition of the album's
        // group got the edition they wanted back: it is not moved again.
        let may_move = match current {
            Some(row) if release.is_some() => match row.release_group_mbid.as_deref() {
                Some(group) => !self.deps.store.edition_change_undone(album, group)?,
                None => false,
            },
            _ => false,
        };
        Ok(Held {
            release,
            doubted_group,
            may_move,
        })
    }

    /// The edition preferences now, `None` while the saved ones do not
    /// read.
    pub(super) fn preferences(&self) -> Option<Preferences> {
        self.deps.preferences.current()
    }

    /// Score every recalled release and decide; a release recall already
    /// scored with the same inputs keeps that match. Candidates come back
    /// chosen edition first, then by distance and edition order (see
    /// `candidate_order`), so of two equally close guesses the one the
    /// files complete comes first. `held.release` is the edition the album
    /// already has: it stays unless another edition of its group fits the
    /// files better by more than the edition cohort, or is confirmed as the
    /// edition the files' barcode or catalog number names (see
    /// [`moves_to_named_edition`]).
    pub(super) fn ranked(
        &self,
        facts: &LocalAlbumFacts,
        recall: &RecallResult,
        mut scored: Scored,
        held: &Held,
        preferences: &Preferences,
        siblings: &[crate::identity::SiblingCopy],
    ) -> (Ranking, Decision) {
        let heard = heard_on_candidates(&recall.fingerprint_support, &recall.releases);
        let local = local_album(facts, &heard);
        let mut matches: Vec<_> = recall
            .releases
            .iter()
            .map(|release| {
                scored
                    .take(release, &heard, &recall.recording_aliases)
                    .unwrap_or_else(|| match_release(&local, release, &recall.recording_aliases))
            })
            .collect();
        let tagged = local.tagged_release();
        let named = recall.named_group.as_deref();
        let sibling_copies = normalize_siblings(siblings, &recall.recording_aliases);
        let prefs = EditionPrefs {
            tagged: tagged.as_deref(),
            preferences: Some(preferences),
            named_group: named,
            sibling_copies: &sibling_copies,
            recording_aliases: Some(&recall.recording_aliases),
        };
        let in_group = |index: usize, group: &str| {
            recall.releases[index]
                .release_group_id
                .eq_ignore_ascii_case(group)
        };
        let verdict = decide_overruling_ids(
            &local,
            &recall.releases,
            &mut matches,
            &recall.recording_aliases,
            prefs,
        );
        let matches = matches;
        let ids = edition_ids(facts);
        let keep = |index: usize, confirmed: bool| -> usize {
            let Some(held_release) = held.release.as_deref() else {
                return index;
            };
            let chosen = &recall.releases[index];
            let Some(kept) = recall
                .releases
                .iter()
                .position(|release| release.answers_to(held_release))
                .filter(|kept| {
                    let release = &recall.releases[*kept];
                    let matched = &matches[*kept];
                    release
                        .release_group_id
                        .eq_ignore_ascii_case(&chosen.release_group_id)
                        && matched.conflicts.is_empty()
                        && matched.names_agree
                        && matched.library_distance()
                            <= matches[index].library_distance() + EDITION_COHORT
                })
            else {
                return index;
            };
            let moves = confirmed
                && held.may_move
                && kept != index
                && moves_to_named_edition(&local, &ids, &recall.releases, kept, index);
            if moves {
                tracing::info!(
                    album = facts.local_album_id,
                    from = recall.releases[kept].id,
                    to = chosen.id,
                    "the files' barcode or catalog number name another edition; the album moves to it"
                );
                index
            } else {
                kept
            }
        };
        // Without the release the files' tags name, nothing is confirmed:
        // the pick is a guess and never moves the album to another edition.
        let tag_unreadable = recall.failure_code.as_deref() == Some(TAGGED_RELEASE_UNREADABLE);
        let verdict = match verdict {
            Verdict::Identified(index) => Verdict::Identified(keep(index, !tag_unreadable)),
            Verdict::EditionUncertain(index) => Verdict::EditionUncertain(keep(index, false)),
            Verdict::OutsideNamedGroup(index) => Verdict::OutsideNamedGroup(keep(index, false)),
            Verdict::AudioDisagrees(index) => Verdict::AudioDisagrees(keep(index, false)),
            other => other,
        };
        let lead = match verdict {
            Verdict::Identified(index)
            | Verdict::EditionUncertain(index)
            | Verdict::OutsideNamedGroup(index)
            | Verdict::AudioDisagrees(index) => Some(index),
            _ => None,
        };
        let mut order: Vec<usize> = (0..recall.releases.len()).collect();
        order.sort_by(|a, b| {
            (Some(*b) == lead)
                .cmp(&(Some(*a) == lead))
                .then_with(|| candidate_order(*a, *b, &local, &recall.releases, &matches, prefs))
        });
        let scored: Vec<CandidateEvidence> = order
            .iter()
            .map(|index| candidate_evidence(&local, &recall.releases[*index], &matches[*index]))
            .collect();
        // The best guess: the lead, else the closest candidate nothing
        // rules out (no vetoed file, names agree, within the review
        // ceiling). A weak match where the group the files name won its
        // tie guesses within that group. Without one the album matches
        // nothing.
        let plausible = |index: usize| {
            let matched = &matches[index];
            eligible(matched) && matched.names_agree && !matched.pairs.is_empty()
        };
        let named_weak = named.filter(|named| {
            verdict == Verdict::Review(ReviewReason::WeakMatch)
                && named_in_tie(&matches, &recall.releases, named)
        });
        let guess = named_weak
            .and_then(|named| {
                order
                    .iter()
                    .position(|index| in_group(*index, named) && plausible(*index))
            })
            .or_else(|| {
                order
                    .iter()
                    .position(|index| Some(*index) == lead || plausible(*index))
            });
        let decision = match verdict {
            Verdict::Identified(_) | Verdict::EditionUncertain(_) if tag_unreadable => {
                Decision::Ambiguous(TAGGED_RELEASE_UNREADABLE.to_owned())
            }
            Verdict::Identified(_) => Decision::Identified(0),
            Verdict::EditionUncertain(_) => Decision::EditionUncertain,
            Verdict::Review(reason) => Decision::Ambiguous(reason.code().to_owned()),
            Verdict::OutsideNamedGroup(_) => Decision::Ambiguous(NAMED_GROUP_DIFFERS.to_owned()),
            Verdict::AudioDisagrees(_) => Decision::Ambiguous(AUDIO_DISAGREES.to_owned()),
            Verdict::Contradictory => Decision::Contradictory,
            Verdict::Insufficient => Decision::Terminal(
                IdentificationOutcome::InsufficientEvidence,
                "INSUFFICIENT_EVIDENCE".to_owned(),
            ),
            Verdict::NoCandidate => Decision::Terminal(
                IdentificationOutcome::NoCandidate,
                "NO_CANDIDATE".to_owned(),
            ),
        };
        // A pick in the group of a guess sealed because the files named
        // another group stays that guess, whatever else this pass found,
        // while nothing names a group.
        let doubted = named.is_none()
            && held.doubted_group.as_deref().is_some_and(|group| {
                guess
                    .and_then(|index| order.get(index))
                    .is_some_and(|index| in_group(*index, group))
            });
        let decision = if doubted {
            Decision::Ambiguous(NAMED_GROUP_DIFFERS.to_owned())
        } else {
            decision
        };
        let ranking = Ranking {
            local,
            order,
            matches,
            candidates: scored,
            outcome: decision.outcome(),
            reason_code: decision.reason_code(),
            lead_identified: matches!(decision, Decision::Identified(_)),
            guess,
            named_group: recall.named_group.clone(),
        };
        (ranking, decision)
    }
}

/// What one attempt decided, before overwrite protection applies.
/// Indexes point into the scored candidates.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Decision {
    Identified(usize),
    Contradictory,
    Ambiguous(String),
    EditionUncertain,
    Terminal(IdentificationOutcome, String),
}

impl Decision {
    pub(super) fn outcome(&self) -> IdentificationOutcome {
        match self {
            Decision::Identified(_) => IdentificationOutcome::Identified,
            Decision::Contradictory => IdentificationOutcome::Contradictory,
            Decision::Ambiguous(_) => IdentificationOutcome::Ambiguous,
            Decision::EditionUncertain => IdentificationOutcome::EditionUncertain,
            Decision::Terminal(outcome, _) => *outcome,
        }
    }

    pub(super) fn reason_code(&self) -> String {
        match self {
            Decision::Identified(_) => "SUPPORTED".to_owned(),
            Decision::Contradictory => "CONFLICTING_TRACK_EVIDENCE".to_owned(),
            Decision::Ambiguous(reason) | Decision::Terminal(_, reason) => reason.clone(),
            Decision::EditionUncertain => "EDITION_UNCERTAIN".to_owned(),
        }
    }
}

/// Every recalled release scored against one album, best first, with the
/// verdict an automatic attempt would reach. Nothing is sealed.
#[derive(Debug, Clone)]
pub struct Ranking {
    /// The matcher's view of the album.
    pub local: LocalAlbum,
    /// Indexes into the recalled releases, in candidate order.
    pub order: Vec<usize>,
    /// One match per recalled release, in recall order.
    pub matches: Vec<ReleaseMatch>,
    /// The candidates, in `order`.
    pub candidates: Vec<CandidateEvidence>,
    pub outcome: IdentificationOutcome,
    pub reason_code: String,
    /// True when the first candidate would seal on its own.
    pub lead_identified: bool,
    /// Index into `candidates` of the best guess, when one is not ruled out.
    pub guess: Option<usize>,
    /// The release group the files name, as recall resolved it.
    pub named_group: Option<String>,
}

/// What the album already holds that this pass weighs.
#[derive(Debug, Clone, Default)]
pub(super) struct Held {
    /// The album's edition, kept unless another fits clearly better.
    pub(super) release: Option<String>,
    /// The group of an automatic guess sealed because the files named
    /// another group: a pick in it stays that guess while nothing names a
    /// group.
    doubted_group: Option<String>,
    /// The album may move to the edition its files' barcode or catalog
    /// number names: false once an administrator undid an automatic
    /// edition of its group.
    may_move: bool,
}

/// True when a confirmation of `releases[chosen]` takes the album off
/// `releases[held]`, another edition of the same group: no file carries a
/// release ID that could be of that group (the release-ID tag outranks
/// the barcode and catalog number), the chosen edition states a barcode or
/// catalog number most files carry and contradicts neither, the held one
/// states another value and agrees with neither, and the chosen one
/// contradicts no more of the files' media, country and disc count. A
/// file's ID blocks when it is the held release's, a recalled release of
/// the group, or a release recall did not fetch.
fn moves_to_named_edition(
    local: &LocalAlbum,
    ids: &EditionHints,
    releases: &[Release],
    held: usize,
    chosen: usize,
) -> bool {
    let (from, to) = (&releases[held], &releases[chosen]);
    let tag_names_group = local
        .tracks
        .iter()
        .filter_map(|track| track.release_mbid.as_deref())
        .any(|mbid| {
            from.answers_to(mbid)
                || releases
                    .iter()
                    .find(|release| release.answers_to(mbid))
                    .is_none_or(|release| {
                        release
                            .release_group_id
                            .eq_ignore_ascii_case(&from.release_group_id)
                    })
        });
    !tag_names_group
        && to
            .release_group_id
            .eq_ignore_ascii_case(&from.release_group_id)
        && id_stance(to, ids) == IdStance::Names
        && id_stance(from, ids) == IdStance::Contradicts
        && hint_misses(to, &local.hints) <= hint_misses(from, &local.hints)
}

/// The reason a release outside the group the files name is only a guess.
pub const NAMED_GROUP_DIFFERS: &str = "NAMED_GROUP_DIFFERS";

/// The reason a release some file's audio disagrees with is only a guess.
pub const AUDIO_DISAGREES: &str = "AUDIO_DISAGREES";

/// The reason an attempt ended in Attention with the album left on its
/// edition: MusicBrainz answers for that edition in a form that does not
/// read.
pub const HELD_RELEASE_UNREADABLE: &str = "HELD_RELEASE_UNREADABLE";

/// The reason an attempt no person asked for left an album alone: a person
/// took its match off, or its automatic edition was undone.
pub const PERSON_DECLINED: &str = "PERSON_DECLINED";

/// The reason an attempt ended at once: the album left the catalog.
pub const ALBUM_GONE: &str = "ALBUM_GONE";

/// The reason an attempt left an album alone: a person chose its edition.
pub const CHOSEN_EDITION_KEPT: &str = "CHOSEN_EDITION_KEPT";

/// True when the new evidence rules `release` out: it was scored and a
/// file's own id contradicts it, or its album title or artist do not
/// agree. A release this pass did not score is not ruled out.
pub(super) fn ruled_out(ranking: &Ranking, release: &str) -> bool {
    ranking
        .candidates
        .iter()
        .zip(&ranking.order)
        .find(|(candidate, _)| {
            candidate
                .release_mbid
                .as_deref()
                .is_some_and(|mbid| mbid.eq_ignore_ascii_case(release))
        })
        .and_then(|(_, index)| ranking.matches.get(*index))
        .is_some_and(|matched| !matched.conflicts.is_empty() || !matched.names_agree)
}

/// Closest candidates kept with an unsure match.
pub(super) const CLOSEST: usize = 5;

/// Distinct non-empty lowercased release group ids present in `releases`
/// plus `named`, in encounter order.
pub(super) fn sibling_groups(releases: &[Release], named: Option<&str>) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut groups: Vec<String> = Vec::new();
    let mut push = |raw: &str| {
        let group = raw.trim().to_ascii_lowercase();
        if !group.is_empty() && seen.insert(group.clone()) {
            groups.push(group);
        }
    };
    if let Some(named) = named {
        push(named);
    }
    for release in releases {
        push(&release.release_group_id);
    }
    groups
}

/// Convert stored sibling copies for `matching::decide`, normalizing each
/// held recording id through `aliases`.
fn normalize_siblings(
    siblings: &[crate::identity::SiblingCopy],
    aliases: &HashMap<String, String>,
) -> Vec<crate::matching::SiblingCopy> {
    siblings
        .iter()
        .map(|sibling| {
            let held_recordings = sibling
                .held_recordings
                .iter()
                .map(|rec| {
                    aliases
                        .get(rec)
                        .map(|mapped| mapped.trim().to_ascii_lowercase())
                        .unwrap_or_else(|| rec.clone())
                })
                .collect();
            crate::matching::SiblingCopy {
                release_mbid: sibling.release_mbid.clone(),
                held_tracks: sibling.held_tracks.clone(),
                held_recordings,
            }
        })
        .collect()
}
