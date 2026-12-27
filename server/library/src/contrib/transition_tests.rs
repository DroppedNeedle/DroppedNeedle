use super::*;
use ContributionState::*;

const NOW: f64 = 1_800_000_000.0;
const ALBUM: &str = "album-1";
const RELEASE: &str = "release-1";
const GROUP: &str = "group-1";
const REVISION: i64 = 3;

fn blank<T: serde::de::DeserializeOwned>() -> T {
    serde_json::from_str("{}").unwrap()
}

fn duplicates(exact: bool) -> DuplicateCheckResult {
    DuplicateCheckResult {
        schema_version: 1,
        checked_at: NOW,
        input_revision: "input-1".into(),
        candidates: vec![DuplicateCandidate {
            release_mbid: Some(RELEASE.into()),
            release_group_mbid: Some(GROUP.into()),
            title: String::new(),
            artist_name: String::new(),
            evidence_kind: DuplicateEvidenceKind::Similar,
            exact,
            differences: Vec::new(),
        }],
        different_edition_confirmed: false,
    }
}

/// A checked contribution on a live, unmatched album.
fn row(state: ContributionState) -> ContributionRow {
    ContributionRow {
        id: "contribution-1".into(),
        local_album_id: ALBUM.into(),
        created_by_user_id: Some("user-1".into()),
        updated_by_user_id: Some("user-1".into()),
        state,
        album_row_revision: 7,
        input_revision: "input-1".into(),
        local_snapshot: blank(),
        draft: blank(),
        source_selection: ContributionSourceSelection::default(),
        provider_snapshot_expires_at: None,
        discogs_release_id: None,
        discogs_canonical_url: None,
        duplicate_result: Some(duplicates(false)),
        duplicate_checked_at: Some(NOW),
        duplicate_input_revision: Some("input-1".into()),
        result_release_mbid: None,
        result_source: None,
        result_received_at: None,
        seeded_at: None,
        seed_token_hash: None,
        seed_token_expires_at: None,
        seed_snapshot_json: None,
        seed_hash: None,
        terminal_at: None,
        created_at: NOW,
        updated_at: NOW,
        row_revision: REVISION,
        last_verification_failure: None,
        album_active: true,
        current_input_revision: "input-1".into(),
        current_album_row_revision: 7,
        links: AlbumLinks {
            artist_id: Some("artist-1".into()),
            identity: None,
            chosen_artist_mbid: None,
        },
    }
}

fn with(state: ContributionState, change: impl FnOnce(&mut ContributionRow)) -> ContributionRow {
    let mut row = row(state);
    change(&mut row);
    row
}

fn attempt() -> ContributionVerificationAttempt {
    ContributionVerificationAttempt {
        id: "attempt-1".into(),
        local_album_id: ALBUM.into(),
        requested_by_user_id: Some("user-1".into()),
        matcher_version: "test".into(),
        state: "identified".into(),
        terminal_reason_code: None,
        selected_candidate_key: Some(format!("{GROUP}:{RELEASE}")),
        candidate_count: 1,
        candidate_keys: vec![format!("{GROUP}:{RELEASE}")],
        started_at: NOW,
        completed_at: NOW,
    }
}

fn edit(update: ContributionUpdate) -> Update {
    Update::Edit {
        expected_row_revision: REVISION,
        actor_user_id: "user-2".into(),
        update: Box::new(update),
    }
}

fn attach() -> Update {
    edit(ContributionUpdate::AttachExisting {
        release_mbid: RELEASE.into(),
        release_group_mbid: GROUP.into(),
        artist_mbid: Some("artist-mbid".into()),
        attempt: attempt(),
        tracks: Vec::new(),
        policy_revision: "policy-1".into(),
    })
}

fn seed() -> Update {
    edit(ContributionUpdate::PrepareSeed {
        token_hash: "hash".into(),
        token_expires_at: NOW + 60.0,
        seed_snapshot_json: "{}".into(),
        seed_hash: "seed".into(),
    })
}

fn manual(release: &str, replace_existing: bool) -> Update {
    edit(ContributionUpdate::ManualResult {
        release_mbid: release.into(),
        replace_existing,
    })
}

fn finish(outcome: VerificationOutcome) -> Update {
    Update::FinishVerification(Box::new(Finish {
        expected_row_revision: REVISION,
        expected_album_revision: 7,
        attempt: attempt(),
        outcome,
        failure_code: (outcome != VerificationOutcome::Linked)
            .then(|| "ATTACHMENT_CONTRADICTION".into()),
        identities: FinishIdentities {
            release_mbid: Some(RELEASE.into()),
            release_group_mbid: Some(GROUP.into()),
            artist_mbid: None,
            tracks: Vec::new(),
        },
        policy_revision: "policy-1".into(),
    }))
}

fn effect_name(effect: &Effect) -> &'static str {
    match effect {
        Effect::ConsumeTokens => "consume tokens",
        Effect::InsertToken { .. } => "insert token",
        Effect::CancelJobs => "cancel jobs",
        Effect::EnqueueJob => "enqueue job",
        Effect::InsertAttempt { .. } => "insert attempt",
        Effect::LinkIdentity { .. } => "link identity",
        Effect::InvalidateCatalog(_) => "invalidate catalog",
    }
}

/// The state a row moves to, whether it is saved (its revision moves)
/// and the effects that go with it, or the error that refuses it.
type Outcome = Result<(ContributionState, bool, Vec<&'static str>), ContribError>;

fn moved(state: ContributionState, effects: &[&'static str]) -> Outcome {
    Ok((state, true, effects.to_vec()))
}

/// Each kind of change, from a state that takes it and from one that
/// refuses it.
#[test]
fn transitions_follow_the_contribution_rules() {
    let verifying = |state| with(state, |r| r.result_release_mbid = Some(RELEASE.into()));
    let cases: Vec<(&str, ContributionRow, Update, Outcome)> = vec![
        (
            "an edit readies a draft",
            row(Draft),
            edit(ContributionUpdate::Draft {
                draft: blank(),
                state: Ready,
            }),
            moved(Ready, &[]),
        ),
        (
            "a linked contribution takes no edit",
            row(Linked),
            edit(ContributionUpdate::Draft {
                draft: blank(),
                state: Ready,
            }),
            Err(ContribError::state(
                "This contribution can no longer be edited.",
            )),
        ),
        (
            "an edit read at an old revision is refused",
            row(Draft),
            Update::Edit {
                expected_row_revision: REVISION - 1,
                actor_user_id: "user-2".into(),
                update: Box::new(ContributionUpdate::Draft {
                    draft: blank(),
                    state: Ready,
                }),
            },
            Err(ContribError::stale(
                "The contribution changed before this edit was saved.",
            )),
        ),
        (
            "selecting Discogs keeps the state",
            row(Ready),
            edit(ContributionUpdate::SelectDiscogs {
                release: DiscogsRelease::default(),
                selection: ContributionSourceSelection::default(),
                expires_at: NOW + 60.0,
            }),
            moved(Ready, &[]),
        ),
        (
            "removing Discogs takes the state asked for",
            row(Ready),
            edit(ContributionUpdate::RemoveDiscogs {
                draft: blank(),
                state: Draft,
            }),
            moved(Draft, &[]),
        ),
        (
            "a duplicate result can force review",
            row(Ready),
            edit(ContributionUpdate::DuplicateResult {
                result: duplicates(false),
                state: NeedsReview,
            }),
            moved(NeedsReview, &[]),
        ),
        (
            "an incomplete draft takes no duplicate result",
            row(Draft),
            edit(ContributionUpdate::DuplicateResult {
                result: duplicates(false),
                state: Ready,
            }),
            Err(ContribError::state(
                "Complete the contribution draft first.",
            )),
        ),
        (
            "attaching a checked release links it",
            row(Ready),
            attach(),
            moved(
                Linked,
                &[
                    "insert attempt",
                    "link identity",
                    "consume tokens",
                    "invalidate catalog",
                ],
            ),
        ),
        (
            "an album matched elsewhere takes no attach",
            with(Ready, |r| {
                r.links.identity = Some((Some("other".into()), "other-group".into()))
            }),
            attach(),
            Err(ContribError::state(
                "The local album already has a different MusicBrainz identity.",
            )),
        ),
        (
            "an artist a person linked elsewhere takes no attach",
            with(Ready, |r| {
                r.links.chosen_artist_mbid = Some("someone-else".into())
            }),
            attach(),
            Err(ContribError::state(
                "The local artist already has a different MusicBrainz identity.",
            )),
        ),
        (
            "opening the editor issues a fresh token",
            row(Ready),
            seed(),
            moved(Seeded, &["consume tokens", "insert token"]),
        ),
        (
            "an exact duplicate keeps the editor closed",
            with(Ready, |r| r.duplicate_result = Some(duplicates(true))),
            seed(),
            Err(ContribError::ExactDuplicate(
                "An exact MusicBrainz release already exists for this Discogs source.".into(),
            )),
        ),
        (
            "a manual result queues verification",
            row(Seeded),
            manual(RELEASE, false),
            moved(Verifying, &["consume tokens", "cancel jobs", "enqueue job"]),
        ),
        (
            "a manual result on a stale row queues nothing",
            row(Stale),
            manual(RELEASE, false),
            moved(Stale, &["consume tokens", "cancel jobs"]),
        ),
        (
            "a different result needs confirming",
            verifying(Verifying),
            manual("other", false),
            Err(ContribError::state(
                "Confirm replacement of the existing MusicBrainz result.",
            )),
        ),
        (
            "a confirmed replacement is refused while verifying",
            verifying(Verifying),
            manual("other", true),
            Err(ContribError::state(
                "Confirm replacement of the existing MusicBrainz result.",
            )),
        ),
        (
            "a retry queues verification again",
            verifying(NeedsReview),
            edit(ContributionUpdate::RequeueVerification),
            moved(Verifying, &["enqueue job"]),
        ),
        (
            "a retry needs a result",
            row(NeedsReview),
            edit(ContributionUpdate::RequeueVerification),
            Err(ContribError::state(
                "No MusicBrainz result is ready to verify.",
            )),
        ),
        (
            "cancel closes and ends tokens and jobs",
            row(Ready),
            edit(ContributionUpdate::Cancel),
            moved(Cancelled, &["consume tokens", "cancel jobs"]),
        ),
        (
            "cancel closes once",
            row(Cancelled),
            edit(ContributionUpdate::Cancel),
            Err(ContribError::state("This contribution is already closed.")),
        ),
        (
            "purging provider data keeps the state",
            with(Ready, |r| r.provider_snapshot_expires_at = Some(NOW)),
            edit(ContributionUpdate::PurgeProviderData {
                draft: blank(),
                selection: ContributionSourceSelection::default(),
            }),
            moved(Ready, &[]),
        ),
        (
            "a row without provider data has nothing to purge",
            row(Ready),
            edit(ContributionUpdate::PurgeProviderData {
                draft: blank(),
                selection: ContributionSourceSelection::default(),
            }),
            Err(ContribError::stale(
                "The contribution changed before cleanup.",
            )),
        ),
        (
            "an open row goes stale and its jobs end",
            row(Ready),
            Update::MarkStale {
                expected_row_revision: REVISION,
            },
            moved(Stale, &["cancel jobs"]),
        ),
        (
            "a closed row never goes stale",
            row(Linked),
            Update::MarkStale {
                expected_row_revision: REVISION,
            },
            Ok((Linked, false, Vec::new())),
        ),
        (
            "the editor's callback queues verification",
            row(Seeded),
            Update::Callback {
                release_mbid: RELEASE.into(),
            },
            moved(Verifying, &["consume tokens", "enqueue job"]),
        ),
        (
            "a callback for a row not waiting is refused",
            row(Ready),
            Update::Callback {
                release_mbid: RELEASE.into(),
            },
            Err(ContribError::state(
                "This contribution is not waiting for MusicBrainz.",
            )),
        ),
        (
            "rebuild retires the stale row",
            row(Stale),
            Update::Retire {
                expected_row_revision: REVISION,
                album_row_revision: 7,
                input_revision: "input-1".into(),
            },
            moved(Stale, &["consume tokens", "cancel jobs"]),
        ),
        (
            "rebuild from an album that moved again is refused",
            row(Stale),
            Update::Retire {
                expected_row_revision: REVISION,
                album_row_revision: 6,
                input_revision: "input-1".into(),
            },
            Err(ContribError::stale(
                "The album changed before the contribution could be rebuilt.",
            )),
        ),
        (
            "a verified release links",
            verifying(Verifying),
            finish(VerificationOutcome::Linked),
            moved(
                Linked,
                &["insert attempt", "link identity", "invalidate catalog"],
            ),
        ),
        (
            "a contradicted release goes to review",
            verifying(Verifying),
            finish(VerificationOutcome::NeedsReview),
            moved(NeedsReview, &["insert attempt"]),
        ),
        (
            "an album that moved mid-verification goes stale",
            with(Verifying, |r| r.current_input_revision = "input-2".into()),
            finish(VerificationOutcome::Linked),
            moved(Stale, &[]),
        ),
        (
            "upkeep drops a seed snapshot",
            with(Linked, |r| r.seed_snapshot_json = Some("{}".into())),
            Update::ClearSeedSnapshot,
            moved(Linked, &[]),
        ),
        (
            "upkeep leaves a row without one alone",
            row(Linked),
            Update::ClearSeedSnapshot,
            Ok((Linked, false, Vec::new())),
        ),
    ];
    for (name, before, update, want) in cases {
        let got = transition(&before, update, NOW).map(|(after, effects)| {
            (
                after.state,
                after.row_revision != before.row_revision,
                effects.iter().map(effect_name).collect::<Vec<_>>(),
            )
        });
        assert_eq!(got, want, "{name}");
    }
}
