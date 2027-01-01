//! Settlement of landed downloads: intake placement, holding, and decision recording.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use super::decision::{Decision, Outcome};
use super::matching::{FilePlan, FoundRelease, MatchSummary};
use super::ports::LandingLibrary;
use super::probe::Landing;
use super::specs::{Disposition, Rejection, Target};
use super::target::{checks_json, common_parent, hold_item, non_empty, own_album_recording_agrees};
use super::{
    Acted, Held, LandingReport, LandingResult, LandingService, acoustid_unavailable, hold,
    journal_unreadable, local_fault, matching, specs,
};
use crate::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};
use crate::downloads::store::TaskRow;
use crate::held::store::{EntryOrigin, NewEntry};
use crate::intake;
use crate::reason::Reason;
use droppedneedle_library::identify::sources::HeardAudio;

impl LandingService {
    /// Carry out an import plan through the one intake: place the files,
    /// hold what must be held, and work out what is still missing. `heard`
    /// is what AcoustID already said about the paired files, when it was
    /// asked.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn act(
        &self,
        task: &TaskRow,
        target: &Target,
        landing: &Landing,
        matched: &MatchSummary,
        heard: Option<HashMap<String, HeardAudio>>,
        mut decision: Decision,
        plan: FilePlan,
        forensics: intake::ForensicsPolicy,
        library: &Arc<dyn LandingLibrary>,
    ) -> Acted {
        let Some(found) = matched.best() else {
            return Acted::decided(decision, 0);
        };
        let heard = match own_album_recording_agrees(
            landing,
            matched,
            &plan,
            heard,
            library.as_ref(),
        )
        .await
        {
            Ok(heard) => heard,
            Err(unavailable) => {
                decision.outcome = Outcome::Reject(acoustid_unavailable(unavailable));
                return Acted::decided(decision, 0);
            }
        };
        let held: Vec<intake::Hold> = plan
            .held
            .iter()
            .map(|(file, track)| intake::Hold {
                file: *file,
                track: Some(*track),
                reason: Reason::TagMismatch,
                detail: found
                    .scored
                    .pair_for(*file)
                    .and_then(|pair| specs::artist_conflict(target, landing, found, pair))
                    .unwrap_or_else(|| {
                        "the file's tags name a different track than the release has here"
                            .to_owned()
                    }),
            })
            .collect();
        let pairing = intake::Pairing {
            import: plan.import.clone(),
            owned: plan
                .owned
                .iter()
                .filter_map(|file| Some((*file, found.scored.pair_for(*file)?.track)))
                .collect(),
            held,
            // Files the release does not list are left out of a download.
            extras: Vec::new(),
        };
        let upgrade = target.origin == "upgrade";
        let single_retag = matches!(
            matched.single_from_parent,
            Some(
                matching::SingleFromParent::Retag { .. }
                    | matching::SingleFromParent::NeedsHearing { .. }
            )
        );
        let sibling_retag = matches!(
            matched.sibling_check,
            matching::SiblingCheck::EquivalentRetag { .. }
        );
        let require_tag_write = sibling_retag || single_retag;
        let read_only_tag_reason = if single_retag {
            Some(Reason::AlbumVersionOnly)
        } else if sibling_retag {
            Some(Reason::NotChosenEdition)
        } else {
            None
        };
        let batch = intake::IntakeBatch {
            files: landing
                .audio
                .iter()
                .enumerate()
                .map(|(index, file)| intake::IntakeFile {
                    file: file.clone(),
                    held_for: None,
                    set_aside: matched.set_aside.contains_key(&index),
                })
                .collect(),
            target: intake::Target {
                release: found.release.clone(),
                join: target.planned_album.clone(),
                asked: target.album_wanted.clone(),
                require_tag_write,
                read_only_tag_reason,
                health_replace_ids: target.health_replace_ids.clone(),
            },
            origin: intake::Origin::Download {
                task_id: task.id.clone(),
                upgrade,
                picked_by_person: target.picked_by_person,
                strict_forensics: target.is_health_replace(),
                staging: None,
                downloads_folders: Some(landing.downloads_folders.clone()),
                held_dir: None,
            },
            gate: intake::Gate::Automatic,
            owner: Some(task.user_id.clone()),
            holders: Vec::new(),
            sidecars: Vec::new(),
            forensics,
        };
        let placed = match intake::place(library.as_ref(), &batch, pairing, heard).await {
            Ok(placed) => placed,
            Err(deferred) => {
                decision.outcome = Outcome::Reject(match deferred.reason {
                    // The library changed under the import twice; the next
                    // pass decides file by file again.
                    Reason::LibraryChanged => Rejection {
                        code: Reason::LibraryChanged,
                        disposition: Disposition::Temporary,
                        quarantine: None,
                        detail: deferred.detail,
                    },
                    // Existing owned copy could not be read (offline mount /
                    // transient I/O): fail closed without blaming the peer.
                    Reason::LibraryUnavailable => Rejection {
                        code: Reason::LibraryUnavailable,
                        disposition: Disposition::Temporary,
                        quarantine: None,
                        detail: deferred.detail,
                    },
                    // A busy database waits without using up the landing's
                    // waits; the next pass lands again.
                    Reason::JournalUnreadable => Rejection {
                        detail: deferred.detail,
                        ..journal_unreadable()
                    },
                    Reason::AcoustidUnavailable => Rejection {
                        code: Reason::AcoustidUnavailable,
                        disposition: if deferred.outage {
                            Disposition::Outage
                        } else {
                            Disposition::Temporary
                        },
                        quarantine: None,
                        detail: deferred.detail,
                    },
                    code => Rejection {
                        code,
                        ..local_fault(deferred.detail)
                    },
                });
                return Acted::decided(decision, 0);
            }
        };
        if let Some(rejection) = placed.rejected {
            decision.outcome = Outcome::Reject(rejection);
            return Acted::decided(decision, 0);
        }
        decision.checks.extend(placed.fingerprint.clone());

        let held: Vec<Held<'_>> = placed
            .held
            .iter()
            .filter_map(|file| match &placed.outcomes[*file] {
                intake::Outcome::Held {
                    track,
                    reason,
                    detail,
                    evidence,
                    forensics,
                } => Some(Held {
                    file: &landing.audio[*file],
                    track: *track,
                    code: *reason,
                    detail: detail.clone(),
                    evidence: evidence.clone(),
                    forensics: forensics.clone(),
                }),
                _ => None,
            })
            .collect();
        let mut imported_tracks: Vec<usize> = Vec::new();
        let mut imported_sources = Vec::new();
        let mut owned_tracks: HashSet<usize> = HashSet::new();
        for (file, outcome) in placed.outcomes.iter().enumerate() {
            match outcome {
                intake::Outcome::Imported {
                    track: Some(track), ..
                } => {
                    imported_tracks.push(*track);
                    imported_sources.push(landing.audio[file].path.clone());
                }
                intake::Outcome::AlreadyOwned { track } => {
                    owned_tracks.insert(*track);
                }
                _ => {}
            }
        }
        let forensic_hold = held
            .iter()
            .find(|item| {
                matches!(
                    item.code,
                    Reason::SuspectTranscode | Reason::LowerDynamicRange | Reason::Corrupt
                )
            })
            .map(|item| (item.code, item.detail.clone()));
        let first_hold = held.first().map(|item| (item.code, item.detail.clone()));
        // Tracks held for a reason on our side: a new source would bring
        // the same files to the same taken destination, so they are not
        // asked for again.
        let locally_held: HashSet<usize> = held
            .iter()
            .filter(|item| !item.code.against_source())
            .filter_map(|item| item.track)
            .collect();
        let any_local = held.iter().any(|item| !item.code.against_source());
        self.record_wrong_product(task, target, &held, imported_tracks.len())
            .await;
        let attempted_hold = held.len();
        let held_count = self.hold(task, target, landing, Some(found), held).await;
        let unheld = attempted_hold.saturating_sub(held_count);

        // What the release still lacks after this landing: the next
        // candidate is asked for these positions only. A track the person
        // asked for by position ("get missing tracks", replacing other
        // versions) is lacking until the library holds that release track,
        // from this landing or an earlier source's: a copy of the same
        // recording elsewhere does not count.
        let covered: HashSet<usize> = imported_tracks.iter().copied().collect();
        let asked = |track: &droppedneedle_library::matching::ReleaseTrack| {
            target
                .album_wanted
                .contains(&(track.disc.max(1), track.position))
        };
        // Tracks on a video medium (DVD-Video, Blu-ray and the like) are
        // never downloaded, so they are never lacking either.
        let health_replace = target.is_health_replace();
        let health_lacking_positions: Vec<(u32, u32)> = if health_replace && !target.is_track {
            let covered_positions: HashSet<(u32, u32)> = covered
                .iter()
                .map(|&index| {
                    let track = &found.release.tracks[index];
                    (track.disc.max(1), track.position)
                })
                .collect();
            target
                .album_wanted
                .iter()
                .copied()
                .filter(|position| !covered_positions.contains(position))
                .collect()
        } else {
            Vec::new()
        };
        let lacking: Vec<usize> = if target.is_track || health_replace {
            Vec::new()
        } else {
            found
                .release
                .audio_tracks()
                .filter(|(index, track)| {
                    !covered.contains(index)
                        && !owned_tracks.contains(index)
                        && if asked(track) {
                            !matched
                                .owned
                                .release_tracks
                                .contains(&track.id.to_ascii_lowercase())
                        } else {
                            // An upgrade adds no track, so none it lacks
                            // is asked of the next source.
                            !upgrade && !matched.owns(track)
                        }
                })
                .map(|(index, _)| index)
                .collect()
        };
        let missing: Vec<(u32, u32)> = if health_replace && !target.is_track {
            let held_positions: HashSet<(u32, u32)> = locally_held
                .iter()
                .map(|&index| {
                    let track = &found.release.tracks[index];
                    (track.disc.max(1), track.position)
                })
                .collect();
            health_lacking_positions
                .iter()
                .copied()
                .filter(|position| !held_positions.contains(position))
                .collect()
        } else {
            lacking
                .iter()
                .filter(|index| !locally_held.contains(index))
                .map(|index| {
                    let track = &found.release.tracks[*index];
                    (track.disc.max(1), track.position)
                })
                .collect()
        };
        let requested_landed = if target.is_track {
            found.requested_pair(target).is_some_and(|pair| {
                covered.contains(&pair.track)
                    || (!upgrade && matched.owns(&found.release.tracks[pair.track]))
            })
        } else if health_replace {
            health_lacking_positions.is_empty()
        } else {
            lacking.is_empty()
        };
        // Short only for local reasons when nothing is left to ask a source
        // for: every track still lacking sits behind a local hold, so
        // another source would bring the same files to the same place.
        let local_only = if target.is_track {
            !requested_landed
                && found
                    .requested_pair(target)
                    .is_some_and(|pair| locally_held.contains(&pair.track))
        } else {
            any_local && missing.is_empty()
        };
        // The release's tracks an upgrade left out (the library lacks them).
        let partial_upgrade = upgrade
            && !target.is_track
            && found.release.audio_tracks().any(|(index, track)| {
                !covered.contains(&index) && !owned_tracks.contains(&index) && !matched.owns(track)
            });
        let anything_landed = !imported_tracks.is_empty()
            || (!upgrade && !health_replace && !owned_tracks.is_empty());
        decision.outcome = if imported_tracks.is_empty()
            && let Some((code, detail)) = forensic_hold
        {
            Outcome::Hold { code, detail }
        } else if anything_landed {
            Outcome::Import(FilePlan {
                complete: requested_landed,
                ..plan
            })
        } else if let Some((code, detail)) = first_hold {
            Outcome::Hold { code, detail }
        } else if upgrade {
            Outcome::Reject(Rejection {
                code: Reason::NotAnUpgrade,
                disposition: Disposition::Permanent,
                quarantine: None,
                detail: "no file beats the copy the library holds".to_owned(),
            })
        } else {
            Outcome::Hold {
                code: Reason::NoTracks,
                detail: "no file could be imported".to_owned(),
            }
        };
        let replaced_positions: HashSet<(u32, u32)> = imported_tracks
            .iter()
            .map(|&index| {
                let track = &found.release.tracks[index];
                (track.disc.max(1), track.position)
            })
            .collect();
        Acted {
            decision,
            imported: imported_tracks.len(),
            held: held_count,
            unheld,
            missing,
            local_only,
            imported_sources,
            format_set_held: false,
            note: None,
            partial_upgrade,
            replaced_positions,
        }
    }

    /// The wrong-product verdict: an album whose files all failed on
    /// their own tags is a different product than asked for. Recorded on
    /// the task once, for the review card.
    async fn record_wrong_product(
        &self,
        task: &TaskRow,
        target: &Target,
        held: &[Held<'_>],
        imported: usize,
    ) {
        if target.is_track
            || imported > 0
            || held.len() < 2
            || held.iter().any(|item| item.code != Reason::TagMismatch)
        {
            return;
        }
        let folder = held
            .first()
            .and_then(|item| item.file.path.parent())
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let task_id = task.id.clone();
        let clock = self.journal.db().clock().clone();
        if let Err(error) = self
            .journal
            .run("downloads.wrong_product", move |store| {
                let now = crate::db::unix_secs_f64(clock.as_ref());
                store.record_wrong_product_verdict(&task_id, &folder, now)
            })
            .await
        {
            tracing::warn!(task_id = %task.id, %error, "wrong-product verdict not recorded");
        }
    }

    /// Hold files, each with the release track it was paired to, in the
    /// download's entry of the held list.
    pub(super) async fn hold(
        &self,
        task: &TaskRow,
        target: &Target,
        landing: &Landing,
        found: Option<&FoundRelease>,
        held: Vec<Held<'_>>,
    ) -> usize {
        if held.is_empty() {
            return 0;
        }
        let root = common_parent(&landing.audio);
        let items = held
            .iter()
            .map(|item| {
                let paired = found.zip(item.track);
                hold_item(
                    task,
                    target,
                    item.file,
                    paired,
                    &root,
                    item.code,
                    &item.detail,
                    item.evidence.as_ref(),
                    item.forensics.clone(),
                )
            })
            .collect();
        let entry = NewEntry {
            user_id: Some(task.user_id.clone()),
            origin: EntryOrigin::Download,
            key: Self::hold_key(task, target),
            release_group_mbid: non_empty(&target.release_group_mbid),
            recording_mbid: (task.download_type == "track")
                .then(|| task.recording_mbid.clone())
                .flatten(),
            drop_item_id: None,
            artist_name: non_empty(&target.artist_name),
            album_title: non_empty(&target.album_title),
        };
        hold::hold(
            self.journal.db(),
            &self.held_dir,
            &landing.downloads_folders,
            &entry,
            items,
        )
        .await
    }

    /// Record the decision, then remove imported sources, and report.
    pub(super) async fn finish(
        &self,
        task: &TaskRow,
        attempt_id: Option<&str>,
        acted: Acted,
        landing: &Landing,
    ) -> LandingReport {
        let Acted {
            decision,
            imported,
            held,
            unheld,
            missing,
            local_only,
            imported_sources,
            format_set_held,
            note,
            partial_upgrade: _,
            replaced_positions,
        } = acted;
        let result = match &decision.outcome {
            Outcome::Import(plan) => LandingResult::Imported {
                complete: plan.complete,
            },
            Outcome::Hold { code, detail } => LandingResult::Held {
                code: *code,
                detail: detail.clone(),
            },
            Outcome::Reject(rejection) => LandingResult::Rejected(rejection.clone()),
        };
        let (outcome, reason_code, detail) = match &result {
            LandingResult::Imported { complete: true } => (ImportOutcome::Imported, None, note),
            LandingResult::Imported { complete: false } => {
                (ImportOutcome::Partial, Some(Reason::TracksMissing), None)
            }
            LandingResult::Held { code, detail } => {
                (ImportOutcome::Held, Some(*code), Some(detail.clone()))
            }
            LandingResult::Rejected(rejection) => (
                if matches!(
                    rejection.disposition,
                    Disposition::Temporary | Disposition::Outage
                ) {
                    ImportOutcome::Deferred
                } else {
                    ImportOutcome::Rejected
                },
                Some(rejection.code),
                Some(rejection.detail.clone()),
            ),
        };
        let row = ImportDecisionRow {
            task_id: task.id.clone(),
            attempt_id: attempt_id.map(str::to_owned),
            outcome,
            reason_code,
            detail,
            release_mbid: decision.release_mbid.clone(),
            distance: decision.distance,
            files_total: landing.audio.len() as i64,
            files_imported: imported as i64,
            files_held: held as i64,
            checks_json: checks_json(&decision.checks),
            missing_positions: serde_json::to_string(&missing).unwrap_or_else(|_| "[]".into()),
            decided_at: self.journal.db().now_unix_f64(),
        };
        // A landing that was not a clean import logs which check said so.
        let code = row.reason_code.map(Reason::code);
        let detail = code.and(row.detail.clone());
        // A long outage lands every pass: it records the wait once.
        let waiting = matches!(
            &result,
            LandingResult::Rejected(rejection) if rejection.disposition == Disposition::Outage
        );
        let repeated = waiting && {
            let task_id = task.id.clone();
            self.journal
                .read("downloads.landing.latest", move |store| {
                    store.latest_import_decision(&task_id)
                })
                .await
                .ok()
                .flatten()
                .is_some_and(|last| {
                    last.attempt_id == row.attempt_id
                        && last.outcome == row.outcome
                        && last.reason_code == row.reason_code
                        && last.detail == row.detail
                        && last.release_mbid == row.release_mbid
                })
        };
        if !repeated
            && let Err(error) = self
                .journal
                .run("downloads.landing.decision", move |store| {
                    if row.outcome == ImportOutcome::Partial && !replaced_positions.is_empty() {
                        let mut plan = store.task_plan(&row.task_id)?;
                        if let Some(health) = plan.health_replace.as_mut() {
                            health.targets.retain(|target| {
                                !replaced_positions.contains(&(target.disc.max(1), target.track))
                            });
                            plan.album_wanted = health.wanted_positions();
                            store.set_task_plan(&row.task_id, &plan, row.decided_at)?;
                        }
                    }
                    store.record_import_decision(&row)
                })
                .await
        {
            tracing::warn!(task_id = %task.id, %error, "import decision not recorded");
        }
        // Only after the decision is durable: a restart in between then
        // still finds the files, sees them in the library, and lands again.
        intake::dispose::remove_downloaded(imported_sources, landing.downloads_folders.clone())
            .await;
        tracing::info!(
            task_id = %task.id,
            outcome = outcome.as_str(),
            imported,
            held,
            code,
            detail = detail.as_deref(),
            "download landing decided"
        );
        LandingReport {
            result,
            files_imported: imported,
            files_held: held,
            files_unheld: unheld,
            local_only,
            format_set_held,
        }
    }
}
