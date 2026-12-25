//! Integration tests covering management overview, local-cache-only preview,
//! album-grouped pagination, selective apply, scoped staleness, per-album
//! freshness isolation, direct organize, inline single-album re-plan, and
//! stateless draft sample preview.

use super::helpers::*;

#[tokio::test]
async fn overview_counts_pipeline_buckets_without_touching_disk() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::tags::{TagEdit, TagField};

    let managed = ManagedLibrary::start("overview-counts", |_| {}).await;
    let (album_organized, _) = managed.add_album("Organized Album", 1).await;
    let (album_waiting, _) = managed.add_album("Waiting Album", 1).await;
    let (album_taken_over, taken_tracks) = managed.add_album("Taken Over Album", 1).await;

    // Plant one unmatched album (not confirmed, not identified).
    let unmatched_file = plant(&managed.music, "Unmatched/01.flac", "management_full.flac");
    droppedneedle_library::test_support::save_tags(
        &unmatched_file,
        &[
            TagEdit::verbatim(TagField::Album, vec!["Unmatched Album".to_owned()]),
            TagEdit::verbatim(TagField::Title, vec!["Unmatched 1".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        ],
    )
    .expect("unmatched tagged");
    rescan(&managed.library).await;

    // An album that has not been flagged for review must not inflate
    // needs_identification_albums above Check albums; once flagged unmatched,
    // both Check albums and overview agree.
    let unmatched_id: String = managed
        .db()
        .query_row(
            "SELECT id FROM local_albums WHERE title = 'Unmatched Album'",
            [],
            |row| row.get(0),
        )
        .expect("unmatched album id");
    let before_flag = managed
        .management()
        .overview()
        .expect("overview before flag");
    assert_eq!(
        before_flag.needs_identification_albums, 0,
        "unflagged album not in Check albums must not inflate needs_identification_albums"
    );
    managed
        .db()
        .execute(
            "INSERT INTO library_album_match_state \
             (local_album_id, state, reason_code, updated_at) \
             VALUES (?1, 'unmatched', 'NO_CANDIDATE', 1)",
            [&unmatched_id],
        )
        .expect("flag unmatched album");

    // Organize the first album so it is managed and undoable.
    let (handle_org, _) = managed
        .preview(
            droppedneedle_library::management::models::SelectionKind::Albums,
            &[&album_organized],
            "overview-org-1",
        )
        .await;
    let applied = management_apply(&managed.library, &handle_org).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");

    // Organize and then externally edit the third album under automatic
    // management so it gets marked taken over.
    managed.activate().await;
    managed.look(&album_taken_over).await;
    managed
        .edit_outside(&taken_tracks[0], title_edit("Hand Edited Title"))
        .await;
    managed.look(&album_taken_over).await;
    assert!(
        managed.mark(&album_taken_over).is_some(),
        "taken over album should be marked"
    );

    // Ensure no disk write probe exists before calling overview().
    let probe = managed.music.join(".droppedneedle-write-probe");
    assert!(!probe.exists(), "no write probe before overview");

    let overview = managed.management().overview().expect("overview");
    assert!(
        !probe.exists(),
        "overview must never write a disk probe to a music root"
    );
    assert_eq!(overview.total_albums, 4);
    assert_eq!(overview.matched_albums, 3);
    assert_eq!(overview.needs_identification_albums, 1);
    assert_eq!(overview.organized_albums, 1);
    assert_eq!(overview.waiting_clean_albums, 1);
    assert_eq!(overview.needs_call_albums, 2);
    assert_eq!(overview.stale_rules_albums, 0);
    assert_eq!(overview.excluded_albums, 0);
    assert_eq!(overview.roots.len(), 1);
    assert_eq!(overview.roots[0].root_id, "music");
    assert!(
        overview.recent_undoable_apply.is_some(),
        "recent undoable apply handle should be reported"
    );
    assert!(
        overview
            .recent_undoable_apply
            .as_ref()
            .is_some_and(|h| h.undo_available_count > 0)
    );

    // Unused variable check: album_waiting is the waiting clean album.
    let _ = album_waiting;

    // Now change the assigned profile so the previously organized album becomes stale_rules.
    managed.edit_settings(|settings: &mut LibraryManagement| {
        if let Some(profile) = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            profile.metadata.scrub_unmanaged_tags = !profile.metadata.scrub_unmanaged_tags;
        }
    });
    let after_edit = managed
        .management()
        .overview()
        .expect("overview after edit");
    assert_eq!(after_edit.stale_rules_albums, 1);
    assert_eq!(after_edit.organized_albums, 0);
}

#[tokio::test]
async fn preview_local_cache_only_marks_will_fetch_on_apply_without_network() {
    use droppedneedle_kernel::runtime_config::sections::{
        FieldMode, GenreSource, ManagedField, ReplayGainMode,
    };
    use droppedneedle_library::management::enrich::{COVER_UNANSWERED, LRCLIB_UNANSWERED};
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::PreviewRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let enrichment = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::start_with(
        "local-cache-only",
        |profile| {
            profile.genres.enabled = true;
            profile.genres.sources = vec![GenreSource::Listenbrainz];
            profile.artwork.embedded_enabled = true;
            profile.artwork.external_enabled = true;
            profile.enrichment.lyrics.enabled = true;
            profile.enrichment.replaygain.enabled = true;
            profile.enrichment.replaygain.mode = ReplayGainMode::Replace;
            for name in ["acoustid_id", "acoustid_fingerprint"] {
                if let Some(existing) = profile.metadata.fields.iter_mut().find(|f| f.field == name)
                {
                    existing.mode = FieldMode::Replace;
                } else {
                    profile.metadata.fields.push(ManagedField {
                        field: name.to_owned(),
                        mode: FieldMode::Replace,
                        clear_when_canonical_missing: false,
                    });
                }
            }
        },
        Some(enrichment.clone()),
    )
    .await;

    let (album, _) = managed.add_album("Cache Only Album", 1).await;
    let management = managed.management();

    // 1. Default fast local-cache-only preview (fetch_online: false) makes ZERO live calls.
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed
                    .library
                    .core
                    .policy_revision()
                    .expect("policy revision"),
                idempotency_key: Some("local-only-1".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("preview queued");
    assert!(management_step(&managed.library).await, "planning runs");

    assert!(
        enrichment.live_calls.lock().expect("live_calls").is_empty(),
        "fetch_online=false must make zero live network/decode enrichment calls, got: {:?}",
        enrichment.live_calls.lock().expect("live_calls")
    );
    assert!(
        management
            .detail(&handle.job_id)
            .expect("cache-only detail")
            .fills_in_on_apply,
        "cache-only manual preview should report fills_in_on_apply=true"
    );
    let page = management
        .albums(&handle.job_id, -1, 10, &Default::default())
        .expect("albums page");
    assert_eq!(page.albums.len(), 1);
    let deferred = &page.albums[0].will_fetch_on_apply;
    for expected in ["listenbrainz", "lrclib", "replaygain", "acoustid"] {
        assert!(
            deferred.iter().any(|s| s == expected),
            "expected '{expected}' in will_fetch_on_apply, got {deferred:?}"
        );
    }
    // Nothing was asked, so nothing is reported as unreachable (the missing
    // AcoustID key is the one real warning here).
    let reviewed = management
        .items(&handle.job_id, -1, 50, &Default::default())
        .expect("items")
        .items;
    for source in ["listenbrainz", "lrclib", "cover"] {
        assert!(
            reviewed[0]
                .diff
                .deferred_sources
                .iter()
                .any(|s| s == source),
            "{source} stays deferred: {:?}",
            reviewed[0].diff.deferred_sources
        );
    }
    let unexplained: Vec<_> = reviewed[0]
        .facts
        .warnings
        .iter()
        .filter(|warning| !warning.starts_with("AcoustID"))
        .collect();
    assert!(unexplained.is_empty(), "{unexplained:?}");

    // 2. Explicit fetch_online: true DOES perform live enrichment calls, and
    // a source asked that does not answer is reported as such.
    enrichment
        .down
        .lock()
        .expect("down")
        .extend(["listenbrainz_genres", "lyrics", "front_cover"]);
    let live_handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed
                    .library
                    .core
                    .policy_revision()
                    .expect("policy revision"),
                idempotency_key: Some("live-fetch-1".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("live preview queued");
    assert!(
        management_step(&managed.library).await,
        "live planning runs"
    );
    assert!(
        !enrichment.live_calls.lock().expect("live_calls").is_empty(),
        "fetch_online=true should invoke live enrichment"
    );
    assert!(
        !management
            .detail(&live_handle.job_id)
            .expect("live detail")
            .fills_in_on_apply,
        "live preview should report fills_in_on_apply=false"
    );
    let asked = management
        .items(&live_handle.job_id, -1, 50, &Default::default())
        .expect("items")
        .items;
    let warnings = &asked[0].facts.warnings;
    for expected in [LRCLIB_UNANSWERED, COVER_UNANSWERED] {
        assert!(
            warnings.iter().any(|warning| warning == expected),
            "{expected}: {warnings:?}"
        );
    }
    assert!(
        warnings
            .iter()
            .any(|warning| warning.starts_with("ListenBrainz genres could not be read")),
        "{warnings:?}"
    );
}

#[tokio::test]
async fn preview_albums_page_never_splits_bundles_and_filters_bucket_risk_search() {
    use droppedneedle_library::management::models::{
        AlbumBucket, AlbumFilter, AlbumRiskTier, SelectionKind,
    };

    let managed = ManagedLibrary::start("albums-pagination", |profile| {
        profile
            .metadata
            .fields
            .retain(|f| !matches!(f.field.as_str(), "artist" | "album_artist" | "album"));
    })
    .await;
    let (album_a, _) = managed.add_album("Alpha Symphony", 2).await;
    let (album_b, tracks_b) = managed.add_album("Beta Nocturne", 2).await;
    let (album_c, _) = managed.add_album("Gamma Etude", 2).await;

    // Organize Beta and edit it externally so a wide preview holds/blocks it.
    let (org_b, _) = managed
        .preview(SelectionKind::Albums, &[&album_b], "org-b")
        .await;
    let applied_b = management_apply(&managed.library, &org_b).await;
    assert_eq!(applied_b.job.state.as_str(), "succeeded");
    managed
        .edit_outside(&tracks_b[0], title_edit("External Edit On Beta"))
        .await;

    // Preview all three albums together.
    let (handle, _) = managed
        .preview_with(
            SelectionKind::Albums,
            &[&album_a, &album_b, &album_c],
            "all-three",
            true,
        )
        .await;

    let management = managed.management();

    // Keyset pagination with limit = 1 must return 3 complete 2-track bundles without splitting.
    let mut seen_albums = Vec::new();
    let mut after = -1;
    loop {
        let page = management
            .albums(&handle.job_id, after, 1, &AlbumFilter::default())
            .expect("album page");
        assert_eq!(page.albums.len(), 1, "limit=1 returns one whole bundle");
        assert_eq!(
            page.albums[0].items.len(),
            2,
            "bundle must never be split across pages"
        );
        seen_albums.push(
            page.albums[0]
                .local_album_id
                .clone()
                .expect("local album id"),
        );
        match page.next_after_bundle_ordinal {
            Some(next) => {
                assert!(page.has_more);
                after = next;
            }
            None => {
                assert!(!page.has_more);
                break;
            }
        }
    }
    assert_eq!(seen_albums.len(), 3);

    // Filter by bucket = Ready (Alpha and Gamma).
    let ready = management
        .albums(
            &handle.job_id,
            -1,
            25,
            &AlbumFilter {
                bucket: Some(AlbumBucket::Ready),
                ..Default::default()
            },
        )
        .expect("ready filter");
    assert_eq!(ready.albums.len(), 2);

    // Filter by bucket = NeedsCall (Beta).
    let needs_call = management
        .albums(
            &handle.job_id,
            -1,
            25,
            &AlbumFilter {
                bucket: Some(AlbumBucket::NeedsCall),
                ..Default::default()
            },
        )
        .expect("needs_call filter");
    assert_eq!(needs_call.albums.len(), 1);
    assert_eq!(
        needs_call.albums[0].local_album_id.as_deref(),
        Some(album_b.as_str())
    );
    assert_eq!(needs_call.albums[0].risk, AlbumRiskTier::WorthALook);

    // Filter by risk = WorthALook.
    let worth = management
        .albums(
            &handle.job_id,
            -1,
            25,
            &AlbumFilter {
                risk: Some(AlbumRiskTier::WorthALook),
                ..Default::default()
            },
        )
        .expect("worth_a_look filter");
    assert_eq!(worth.albums.len(), 1);
    assert_eq!(
        worth.albums[0].local_album_id.as_deref(),
        Some(album_b.as_str())
    );

    // Filter by search substring (case-insensitive).
    let search = management
        .albums(
            &handle.job_id,
            -1,
            25,
            &AlbumFilter {
                search: Some("gamma".to_owned()),
                ..Default::default()
            },
        )
        .expect("search filter");
    assert_eq!(search.albums.len(), 1);
    assert_eq!(
        search.albums[0].local_album_id.as_deref(),
        Some(album_c.as_str())
    );
}

#[tokio::test]
async fn apply_all_writable_with_exclusions_skips_excluded_and_rejects_unknown_selected() {
    use droppedneedle_library::management::models::{
        ApplySelection, ManagementError, SelectionKind,
    };
    use droppedneedle_library::management::service::ApplyRequest;

    let managed = ManagedLibrary::start("selective-apply", |_| {}).await;
    let (album_a, tracks_a) = managed.add_album("Select A", 1).await;
    let (album_b, tracks_b) = managed.add_album("Select B", 1).await;
    let before_a = managed.path(&tracks_a[0]);
    let before_b = managed.path(&tracks_b[0]);

    let (handle, _) = managed
        .preview(SelectionKind::Albums, &[&album_a, &album_b], "sel-preview")
        .await;
    let management = managed.management();
    let albums = management
        .albums(&handle.job_id, -1, 10, &Default::default())
        .expect("albums")
        .albums;
    let ord_b = albums
        .iter()
        .find(|a| a.local_album_id.as_deref() == Some(album_b.as_str()))
        .expect("album b")
        .bundle_ordinal;
    let detail = management.detail(&handle.job_id).expect("detail");

    // 1. Unknown bundle ordinal in SelectedBundles is rejected with Invalid (400).
    let bad = management.apply(
        &handle.job_id,
        ApplyRequest {
            preview_token: handle.preview_token.clone(),
            expected_row_revision: detail.job.row_revision,
            idempotency_key: "apply-bad-ord".to_owned(),
            confirmation: true,
            selection: Some(ApplySelection::SelectedBundles {
                bundle_ordinals: vec![9999],
            }),
        },
        "admin",
    );
    assert!(
        matches!(bad, Err(ManagementError::Invalid(_))),
        "unknown bundle ordinal must be rejected with Invalid, got {bad:?}"
    );

    // 2. AllWritable excluding album B applies ONLY album A.
    let sel = ApplySelection::AllWritable {
        exclude_bundle_ordinals: vec![ord_b],
    };
    management
        .apply(
            &handle.job_id,
            ApplyRequest {
                preview_token: handle.preview_token.clone(),
                expected_row_revision: detail.job.row_revision,
                idempotency_key: "apply-excl-b".to_owned(),
                confirmation: true,
                selection: Some(sel.clone()),
            },
            "admin",
        )
        .expect("selective apply queued");

    // 3. Replaying same idempotency key with DIFFERENT selection is rejected.
    let mismatch = management.apply(
        &handle.job_id,
        ApplyRequest {
            preview_token: handle.preview_token.clone(),
            expected_row_revision: detail.job.row_revision,
            idempotency_key: "apply-excl-b".to_owned(),
            confirmation: true,
            selection: Some(ApplySelection::AllWritable {
                exclude_bundle_ordinals: Vec::new(),
            }),
        },
        "admin",
    );
    assert!(
        matches!(mismatch, Err(ManagementError::Conflict(_))),
        "idempotency replay with different selection must be refused, got {mismatch:?}"
    );

    // Replaying same idempotency key with SAME selection succeeds idempotently.
    let replay = management
        .apply(
            &handle.job_id,
            ApplyRequest {
                preview_token: handle.preview_token.clone(),
                expected_row_revision: detail.job.row_revision,
                idempotency_key: "apply-excl-b".to_owned(),
                confirmation: true,
                selection: Some(sel),
            },
            "admin",
        )
        .expect("idempotent replay");
    assert_eq!(replay.id, handle.job_id);

    while management_step(&managed.library).await {}
    let finished = management.detail(&handle.job_id).expect("finished");
    assert_eq!(finished.job.state.as_str(), "succeeded");
    assert_eq!(finished.job.succeeded_count, 1);

    // Album A moved; Album B stayed untouched at its original path.
    assert!(!before_a.exists(), "album A should have moved");
    assert!(before_b.exists(), "excluded album B must stay untouched");
}

#[tokio::test]
async fn unrelated_root_or_profile_edit_does_not_stale_active_preview_or_abort_apply() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, TypedLibrary,
    };
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::scan::EffectivePolicy;

    let managed = ManagedLibrary::start("scoped-staleness", |_| {}).await;
    // Add a second unrelated root ("extra").
    let extra_dir = managed.scratch.to_path_buf().join("extra");
    std::fs::create_dir_all(&extra_dir).expect("extra dir");
    managed
        .library
        .scans
        .add_root(
            Some("extra".to_owned()),
            extra_dir.to_string_lossy().into_owned(),
            EffectivePolicy::LocalMetadata,
        )
        .expect("extra root adds");
    drain_scans(&managed.library).await;

    let (album, _) = managed.add_album("Scoped Album", 1).await;
    let (handle, _) = managed
        .preview(SelectionKind::Albums, &[&album], "scoped-1")
        .await;

    // 1. Edit an unrelated profile AND global preview retention hours AND the unrelated root "extra".
    managed.edit_settings(|settings: &mut LibraryManagement| {
        settings.preview_retention_hours = 48;
        if let Some(other) = settings
            .profiles
            .iter_mut()
            .find(|p| p.id != lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            other.metadata.scrub_unmanaged_tags = !other.metadata.scrub_unmanaged_tags;
        }
    });
    managed
        .library
        .settings
        .store()
        .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
            let mut next = stored.into_inner();
            if let Some(extra) = next.library_roots.iter_mut().find(|r| r.id == "extra") {
                extra.policy = IdentificationPolicy::Excluded;
            }
            Ok(next)
        })
        .expect("extra root policy updated");
    managed.library.core.refresh_registry();

    let management = managed.management();
    let detail = management.detail(&handle.job_id).expect("detail");
    assert!(
        detail.stale_reasons.is_empty(),
        "unrelated root/profile edits must NOT stale the preview, got {:?}",
        detail.stale_reasons
    );
    assert!(detail.ready_for_confirmation);

    // Apply succeeds cleanly despite those unrelated edits.
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");

    // 2. Contrast: editing the touched profile DOES stale an active preview.
    let (handle2, _) = managed
        .preview_with(SelectionKind::Albums, &[&album], "scoped-2", true)
        .await;
    managed.edit_settings(|settings: &mut LibraryManagement| {
        if let Some(profile) = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            profile.metadata.scrub_unmanaged_tags = !profile.metadata.scrub_unmanaged_tags;
        }
    });
    let stale_detail = management.detail(&handle2.job_id).expect("stale detail");
    assert!(
        !stale_detail.stale_reasons.is_empty(),
        "editing the pinned profile must stale the active preview"
    );
}

#[tokio::test]
async fn per_album_freshness_failure_isolates_and_replan_failed_rebuilds_only_failed() {
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::management::service::ApplyRequest;

    let managed = ManagedLibrary::start("freshness-isolate", |_| {}).await;
    let (album_a, tracks_a) = managed.add_album("Fresh A", 1).await;
    let (album_b, tracks_b) = managed.add_album("Fresh B", 1).await;

    let (handle, _) = managed
        .preview(SelectionKind::Albums, &[&album_a, &album_b], "fresh-1")
        .await;
    let management = managed.management();
    let detail = management.detail(&handle.job_id).expect("detail");

    // Queue apply for both albums, then mutate album B on disk BEFORE apply executes
    // so album B fails freshness while album A succeeds.
    management
        .apply(
            &handle.job_id,
            ApplyRequest {
                preview_token: handle.preview_token.clone(),
                expected_row_revision: detail.job.row_revision,
                idempotency_key: "fresh-apply".to_owned(),
                confirmation: true,
                selection: None,
            },
            "admin",
        )
        .expect("apply queued");

    let path_b = managed.path(&tracks_b[0]);
    droppedneedle_library::test_support::save_tags(&path_b, &[title_edit("Changed Mid-Flight")])
        .expect("mutated B on disk");

    while management_step(&managed.library).await {}
    let finished = management.detail(&handle.job_id).expect("finished");
    assert_eq!(finished.job.succeeded_count, 1, "album A must succeed");
    assert_eq!(finished.job.failed_count, 1, "album B must fail freshness");
    assert!(
        !managed.music.join("Fresh A/01.flac").exists(),
        "album A should have moved"
    );
    let _ = tracks_a;

    // Rescan so album B's modified file is indexed, then call replan_failed.
    rescan(&managed.library).await;
    let replan_handle = management
        .replan_failed(&handle.job_id, "replan-failed-1", "admin")
        .expect("replan_failed queued");
    assert!(management_step(&managed.library).await, "replan runs");

    let albums = management
        .albums(&replan_handle.job_id, -1, 10, &Default::default())
        .expect("replan albums")
        .albums;
    assert_eq!(
        albums.len(),
        1,
        "replan_failed must contain ONLY the failed album"
    );
    assert_eq!(
        albums[0].local_album_id.as_deref(),
        Some(album_b.as_str()),
        "replan_failed must target album B"
    );
}

#[tokio::test]
async fn direct_organize_with_limit_applies_clean_albums_with_safety_gates_and_undo() {
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::DirectOrganizeRequest;

    let managed = ManagedLibrary::start("direct-organize", |_| {}).await;
    let (album_a, _) = managed.add_album("Direct A", 1).await;
    let (album_b, _) = managed.add_album("Direct B", 1).await;
    let (album_c, _) = managed.add_album("Direct C", 1).await;

    let management = managed.management();
    let handle = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                limit: Some(2),
                idempotency_key: "direct-limit-2".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("direct organize queued");
    assert_eq!(handle.selected_album_count, 2);

    // Step worker through planning -> direct apply -> completion.
    while management_step(&managed.library).await {}
    let finished = management.detail(&handle.job_id).expect("finished");
    assert_eq!(finished.job.state.as_str(), "succeeded");
    assert_eq!(finished.job.succeeded_count, 2);
    assert!(
        finished.undo_available_count >= 2,
        "direct organize must produce undoable journal entries"
    );

    // Undo the direct-organize job cleanly.
    let undo = management
        .undo_preview(
            &handle.job_id,
            finished.job.row_revision,
            "direct-undo-1",
            "admin",
        )
        .expect("undo preview queued");
    assert!(management_step(&managed.library).await, "undo plans");
    let undone = management_apply(&managed.library, &undo).await;
    assert_eq!(undone.job.state.as_str(), "succeeded");
    let _ = (album_a, album_b, album_c);

    // Safety gate check: organize one album, externally edit its file on disk,
    // rescan (without marking takeover), then run direct_organize targeting that
    // album - wide=true must run hold_changed and refuse to overwrite the edit.
    let managed_safety = ManagedLibrary::start("direct-organize-safety", |_| {}).await;
    let safety_mgmt = managed_safety.management();
    let (album_d, tracks_d) = managed_safety.add_album("Direct Safety D", 1).await;
    let (org_d, _) = managed_safety
        .preview(SelectionKind::Albums, &[&album_d], "org-d")
        .await;
    let applied_d = management_apply(&managed_safety.library, &org_d).await;
    assert_eq!(applied_d.job.state.as_str(), "succeeded");
    managed_safety
        .edit_outside(&tracks_d[0], title_edit("Do Not Overwrite Me"))
        .await;
    let before_sha = file_sha256(&managed_safety.path(&tracks_d[0]));

    let safe_handle = safety_mgmt
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album_d.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(
                    droppedneedle_library::management::settings::PICARD_ORGANIZER_PROFILE_ID
                        .to_owned(),
                ),
                limit: Some(1),
                idempotency_key: "direct-safety-d".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("direct organize queued for edited album");
    while management_step(&managed_safety.library).await {}
    assert_eq!(
        file_sha256(&managed_safety.path(&tracks_d[0])),
        before_sha,
        "direct organize must hold externally edited files and never overwrite them"
    );
    let safe_detail = safety_mgmt
        .detail(&safe_handle.job_id)
        .expect("safe detail");
    assert!(
        safe_detail.summary.blocked_count > 0,
        "externally edited album must be blocked by direct organize safety gate"
    );
}

#[tokio::test]
async fn replan_preview_album_handles_added_track_collisions_override_skip_and_cas() {
    use droppedneedle_library::management::models::{
        AlbumBucket, DuplicateAction, Eligibility, ManagementError, ReplanAction, SelectionKind,
    };
    use droppedneedle_library::management::service::STALE_REVISION;
    use droppedneedle_library::tags::{TagEdit, TagField};

    let managed = ManagedLibrary::start("inline-replan", |_| {}).await;
    let (album_a, _) = managed.add_album("Replan A", 1).await;
    let (album_b, _) = managed.add_album("Replan B", 1).await;
    let (album_c, tracks_c) = managed.add_album("Replan C", 1).await;

    // Organize C and externally edit it so wide preview blocks C.
    let (org_c, _) = managed
        .preview(SelectionKind::Albums, &[&album_c], "replan-org-c")
        .await;
    let applied_c = management_apply(&managed.library, &org_c).await;
    assert_eq!(applied_c.job.state.as_str(), "succeeded");
    managed
        .edit_outside(&tracks_c[0], title_edit("External Edit On C"))
        .await;

    // Preview A, B, C together.
    let (handle, _) = managed
        .preview_with(
            SelectionKind::Albums,
            &[&album_a, &album_b, &album_c],
            "replan-all",
            true,
        )
        .await;
    let management = managed.management();
    let replan_blocking =
        |job_id: &str, album_id: &str, expected_rev: i64, action: ReplanAction| {
            let mgmt = management.clone();
            let job_id = job_id.to_owned();
            let album_id = album_id.to_owned();
            async move {
                tokio::task::spawn_blocking(move || {
                    mgmt.replan_preview_album(&job_id, &album_id, expected_rev, action)
                })
                .await
                .expect("join replan")
            }
        };
    let detail = management.detail(&handle.job_id).expect("detail");
    let mut rev = detail.job.row_revision;

    // 1. CAS mismatch returns Refused(STALE_REVISION).
    let stale_err =
        replan_blocking(&handle.job_id, &album_a, rev - 1, ReplanAction::SkipAlbum).await;
    assert!(
        matches!(stale_err, Err(ManagementError::Refused(code)) if code == STALE_REVISION),
        "stale row revision must return STALE_REVISION, got {stale_err:?}"
    );

    // 2. Add a second track to Album A on disk, rescan, then replan Album A in place.
    let extra_track = plant(&managed.music, "Replan A/02.flac", "management_full.flac");
    droppedneedle_library::test_support::save_tags(
        &extra_track,
        &[
            TagEdit::verbatim(TagField::Title, vec!["Replan A 2".to_owned()]),
            TagEdit::verbatim(TagField::TrackNumber, vec!["2".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
        ],
    )
    .expect("second track tagged");
    rescan(&managed.library).await;

    let before_albums = management
        .albums(&handle.job_id, -1, 10, &Default::default())
        .expect("before albums")
        .albums;
    let orig_bundle_a = before_albums
        .iter()
        .find(|a| a.local_album_id.as_deref() == Some(album_a.as_str()))
        .expect("album a bundle")
        .bundle_ordinal;

    let replanned_a = replan_blocking(
        &handle.job_id,
        &album_a,
        rev,
        ReplanAction::ReplanCurrentIdentity,
    )
    .await
    .expect("replan album A with added track");
    assert_eq!(
        replanned_a.album.bundle_ordinal, orig_bundle_a,
        "bundle_ordinal must stay unchanged"
    );
    assert_eq!(
        replanned_a.album.items.len(),
        2,
        "newly added track must appear in replanned bundle"
    );
    assert!(
        replanned_a.operation_row_revision > rev,
        "operation_row_revision must bump"
    );
    rev = replanned_a.operation_row_revision;

    // 3. OverrideExternalEdit on blocked Album C unblocks it.
    let replanned_c = replan_blocking(
        &handle.job_id,
        &album_c,
        rev,
        ReplanAction::OverrideExternalEdit,
    )
    .await
    .expect("override external edit on C");
    assert!(
        replanned_c
            .album
            .items
            .iter()
            .all(|item| item.eligibility != Eligibility::Blocked),
        "OverrideExternalEdit must unblock album C, got {:?}",
        replanned_c.album.items
    );
    rev = replanned_c.operation_row_revision;

    // 4. Plant a colliding file at Album B's planned destination, replan with
    // CollisionResolution(KeepIncomingAlternate), and verify it resolves inline.
    let album_b_before = before_albums
        .iter()
        .find(|a| a.local_album_id.as_deref() == Some(album_b.as_str()))
        .expect("album b bundle");
    let dest_b = album_b_before.items[0]
        .dest_rel
        .clone()
        .expect("dest rel for B");
    plant(&managed.music, &dest_b, "management_full.flac");

    let resolved_b = replan_blocking(
        &handle.job_id,
        &album_b,
        rev,
        ReplanAction::CollisionResolution {
            action: DuplicateAction::KeepIncomingAlternate,
            alternate_relative_path: Some("Replan B Alternate/01 - Alt.flac".to_owned()),
        },
    )
    .await
    .expect("inline collision resolution");
    assert!(
        resolved_b
            .album
            .items
            .iter()
            .all(|item| item.eligibility.writes()),
        "KeepIncomingAlternate should make bundle writable, got {:?}",
        resolved_b.album.items
    );
    assert_eq!(
        resolved_b.album.items[0].dest_rel.as_deref(),
        Some("Replan B Alternate/01 - Alt.flac")
    );
    rev = resolved_b.operation_row_revision;

    // 5. SkipAlbum on Album B turns it into a SKIPPED_BY_USER no-op.
    let skipped_b = replan_blocking(&handle.job_id, &album_b, rev, ReplanAction::SkipAlbum)
        .await
        .expect("skip album B");
    assert_eq!(skipped_b.album.bucket, AlbumBucket::Organized);
    assert_eq!(
        skipped_b.album.items[0]
            .facts
            .reason
            .as_ref()
            .map(|r| r.code.as_str()),
        Some("SKIPPED_BY_USER")
    );
}

#[tokio::test]
async fn preview_sample_writes_zero_jobs_or_blobs_and_returns_9_aspect_receipt() {
    use droppedneedle_kernel::runtime_config::sections::{
        GenreSource, NamingScript, ReplayGainMode,
    };
    use droppedneedle_library::management::models::ManagementError;
    use droppedneedle_library::management::sample::SamplePreviewRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let enrichment = Arc::new(ScriptedEnrichment::default());
    let managed =
        ManagedLibrary::start_with("sample-preview", |_| {}, Some(enrichment.clone())).await;
    let management = managed.management();
    let sample_blocking = |req: SamplePreviewRequest| {
        let mgmt = management.clone();
        async move {
            tokio::task::spawn_blocking(move || mgmt.preview_sample(req))
                .await
                .expect("join sample")
        }
    };

    let count_blobs = || -> i64 {
        managed.count("SELECT COUNT(*) FROM library_publish_blobs")
            + managed.count("SELECT COUNT(*) FROM library_publish_blob_refs")
            + managed.count("SELECT COUNT(*) FROM library_management_blobs")
    };

    // 1. Empty library falls back to synthetic ExampleAlbum::OneDisc with zero writes.
    let mut draft = lm::picard_style_organizer_profile();
    draft.metadata.normalize_tags = true;
    draft.genres.enabled = true;
    draft.genres.sources = vec![GenreSource::Listenbrainz];
    draft.enrichment.lyrics.enabled = true;
    draft.enrichment.replaygain.enabled = true;
    draft.enrichment.replaygain.mode = ReplayGainMode::Replace;

    let synthetic = sample_blocking(SamplePreviewRequest {
        profile: draft.clone(),
        naming_scripts: None,
        tagging_scripts: None,
        local_album_id: None,
        root_id: None,
    })
    .await
    .expect("synthetic sample");
    assert!(
        synthetic.is_synthetic,
        "empty library must use synthetic sample"
    );
    assert!(synthetic.local_album_id.is_none());
    assert!(synthetic.tags.normalize_tags);
    assert!(synthetic.lyrics.enabled && synthetic.lyrics.deferred);
    assert!(synthetic.replaygain.enabled && synthetic.replaygain.deferred);
    assert!(synthetic.genres.enabled && synthetic.genres.deferred);
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_operation_jobs"),
        0
    );
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_management_job_snapshots"),
        0
    );
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_management_plan_items"),
        0
    );
    assert_eq!(count_blobs(), 0);

    // 2. Real matched album: returns 9-aspect receipt with zero DB/blob/network side effects.
    let (album, _) = managed.add_album("Real Sample Album", 2).await;
    let jobs_before = managed.count("SELECT COUNT(*) FROM library_operation_jobs");
    let snaps_before = managed.count("SELECT COUNT(*) FROM library_management_job_snapshots");
    let items_before = managed.count("SELECT COUNT(*) FROM library_management_plan_items");
    let artist_links_before = managed.count("SELECT COUNT(*) FROM local_album_artists");
    let blobs_before = count_blobs();

    let mut custom_naming = managed
        .library
        .settings
        .store()
        .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
        .expect("settings")
        .naming_scripts;
    custom_naming.push(NamingScript {
        id: "draft-naming".to_owned(),
        name: "Draft Custom".to_owned(),
        source: "DraftFolder/$if2(%albumartist%,Unknown)/%album%/$num(%tracknumber%,2) - %title%"
            .to_owned(),
        revision: String::new(),
        preset_origin: None,
        preset_version: None,
    });
    draft.organization.naming_script_id = "draft-naming".to_owned();

    let real = sample_blocking(SamplePreviewRequest {
        profile: draft.clone(),
        naming_scripts: Some(custom_naming),
        tagging_scripts: None,
        local_album_id: None,
        root_id: None,
    })
    .await
    .expect("real sample");
    assert!(!real.is_synthetic);
    assert_eq!(real.local_album_id.as_deref(), Some(album.as_str()));
    assert_eq!(real.track_count, 2);
    assert!(real.tags.enabled);
    assert!(real.tags.normalize_tags);
    assert!(real.naming_and_paths.rename_enabled);
    assert!(real.naming_and_paths.move_enabled);
    assert!(
        real.naming_and_paths
            .samples
            .iter()
            .all(|s| s.after_relative_path.starts_with("DraftFolder/")),
        "draft naming script must be rendered in memory, got samples={:?} blockers={:?} warnings={:?}",
        real.naming_and_paths.samples,
        real.blockers,
        real.warnings
    );
    assert!(real.lyrics.enabled && real.lyrics.deferred);
    assert!(real.replaygain.enabled && real.replaygain.deferred);
    assert!(
        enrichment.live_calls.lock().expect("live_calls").is_empty(),
        "preview_sample must never make live HTTP/enrichment calls"
    );
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_operation_jobs"),
        jobs_before
    );
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_management_job_snapshots"),
        snaps_before
    );
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_management_plan_items"),
        items_before
    );
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM local_album_artists"),
        artist_links_before
    );
    assert_eq!(
        count_blobs(),
        blobs_before,
        "preview_sample must write zero blobs"
    );

    // 3. Invalid draft script returns Invalid (400) without saving.
    let bad_script = sample_blocking(SamplePreviewRequest {
        profile: draft.clone(),
        naming_scripts: Some(vec![NamingScript {
            id: "draft-naming".to_owned(),
            name: "Broken".to_owned(),
            source: "$if(unclosed".to_owned(),
            revision: String::new(),
            preset_origin: None,
            preset_version: None,
        }]),
        tagging_scripts: None,
        local_album_id: None,
        root_id: None,
    })
    .await;
    assert!(
        matches!(bad_script, Err(ManagementError::Invalid(_))),
        "broken draft script must return Invalid, got {bad_script:?}"
    );

    // 4. Unknown local_album_id returns NotFound (404).
    let missing = sample_blocking(SamplePreviewRequest {
        profile: lm::picard_style_organizer_profile(),
        naming_scripts: None,
        tagging_scripts: None,
        local_album_id: Some("does-not-exist".to_owned()),
        root_id: None,
    })
    .await;
    assert!(
        matches!(missing, Err(ManagementError::NotFound(_))),
        "unknown local_album_id must return NotFound, got {missing:?}"
    );
}

#[tokio::test]
async fn replan_use_local_tags_applies_to_completion_on_matched_and_unconfirmed_albums() {
    use droppedneedle_library::management::models::{ReplanAction, SelectionKind};
    use droppedneedle_library::tags::{TagEdit, TagField};

    let managed = ManagedLibrary::start("replan-use-local-tags", |_| {}).await;
    let (matched_album, _) = managed.add_album("Matched Local Replan", 1).await;

    // Plant a second album that gets identified with an unconfirmed (ambiguous) match.
    let unconfirmed_file = plant(
        &managed.music,
        "Unconfirmed Local Replan/01.flac",
        "management_full.flac",
    );
    droppedneedle_library::test_support::save_tags(
        &unconfirmed_file,
        &[
            TagEdit::verbatim(TagField::Album, vec!["Unconfirmed Local Replan".to_owned()]),
            TagEdit::verbatim(TagField::Title, vec!["Unconfirmed Local Track".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        ],
    )
    .expect("unconfirmed tagged");
    rescan(&managed.library).await;
    let unconfirmed_track = managed
        .library
        .scan_store
        .track_at("music", "Unconfirmed Local Replan/01.flac")
        .expect("track query")
        .expect("unconfirmed track");
    let unconfirmed_album = managed
        .library
        .scan_store
        .album_for_track(&unconfirmed_track)
        .expect("album query")
        .expect("unconfirmed album");
    let mut recall = ambiguous_recall(&managed.library.identify_store, &unconfirmed_album);
    for (idx, release) in recall.releases.iter_mut().enumerate() {
        release.id = format!("99990001-{idx:04x}-4111-8111-111111111111");
        release.release_group_id = format!("rg-unconfirmed-{idx}");
    }
    managed.scratch.identify.set_recall(recall);
    assert_eq!(managed.library.identification.identify_tick().await, 1);

    let (handle, _) = managed
        .preview(
            SelectionKind::Albums,
            &[&matched_album, &unconfirmed_album],
            "local-replan-1",
        )
        .await;
    let management = managed.management();
    let mut rev = management
        .detail(&handle.job_id)
        .expect("detail")
        .job
        .row_revision;

    for album_id in [&matched_album, &unconfirmed_album] {
        let mgmt = management.clone();
        let job_id = handle.job_id.clone();
        let aid = album_id.clone();
        let res = tokio::task::spawn_blocking(move || {
            mgmt.replan_preview_album(&job_id, &aid, rev, ReplanAction::UseLocalTags)
        })
        .await
        .expect("join")
        .expect("UseLocalTags replan succeeds");
        assert!(
            res.album.items.iter().all(|i| i.eligibility.writes()),
            "UseLocalTags bundle must be writable for {album_id}, got {:?}",
            res.album.items
        );
        rev = res.operation_row_revision;
    }

    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(
        applied.job.state.as_str(),
        "succeeded",
        "applying UseLocalTags on matched + unconfirmed albums must succeed, failed={}",
        applied.job.failed_count
    );
    assert_eq!(applied.job.succeeded_count, 2);

    // Undo after UseLocalTags apply must succeed for both the matched and unconfirmed albums.
    let undo = management
        .undo_preview(
            &handle.job_id,
            applied.job.row_revision,
            "local-replan-undo-1",
            "admin",
        )
        .expect("undo preview queued");
    assert!(management_step(&managed.library).await, "undo plans");
    let undone = management_apply(&managed.library, &undo).await;
    assert_eq!(
        undone.job.state.as_str(),
        "succeeded",
        "undoing UseLocalTags apply must succeed for matched + unconfirmed albums"
    );
    assert_eq!(undone.job.succeeded_count, 2);
    assert_eq!(undone.job.failed_count, 0);
}

#[tokio::test]
async fn overview_respects_deferred_sources_excluded_roots_and_tagging_scripts() {
    use droppedneedle_kernel::runtime_config::sections::{LibraryManagement, TaggingScript};
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::scan::EffectivePolicy;
    use droppedneedle_library::tags::{TagEdit, TagField};

    let managed = ManagedLibrary::start("overview-edge-cases", |_| {}).await;

    // Attach a tagging script to the profile and assign the profile to root "music"
    // so overview compares against it.
    let tag_script_id = "11111111-1111-4111-8111-111111111111";
    managed.edit_settings(|settings: &mut LibraryManagement| {
        settings.default_profile_id = lm::PICARD_ORGANIZER_PROFILE_ID.to_owned();
        settings.tagging_scripts.push(TaggingScript {
            id: tag_script_id.to_owned(),
            name: "Overview Script".to_owned(),
            source: "set comment = \"v1\"".to_owned(),
            revision: String::new(),
            preset_origin: None,
            preset_version: None,
        });
        if let Some(profile) = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            profile
                .metadata
                .tagging_script_ids
                .push(tag_script_id.to_owned());
        }
    });

    let (album_org, _) = managed.add_album("Overview Scripted", 1).await;
    let (album_deferred, _) = managed.add_album("Overview Deferred", 1).await;
    let (album_excl, _) = managed.add_album("Overview Excluded", 1).await;

    // Organize the first album.
    let (h_org, _) = managed
        .preview(SelectionKind::Albums, &[&album_org], "ov-org-1")
        .await;
    let applied = management_apply(&managed.library, &h_org).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");

    // Insert a SOURCES_DEFERRED queue row for album_deferred (must NOT count in needs_call).
    managed
        .db()
        .execute(
            "INSERT OR REPLACE INTO library_management_automatic_queue \
             (local_album_id, queued_at, not_before_at, attempts, last_reason_code) \
             VALUES (?1, 1, 9999999999000, 1, 'SOURCES_DEFERRED')",
            [&album_deferred],
        )
        .expect("deferred queue row");

    // Exclude album_excl AND mark it taken over (excluded must NOT count in needs_call).
    managed
        .db()
        .execute(
            "INSERT INTO library_management_exclusions (local_album_id, reason, excluded_at) \
             VALUES (?1, 'manual', 1)",
            [&album_excl],
        )
        .expect("exclusion row");
    managed
        .db()
        .execute(
            "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
             VALUES (?1, 'files_changed', 1)",
            [&album_excl],
        )
        .expect("takeover row on excluded");

    // Add a LocalMetadata root with an unmatched album (must NOT count in needs_identification).
    let local_dir = managed.scratch.to_path_buf().join("local-only");
    std::fs::create_dir_all(&local_dir).expect("local dir");
    managed
        .library
        .scans
        .add_root(
            Some("local-only".to_owned()),
            local_dir.to_string_lossy().into_owned(),
            EffectivePolicy::LocalMetadata,
        )
        .expect("local root adds");
    let local_file = plant(&local_dir, "LocalUnmatched/01.flac", "management_full.flac");
    droppedneedle_library::test_support::save_tags(
        &local_file,
        &[
            TagEdit::verbatim(TagField::Album, vec!["Local Only Album".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
        ],
    )
    .expect("local tagged");
    rescan(&managed.library).await;

    let ov = managed.management().overview().expect("overview");
    assert_eq!(ov.organized_albums, 1);
    assert_eq!(ov.stale_rules_albums, 0);
    assert_eq!(
        ov.needs_call_albums, 0,
        "SOURCES_DEFERRED and excluded albums must not count in needs_call_albums"
    );
    assert_eq!(
        ov.needs_identification_albums, 0,
        "LocalMetadata root albums must not count in needs_identification_albums"
    );
    assert_eq!(ov.excluded_albums, 1);
    assert_eq!(ov.waiting_clean_albums, 1);

    // Now edit ONLY the attached tagging script -> organized album must flip to stale_rules!
    managed.edit_settings(|settings: &mut LibraryManagement| {
        if let Some(script) = settings
            .tagging_scripts
            .iter_mut()
            .find(|s| s.id == tag_script_id)
        {
            script.source = "set comment = \"v2\"".to_owned();
        }
    });
    let ov_after = managed
        .management()
        .overview()
        .expect("overview after script");
    assert_eq!(ov_after.organized_albums, 0);
    assert_eq!(ov_after.stale_rules_albums, 1);
}

#[tokio::test]
async fn replan_rejects_non_preview_modes_normalizes_without_cross_root_move_and_blocks_intra_bundle_alternate()
 {
    use droppedneedle_library::management::models::{
        DuplicateAction, Eligibility, ManagementError, ReplanAction, Selection, SelectionKind,
    };
    use droppedneedle_library::management::service::PreviewRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::scan::EffectivePolicy;

    let managed = ManagedLibrary::start("replan-guards", |_| {}).await;
    let extra_dir = managed.scratch.to_path_buf().join("dest-root");
    std::fs::create_dir_all(&extra_dir).expect("dest dir");
    managed
        .library
        .scans
        .add_root(
            Some("dest".to_owned()),
            extra_dir.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("dest root adds");
    drain_scans(&managed.library).await;

    let (album_a, _) = managed.add_album("Guard A", 2).await;
    let management = managed.management();

    // 1. Cross-root preview -> NormalizeTags must NOT move files to target_root_id ("dest").
    let cross_handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album_a.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed
                    .library
                    .core
                    .policy_revision()
                    .expect("policy revision"),
                idempotency_key: Some("cross-root-norm".to_owned()),
                target_root_id: Some("dest".to_owned()),
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("cross-root preview queued");
    assert!(management_step(&managed.library).await, "cross-root plans");
    let rev = management
        .detail(&cross_handle.job_id)
        .expect("detail")
        .job
        .row_revision;
    let norm = {
        let mgmt = management.clone();
        let jid = cross_handle.job_id.clone();
        let aid = album_a.clone();
        tokio::task::spawn_blocking(move || {
            mgmt.replan_preview_album(&jid, &aid, rev, ReplanAction::NormalizeTags)
        })
        .await
        .expect("join")
        .expect("NormalizeTags succeeds")
    };
    assert!(
        norm.album
            .items
            .iter()
            .all(|i| { i.dest_root.as_deref() == Some("music") && !i.diff.path_changed }),
        "NormalizeTags must stay in source root with no move, got {:?}",
        norm.album.items
    );

    // 2. OverrideExternalEdit on a non-automatic root emits Warning even without takeover mark.
    let ov_rev = norm.operation_row_revision;
    let overridden = {
        let mgmt = management.clone();
        let jid = cross_handle.job_id.clone();
        let aid = album_a.clone();
        tokio::task::spawn_blocking(move || {
            mgmt.replan_preview_album(&jid, &aid, ov_rev, ReplanAction::OverrideExternalEdit)
        })
        .await
        .expect("join")
        .expect("OverrideExternalEdit succeeds")
    };
    assert!(
        overridden
            .album
            .items
            .iter()
            .all(|i| { i.eligibility == Eligibility::Warning && !i.facts.warnings.is_empty() }),
        "OverrideExternalEdit must always warn on writable items"
    );

    // 3. CollisionResolution(KeepIncomingAlternate) pointing at sibling track's destination
    // must block with POSITION_COLLISION.
    let (h_coll, items_coll) = managed
        .preview(SelectionKind::Albums, &[&album_a], "coll-intra")
        .await;
    let dest0 = items_coll[0].dest_rel.clone().expect("dest 0");
    let dest1 = items_coll[1].dest_rel.clone().expect("dest 1");
    plant(&managed.music, &dest0, "management_full.flac");
    let coll_rev = management
        .detail(&h_coll.job_id)
        .expect("detail")
        .job
        .row_revision;
    let intra = {
        let mgmt = management.clone();
        let jid = h_coll.job_id.clone();
        let aid = album_a.clone();
        tokio::task::spawn_blocking(move || {
            mgmt.replan_preview_album(
                &jid,
                &aid,
                coll_rev,
                ReplanAction::CollisionResolution {
                    action: DuplicateAction::KeepIncomingAlternate,
                    alternate_relative_path: Some(dest1),
                },
            )
        })
        .await
        .expect("join")
        .expect("replan runs")
    };
    assert!(
        intra.album.items.iter().any(|i| {
            i.facts.reason.as_ref().map(|r| r.code.as_str()) == Some("POSITION_COLLISION")
        }),
        "alternate colliding with sibling track must block with POSITION_COLLISION, got {:?}",
        intra.album.items
    );

    // 4. Undo preview (non-JobMode::Preview) must be rejected by replan_preview_album.
    std::fs::remove_file(managed.music.join(&dest0)).expect("remove collider");
    let (h_apply, _) = managed
        .preview(SelectionKind::Albums, &[&album_a], "for-undo")
        .await;
    let applied = management_apply(&managed.library, &h_apply).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let undo = management
        .undo_preview(
            &h_apply.job_id,
            applied.job.row_revision,
            "undo-guard",
            "admin",
        )
        .expect("undo preview");
    assert!(management_step(&managed.library).await, "undo plans");
    let undo_rev = management
        .detail(&undo.job_id)
        .expect("undo detail")
        .job
        .row_revision;
    let refused = {
        let mgmt = management.clone();
        let jid = undo.job_id.clone();
        let aid = album_a.clone();
        tokio::task::spawn_blocking(move || {
            mgmt.replan_preview_album(&jid, &aid, undo_rev, ReplanAction::SkipAlbum)
        })
        .await
        .expect("join")
    };
    assert!(
        matches!(refused, Err(ManagementError::Conflict(_))),
        "replan_preview_album must reject Undo previews, got {refused:?}"
    );
}

#[tokio::test]
async fn local_cache_only_skips_unkeyed_acoustid_and_sample_and_search_behave_accurately() {
    use droppedneedle_kernel::runtime_config::sections::{
        FieldMode, ReplayGainMode, TaggingScript,
    };
    use droppedneedle_library::management::models::{AlbumFilter, Selection, SelectionKind};
    use droppedneedle_library::management::sample::SamplePreviewRequest;
    use droppedneedle_library::management::service::PreviewRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::test_support::ScriptedEnrichment;

    // 1. Unkeyed AcoustID id-only field must NOT defer "acoustid" in LocalCacheOnly.
    let enrichment = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::start_with(
        "unkeyed-acoustid",
        |profile| {
            for field in &mut profile.metadata.fields {
                if field.field == "acoustid_id" {
                    field.mode = FieldMode::Replace;
                } else if field.field == "acoustid_fingerprint" {
                    field.mode = FieldMode::Disabled;
                }
            }
        },
        Some(enrichment.clone()),
    )
    .await;
    let management = managed.management();

    // 2. Synthetic sample honors Disabled/Preserve field modes, ReplayGain Preserve,
    // lyrics write flags, musicbrainz credits, and post-script naming variables.
    let mut draft = lm::picard_style_organizer_profile();
    for field in &mut draft.metadata.fields {
        if field.field == "acoustid_id" || field.field == "acoustid_fingerprint" {
            field.mode = FieldMode::Disabled;
        }
    }
    draft.enrichment.replaygain.enabled = true;
    draft.enrichment.replaygain.mode = ReplayGainMode::Preserve;
    draft.enrichment.lyrics.enabled = true;
    draft.enrichment.lyrics.write_plain = false;
    draft.enrichment.lyrics.write_synced = false;
    draft.metadata.tagging_script_ids = vec!["syn-tag".to_owned()];
    let syn = {
        let mgmt = management.clone();
        let req = SamplePreviewRequest {
            profile: draft,
            naming_scripts: None,
            tagging_scripts: Some(vec![TaggingScript {
                id: "syn-tag".to_owned(),
                name: "Rewrite Album".to_owned(),
                source: "set album = \"ScriptedAlbumName\"".to_owned(),
                revision: String::new(),
                preset_origin: None,
                preset_version: None,
            }]),
            local_album_id: None,
            root_id: Some("   ".to_owned()),
        };
        tokio::task::spawn_blocking(move || mgmt.preview_sample(req))
            .await
            .expect("join")
            .expect("synthetic sample")
    };
    assert!(!syn.identity_and_credits.acoustid_enabled);
    assert!(!syn.will_fetch_on_apply.iter().any(|s| s == "acoustid"));
    assert!(!syn.replaygain.deferred);
    assert!(!syn.lyrics.deferred);
    assert!(
        syn.will_fetch_on_apply.iter().any(|s| s == "musicbrainz"),
        "credits_wanted must mark musicbrainz in synthetic will_fetch_on_apply, got {:?}",
        syn.will_fetch_on_apply
    );
    assert!(syn.identity_and_credits.deferred);
    assert!(
        syn.naming_and_paths.samples[0]
            .after_relative_path
            .contains("ScriptedAlbumName"),
        "synthetic path must use post-script album value, got {:?}",
        syn.naming_and_paths.samples
    );

    // 3. Real albums (add a seed album first so album_a/album_b get folder titles)
    // with unkeyed acoustid_id must not defer "acoustid".
    let _ = managed.add_album("Seed Album", 1).await;
    let (album_a, _) = managed.add_album("100%_Literal", 1).await;
    let (album_b, _) = managed.add_album("100XLiteral", 1).await;
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album_a.clone(), album_b.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed
                    .library
                    .core
                    .policy_revision()
                    .expect("policy revision"),
                idempotency_key: Some("unkeyed-acoustid-1".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("preview queued");
    assert!(management_step(&managed.library).await, "planning runs");
    assert!(enrichment.live_calls.lock().expect("live_calls").is_empty());

    let page = management
        .albums(&handle.job_id, -1, 10, &AlbumFilter::default())
        .expect("albums");
    for album in &page.albums {
        assert!(
            !album.will_fetch_on_apply.iter().any(|s| s == "acoustid"),
            "unkeyed acoustid_id must not defer acoustid, got {:?}",
            album.will_fetch_on_apply
        );
    }

    // 4. LIKE wildcard escaping: searching "100%_" matches ONLY "100%_Literal", not "100XLiteral".
    let escaped = management
        .albums(
            &handle.job_id,
            -1,
            10,
            &AlbumFilter {
                search: Some("100%_".to_owned()),
                ..Default::default()
            },
        )
        .expect("escaped search");
    assert_eq!(escaped.albums.len(), 1);
    assert_eq!(
        escaped.albums[0].local_album_id.as_deref(),
        Some(album_a.as_str())
    );
}

#[tokio::test]
async fn disabling_automatic_root_stales_automatic_preview() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;

    let managed = ManagedLibrary::start("disable-auto-stale", |_| {}).await;
    let (album, _) = managed.add_album("Auto Disable Album", 1).await;
    managed.activate().await;

    managed
        .library
        .identification
        .queue_automatic_management(&album);
    assert!(
        automatic_next(&managed.library).await,
        "automatic job queued"
    );
    let (history, _) = managed
        .management()
        .history(Default::default())
        .expect("history");
    let auto_job_id = history
        .iter()
        .find(|h| h.origin != "manual")
        .expect("automatic job")
        .job
        .id
        .clone();

    // Disable automatic management on root "music" -> stale_reasons must report it.
    managed.edit_settings(|settings: &mut LibraryManagement| {
        if let Some(assignment) = settings
            .root_assignments
            .iter_mut()
            .find(|a| a.root_id == "music")
        {
            assignment.enabled = false;
        }
    });

    // Step planning if still queued so detail() evaluates stale_reasons in Ready,
    // or verify via detail/stale_reasons when ready.
    let detail = managed.management().detail(&auto_job_id).expect("detail");
    if detail.job.state.as_str() == "queued" {
        // Planning will run; after disabling enabled=false, apply_automatic must not apply stale plan.
        while management_step(&managed.library).await {}
        let after = managed.management().detail(&auto_job_id).expect("after");
        assert!(
            !after.stale_reasons.is_empty() || after.job.state.as_str() != "succeeded",
            "disabling automatic root must prevent in-flight automatic apply from succeeding: {after:?}"
        );
    } else {
        assert!(!detail.stale_reasons.is_empty());
    }
}

#[tokio::test]
async fn undo_counts_and_history_exclude_already_undone_bundles() {
    use droppedneedle_library::management::models::{
        SelectionKind, UndoMode, UndoOutcome, UndoRequest,
    };

    let managed = ManagedLibrary::start("undo-counts-exclude", |_| {}).await;
    let (album_a, _) = managed.add_album("Undo First Album", 1).await;
    let (album_b, _) = managed.add_album("Undo Second Album", 1).await;
    let management = managed.management();

    let (handle, _) = managed
        .preview(SelectionKind::Albums, &[&album_a, &album_b], "apply-two")
        .await;
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let apply_job_id = handle.job_id.clone();

    // Before any undo: both detail and batched history report 2 undoable tracks with an expiry.
    let before_detail = management.detail(&apply_job_id).expect("detail before");
    assert_eq!(before_detail.undo_available_count, 2);
    assert!(before_detail.undo_expires_at.is_some());

    let (history_before, _) = management.history(Default::default()).expect("history");
    let row_before = history_before
        .iter()
        .find(|item| item.job.id == apply_job_id)
        .expect("apply row in history");
    assert_eq!(row_before.undo_available_count, 2);
    assert!(row_before.undo_expires_at.is_some());

    // Partial undo of bundle ordinal 0 decrements undo_available_count to 1 in detail & history.
    let partial = management
        .undo(
            &apply_job_id,
            UndoRequest {
                expected_row_revision: before_detail.job.row_revision,
                idempotency_key: "partial-undo-0".to_owned(),
                mode: UndoMode::Direct,
                bundle_ordinals: Some(vec![0]),
            },
            "admin",
        )
        .expect("partial undo");
    assert!(matches!(partial, UndoOutcome::Queued { .. }));
    while management_step(&managed.library).await {}

    let mid_detail = management.detail(&apply_job_id).expect("detail mid");
    assert_eq!(mid_detail.undo_available_count, 1);
    assert!(mid_detail.undo_expires_at.is_some());

    let (history_mid, _) = management.history(Default::default()).expect("history mid");
    let row_mid = history_mid
        .iter()
        .find(|item| item.job.id == apply_job_id)
        .expect("apply row in mid history");
    assert_eq!(row_mid.undo_available_count, 1);
    assert!(row_mid.undo_expires_at.is_some());

    // Undoing the remaining bundle drops undo_available_count to 0 and clears undo_expires_at.
    let rest = management
        .undo(
            &apply_job_id,
            UndoRequest {
                expected_row_revision: mid_detail.job.row_revision,
                idempotency_key: "partial-undo-1".to_owned(),
                mode: UndoMode::Direct,
                bundle_ordinals: Some(vec![1]),
            },
            "admin",
        )
        .expect("remaining undo");
    assert!(matches!(rest, UndoOutcome::Queued { .. }));
    while management_step(&managed.library).await {}

    let after_detail = management.detail(&apply_job_id).expect("detail after");
    assert_eq!(after_detail.undo_available_count, 0);
    assert_eq!(after_detail.undo_expires_at, None);

    let (history_after, _) = management
        .history(Default::default())
        .expect("history after");
    let row_after = history_after
        .iter()
        .find(|item| item.job.id == apply_job_id)
        .expect("apply row in after history");
    assert_eq!(row_after.undo_available_count, 0);
    assert_eq!(row_after.undo_expires_at, None);
}

#[tokio::test]
async fn preview_activity_mode_progress_and_stateless_preflight() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_library::activity::feed::WorkKind;
    use droppedneedle_library::management::activation::ActivationPreflightRequest;
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::sample::SamplePreviewRequest;
    use droppedneedle_library::management::service::PreviewRequest;

    let managed = ManagedLibrary::start("preview-progress-activity", |_| {}).await;
    let mut album_ids = Vec::new();
    for idx in 1..=6 {
        let (album_id, _) = managed.add_album(&format!("Progress Album {idx}"), 1).await;
        album_ids.push(album_id);
    }
    let management = managed.management();

    // Queue a 6-album preview without stepping it yet, so it is live in the activity feed.
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let profile_id = current.settings.default_profile_id.clone();
    let expected_profile_name = current
        .settings
        .profiles
        .iter()
        .find(|p| p.id == profile_id)
        .expect("default profile")
        .name
        .clone();
    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: album_ids.clone(),
                    catalog_filter: None,
                },
                profile_id: Some(profile_id.clone()),
                expected_settings_revision: current.settings_revision.clone(),
                expected_policy_revision: policy_rev.clone(),
                idempotency_key: Some("preview-activity-progress".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("create preview");

    // (a) Activity feed joins library_management_job_snapshots and reports mode="preview",
    // phase="planning", and the pinned profile name.
    let queued_feed = tokio::task::spawn_blocking({
        let activity = managed.library.activity.clone();
        move || activity.library_activity(true)
    })
    .await
    .expect("spawn_blocking activity")
    .expect("activity feed");
    let work = queued_feed
        .work_items
        .iter()
        .find(|item| item.id == handle.job_id)
        .expect("preview job present in activity feed");
    assert_eq!(work.kind, WorkKind::LibraryManagement);
    assert_eq!(work.mode.as_deref(), Some("preview"));
    assert_eq!(work.phase.as_deref(), Some("planning"));
    assert_eq!(
        work.profile_name.as_deref(),
        Some(expected_profile_name.as_str())
    );

    // (b) Running plan_preview records expected_work_count and incremental completed_count
    // updates via event_revision bumps AND bumps the `'operation'` event stream revision.
    let op_stream_before = tokio::task::spawn_blocking({
        let activity = managed.library.activity.clone();
        move || activity.library_activity(true)
    })
    .await
    .expect("spawn_blocking activity before")
    .expect("activity feed before")
    .revisions
    .get("operation")
    .copied()
    .unwrap_or(0);
    assert!(
        op_stream_before >= 1,
        "creating a preview must bump the operation stream revision"
    );
    let before = management.detail(&handle.job_id).expect("queued detail");
    let initial_event_rev = before.job.event_revision;
    assert!(management_step(&managed.library).await);
    let ready = management.detail(&handle.job_id).expect("ready detail");
    assert_eq!(ready.job.state.as_str(), "ready");
    assert_eq!(ready.summary.bundle_count, 6);
    assert!(
        ready.job.event_revision >= initial_event_rev + 4,
        "expected incremental planning progress bumps in event_revision (before={initial_event_rev}, after={})",
        ready.job.event_revision
    );
    let op_stream_after = tokio::task::spawn_blocking({
        let activity = managed.library.activity.clone();
        move || activity.library_activity(true)
    })
    .await
    .expect("spawn_blocking activity after")
    .expect("activity feed after")
    .revisions
    .get("operation")
    .copied()
    .unwrap_or(0);
    assert!(
        op_stream_after >= op_stream_before + 4,
        "expected incremental operation stream bumps during planning (before={op_stream_before}, after={op_stream_after})"
    );

    // Never-managed preview items defer full-file SHA-256 hashing while pinning
    // exact FileStat for fail-closed verification at apply time.
    let page = management
        .items(&handle.job_id, -1, 50, &Default::default())
        .expect("items");
    assert_eq!(page.items.len(), 6);
    for item in &page.items {
        assert!(
            item.fingerprint.is_empty(),
            "never-managed preview item should defer source SHA-256 hashing"
        );
        let plan = item.desired.plan.as_ref().expect("planned item");
        assert!(plan.fingerprint.sha256.is_empty());
        assert!(
            plan.fingerprint.stat.is_some(),
            "deferred preview item must pin exact FileStat"
        );
    }

    // (c) Stateless activation preflight succeeds cleanly (skipping full-file source hashing)
    // and sample receipt exposes album_has_cover.
    let mut proposed = current.settings.clone();
    proposed.root_assignments.retain(|a| a.root_id != "music");
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            enabled: true,
            profile_id: Some(profile_id.clone()),
            automatic_scan_discovered: false,
            automatic_acquisitions: true,
            automatic_drop_imports: false,
            ..LibraryManagementRootAssignment::default()
        });
    let preflight = tokio::task::spawn_blocking({
        let management = management.clone();
        let expected_settings_revision = current.settings_revision.clone();
        move || {
            management.activation_preflight(
                ActivationPreflightRequest {
                    root_id: "music".to_owned(),
                    settings: proposed,
                    expected_settings_revision,
                    expected_policy_revision: policy_rev,
                    sample_size: Some(5),
                },
                "admin",
            )
        }
    })
    .await
    .expect("spawn_blocking preflight")
    .expect("activation preflight");
    assert_eq!(preflight.sampled_albums.len(), 5);
    assert_eq!(preflight.total_root_albums, 6);

    let profile = current
        .settings
        .profiles
        .iter()
        .find(|p| p.id == profile_id)
        .expect("default profile")
        .clone();
    let receipt = tokio::task::spawn_blocking({
        let management = management.clone();
        let album_id = album_ids[0].clone();
        move || {
            management.preview_sample(SamplePreviewRequest {
                profile,
                naming_scripts: None,
                tagging_scripts: None,
                local_album_id: Some(album_id),
                root_id: None,
            })
        }
    })
    .await
    .expect("spawn_blocking preview_sample")
    .expect("sample receipt");
    assert_eq!(
        receipt.local_album_id.as_deref(),
        Some(album_ids[0].as_str())
    );
    assert!(!receipt.album_has_cover);
}

#[tokio::test]
async fn stale_rules_only_preview_plans_only_stale_albums() {
    use droppedneedle_kernel::runtime_config::sections::{FieldMode, LibraryManagement};
    use droppedneedle_library::management::enrich::{CachePeek, Cover, LyricsFound, credit_asked};
    use droppedneedle_library::management::models::{Eligibility, Selection, SelectionKind};
    use droppedneedle_library::management::service::{DirectOrganizeRequest, PreviewRequest};
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::tags::{TagEdit, TagField};
    use droppedneedle_library::test_support::ScriptedEnrichment;
    use droppedneedle_library::test_support::save_tags;

    let mut cover = Vec::new();
    image::RgbImage::from_pixel(8, 8, image::Rgb([40, 120, 200]))
        .write_to(
            &mut std::io::Cursor::new(&mut cover),
            image::ImageFormat::Png,
        )
        .expect("png");
    let synced = "[00:01.00] Stale words\n".to_owned();
    let found = LyricsFound {
        plain: None,
        synced: Some(synced.clone()),
    };
    let scripted = Arc::new(ScriptedEnrichment {
        cached_lyrics: Some(CachePeek::Hit(Some(found.clone()))),
        lyrics: Some(found),
        cached_cover: None,
        cover: Some(Cover {
            bytes: cover,
            mime: "image/png".to_owned(),
        }),
        ..Default::default()
    });
    *scripted.relations.lock().expect("lock") =
        Some(droppedneedle_library::matching::model::ReleaseRelations::default());

    let managed = ManagedLibrary::scripted(
        "stale-rules-loop",
        |profile| {
            profile.genres.enabled = false;
            profile.artwork.embedded_enabled = false;
            profile.artwork.external_enabled = false;
            profile.artwork.use_edition_cover = false;
            profile.enrichment.lyrics.enabled = false;
            profile.enrichment.replaygain.enabled = false;
            let credits: Vec<String> = profile
                .metadata
                .fields
                .iter()
                .filter(|field| credit_asked(profile, &field.field).is_some())
                .map(|field| field.field.clone())
                .collect();
            for field in &mut profile.metadata.fields {
                if credits.contains(&field.field)
                    || matches!(field.field.as_str(), "acoustid_id" | "acoustid_fingerprint")
                {
                    field.mode = FieldMode::Preserve;
                }
            }
        },
        Arc::clone(&scripted),
    )
    .await;
    managed.edit_settings(|settings: &mut LibraryManagement| {
        settings.default_profile_id = lm::PICARD_ORGANIZER_PROFILE_ID.to_owned();
    });

    let (stale_1, stale_1_tracks) = managed.add_album("Stale Rules One", 1).await;
    let (stale_2, stale_2_tracks) = managed.add_album("Stale Rules Two", 1).await;
    let (stale_3, stale_3_tracks) = managed.add_album("Stale Rules Three", 1).await;
    let (waiting_album, _) = managed.add_album("Waiting Unorganized", 1).await;
    let (excluded_stale, _) = managed.add_album("Excluded Stale", 1).await;

    save_tags(
        &managed.path(&stale_3_tracks[0]),
        &[TagEdit::verbatim(
            TagField::Lyrics,
            vec!["Kept words".to_owned()],
        )],
    )
    .expect("seed lyrics tag");
    rescan(&managed.library).await;

    // Organize stale_1, stale_2, stale_3, and excluded_stale under the initial profile.
    let (org_handle, _) = managed
        .preview(
            SelectionKind::Albums,
            &[&stale_1, &stale_2, &stale_3, &excluded_stale],
            "stale-seed-organize",
        )
        .await;
    let applied = management_apply(&managed.library, &org_handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");

    // Exclude excluded_stale so it must not count or be planned as stale.
    managed
        .db()
        .execute(
            "INSERT INTO library_management_exclusions (local_album_id, reason, excluded_at) \
             VALUES (?1, 'manual', 1)",
            [&excluded_stale],
        )
        .expect("exclude album");

    let stale_1_audio = managed.path(&stale_1_tracks[0]);
    let stale_2_audio = managed.path(&stale_2_tracks[0]);
    let stale_3_audio = managed.path(&stale_3_tracks[0]);
    std::fs::write(stale_1_audio.with_extension("lrc"), synced.as_bytes()).expect("stale_1 lrc");
    std::fs::write(
        stale_2_audio.with_extension("lrc"),
        b"[00:02.00] Other words\n",
    )
    .expect("stale_2 lrc");
    std::fs::write(
        stale_3_audio.with_extension("lrc"),
        b"[00:03.00] Other words\n",
    )
    .expect("stale_3 lrc");
    for audio in [&stale_2_audio, &stale_3_audio] {
        std::fs::write(
            audio.parent().expect("album folder").join("cover.jpg"),
            b"existing cover",
        )
        .expect("album cover");
    }

    // Enable lyrics and external covers while keeping genres, embedded art,
    // and edition-cover replacement off.
    managed.edit_settings(|settings: &mut LibraryManagement| {
        if let Some(profile) = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            profile.enrichment.lyrics.enabled = true;
            profile.enrichment.lyrics.write_plain = true;
            profile.enrichment.lyrics.write_synced = true;
            profile.enrichment.lyrics.preserve_existing = true;
            profile.artwork.external_enabled = true;
            profile.artwork.embedded_enabled = false;
            profile.artwork.use_edition_cover = false;
            profile.genres.enabled = false;
        }
    });

    let overview = managed.management().overview().expect("overview");
    assert_eq!(overview.stale_rules_albums, 3);
    assert_eq!(overview.roots.len(), 1);
    assert_eq!(overview.roots[0].stale_rules_albums, 3);

    // Create a root-wide preview scoped strictly to stale_rules_only.
    let management = managed.management();
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                expected_settings_revision: current.settings_revision.clone(),
                expected_policy_revision: policy_rev,
                idempotency_key: Some("stale-rules-only-run".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: true,
            },
            "admin",
        )
        .expect("create stale_rules_only preview");

    assert!(management_step(&managed.library).await);
    let detail = management.detail(&handle.job_id).expect("detail");
    assert_eq!(detail.job.state.as_str(), "ready");
    assert_eq!(detail.summary.bundle_count, 3);
    assert_eq!(detail.summary.organized_bundle_count, 3);
    assert_eq!(detail.summary.deferred_no_change_bundle_count, 1);
    assert_eq!(detail.summary.deferred_bundle_count, 1);
    assert_eq!(detail.summary.ready_bundle_count, 0);
    assert_eq!(detail.summary.needs_call_bundle_count, 0);

    let page = management
        .items(&handle.job_id, -1, 50, &Default::default())
        .expect("items");
    let planned_albums: std::collections::BTreeSet<String> = page
        .items
        .iter()
        .map(|item| item.album_id.clone())
        .collect();
    assert_eq!(
        planned_albums,
        std::collections::BTreeSet::from([stale_1.clone(), stale_2.clone(), stale_3.clone()]),
        "stale_rules_only must plan only the non-excluded, non-taken-over stale albums"
    );
    assert!(!planned_albums.contains(&waiting_album));
    assert!(!planned_albums.contains(&excluded_stale));

    let item = |album: &str| {
        page.items
            .iter()
            .find(|item| item.album_id == album)
            .expect("planned album item")
    };
    let stale_1_item = item(&stale_1);
    assert_eq!(stale_1_item.diff.deferred_sources, vec!["cover".to_owned()]);
    assert_eq!(
        managed.outcome(&stale_1_tracks[0]).as_deref(),
        Some("managed")
    );
    let stale_2_item = item(&stale_2);
    assert!(
        stale_2_item
            .facts
            .warnings
            .iter()
            .any(|warning| warning.contains("already exists, so its lyrics are kept")),
        "stale_2 kept .lrc warning: {:?}",
        stale_2_item.facts.warnings
    );
    assert!(stale_2_item.diff.deferred_sources.is_empty());
    assert_eq!(
        managed.outcome(&stale_2_tracks[0]).as_deref(),
        Some("succeeded")
    );
    let stale_3_item = item(&stale_3);
    assert_eq!(stale_3_item.eligibility, Eligibility::Eligible);
    assert!(stale_3_item.diff.deferred_sources.is_empty());
    assert_eq!(
        managed.outcome(&stale_3_tracks[0]).as_deref(),
        Some("succeeded")
    );

    let asked = scripted.lyrics_asked.lock().expect("asked").clone();
    assert_eq!(asked.len(), 2, "lyrics asked: {asked:?}");
    assert!(
        !asked.iter().any(|album| album == "Stale Rules Three"),
        "stale_3 plain lyrics were already met: {asked:?}"
    );
    assert!(
        scripted.live_calls.lock().expect("live").is_empty(),
        "cache-only review made live calls"
    );

    let after = managed.management().overview().expect("overview after");
    assert_eq!(after.stale_rules_albums, 0);
    assert_eq!(after.organized_albums, 2);
    assert_eq!(after.waiting_clean_albums, 2);

    let direct = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![stale_1.clone()],
                    catalog_filter: None,
                },
                profile_id: None,
                limit: None,
                idempotency_key: "stale-direct-1".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("direct organize stale_1");
    assert_eq!(direct.selected_album_count, 1);
    while management_step(&managed.library).await {}
    let live = scripted.live_calls.lock().expect("live").clone();
    assert!(
        live.iter().any(|call| call == "front_cover"),
        "live calls: {live:?}"
    );
    let cover_path = managed
        .path(&stale_1_tracks[0])
        .parent()
        .expect("album folder")
        .join("cover.png");
    assert!(
        cover_path.is_file(),
        "cover.png written at {}",
        cover_path.display()
    );
    assert_eq!(
        managed.outcome(&stale_1_tracks[0]).as_deref(),
        Some("succeeded")
    );
}

#[tokio::test]
async fn deferred_fingerprint_apply_safety_and_undo() {
    use droppedneedle_kernel::runtime_config::sections::FieldMode;
    use droppedneedle_library::management::enrich::{Cover, LyricsFound, credit_asked};
    use droppedneedle_library::management::genre::Candidate;
    use droppedneedle_library::management::models::{
        Selection, SelectionKind, UndoMode, UndoOutcome, UndoRequest,
    };
    use droppedneedle_library::management::service::PreviewRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::management::takeover;
    use droppedneedle_library::tags::{TagEdit, TagField, read_fields};
    use droppedneedle_library::test_support::ScriptedEnrichment;
    use droppedneedle_library::test_support::save_tags_with_pictures;

    // The preview reads caches only; applying it looks up the genre, the
    // lyrics and the cover it waited for.
    let mut cover = Vec::new();
    image::RgbImage::from_pixel(8, 8, image::Rgb([200, 30, 30]))
        .write_to(
            &mut std::io::Cursor::new(&mut cover),
            image::ImageFormat::Png,
        )
        .expect("png");
    // No credits are written, so the only warnings a file gets are those
    // of the sources it waits for, and filling them in clears them.
    let managed = ManagedLibrary::scripted(
        "deferred-fp-safety",
        |profile| {
            profile.enrichment.lyrics.enabled = true;
            let credits: Vec<String> = profile
                .metadata
                .fields
                .iter()
                .filter(|field| credit_asked(profile, &field.field).is_some())
                .map(|field| field.field.clone())
                .collect();
            for field in &mut profile.metadata.fields {
                if credits.contains(&field.field) {
                    field.mode = FieldMode::Preserve;
                }
            }
        },
        Arc::new(ScriptedEnrichment {
            listenbrainz: Some(vec![Candidate {
                name: "Shoegaze".to_owned(),
                count: Some(10),
                curated: true,
            }]),
            lyrics: Some(LyricsFound {
                plain: Some("Plain words".to_owned()),
                synced: Some("[00:01.00]Plain words\n".to_owned()),
            }),
            cover: Some(Cover {
                bytes: cover,
                mime: "image/png".to_owned(),
            }),
            ..Default::default()
        }),
    )
    .await;
    let (album_a, tracks_a) = managed.add_album("Deferred Clean Album", 1).await;
    let (album_b, tracks_b) = managed.add_album("Deferred Mutated Album", 1).await;
    // Nothing to replace: a looked-up value only fills a gap.
    for track in [&tracks_a[0], &tracks_b[0]] {
        save_tags_with_pictures(
            &managed.path(track),
            &[TagEdit::verbatim(TagField::Genre, Vec::new())],
            Some(&[]),
        )
        .expect("genre and art taken off");
    }
    rescan(&managed.library).await;

    // Record exact original SHA-256 of Album A before preview.
    let rel_a: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&tracks_a[0]],
            |row| row.get(0),
        )
        .expect("rel_a");
    let orig_sha_a =
        droppedneedle_library::publish::paths::hash_regular_file(&managed.music.join(&rel_a))
            .expect("hash orig a")
            .sha256;

    // 1. Preview both never-managed albums -> fingerprints are deferred + FileStat-pinned.
    let management = managed.management();
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("settings");
    let policy_rev = managed.library.core.policy_revision().expect("policy");
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album_a.clone(), album_b.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: current.settings_revision.clone(),
                expected_policy_revision: policy_rev.clone(),
                idempotency_key: Some("deferred-preview-both".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("create preview");
    assert!(management_step(&managed.library).await);
    let items = management
        .items(&handle.job_id, -1, 50, &Default::default())
        .expect("items")
        .items;
    assert_eq!(items.len(), 2);
    for item in &items {
        assert!(
            item.fingerprint.is_empty(),
            "never-managed hash is deferred"
        );
        let plan = item.desired.plan.as_ref().expect("plan");
        assert!(plan.fingerprint.sha256.is_empty());
        assert!(plan.fingerprint.stat.is_some(), "FileStat must be pinned");
        assert!(
            ["listenbrainz", "lrclib", "cover"].iter().all(|source| item
                .diff
                .deferred_sources
                .iter()
                .any(|s| s == source)),
            "{:?}",
            item.diff.deferred_sources
        );
    }

    // 2. Modify Album B on disk AFTER preview and BEFORE apply -> must be
    // rejected, though its lookups would replan it. A tag no rule manages
    // changes no planned field: only the pinned bytes tell.
    let genre_before = read_fields(track_file(&managed.path(&tracks_a[0])))
        .expect("tags read")
        .get(&TagField::Genre)
        .cloned();
    let rel_b: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&tracks_b[0]],
            |row| row.get(0),
        )
        .expect("rel_b");
    let path_b = managed.music.join(&rel_b);
    droppedneedle_library::test_support::save_tags(
        &path_b,
        &[TagEdit::native("vorbis:MOOD", vec!["Tampered".to_owned()])],
    )
    .expect("tamper album b");
    let tampered_sha_b = droppedneedle_library::publish::paths::hash_regular_file(&path_b)
        .expect("hash tampered b")
        .sha256;

    // Apply preview: Album A succeeds with exact journal.source_sha256 & written_sha256;
    // Album B fails closed and is NOT overwritten!
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.succeeded_count, 1);
    assert_eq!(applied.job.failed_count, 1);

    let after_sha_b = droppedneedle_library::publish::paths::hash_regular_file(&path_b)
        .expect("hash after b")
        .sha256;
    assert_eq!(
        after_sha_b, tampered_sha_b,
        "modified file must not be overwritten when deferred apply fails closed"
    );

    let journal_source_sha: String = managed
        .db()
        .query_row(
            "SELECT source_sha256 FROM library_publish_journal \
             WHERE track_id = ?1 ORDER BY rowid DESC LIMIT 1",
            [&tracks_a[0]],
            |row| row.get(0),
        )
        .expect("journal source_sha256");
    assert_eq!(
        journal_source_sha, orig_sha_a,
        "journal.source_sha256 must hold exact resolved original SHA-256"
    );
    let written_sha_a: String = managed
        .db()
        .query_row(
            "SELECT written_sha256 FROM library_track_management_state WHERE local_track_id = ?1",
            [&tracks_a[0]],
            |row| row.get(0),
        )
        .expect("written_sha256");
    assert_eq!(written_sha_a.len(), 64);
    let filled_a = managed.path(&tracks_a[0]);
    let folder_a = filled_a.parent().expect("album folder").to_path_buf();
    let lrc_a = filled_a.with_extension("lrc");
    let genre = |path: &std::path::Path| {
        read_fields(track_file(path))
            .expect("tags read")
            .get(&TagField::Genre)
            .cloned()
    };
    assert!(has_cover(&folder_a), "the looked-up cover is written");
    assert!(lrc_a.exists(), "the looked-up lyrics are written");
    assert!(
        genre(&filled_a).is_some_and(|genres| genres
            .iter()
            .any(|genre| genre.eq_ignore_ascii_case("shoegaze"))),
        "the looked-up genre is written"
    );

    // 3. Undo Album A works cleanly.
    let apply_detail = management.detail(&applied.job.id).expect("apply detail");
    assert_eq!(apply_detail.undo_available_count, 1);
    let undo_res = management
        .undo(
            &applied.job.id,
            UndoRequest {
                expected_row_revision: apply_detail.job.row_revision,
                idempotency_key: "deferred-undo-a".to_owned(),
                mode: UndoMode::Direct,
                bundle_ordinals: None,
            },
            "admin",
        )
        .expect("undo");
    assert!(matches!(undo_res, UndoOutcome::Queued { .. }));
    while management_step(&managed.library).await {}
    assert!(
        managed.music.join(&rel_a).exists(),
        "undo must restore Album A back to its original path"
    );
    assert!(
        !folder_a.exists() || (!lrc_a.exists() && !has_cover(&folder_a)),
        "undo takes the looked-up cover and lyrics away"
    );
    assert_eq!(
        genre(&managed.music.join(&rel_a)),
        genre_before,
        "undo puts the genre back"
    );
    let after_undo_detail = management
        .detail(&applied.job.id)
        .expect("after undo detail");
    assert_eq!(after_undo_detail.undo_available_count, 0);

    // 4. Re-apply Album A so it is managed, then externally edit it -> wide preview
    // must hash the changed file and block with CHANGED_OUTSIDE (takeover protection).
    let (re_handle, _) = managed
        .preview(SelectionKind::Albums, &[&album_a], "deferred-reapply-a")
        .await;
    let re_applied = management_apply(&managed.library, &re_handle).await;
    assert_eq!(re_applied.job.state.as_str(), "succeeded");
    managed
        .edit_outside(&tracks_a[0], title_edit("External Edit On Managed"))
        .await;

    let wide_handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: current.settings_revision,
                expected_policy_revision: policy_rev,
                idempotency_key: Some("deferred-wide-takeover".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: true,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("wide preview");
    assert!(management_step(&managed.library).await);
    let wide_items = management
        .items(&wide_handle.job_id, -1, 50, &Default::default())
        .expect("wide items")
        .items;
    let item_a = wide_items
        .iter()
        .find(|item| item.album_id == album_a)
        .expect("album a in wide preview");
    assert_eq!(
        item_a.fingerprint.len(),
        64,
        "externally edited managed track must be hashed during preview"
    );
    assert_eq!(
        item_a.reason().map(|r| r.code.as_str()),
        Some(takeover::CHANGED_OUTSIDE),
        "externally edited managed track must trigger CHANGED_OUTSIDE"
    );
}

/// Whether `folder` holds a `cover.*` file.
fn has_cover(folder: &std::path::Path) -> bool {
    std::fs::read_dir(folder)
        .expect("folder lists")
        .any(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .starts_with("cover.")
        })
}

/// Applying a person's cache-only preview on the default rules looks up
/// the genres and cover it waited for and never asks MusicBrainz; writes
/// the reviewed plan as shown when the genres would change the path or the
/// cover would replace one the file holds; says what a lookup that failed
/// left out, keeping the lookups that did answer; and writes nothing when
/// Stop is pressed during the lookups.
#[tokio::test]
async fn applying_a_cache_only_preview_fills_in_only_what_it_waited_for() {
    use droppedneedle_kernel::runtime_config::sections::{LibraryManagement, NamingScript};
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::management::genre::Candidate;
    use droppedneedle_library::management::models::{PlannedItem, PreviewHandle, SelectionKind};
    use droppedneedle_library::management::service::ApplyRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::publish::paths::hash_regular_file;
    use droppedneedle_library::tags::{TagEdit, TagField, read_fields};
    use droppedneedle_library::test_support::ScriptedEnrichment;
    use droppedneedle_library::test_support::save_tags_with_pictures;

    async fn cache_only(
        managed: &ManagedLibrary,
        album: &str,
        profile: &str,
    ) -> (PreviewHandle, Vec<PlannedItem>) {
        managed
            .preview_as(SelectionKind::Albums, &[album], album, |request| {
                request.profile_id = Some(profile.to_owned());
                request.fetch_online = false;
            })
            .await
    }
    let genres = |path: &std::path::Path| {
        read_fields(track_file(path))
            .expect("tags read")
            .get(&TagField::Genre)
            .cloned()
            .unwrap_or_default()
    };
    let mut cover = Vec::new();
    image::RgbImage::from_pixel(8, 8, image::Rgb([30, 30, 200]))
        .write_to(
            &mut std::io::Cursor::new(&mut cover),
            image::ImageFormat::Png,
        )
        .expect("png");
    let genre = |name: &str| Candidate {
        name: name.to_owned(),
        count: Some(10),
        curated: true,
    };
    // MusicBrainz is down: a credits lookup would be recorded and fail.
    let enrichment = Arc::new(ScriptedEnrichment {
        listenbrainz: Some(vec![genre("Shoegaze"), genre("Dream Pop")]),
        cover: Some(Cover {
            bytes: cover,
            mime: "image/png".to_owned(),
        }),
        ..Default::default()
    });
    let managed = ManagedLibrary::scripted("fill-in-default", |_| {}, enrichment.clone()).await;
    let management = managed.management();
    let left_out = |job_id: &str| -> Vec<Value> {
        let results = management
            .results(job_id, -1, 10, None, false)
            .expect("results");
        results.items[0].result["warnings"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    };
    let (album, tracks) = managed.add_album("Fill In Album", 1).await;
    let (path_album, path_tracks) = managed.add_album("Genre Path Album", 1).await;
    let (stop_album, stop_tracks) = managed.add_album("Stopped Album", 1).await;
    let (kept_album, kept_tracks) = managed.add_album("Kept Cover Album", 1).await;
    let (down_album, down_tracks) = managed.add_album("Unanswered Album", 1).await;
    let (partial_album, partial_tracks) = managed.add_album("Partly Answered Album", 1).await;
    for (track, genre) in [
        (&tracks[0], true),
        (&path_tracks[0], true),
        (&down_tracks[0], false),
        (&partial_tracks[0], true),
    ] {
        let edits = [TagEdit::verbatim(TagField::Genre, Vec::new())];
        save_tags_with_pictures(
            &managed.path(track),
            &edits[..usize::from(genre)],
            Some(&[]),
        )
        .expect("genre and art taken off");
    }
    rescan(&managed.library).await;
    // The default rules, filing albums under their first genre.
    let genre_folders = "44444444-4444-4444-8444-444444444444";
    managed.edit_settings(|settings: &mut LibraryManagement| {
        settings.naming_scripts.push(NamingScript {
            id: genre_folders.to_owned(),
            name: "Genre folders".to_owned(),
            source: "{default(primary_genre, \"No genre\")}/{album}/{track:02d} - {title}.{ext}"
                .to_owned(),
            ..NamingScript::default()
        });
        let mut profile = lm::names_folders_and_missing_tags_profile();
        profile.id = genre_folders.to_owned();
        profile.name = "Genre folders".to_owned();
        profile.preset_origin = None;
        profile.organization.naming_script_id = genre_folders.to_owned();
        profile.organization.multi_disc_naming_script_id = None;
        settings.profiles.push(profile);
    });
    let default_rules = lm::NAMES_FOLDERS_AND_MISSING_TAGS_PROFILE_ID;

    // 1. Credits not cached: the album is organized with the genres and the
    // cover, and MusicBrainz is never asked.
    let (handle, reviewed) = cache_only(&managed, &album, default_rules).await;
    let waited = &reviewed[0].diff.deferred_sources;
    assert!(
        ["musicbrainz", "listenbrainz", "cover"]
            .iter()
            .all(|source| waited.iter().any(|s| s == source)),
        "{waited:?}"
    );
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let written = managed.path(&tracks[0]);
    assert!(written.ends_with(reviewed[0].dest_rel.as_deref().expect("dest")));
    assert_ne!(reviewed[0].dest_rel, Some(reviewed[0].source_rel.clone()));
    assert!(
        genres(&written)
            .iter()
            .any(|genre| genre.eq_ignore_ascii_case("shoegaze")),
        "{:?}",
        genres(&written)
    );
    assert!(has_cover(written.parent().expect("folder")));
    assert!(
        enrichment.lookups.lock().expect("lookups").is_empty(),
        "MusicBrainz is never asked"
    );
    let stored = management
        .items(&handle.job_id, -1, 50, &Default::default())
        .expect("items")
        .items;
    assert_eq!(stored[0].ordinal, reviewed[0].ordinal);
    let still = &stored[0].diff.deferred_sources;
    assert!(
        still.contains(&"musicbrainz".to_owned())
            && !still.contains(&"listenbrainz".to_owned())
            && !still.contains(&"cover".to_owned()),
        "{still:?}"
    );
    assert!(
        !left_out(&handle.job_id)
            .iter()
            .any(|w| w.as_str().is_some_and(|w| w.starts_with("Not added")))
    );

    // 2. A genre would change the path: the album is written as reviewed,
    // and its result says what was left out.
    let (handle, reviewed) = cache_only(&managed, &path_album, genre_folders).await;
    let dest = reviewed[0].dest_rel.as_deref().expect("dest");
    assert!(dest.starts_with("No genre/"), "{dest}");
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let written = managed.path(&path_tracks[0]);
    assert!(written.ends_with(dest));
    assert!(genres(&written).is_empty(), "{:?}", genres(&written));
    assert!(left_out(&handle.job_id).contains(&"Not added: genres and cover.".into()));

    // 3. The file has a cover the preview kept: the archive's is not
    // written over it.
    let (handle, _) = cache_only(&managed, &kept_album, default_rules).await;
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert!(left_out(&handle.job_id).contains(&"Not added: cover.".into()));
    assert!(!has_cover(
        managed.path(&kept_tracks[0]).parent().expect("folder")
    ));

    // 4. The archive does not answer: the album is organized without the
    // cover, and its result says so.
    enrichment.down.lock().expect("down").push("front_cover");
    let (handle, reviewed) = cache_only(&managed, &down_album, default_rules).await;
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let written = managed.path(&down_tracks[0]);
    assert!(written.ends_with(reviewed[0].dest_rel.as_deref().expect("dest")));
    assert!(left_out(&handle.job_id).contains(&"Not added: cover.".into()));

    // 4b. The archive still does not answer but ListenBrainz does: the
    // genres are added and only the cover is left out.
    let (handle, _) = cache_only(&managed, &partial_album, default_rules).await;
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let written = managed.path(&partial_tracks[0]);
    assert!(
        genres(&written)
            .iter()
            .any(|genre| genre.eq_ignore_ascii_case("shoegaze")),
        "{:?}",
        genres(&written)
    );
    assert!(left_out(&handle.job_id).contains(&"Not added: cover.".into()));

    // 5. Stop pressed during the lookups: nothing of the album is written.
    let before = managed.path(&stop_tracks[0]);
    let sha = hash_regular_file(&before).expect("hash").sha256;
    let (handle, _) = cache_only(&managed, &stop_album, default_rules).await;
    let db = managed.db();
    let job_id = handle.job_id.clone();
    enrichment
        .on_live_call
        .lock()
        .expect("hooks")
        .push(Box::new(move || {
            db.execute(
                "UPDATE library_operation_jobs SET control_request = 'stop' WHERE id = ?1",
                [&job_id],
            )
            .expect("stop pressed");
        }));
    let detail = management.detail(&handle.job_id).expect("detail");
    management
        .apply(
            &handle.job_id,
            ApplyRequest {
                preview_token: handle.preview_token.clone(),
                expected_row_revision: detail.job.row_revision,
                idempotency_key: "apply-fill-in-stop".to_owned(),
                confirmation: true,
                selection: None,
            },
            "admin",
        )
        .expect("apply queued");
    management_step(&managed.library).await;
    let detail = management.detail(&handle.job_id).expect("detail");
    assert_eq!(detail.job.state.as_str(), "stopped");
    assert_eq!(managed.path(&stop_tracks[0]), before);
    assert_eq!(hash_regular_file(&before).expect("hash").sha256, sha);
}

#[tokio::test]
async fn mtime_preserving_edit_without_managed_path_revision_triggers_takeover() {
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::PreviewRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::management::takeover;

    let managed = ManagedLibrary::start("mtime-preserving-no-path-rev", |_| {}).await;
    let (album_id, tracks) = managed.add_album("Preserved Stat Album", 1).await;

    // Organize the album so it has written_sha256 and written_stat_revision.
    let (org_handle, _) = managed
        .preview(SelectionKind::Albums, &[&album_id], "preserved-stat-org")
        .await;
    let applied = management_apply(&managed.library, &org_handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");

    let rel: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&tracks[0]],
            |row| row.get(0),
        )
        .expect("track relative path");
    let path = managed.music.join(&rel);
    let orig_meta = std::fs::metadata(&path).expect("orig metadata");
    let orig_mtime = orig_meta.modified().expect("orig mtime");
    let (written_sha, written_stat_rev): (String, String) = managed
        .db()
        .query_row(
            "SELECT written_sha256, written_stat_revision \
             FROM library_track_management_state WHERE local_track_id = ?1",
            [&tracks[0]],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("written state");

    // Simulate a row that has written_sha256 + written_stat_revision without
    // managed_path_revision (no ctime coverage).
    managed
        .db()
        .execute(
            "UPDATE library_track_management_state SET managed_path_revision = NULL \
             WHERE local_track_id = ?1",
            [&tracks[0]],
        )
        .expect("clear managed_path_revision");

    // Perform an in-place same-length tag edit and restore the exact mtime so
    // live (size, mtime_ns) still matches written_stat_revision identically.
    let current_title: String = managed
        .db()
        .query_row(
            "SELECT title FROM local_tracks WHERE id = ?1",
            [&tracks[0]],
            |row| row.get(0),
        )
        .expect("track title");
    let mut edited_title = current_title.clone();
    let replacement = if edited_title.ends_with('X') {
        'Y'
    } else {
        'X'
    };
    edited_title.pop();
    edited_title.push(replacement);
    assert_eq!(edited_title.len(), current_title.len());

    droppedneedle_library::test_support::save_tags(&path, &[title_edit(&edited_title)])
        .expect("in-place same-length tag edit");
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open for set_modified")
        .set_modified(orig_mtime)
        .expect("restore original mtime");

    let after_hashed =
        droppedneedle_library::publish::paths::hash_regular_file(&path).expect("hash after edit");
    assert_ne!(
        after_hashed.sha256, written_sha,
        "file bytes must differ after external edit"
    );
    let live_stat_rev = droppedneedle_library::scan::exact_stat_revision(
        after_hashed.stat.size,
        after_hashed.stat.mtime_ns,
    );
    assert_eq!(
        live_stat_rev, written_stat_rev,
        "edited file must preserve exact (size, mtime_ns) matching written_stat_revision"
    );

    // Wide preview must NOT trust written_stat_revision alone: it must hash the
    // live file and block with CHANGED_OUTSIDE.
    let management = managed.management();
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("settings");
    let policy_rev = managed.library.core.policy_revision().expect("policy");
    let wide_handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: current.settings_revision,
                expected_policy_revision: policy_rev,
                idempotency_key: Some("mtime-preserving-wide-preview".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: true,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("create wide preview");
    assert!(management_step(&managed.library).await);
    let items = management
        .items(&wide_handle.job_id, -1, 50, &Default::default())
        .expect("items")
        .items;
    let item = items
        .iter()
        .find(|item| item.album_id == album_id)
        .expect("album item in wide preview");
    assert_eq!(
        item.fingerprint, after_hashed.sha256,
        "preview must hash live file when managed_path_revision is NULL"
    );
    assert_eq!(
        item.reason().map(|r| r.code.as_str()),
        Some(takeover::CHANGED_OUTSIDE),
        "mtime-preserving external edit must trigger CHANGED_OUTSIDE"
    );
}

#[tokio::test]
async fn multi_folder_default_profile_pins_each_folders_rules_overrides_stale_rules_and_undoes() {
    use droppedneedle_kernel::runtime_config::sections::{
        LibraryManagement, LibraryManagementRootAssignment, LibraryManagementRootOverrides,
        NamingScript, TaggingScript,
    };
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::PreviewRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::scan::EffectivePolicy;

    let managed = ManagedLibrary::start("multi-folder-pin", |_| {}).await;

    // Add a second root ("classical") with its own assigned rule set + root override.
    let classical_dir = managed.scratch.to_path_buf().join("classical");
    std::fs::create_dir_all(&classical_dir).expect("classical dir");
    managed
        .library
        .scans
        .add_root(
            Some("classical".to_owned()),
            classical_dir.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("classical root adds");

    let classical_naming_id = "22222222-2222-4222-8222-222222222222";
    let main_tag_script_id = "33333333-3333-4333-8333-333333333333";
    managed.edit_settings(|settings: &mut LibraryManagement| {
        settings.default_profile_id = lm::PICARD_ORGANIZER_PROFILE_ID.to_owned();
        settings.naming_scripts.push(NamingScript {
            id: classical_naming_id.to_owned(),
            name: "Classical Naming".to_owned(),
            source: "CLS-{track:02d}-{title}.{ext}".to_owned(),
            revision: String::new(),
            preset_origin: None,
            preset_version: None,
        });
        settings.tagging_scripts.push(TaggingScript {
            id: main_tag_script_id.to_owned(),
            name: "Main Comment".to_owned(),
            source: "set comment = \"main-v1\"".to_owned(),
            revision: String::new(),
            preset_origin: None,
            preset_version: None,
        });
        if let Some(picard) = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            picard
                .metadata
                .tagging_script_ids
                .push(main_tag_script_id.to_owned());
        }
        settings
            .root_assignments
            .retain(|a| a.root_id != "music" && a.root_id != "classical");
        settings
            .root_assignments
            .push(LibraryManagementRootAssignment {
                root_id: "music".to_owned(),
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                enabled: true,
                ..LibraryManagementRootAssignment::default()
            });
        settings
            .root_assignments
            .push(LibraryManagementRootAssignment {
                root_id: "classical".to_owned(),
                profile_id: Some(lm::TAG_FILES_ONLY_PROFILE_ID.to_owned()),
                overrides: Some(LibraryManagementRootOverrides {
                    rename_enabled: Some(true),
                    naming_script_id: Some(classical_naming_id.to_owned()),
                    ..LibraryManagementRootOverrides::default()
                }),
                enabled: true,
                ..LibraryManagementRootAssignment::default()
            });
    });

    let (main_album, main_tracks) = managed.add_album("Main Inbox", 1).await;
    let (classical_album, classical_tracks) = managed
        .add_album_in_root("classical", &classical_dir, "Classical Inbox", 1)
        .await;

    let orig_main_rel: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&main_tracks[0]],
            |row| row.get(0),
        )
        .expect("orig main path");
    let orig_classical_rel: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&classical_tracks[0]],
            |row| row.get(0),
        )
        .expect("orig classical path");

    // 1. Whole-library Preview with profile_id: None must pin each folder's rule set + override.
    let management = managed.management();
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("settings");
    let policy_rev = managed.library.core.policy_revision().expect("policy");
    let handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned(), "classical".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                expected_settings_revision: current.settings_revision.clone(),
                expected_policy_revision: policy_rev.clone(),
                idempotency_key: Some("multi-folder-preview-1".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("mixed-folder preview queued");
    assert!(management_step(&managed.library).await, "planning runs");

    let items = management
        .items(&handle.job_id, -1, 50, &Default::default())
        .expect("items")
        .items;
    let main_item = items
        .iter()
        .find(|i| i.album_id == main_album)
        .expect("main item");
    let classical_item = items
        .iter()
        .find(|i| i.album_id == classical_album)
        .expect("classical item");
    assert!(
        main_item.eligibility.writes(),
        "main item should be ready: {:?}",
        main_item.reason()
    );
    assert!(
        classical_item.eligibility.writes(),
        "classical item should be ready: {:?}",
        classical_item.reason()
    );

    // Main (Picard) moves out of "Main Inbox/..."; Classical (Tags only + rename override)
    // stays under "Classical Inbox/" with its overridden "CLS-..." filename.
    let planned_main = main_item.dest_rel.as_deref().expect("main planned path");
    let planned_classical = classical_item
        .dest_rel
        .as_deref()
        .expect("classical planned path");
    assert!(
        !planned_main.starts_with("Main Inbox/"),
        "main album should move under Picard rules, got {planned_main}"
    );
    assert!(
        planned_classical.starts_with("Classical Inbox/CLS-"),
        "classical album should stay in place and rename via root override, got {planned_classical}"
    );

    // 2. Apply and verify per-track applied profile + revision stamping and overview counts.
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert!(managed.music.join(planned_main).exists());
    assert!(classical_dir.join(planned_classical).exists());

    let (main_prof_id, main_prof_rev, main_naming_rev): (String, String, String) = managed
        .db()
        .query_row(
            "SELECT applied_profile_id, applied_profile_revision, applied_naming_script_revision \
             FROM library_track_management_state WHERE local_track_id = ?1",
            [&main_tracks[0]],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("main track management state");
    let (cls_prof_id, cls_prof_rev, cls_naming_rev): (String, String, String) = managed
        .db()
        .query_row(
            "SELECT applied_profile_id, applied_profile_revision, applied_naming_script_revision \
             FROM library_track_management_state WHERE local_track_id = ?1",
            [&classical_tracks[0]],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("classical track management state");
    assert_eq!(main_prof_id, lm::PICARD_ORGANIZER_PROFILE_ID);
    assert_eq!(cls_prof_id, lm::TAG_FILES_ONLY_PROFILE_ID);
    assert_ne!(main_prof_rev, cls_prof_rev);
    assert_ne!(main_naming_rev, cls_naming_rev);

    let ov = management.overview().expect("overview after apply");
    assert_eq!(ov.organized_albums, 2);
    assert_eq!(ov.waiting_clean_albums, 0);
    assert_eq!(ov.stale_rules_albums, 0);

    // 3. Edit ONLY Classical's naming script -> only Classical becomes stale in overview AND
    // in a whole-library stale_rules_only preview with profile_id: None.
    managed.edit_settings(|settings: &mut LibraryManagement| {
        if let Some(script) = settings
            .naming_scripts
            .iter_mut()
            .find(|s| s.id == classical_naming_id)
        {
            script.source = "CLASSICAL-{track:02d}-{title}.{ext}".to_owned();
        }
    });
    let ov_stale = management.overview().expect("overview after script edit");
    assert_eq!(ov_stale.organized_albums, 1);
    assert_eq!(ov_stale.stale_rules_albums, 1);

    let current_after = managed
        .library
        .management_settings
        .get_settings()
        .expect("settings after edit");
    let stale_handle = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned(), "classical".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                expected_settings_revision: current_after.settings_revision,
                expected_policy_revision: policy_rev,
                idempotency_key: Some("multi-folder-stale-only".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: true,
            },
            "admin",
        )
        .expect("stale-only preview queued");
    assert!(
        management_step(&managed.library).await,
        "stale planning runs"
    );
    let stale_items = management
        .items(&stale_handle.job_id, -1, 50, &Default::default())
        .expect("stale items")
        .items;
    assert_eq!(
        stale_items.len(),
        1,
        "only the classical album should be stale, got {:?}",
        stale_items.iter().map(|i| &i.album_id).collect::<Vec<_>>()
    );
    assert_eq!(stale_items[0].album_id, classical_album);
    assert!(
        stale_items[0]
            .dest_rel
            .as_deref()
            .unwrap_or("")
            .starts_with("Classical Inbox/CLASSICAL-"),
        "stale replan must use classical's updated naming script, got dest={:?} eligibility={:?} reason={:?}",
        stale_items[0].dest_rel,
        stale_items[0].eligibility,
        stale_items[0].reason()
    );
    let stale_detail = management
        .detail(&stale_handle.job_id)
        .expect("stale detail");
    management
        .discard(&stale_handle.job_id, stale_detail.job.row_revision)
        .expect("discard stale preview");

    // 4. Undo the mixed-folder apply and verify both albums restore to their original paths.
    let undo = management
        .undo_preview(
            &applied.job.id,
            applied.job.row_revision,
            "multi-folder-undo-1",
            "admin",
        )
        .expect("undo preview queued");
    assert!(management_step(&managed.library).await, "undo plans");
    let undone = management_apply(&managed.library, &undo).await;
    assert_eq!(undone.job.state.as_str(), "succeeded");
    assert!(managed.music.join(&orig_main_rel).exists());
    assert!(classical_dir.join(&orig_classical_rel).exists());
}

#[tokio::test]
async fn single_folder_direct_organize_pins_folders_assigned_rules_and_overrides() {
    use droppedneedle_kernel::runtime_config::sections::{
        LibraryManagement, LibraryManagementRootAssignment, LibraryManagementRootOverrides,
        NamingScript,
    };
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::DirectOrganizeRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::scan::EffectivePolicy;

    let managed = ManagedLibrary::start("single-folder-direct", |_| {}).await;
    let classical_dir = managed.scratch.to_path_buf().join("classical");
    std::fs::create_dir_all(&classical_dir).expect("classical dir");
    managed
        .library
        .scans
        .add_root(
            Some("classical".to_owned()),
            classical_dir.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("classical root adds");

    let classical_naming_id = "44444444-4444-4444-8444-444444444444";
    managed.edit_settings(|settings: &mut LibraryManagement| {
        // Global default is Picard (moves + renames), while Classical is Tags Only + custom rename override.
        settings.default_profile_id = lm::PICARD_ORGANIZER_PROFILE_ID.to_owned();
        settings.naming_scripts.push(NamingScript {
            id: classical_naming_id.to_owned(),
            name: "Classical Direct Naming".to_owned(),
            source: "DIRCLS-{track:02d}-{title}.{ext}".to_owned(),
            revision: String::new(),
            preset_origin: None,
            preset_version: None,
        });
        settings
            .root_assignments
            .retain(|a| a.root_id != "classical");
        settings
            .root_assignments
            .push(LibraryManagementRootAssignment {
                root_id: "classical".to_owned(),
                profile_id: Some(lm::TAG_FILES_ONLY_PROFILE_ID.to_owned()),
                overrides: Some(LibraryManagementRootOverrides {
                    rename_enabled: Some(true),
                    naming_script_id: Some(classical_naming_id.to_owned()),
                    ..LibraryManagementRootOverrides::default()
                }),
                enabled: true,
                ..LibraryManagementRootAssignment::default()
            });
    });

    let (_classical_album, classical_tracks) = managed
        .add_album_in_root("classical", &classical_dir, "Solo Classical", 1)
        .await;

    let management = managed.management();
    let handle = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["classical".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                limit: None,
                idempotency_key: "direct-classical-1".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("direct organize queued");
    assert_eq!(handle.selected_album_count, 1);

    while management_step(&managed.library).await {}
    let finished = management.detail(&handle.job_id).expect("finished");
    assert_eq!(finished.job.state.as_str(), "succeeded");

    let (rel_path, prof_id): (String, String) = managed
        .db()
        .query_row(
            "SELECT lt.relative_path, ms.applied_profile_id \
             FROM local_tracks lt \
             JOIN library_track_management_state ms ON ms.local_track_id = lt.id \
             WHERE lt.id = ?1",
            [&classical_tracks[0]],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("classical track applied state");
    assert_eq!(
        prof_id,
        lm::TAG_FILES_ONLY_PROFILE_ID,
        "direct organize with profile_id: None must use classical's assigned profile, not global default"
    );
    assert!(
        rel_path.starts_with("Solo Classical/DIRCLS-"),
        "direct organize must apply classical's root override (stay in folder + custom naming), got {rel_path}"
    );
}

#[tokio::test]
async fn left_alone_folder_excluded_from_overview_and_wide_runs_while_unconfigured_defaults_enabled()
 {
    use droppedneedle_kernel::runtime_config::sections::{
        LibraryManagement, LibraryManagementRootAssignment,
    };
    use droppedneedle_library::management::models::{ManagementError, Selection, SelectionKind};
    use droppedneedle_library::management::overview::RootActivationState;
    use droppedneedle_library::management::service::{
        DirectOrganizeRequest, NO_MANAGED_FOLDERS, PreviewRequest,
    };
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::scan::EffectivePolicy;

    let managed = ManagedLibrary::start("left-alone-roots", |_| {}).await;

    let archive_dir = managed.scratch.to_path_buf().join("archive");
    let fresh_dir = managed.scratch.to_path_buf().join("fresh");
    std::fs::create_dir_all(&archive_dir).expect("archive dir");
    std::fs::create_dir_all(&fresh_dir).expect("fresh dir");
    managed
        .library
        .scans
        .add_root(
            Some("archive".to_owned()),
            archive_dir.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("archive root adds");
    managed
        .library
        .scans
        .add_root(
            Some("fresh".to_owned()),
            fresh_dir.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("fresh root adds");

    // "music": enabled = true; "archive": explicitly enabled = false ("left alone");
    // "fresh": absent from root_assignments (unconfigured -> defaults enabled = true, automatic OFF).
    managed.edit_settings(|settings: &mut LibraryManagement| {
        settings.default_profile_id = lm::PICARD_ORGANIZER_PROFILE_ID.to_owned();
        settings
            .root_assignments
            .retain(|a| a.root_id != "music" && a.root_id != "archive" && a.root_id != "fresh");
        settings
            .root_assignments
            .push(LibraryManagementRootAssignment {
                root_id: "music".to_owned(),
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                enabled: true,
                ..LibraryManagementRootAssignment::default()
            });
        settings
            .root_assignments
            .push(LibraryManagementRootAssignment {
                root_id: "archive".to_owned(),
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                enabled: false,
                ..LibraryManagementRootAssignment::default()
            });
    });

    let (main_album, _) = managed.add_album("Enabled Main", 1).await;
    let (archive_album, archive_tracks) = managed
        .add_album_in_root("archive", &archive_dir, "Left Alone Archive", 1)
        .await;
    let (fresh_album, _) = managed
        .add_album_in_root("fresh", &fresh_dir, "Unconfigured Fresh", 1)
        .await;

    let archive_orig_rel: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&archive_tracks[0]],
            |row| row.get(0),
        )
        .expect("archive orig path");

    // 1. Overview must exclude "archive" from actionable counts and expose enabled per root.
    let management = managed.management();
    let ov = management.overview().expect("overview");
    assert_eq!(
        ov.waiting_clean_albums, 2,
        "only music + fresh count as waiting"
    );
    assert_eq!(ov.needs_call_albums, 0);
    assert_eq!(ov.stale_rules_albums, 0);

    let r_music = ov
        .roots
        .iter()
        .find(|r| r.root_id == "music")
        .expect("music");
    let r_archive = ov
        .roots
        .iter()
        .find(|r| r.root_id == "archive")
        .expect("archive");
    let r_fresh = ov
        .roots
        .iter()
        .find(|r| r.root_id == "fresh")
        .expect("fresh");
    assert!(r_music.enabled);
    assert_eq!(r_music.waiting_clean_albums, 1);
    assert!(!r_archive.enabled);
    assert_eq!(r_archive.waiting_clean_albums, 0);
    assert_eq!(r_archive.needs_call_albums, 0);
    assert_eq!(r_archive.stale_rules_albums, 0);
    assert!(
        r_fresh.enabled,
        "unconfigured folder must default enabled = true"
    );
    assert_eq!(r_fresh.activation_state, RootActivationState::Off);
    assert_eq!(r_fresh.waiting_clean_albums, 1);

    // 2. Targeting ONLY the left-alone folder refuses with NO_MANAGED_FOLDERS on both Preview & Direct Organize.
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("settings");
    let policy_rev = managed.library.core.policy_revision().expect("policy");
    let err_preview = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["archive".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                expected_settings_revision: current.settings_revision.clone(),
                expected_policy_revision: policy_rev.clone(),
                idempotency_key: Some("only-left-alone-preview".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect_err("preview of only left-alone folder must be refused");
    match err_preview {
        ManagementError::Refused(refused) => assert_eq!(refused.code, NO_MANAGED_FOLDERS.code),
        other => panic!("expected Refused(NO_MANAGED_FOLDERS), got {other:?}"),
    }

    let err_direct = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["archive".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                limit: None,
                idempotency_key: "only-left-alone-direct".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect_err("direct organize of only left-alone folder must be refused");
    match err_direct {
        ManagementError::Refused(refused) => assert_eq!(refused.code, NO_MANAGED_FOLDERS.code),
        other => panic!("expected Refused(NO_MANAGED_FOLDERS), got {other:?}"),
    }

    // 3. Whole-library Preview skips "archive" and includes both "music" and "fresh".
    let wide_preview = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned(), "archive".to_owned(), "fresh".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                expected_settings_revision: current.settings_revision.clone(),
                expected_policy_revision: policy_rev.clone(),
                idempotency_key: Some("wide-skips-left-alone".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("wide preview queued");
    assert!(
        management_step(&managed.library).await,
        "wide preview plans"
    );
    let wide_items = management
        .items(&wide_preview.job_id, -1, 50, &Default::default())
        .expect("wide items")
        .items;
    let wide_albums: Vec<&str> = wide_items.iter().map(|i| i.album_id.as_str()).collect();
    assert!(wide_albums.contains(&main_album.as_str()));
    assert!(wide_albums.contains(&fresh_album.as_str()));
    assert!(
        !wide_albums.contains(&archive_album.as_str()),
        "wide preview must skip enabled: false folder, got {wide_albums:?}"
    );
    let wide_detail = management
        .detail(&wide_preview.job_id)
        .expect("wide detail");
    management
        .discard(&wide_preview.job_id, wide_detail.job.row_revision)
        .expect("discard wide preview");

    // 4. Whole-library Try 5 (limit: Some(5)) skips "archive" and organizes only "music" + "fresh".
    let try5 = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned(), "archive".to_owned(), "fresh".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                limit: Some(5),
                idempotency_key: "try5-skips-left-alone".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("try 5 queued");
    assert_eq!(try5.selected_album_count, 2);
    while management_step(&managed.library).await {}
    let finished = management.detail(&try5.job_id).expect("try5 finished");
    assert_eq!(finished.job.state.as_str(), "succeeded");
    assert_eq!(finished.job.succeeded_count, 2);

    // Archive file must still sit at its original path with no applied management row.
    assert!(archive_dir.join(&archive_orig_rel).exists());
    let archive_applied: Option<String> = managed
        .db()
        .query_row(
            "SELECT applied_profile_id FROM library_track_management_state WHERE local_track_id = ?1",
            [&archive_tracks[0]],
            |row| row.get(0),
        )
        .ok()
        .flatten();
    assert!(
        archive_applied.is_none(),
        "left-alone folder track must remain untouched, got {archive_applied:?}"
    );

    // 5. Explicit single-album SelectionKind::Albums on an archive album still works.
    let single_preview = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![archive_album.clone()],
                    catalog_filter: None,
                },
                profile_id: None,
                expected_settings_revision: current.settings_revision,
                expected_policy_revision: policy_rev,
                idempotency_key: Some("explicit-single-album-in-archive".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("explicit single-album preview still allowed");
    assert!(management_step(&managed.library).await);
    let single_items = management
        .items(&single_preview.job_id, -1, 10, &Default::default())
        .expect("single items")
        .items;
    assert_eq!(single_items.len(), 1);
    assert_eq!(single_items[0].album_id, archive_album);
}

#[tokio::test]
async fn disabling_folder_after_queue_stales_preview_and_blocks_direct_organize_and_cross_root_tracks()
 {
    use droppedneedle_kernel::runtime_config::sections::{
        LibraryManagement, LibraryManagementRootAssignment,
    };
    use droppedneedle_library::management::models::{ManagementError, Selection, SelectionKind};
    use droppedneedle_library::management::service::{
        ApplyRequest, DirectOrganizeRequest, PreviewRequest,
    };
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::scan::EffectivePolicy;

    let managed = ManagedLibrary::start("disable-post-queue", |_| {}).await;
    let classical_dir = managed.scratch.to_path_buf().join("classical");
    std::fs::create_dir_all(&classical_dir).expect("classical dir");
    managed
        .library
        .scans
        .add_root(
            Some("classical".to_owned()),
            classical_dir.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("classical root adds");

    let set_classical_enabled = |enabled: bool| {
        managed.edit_settings(|settings: &mut LibraryManagement| {
            settings
                .root_assignments
                .retain(|a| a.root_id != "music" && a.root_id != "classical");
            settings
                .root_assignments
                .push(LibraryManagementRootAssignment {
                    root_id: "music".to_owned(),
                    profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                    enabled: true,
                    ..LibraryManagementRootAssignment::default()
                });
            settings
                .root_assignments
                .push(LibraryManagementRootAssignment {
                    root_id: "classical".to_owned(),
                    profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                    enabled,
                    ..LibraryManagementRootAssignment::default()
                });
        });
    };
    set_classical_enabled(true);

    let (_main_album, _) = managed.add_album("Main Keep", 1).await;
    let (_classical_album, classical_tracks) = managed
        .add_album_in_root("classical", &classical_dir, "Classical Disable", 1)
        .await;
    let classical_orig_rel: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&classical_tracks[0]],
            |row| row.get(0),
        )
        .expect("classical orig path");

    let management = managed.management();
    let policy_rev = managed.library.core.policy_revision().expect("policy");

    // 1. Turning a folder to enabled: false between preview and apply stales the preview
    // and refuses apply with Conflict.
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("settings");
    let preview = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned(), "classical".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                expected_settings_revision: current.settings_revision,
                expected_policy_revision: policy_rev.clone(),
                idempotency_key: Some("disable-between-preview-and-apply".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("preview queued");
    assert!(management_step(&managed.library).await, "preview plans");

    set_classical_enabled(false);
    let stale_detail = management.detail(&preview.job_id).expect("stale detail");
    assert!(
        !stale_detail.stale_reasons.is_empty(),
        "disabling a folder must mark an active root-wide preview stale"
    );
    assert!(!stale_detail.ready_for_confirmation);
    let err = management
        .apply(
            &preview.job_id,
            ApplyRequest {
                preview_token: preview.preview_token.clone(),
                expected_row_revision: stale_detail.job.row_revision,
                idempotency_key: "apply-after-disable".to_owned(),
                confirmation: true,
                selection: None,
            },
            "admin",
        )
        .expect_err("apply must refuse after folder disabled");
    assert!(
        matches!(err, ManagementError::Conflict(_)),
        "expected Conflict, got {err:?}"
    );
    management
        .discard(&preview.job_id, stale_detail.job.row_revision)
        .expect("discard stale preview");

    // 2. Turning a folder to enabled: false after direct_organize is queued (even though
    // direct_organize narrows selection_json to SelectionKind::Albums) must stop it from
    // planning/applying writes to the disabled folder.
    set_classical_enabled(true);
    let direct = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["classical".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                limit: None,
                idempotency_key: "direct-disable-post-queue".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("direct organize queued");
    assert_eq!(direct.selected_album_count, 1);

    set_classical_enabled(false);
    while management_step(&managed.library).await {}

    let direct_detail = management.detail(&direct.job_id).expect("direct detail");
    assert!(
        !direct_detail.stale_reasons.is_empty(),
        "direct_organize must become stale when its folder is disabled post-queue"
    );
    assert_eq!(
        direct_detail.job.succeeded_count, 0,
        "direct_organize must not write after folder disabled post-queue"
    );
    assert!(classical_dir.join(&classical_orig_rel).exists());
    let applied_row: Option<String> = managed
        .db()
        .query_row(
            "SELECT applied_profile_id FROM library_track_management_state WHERE local_track_id = ?1",
            [&classical_tracks[0]],
            |row| row.get(0),
        )
        .ok()
        .flatten();
    assert!(
        applied_row.is_none(),
        "disabled folder track must remain unwritten, got {applied_row:?}"
    );
    management
        .discard(&direct.job_id, direct_detail.job.row_revision)
        .expect("discard stale direct organize");

    // 3. A cross-root album whose local_albums.root_id is enabled ("music") but which
    // has a track sitting in an enabled: false root ("classical") must be skipped by
    // plan_preview under SelectionKind::Roots.
    let (cross_album, cross_tracks) = managed.add_album("Cross Root Album", 2).await;
    managed
        .db()
        .execute(
            "UPDATE local_tracks SET root_id = 'classical' WHERE id = ?1",
            [&cross_tracks[1]],
        )
        .expect("move second track to disabled root");

    let current_cross = managed
        .library
        .management_settings
        .get_settings()
        .expect("settings");
    let cross_preview = management
        .create_preview(
            PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                expected_settings_revision: current_cross.settings_revision,
                expected_policy_revision: policy_rev,
                idempotency_key: Some("skip-cross-root-disabled-track".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: true,
                stale_rules_only: false,
            },
            "admin",
        )
        .expect("cross-root preview queued");
    assert!(management_step(&managed.library).await);
    let cross_items = management
        .items(&cross_preview.job_id, -1, 50, &Default::default())
        .expect("cross items")
        .items;
    assert!(
        cross_items.iter().all(|item| item.album_id != cross_album),
        "album with a track in a disabled root must be skipped by plan_preview"
    );
}

#[tokio::test]
async fn editing_folder_profile_or_overrides_stales_root_assigned_preview() {
    use droppedneedle_kernel::runtime_config::sections::{
        LibraryManagement, LibraryManagementRootAssignment, LibraryManagementRootOverrides,
    };
    use droppedneedle_library::management::models::{ManagementError, Selection, SelectionKind};
    use droppedneedle_library::management::service::{ApplyRequest, PreviewRequest};
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::scan::EffectivePolicy;

    let managed = ManagedLibrary::start("stale-root-assign-edits", |_| {}).await;
    let classical_dir = managed.scratch.to_path_buf().join("classical");
    std::fs::create_dir_all(&classical_dir).expect("classical dir");
    managed
        .library
        .scans
        .add_root(
            Some("classical".to_owned()),
            classical_dir.to_string_lossy().into_owned(),
            EffectivePolicy::Automatic,
        )
        .expect("classical root adds");

    let configure_roots =
        |classical_profile: &str, classical_overrides: Option<LibraryManagementRootOverrides>| {
            managed.edit_settings(|settings: &mut LibraryManagement| {
                settings.default_profile_id = lm::PICARD_ORGANIZER_PROFILE_ID.to_owned();
                settings
                    .root_assignments
                    .retain(|a| a.root_id != "music" && a.root_id != "classical");
                settings
                    .root_assignments
                    .push(LibraryManagementRootAssignment {
                        root_id: "music".to_owned(),
                        profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                        enabled: true,
                        ..LibraryManagementRootAssignment::default()
                    });
                settings
                    .root_assignments
                    .push(LibraryManagementRootAssignment {
                        root_id: "classical".to_owned(),
                        profile_id: Some(classical_profile.to_owned()),
                        overrides: classical_overrides.clone(),
                        enabled: true,
                        ..LibraryManagementRootAssignment::default()
                    });
            });
        };

    let (_main_album, _) = managed.add_album("Stale Assign Main", 1).await;
    let (_classical_album, _) = managed
        .add_album_in_root("classical", &classical_dir, "Stale Assign Classical", 1)
        .await;

    let management = managed.management();
    let policy_rev = managed.library.core.policy_revision().expect("policy");

    let make_preview = |key: &str| {
        let current = managed
            .library
            .management_settings
            .get_settings()
            .expect("settings");
        management
            .create_preview(
                PreviewRequest {
                    selection: Selection {
                        kind: SelectionKind::Roots,
                        ids: vec!["music".to_owned(), "classical".to_owned()],
                        catalog_filter: None,
                    },
                    profile_id: None,
                    expected_settings_revision: current.settings_revision,
                    expected_policy_revision: policy_rev.clone(),
                    idempotency_key: Some(key.to_owned()),
                    target_root_id: None,
                    overrides: None,
                    include_organized: false,
                    fetch_online: true,
                    stale_rules_only: false,
                },
                "admin",
            )
            .expect("preview queued")
    };

    let assert_stale_and_refused = |job_id: &str, token: &str, apply_key: &str, label: &str| {
        let detail = management.detail(job_id).expect("detail");
        assert!(
            !detail.stale_reasons.is_empty(),
            "{label}: expected stale_reasons, got empty"
        );
        assert!(!detail.ready_for_confirmation);
        let err = management
            .apply(
                job_id,
                ApplyRequest {
                    preview_token: token.to_owned(),
                    expected_row_revision: detail.job.row_revision,
                    idempotency_key: apply_key.to_owned(),
                    confirmation: true,
                    selection: None,
                },
                "admin",
            )
            .expect_err("apply must refuse stale preview");
        assert!(
            matches!(err, ManagementError::Conflict(_)),
            "{label}: expected Conflict, got {err:?}"
        );
        management
            .discard(job_id, detail.job.row_revision)
            .expect("discard stale preview");
    };

    // 1a. Collapsed single-profile (both roots identical -> root_profiles empty,
    // use_root_assignments = true): editing a folder's overrides stales the preview.
    configure_roots(lm::PICARD_ORGANIZER_PROFILE_ID, None);
    let p1 = make_preview("collapsed-override-edit");
    assert!(management_step(&managed.library).await);
    assert!(
        management
            .detail(&p1.job_id)
            .expect("d")
            .stale_reasons
            .is_empty()
    );
    configure_roots(
        lm::PICARD_ORGANIZER_PROFILE_ID,
        Some(LibraryManagementRootOverrides {
            move_enabled: Some(false),
            ..LibraryManagementRootOverrides::default()
        }),
    );
    assert_stale_and_refused(
        &p1.job_id,
        &p1.preview_token,
        "apply-collapsed-override",
        "collapsed override edit",
    );

    // 1b. Collapsed single-profile: editing a folder's profile_id stales the preview.
    configure_roots(lm::PICARD_ORGANIZER_PROFILE_ID, None);
    let p2 = make_preview("collapsed-profile-edit");
    assert!(management_step(&managed.library).await);
    assert!(
        management
            .detail(&p2.job_id)
            .expect("d")
            .stale_reasons
            .is_empty()
    );
    configure_roots(lm::TAG_FILES_ONLY_PROFILE_ID, None);
    assert_stale_and_refused(
        &p2.job_id,
        &p2.preview_token,
        "apply-collapsed-profile",
        "collapsed profile_id edit",
    );

    // 2a. Populated root_profiles (roots diverge): editing a folder's overrides stales the preview.
    let p3 = make_preview("populated-override-edit");
    assert!(management_step(&managed.library).await);
    assert!(
        management
            .detail(&p3.job_id)
            .expect("d")
            .stale_reasons
            .is_empty()
    );
    configure_roots(
        lm::TAG_FILES_ONLY_PROFILE_ID,
        Some(LibraryManagementRootOverrides {
            rename_enabled: Some(true),
            ..LibraryManagementRootOverrides::default()
        }),
    );
    assert_stale_and_refused(
        &p3.job_id,
        &p3.preview_token,
        "apply-populated-override",
        "populated override edit",
    );

    // 2b. Populated root_profiles: editing a folder's profile_id stales the preview.
    let p4 = make_preview("populated-profile-edit");
    assert!(management_step(&managed.library).await);
    assert!(
        management
            .detail(&p4.job_id)
            .expect("d")
            .stale_reasons
            .is_empty()
    );
    configure_roots(lm::NAMES_AND_FOLDERS_PROFILE_ID, None);
    assert_stale_and_refused(
        &p4.job_id,
        &p4.preview_token,
        "apply-populated-profile",
        "populated profile_id edit",
    );
}

#[tokio::test]
async fn direct_organize_converges_mixed_batch_reports_last_direct_run_and_replans_blocked() {
    use droppedneedle_library::jobs::OperationState;
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::DirectOrganizeRequest;
    use droppedneedle_library::management::settings as lm;

    let managed = ManagedLibrary::start("direct-mixed-converge", |profile| {
        profile.genres.enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.artwork.external_enabled = false;
        profile.enrichment.lyrics.enabled = false;
        profile.enrichment.replaygain.enabled = false;
    })
    .await;
    managed.edit_settings(
        |settings: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagement| {
            settings.default_profile_id = lm::PICARD_ORGANIZER_PROFILE_ID.to_owned();
        },
    );

    let (album_writable, _) = managed.add_album("Writable Album", 1).await;
    let (album_unchanged, unchanged_tracks) = managed.add_album("Unchanged Album", 1).await;
    let (album_warn_unchanged, warn_tracks) = managed.add_album("Warn Unchanged Album", 1).await;
    let (album_blocked, _) = managed.add_album("Blocked Album", 1).await;

    // Pre-organize album_unchanged and album_warn_unchanged so their files on
    // disk already match the profile, then wipe their management state so they
    // look like pre-organized/imported albums waiting for Direct Organize.
    for (album_id, key) in [
        (&album_unchanged, "seed-unchanged"),
        (&album_warn_unchanged, "seed-warn-unchanged"),
    ] {
        let (handle, _) = managed
            .preview(SelectionKind::Albums, &[album_id.as_str()], key)
            .await;
        let applied = management_apply(&managed.library, &handle).await;
        assert_eq!(applied.job.state.as_str(), "succeeded");
    }
    // Strip ONLY acoustid_id (keeping acoustid_fingerprint intact) so planning
    // yields zero changes with a lasting Eligibility::Warning ("need an AcoustID
    // key") and empty deferred_sources.
    let warn_file = managed.path(&warn_tracks[0]);
    droppedneedle_library::test_support::save_tags(
        &warn_file,
        &[droppedneedle_library::tags::TagEdit::verbatim(
            droppedneedle_library::tags::TagField::AcoustIdId,
            Vec::new(),
        )],
    )
    .expect("strip acoustid_id only");
    rescan(&managed.library).await;
    // Wipe management state on both unchanged albums so they enter Direct Organize.
    for track_id in [&unchanged_tracks[0], &warn_tracks[0]] {
        managed
            .db()
            .execute(
                "DELETE FROM library_track_management_state WHERE local_track_id = ?1",
                [track_id],
            )
            .expect("wipe management state");
        managed
            .db()
            .execute(
                "DELETE FROM library_track_management_identity WHERE local_track_id = ?1",
                [track_id],
            )
            .expect("wipe management identity");
    }

    // Plant an unrelated occupying file at album_blocked's planned destination.
    let (_, probe_items) = managed
        .preview(
            SelectionKind::Albums,
            &[album_blocked.as_str()],
            "probe-blocked-dest",
        )
        .await;
    let blocked_dest_rel = probe_items[0]
        .dest_rel
        .clone()
        .expect("planned blocked dest");
    let occupier = managed.music.join(&blocked_dest_rel);
    std::fs::create_dir_all(occupier.parent().expect("parent")).expect("mkdir");
    std::fs::write(&occupier, b"existing file in the way").expect("occupier");

    let management = managed.management();
    let before = management.overview().expect("overview before");
    assert_eq!(before.waiting_clean_albums, 4);
    assert_eq!(before.organized_albums, 0);

    // Run Direct Organize across the whole root.
    let direct = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                limit: None,
                idempotency_key: "direct-mixed-1".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("direct organize queued");
    assert_eq!(direct.selected_album_count, 4);

    // First step plans and atomically queues apply work without leaving a
    // transient `state = 'ready'` window.
    assert!(management_step(&managed.library).await);
    let after_plan = management
        .detail(&direct.job_id)
        .expect("after plan detail");
    assert_eq!(
        after_plan.job.state,
        OperationState::Queued,
        "direct organize with writable bundles must transition atomically from planning to queued apply"
    );
    assert_eq!(
        after_plan.phase,
        droppedneedle_library::jobs::ManagementPhase::Applying
    );

    // Step until apply finishes.
    while management_step(&managed.library).await {}

    let detail = management.detail(&direct.job_id).expect("direct detail");
    assert_eq!(detail.job.state, OperationState::Succeeded);
    assert_eq!(detail.summary.ready_bundle_count, 1);
    assert_eq!(detail.summary.organized_bundle_count, 2);
    assert_eq!(detail.summary.needs_call_bundle_count, 1);
    assert_eq!(detail.summary.deferred_bundle_count, 0);

    // Both unchanged albums (clean and lasting-warning) must have converged!
    let after = management.overview().expect("overview after");
    assert_eq!(
        after.organized_albums, 3,
        "writable + unchanged + warning-unchanged must all converge to organized"
    );
    assert_eq!(
        after.waiting_clean_albums, 1,
        "only the blocked album remains waiting"
    );
    let last_run = after
        .last_direct_run
        .as_ref()
        .expect("last_direct_run must surface blocked direct organize run");
    assert_eq!(last_run.job_id, direct.job_id);
    assert_eq!(last_run.written_albums, 1);
    assert_eq!(last_run.organized_albums, 2);
    assert_eq!(last_run.failed_albums, 0);
    assert_eq!(last_run.blocked_albums, 1);
    assert_eq!(last_run.deferred_albums, 0);
    assert_eq!(last_run.stale_albums, 0);

    // replan_blocked must build a fresh preview containing ONLY album_blocked.
    let replanned = management
        .replan_blocked(&direct.job_id, "replan-blocked-1", "admin")
        .expect("replan_blocked queued");
    assert!(!replanned.existing);
    let replayed = management
        .replan_blocked(&direct.job_id, "replan-blocked-1", "admin")
        .expect("replan_blocked replay");
    assert!(replayed.existing);
    assert_eq!(replayed.job_id, replanned.job_id);
    // Reusing the same idempotency key on replan_failed must be refused (409 Conflict).
    let cross_endpoint = management.replan_failed(&direct.job_id, "replan-blocked-1", "admin");
    assert!(
        matches!(
            cross_endpoint,
            Err(droppedneedle_library::management::models::ManagementError::Conflict(_))
        ),
        "reusing replan-blocked idempotency key on replan-failed must return Conflict: {cross_endpoint:?}"
    );

    while management_step(&managed.library).await {}
    let albums_page = management
        .albums(&replanned.job_id, -1, 10, &Default::default())
        .expect("replanned albums");
    assert_eq!(
        albums_page.albums.len(),
        1,
        "replan_blocked must contain ONLY the blocked album"
    );
    assert_eq!(
        albums_page.albums[0].local_album_id.as_deref(),
        Some(album_blocked.as_str())
    );
    assert!(
        albums_page.albums[0].items[0]
            .reason()
            .is_some_and(|r| r.message.contains(&blocked_dest_rel)),
        "blocked reason must name the exact colliding relative path: {:?}",
        albums_page.albums[0].items[0].reason()
    );

    // A blocked-only direct_organize still parks in Ready for review.
    let direct_blocked_only = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                limit: None,
                idempotency_key: "direct-blocked-only".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("blocked-only direct organize queued");
    assert_eq!(direct_blocked_only.selected_album_count, 1);
    assert!(management_step(&managed.library).await);
    let blocked_only_detail = management
        .detail(&direct_blocked_only.job_id)
        .expect("blocked-only detail");
    assert_eq!(blocked_only_detail.job.state, OperationState::Ready);
    assert_eq!(
        blocked_only_detail.phase,
        droppedneedle_library::jobs::ManagementPhase::Ready
    );
    let parked_fresh = management
        .overview()
        .expect("parked overview")
        .last_direct_run
        .expect("parked last_direct_run");
    assert!(!parked_fresh.stale, "fresh parked run is not stale");
    managed.edit_settings(|settings| {
        if let Some(profile) = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            profile.organization.rename_enabled = false;
        }
    });
    let parked_stale = management
        .overview()
        .expect("stale parked overview")
        .last_direct_run
        .expect("stale parked last_direct_run");
    assert!(
        parked_stale.stale,
        "parked direct run reports stale=true once its profile changes"
    );
    managed.edit_settings(|settings| {
        if let Some(profile) = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            profile.organization.rename_enabled = true;
        }
    });

    // Removing the occupier and running a clean direct_organize supersedes last_direct_run to None.
    std::fs::remove_file(&occupier).expect("remove occupier");
    let direct_clean = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                limit: None,
                idempotency_key: "direct-mixed-2".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("second direct organize queued");
    assert_eq!(direct_clean.selected_album_count, 1);
    while management_step(&managed.library).await {}

    let final_ov = management.overview().expect("final overview");
    assert_eq!(final_ov.organized_albums, 4);
    assert_eq!(final_ov.waiting_clean_albums, 0);
    assert!(
        final_ov.last_direct_run.is_none(),
        "a clean direct organize run supersedes last_direct_run to None: {:?}",
        final_ov.last_direct_run
    );

    // Unchanged-only direct_organize completes atomically in one step (never parking in Ready).
    managed
        .db()
        .execute(
            "DELETE FROM library_track_management_state WHERE local_track_id = ?1",
            [&unchanged_tracks[0]],
        )
        .expect("wipe unchanged state");
    managed
        .db()
        .execute(
            "DELETE FROM library_track_management_identity WHERE local_track_id = ?1",
            [&unchanged_tracks[0]],
        )
        .expect("wipe unchanged identity");
    let direct_unchanged = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                limit: None,
                idempotency_key: "direct-unchanged-atomic".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("unchanged direct organize queued");
    assert_eq!(direct_unchanged.selected_album_count, 1);
    assert!(management_step(&managed.library).await);
    let unchanged_detail = management
        .detail(&direct_unchanged.job_id)
        .expect("unchanged detail");
    assert_eq!(
        unchanged_detail.job.state,
        OperationState::Succeeded,
        "unchanged direct organize must complete atomically without parking in Ready"
    );
    assert_eq!(
        unchanged_detail.phase,
        droppedneedle_library::jobs::ManagementPhase::Complete
    );
    let _ = album_writable;
}

#[tokio::test]
async fn overview_direct_organize_parity_and_excluded_takeover_filtering() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryPathRule, TypedLibrary,
    };
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::DirectOrganizeRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::scan::EffectivePolicy;

    let managed = ManagedLibrary::start("parity-and-takeovers", |profile| {
        profile.genres.enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.artwork.external_enabled = false;
        profile.enrichment.lyrics.enabled = false;
        profile.enrichment.replaygain.enabled = false;
    })
    .await;
    managed.edit_settings(
        |settings: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagement| {
            settings.default_profile_id = lm::PICARD_ORGANIZER_PROFILE_ID.to_owned();
        },
    );

    // Plant and identify all albums up front before mutating DB/held scopes/path rules.
    let (album_custom, custom_tracks) = managed.add_album("Custom Album", 1).await;
    let (album_held, held_tracks) = managed.add_album("Held Album", 1).await;
    let (album_qerr, _) = managed.add_album("Queue Error Album", 1).await;
    let (album_deferred_managed, deferred_tracks) =
        managed.add_album("Deferred Managed Album", 1).await;
    let (album_local_sub, _) = managed.add_album("LocalSub/SubAlbum", 1).await;
    let (album_auto_sub_src, auto_sub_src_tracks) = managed.add_album("TempAutoSub", 1).await;
    let (album_excl_tk, _) = managed.add_album("Excluded Takeover", 1).await;

    // 1. Custom edition album with an UNMAPPED track (no track external identity).
    {
        let db = managed.db();
        db.execute(
            "UPDATE local_album_external_identities SET release_mbid = NULL, \
             row_revision = row_revision + 1 WHERE local_album_id = ?1",
            [&album_custom],
        )
        .expect("clear release_mbid");
        db.execute(
            "DELETE FROM local_track_external_identities WHERE local_track_id = ?1",
            [&custom_tracks[0]],
        )
        .expect("unmap custom track");
        db.execute(
            "INSERT INTO library_custom_edition_manifests \
             (id, local_album_id, version, release_group_mbid, album_title, album_artist_name, \
              source_album_revision, input_revision, content_hash, sealed_by_user_id, sealed_at) \
             VALUES ('custom-m1', ?1, 1, '11111111-1111-4111-8111-111111111111', \
                     'Custom Album', 'Custom Artist', 1, 'in', 'h', 'admin', 0)",
            [&album_custom],
        )
        .expect("manifest");
        db.execute(
            "INSERT INTO library_custom_edition_tracks \
             (manifest_id, ordinal, local_track_id, source_track_revision, stat_revision, \
              tag_revision, title, artist_name, album_title, album_artist_name, disc_number, track_number) \
             VALUES ('custom-m1', 0, ?1, 1, 's', 't', 'Custom Track', 'Custom Artist', \
                     'Custom Album', 'Custom Artist', 1, 1)",
            [&custom_tracks[0]],
        )
        .expect("custom track");
        db.execute(
            "INSERT INTO library_custom_edition_active (local_album_id, manifest_id, activated_at) \
             VALUES (?1, 'custom-m1', 0)",
            [&album_custom],
        )
        .expect("activate custom");
    }

    // 2. Scan-held album (must be excluded from overview waiting_clean AND direct_organize).
    managed
        .db()
        .execute(
            "INSERT INTO library_scan_held_scopes (root_id, relative_path, held_at) \
             VALUES ('music', '.', 0)",
            [],
        )
        .expect("insert held scope");
    managed
        .db()
        .execute(
            "UPDATE local_tracks SET ingest_source = 'import' WHERE id <> ?1",
            [&held_tracks[0]],
        )
        .expect("mark non-held");
    managed
        .db()
        .execute(
            "UPDATE local_tracks SET ingest_source = 'scan', imported_at = 1000 WHERE id = ?1",
            [&held_tracks[0]],
        )
        .expect("mark held");

    // 3. Queued-error album (PREVIEW_BLOCKED) -> excluded from waiting_clean AND direct_organize.
    managed
        .db()
        .execute(
            "INSERT OR REPLACE INTO library_management_automatic_queue \
             (local_album_id, queued_at, not_before_at, attempts, last_reason_code) \
             VALUES (?1, 1, 9999999999000, 1, 'PREVIEW_BLOCKED')",
            [&album_qerr],
        )
        .expect("queue error row");

    // 4. Already-managed album with SOURCES_DEFERRED retry -> excluded from BOTH.
    let (h_def, _) = managed
        .preview(
            SelectionKind::Albums,
            &[album_deferred_managed.as_str()],
            "seed-deferred-managed",
        )
        .await;
    let applied_def = management_apply(&managed.library, &h_def).await;
    assert_eq!(applied_def.job.state.as_str(), "succeeded");
    managed
        .db()
        .execute(
            "UPDATE library_track_management_state SET last_outcome = 'managed' \
             WHERE local_track_id = ?1",
            [&deferred_tracks[0]],
        )
        .expect("set managed outcome");
    managed
        .db()
        .execute(
            "INSERT OR REPLACE INTO library_management_automatic_queue \
             (local_album_id, queued_at, not_before_at, attempts, last_reason_code) \
             VALUES (?1, 1, 9999999999000, 1, 'SOURCES_DEFERRED')",
            [&album_deferred_managed],
        )
        .expect("insert SOURCES_DEFERRED");

    // 5. Subfolder policy rules in BOTH directions:
    //    - In Automatic root 'music': subfolder 'LocalSub' -> LocalMetadata (album there excluded).
    //    - In LocalMetadata root 'local-root': subfolder 'AutoSub' -> Automatic (album there included!).
    let local_root_dir = managed.scratch.to_path_buf().join("local-root");
    std::fs::create_dir_all(local_root_dir.join("AutoSub")).expect("mkdir AutoSub");
    managed
        .library
        .scans
        .add_root(
            Some("local-root".to_owned()),
            local_root_dir.to_string_lossy().into_owned(),
            EffectivePolicy::LocalMetadata,
        )
        .expect("add local-root");
    let src_file = managed.path(&auto_sub_src_tracks[0]);
    let dst_sub_file = local_root_dir.join("AutoSub/01.flac");
    std::fs::copy(&src_file, &dst_sub_file).expect("copy to AutoSub");
    std::fs::remove_file(&src_file).expect("remove temp src");
    managed
        .db()
        .execute(
            "UPDATE local_albums SET root_id = 'local-root' WHERE id = ?1",
            [&album_auto_sub_src],
        )
        .expect("move album row");
    managed
        .db()
        .execute(
            "UPDATE local_tracks SET root_id = 'local-root', relative_path = 'AutoSub/01.flac', \
             ingest_source = 'import' WHERE local_album_id = ?1",
            [&album_auto_sub_src],
        )
        .expect("move track row");

    // Save subfolder path rules on both roots.
    managed
        .library
        .settings
        .store()
        .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
            let mut settings = stored.into_inner();
            if let Some(root) = settings.library_roots.iter_mut().find(|r| r.id == "music") {
                root.rules.push(LibraryPathRule {
                    id: "rule-local-sub".to_owned(),
                    relative_path: "LocalSub".to_owned(),
                    policy: IdentificationPolicy::LocalMetadata,
                });
            }
            if let Some(root) = settings
                .library_roots
                .iter_mut()
                .find(|r| r.id == "local-root")
            {
                root.rules.push(LibraryPathRule {
                    id: "rule-auto-sub".to_owned(),
                    relative_path: "AutoSub".to_owned(),
                    policy: IdentificationPolicy::Automatic,
                });
            }
            Ok(settings)
        })
        .expect("rules saved");

    // 6. Excluded takeover must be filtered from takeovers() and stamp_all().
    managed
        .db()
        .execute(
            "INSERT INTO library_management_exclusions (local_album_id, reason, excluded_at) \
             VALUES (?1, 'manual', 1)",
            [&album_excl_tk],
        )
        .expect("exclude");
    managed
        .db()
        .execute(
            "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
             VALUES (?1, 'files_changed', 1)",
            [&album_excl_tk],
        )
        .expect("takeover on excluded");
    let _ = album_local_sub;

    let management = managed.management();
    let tk_waiting = management.takeovers(100).expect("takeovers");
    assert_eq!(
        tk_waiting.total, 0,
        "excluded album takeover must not appear in takeover counts"
    );
    assert!(tk_waiting.albums.is_empty());
    let stamped = droppedneedle_library::removal::Mutations::new(&managed.library)
        .hand_back_all("admin")
        .expect("hand_back_all");
    assert_eq!(
        stamped, 0,
        "hand_back_all (STAMP_ALL) must not stamp excluded album takeovers"
    );

    // Check overview <-> direct_organize parity:
    // ONLY album_custom + album_auto_sub_src should be waiting_clean (2 albums total)!
    let ov = management.overview().expect("overview");
    assert_eq!(
        ov.waiting_clean_albums, 2,
        "only custom edition + Automatic subfolder under LocalMetadata root should be waiting_clean, got {ov:?}"
    );
    let direct = management
        .direct_organize(
            DirectOrganizeRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned(), "local-root".to_owned()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                limit: None,
                idempotency_key: "parity-direct-1".to_owned(),
                target_root_id: None,
                overrides: None,
            },
            "admin",
        )
        .expect("direct organize parity");
    assert_eq!(
        direct.selected_album_count, 2,
        "direct_organize must select the exact same 2 albums as overview().waiting_clean_albums"
    );
    while management_step(&managed.library).await {}

    // Custom edition with unmapped track must have applied_track_identity_revision = 0 and converge!
    let custom_track_rev: Option<i64> = managed
        .db()
        .query_row(
            "SELECT applied_track_identity_revision FROM library_track_management_identity \
             WHERE local_track_id = ?1",
            [&custom_tracks[0]],
            |row| row.get(0),
        )
        .expect("custom track identity row");
    assert_eq!(
        custom_track_rev,
        Some(0),
        "custom edition unmapped track must record 0 instead of NULL"
    );

    let ov_after = management.overview().expect("overview after");
    assert_eq!(ov_after.waiting_clean_albums, 0);
    assert_eq!(ov_after.organized_albums, 2);

    // Put the Automatic subfolder album back under AutoSub so it sits in an
    // allowed subfolder of the LocalMetadata root before the rules change.
    let auto_rel: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&auto_sub_src_tracks[0]],
            |row| row.get(0),
        )
        .expect("auto rel");
    let auto_src = local_root_dir.join(&auto_rel);
    let auto_dst = local_root_dir.join("AutoSub/01.flac");
    if auto_src != auto_dst {
        std::fs::create_dir_all(auto_dst.parent().expect("AutoSub")).expect("mkdir AutoSub");
        std::fs::rename(&auto_src, &auto_dst).expect("move back under AutoSub");
        managed
            .db()
            .execute(
                "UPDATE local_tracks SET relative_path = 'AutoSub/01.flac' \
                 WHERE local_album_id = ?1",
                [&album_auto_sub_src],
            )
            .expect("move track row back");
    }

    // Flipping the assigned profile makes its organized albums follow older rules.
    managed.edit_settings(
        |settings: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagement| {
            if let Some(profile) = settings
                .profiles
                .iter_mut()
                .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
            {
                profile.metadata.scrub_unmanaged_tags = !profile.metadata.scrub_unmanaged_tags;
            }
        },
    );
    let ov_flipped = management.overview().expect("overview after profile edit");
    assert_eq!(ov_flipped.stale_rules_albums, 2, "{ov_flipped:?}");

    // A queue error excludes an album from older-rules review, matching Waiting.
    managed
        .db()
        .execute(
            "INSERT OR REPLACE INTO library_management_automatic_queue \
             (local_album_id, queued_at, not_before_at, attempts, last_reason_code) \
             VALUES (?1, 1, 9999999999000, 1, 'PREVIEW_BLOCKED')",
            [&album_custom],
        )
        .expect("insert queue error");
    let ov_queue_error = management.overview().expect("overview after queue error");
    assert_eq!(ov_queue_error.stale_rules_albums, 1);

    // A stale-only preview over both roots selects only the remaining stale album.
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let stale_handle = management
        .create_preview(
            droppedneedle_library::management::service::PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Roots,
                    ids: vec!["music".to_owned(), "local-root".to_owned()],
                    catalog_filter: None,
                },
                profile_id: None,
                expected_settings_revision: current.settings_revision.clone(),
                expected_policy_revision: policy_rev,
                idempotency_key: Some("parity-stale-only".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: false,
                fetch_online: false,
                stale_rules_only: true,
            },
            "admin",
        )
        .expect("create stale-only preview");
    assert!(management_step(&managed.library).await);
    let stale_detail = management
        .detail(&stale_handle.job_id)
        .expect("stale detail");
    assert_eq!(stale_detail.summary.bundle_count, 1);
    let stale_items = management
        .items(&stale_handle.job_id, -1, 50, &Default::default())
        .expect("stale items")
        .items;
    assert_eq!(stale_items.len(), 1);
    assert_eq!(stale_items[0].album_id, album_auto_sub_src);

    // 7. Re-running an already-succeeded album during a transient enrichment outage
    //    must preserve 'succeeded' and NOT queue a SOURCES_DEFERRED retry (after_apply M1).
    //    Also verify MusicBrainz credits outage records "musicbrainz" in deferred_sources.
    let scripted = Arc::new(droppedneedle_library::test_support::ScriptedEnrichment::default());
    *scripted.relations.lock().expect("lock") =
        Some(droppedneedle_library::matching::model::ReleaseRelations::default());
    *scripted.edition.lock().expect("lock") = Some(Ok(None));
    let preserve_managed = ManagedLibrary::scripted(
        "preserve-succeeded-on-outage",
        |profile| {
            profile.genres.enabled = false;
            profile.artwork.embedded_enabled = false;
            profile.artwork.external_enabled = true;
            profile.artwork.use_edition_cover = true;
            profile.enrichment.lyrics.enabled = false;
            profile.enrichment.replaygain.enabled = false;
        },
        Arc::clone(&scripted),
    )
    .await;
    let (album_pres, pres_tracks) = preserve_managed.add_album("Preserve Outage", 1).await;
    let (album_pres_dirty, _) = preserve_managed.add_album("Preserve Dirty", 1).await;
    std::fs::write(
        preserve_managed
            .path(&pres_tracks[0])
            .parent()
            .expect("dir")
            .join("cover.png"),
        b"existing cover bytes",
    )
    .expect("seed cover");
    let (h_pres1, _) = preserve_managed
        .preview(SelectionKind::Albums, &[&album_pres], "pres-1")
        .await;
    let applied_pres1 = management_apply(&preserve_managed.library, &h_pres1).await;
    assert_eq!(applied_pres1.job.state.as_str(), "succeeded");
    assert_eq!(
        preserve_managed.outcome(&pres_tracks[0]).as_deref(),
        Some("succeeded")
    );

    // Simulate cover archive outage and re-apply a batch containing both the already-succeeded
    // album (zero changes, "cover" deferred, included explicitly via include_organized: true)
    // and a writable album so apply runs `after_album` on both.
    *scripted.edition.lock().expect("lock") = Some(Err("archive down".to_owned()));
    let pres2_handle = preserve_managed
        .management()
        .create_preview(
            droppedneedle_library::management::service::PreviewRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album_pres.clone(), album_pres_dirty.clone()],
                    catalog_filter: None,
                },
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
                expected_settings_revision: preserve_managed.settings_revision(),
                expected_policy_revision: preserve_managed
                    .library
                    .core
                    .policy_revision()
                    .expect("policy revision"),
                idempotency_key: Some("pres-2".to_owned()),
                target_root_id: None,
                overrides: None,
                include_organized: true,
                stale_rules_only: false,
                fetch_online: true,
            },
            "admin",
        )
        .expect("pres-2 queued");
    while management_step(&preserve_managed.library).await {}
    let pres2_items = preserve_managed
        .management()
        .items(&pres2_handle.job_id, -1, 50, &Default::default())
        .expect("pres-2 items")
        .items;
    let pres_item = pres2_items
        .iter()
        .find(|i| i.album_id == album_pres)
        .expect("pres item");
    assert!(
        pres_item.diff.deferred_sources.iter().any(|s| s == "cover"),
        "cover outage must record cover in deferred_sources: {:?}",
        pres_item.diff.deferred_sources
    );
    let applied_pres2 = management_apply(&preserve_managed.library, &pres2_handle).await;
    assert_eq!(applied_pres2.job.state.as_str(), "succeeded");
    assert_eq!(
        preserve_managed.outcome(&pres_tracks[0]).as_deref(),
        Some("succeeded"),
        "already-succeeded track must not be downgraded to 'managed' on zero-change outage"
    );
    let queued_deferred: i64 = preserve_managed
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_management_automatic_queue \
             WHERE local_album_id = ?1 AND last_reason_code = 'SOURCES_DEFERRED'",
            [&album_pres],
            |row| row.get(0),
        )
        .expect("count deferred queue");
    assert_eq!(
        queued_deferred, 0,
        "preserved succeeded album must not queue a SOURCES_DEFERRED retry"
    );
    let _ = album_held;
}

#[tokio::test]
async fn sidecars_and_file_errors_name_exact_paths_and_fix_lrc_bugs() {
    use droppedneedle_library::http::management::ManagementPlanItemView;
    use droppedneedle_library::management::enrich::LyricsFound;
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    // 1. SIDECAR_COLLISION names exact .lrc destination path and does NOT falsely
    //    report the audio file's dest_rel in ManagementPlanItemView.collisions.
    let managed = ManagedLibrary::start("sidecar-exact-paths", |profile| {
        profile.genres.enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.artwork.external_enabled = false;
        profile.enrichment.lyrics.enabled = false;
        profile.enrichment.replaygain.enabled = false;
        profile.organization.move_sidecars = true;
        profile.organization.sidecar_patterns = vec!["*.lrc".to_owned(), "*.jpg".to_owned()];
    })
    .await;
    let (album_col, col_tracks) = managed.add_album("lrc-col", 1).await;
    let (_, probe) = managed
        .preview(SelectionKind::Albums, &[&album_col], "probe-lrc-col")
        .await;
    let audio_dest = probe[0].dest_rel.clone().expect("audio dest");
    let lrc_dest = std::path::Path::new(&audio_dest)
        .with_extension("lrc")
        .to_string_lossy()
        .replace('\\', "/");
    let src_audio = managed.path(&col_tracks[0]);
    std::fs::write(src_audio.with_extension("lrc"), b"[00:01.00] source").expect("src lrc");
    let dst_lrc_abs = managed.music.join(&lrc_dest);
    std::fs::create_dir_all(dst_lrc_abs.parent().expect("parent")).expect("mkdir");
    std::fs::write(&dst_lrc_abs, b"[00:01.00] existing").expect("dst lrc");

    let (_, col_items) = managed
        .preview(SelectionKind::Albums, &[&album_col], "check-lrc-col")
        .await;
    assert_eq!(col_items[0].eligibility, Eligibility::Blocked);
    let reason = col_items[0].reason().expect("reason");
    assert_eq!(reason.code, "SIDECAR_COLLISION");
    assert!(
        reason.message.contains(&lrc_dest),
        "SIDECAR_COLLISION must name exact .lrc path {lrc_dest}, got: {}",
        reason.message
    );
    assert!(
        !reason
            .message
            .contains(managed.music.to_string_lossy().as_ref()),
        "must never leak host path: {}",
        reason.message
    );
    let view = ManagementPlanItemView::from(col_items[0].clone());
    assert_eq!(view.collisions.len(), 1);
    assert_eq!(
        view.collisions[0]["destination_relative_path"].as_str(),
        Some(lrc_dest.as_str()),
        "collisions must report the colliding sidecar path, not audio dest_rel"
    );
    assert_ne!(
        view.collisions[0]["destination_relative_path"].as_str(),
        Some(audio_dest.as_str())
    );

    // 2. Destination symlink triggers SIDECAR_UNREADABLE (NEVER SIDECAR_COLLISION)
    //    and names the exact relative destination path.
    std::fs::remove_file(&dst_lrc_abs).expect("rm dst lrc");
    std::os::unix::fs::symlink("/nonexistent-symlink-target", &dst_lrc_abs).expect("symlink lrc");
    let (_, sym_items) = managed
        .preview(SelectionKind::Albums, &[&album_col], "check-lrc-symlink")
        .await;
    assert_eq!(sym_items[0].eligibility, Eligibility::Blocked);
    let sym_reason = sym_items[0].reason().expect("sym reason");
    assert_eq!(
        sym_reason.code, "SIDECAR_UNREADABLE",
        "symlink destination must report SIDECAR_UNREADABLE, not SIDECAR_COLLISION: {sym_reason:?}"
    );
    assert!(
        sym_reason.message.contains(&lrc_dest),
        "SIDECAR_UNREADABLE must name {lrc_dest}: {}",
        sym_reason.message
    );
    std::fs::remove_file(&dst_lrc_abs).expect("cleanup symlink");

    // 3. in_same_dir rename ignores unrelated symlinked sidecar (e.g. cover.jpg -> /nonexistent).
    let (album_inplace, inplace_tracks) = managed.add_album("inplace-sym", 1).await;
    let (_, inplace_probe) = managed
        .preview(SelectionKind::Albums, &[&album_inplace], "probe-inplace")
        .await;
    let inplace_dest = inplace_probe[0].dest_rel.clone().expect("inplace dest");
    let inplace_dest_dir = std::path::Path::new(&inplace_dest)
        .parent()
        .expect("dest dir")
        .to_string_lossy()
        .replace('\\', "/");
    // Move the source track into its destination directory with a different filename
    // so source_dir == dest_dir while the file still renames.
    let old_inplace_abs = managed.path(&inplace_tracks[0]);
    let same_dir_rel = format!("{inplace_dest_dir}/old-name.flac");
    let same_dir_abs = managed.music.join(&same_dir_rel);
    std::fs::create_dir_all(same_dir_abs.parent().expect("dir")).expect("mkdir");
    std::fs::rename(&old_inplace_abs, &same_dir_abs).expect("move into dest dir");
    managed
        .db()
        .execute(
            "UPDATE local_tracks SET relative_path = ?1 WHERE id = ?2",
            rusqlite::params![&same_dir_rel, &inplace_tracks[0]],
        )
        .expect("update path");
    std::os::unix::fs::symlink(
        "/nonexistent-cover-target",
        managed.music.join(&inplace_dest_dir).join("cover.jpg"),
    )
    .expect("plant unrelated symlinked cover");

    let (_, inplace_items) = managed
        .preview(
            SelectionKind::Albums,
            &[&album_inplace],
            "check-inplace-sym",
        )
        .await;
    assert_eq!(
        inplace_items[0].eligibility,
        Eligibility::Eligible,
        "in_same_dir rename must ignore unrelated symlinked cover.jpg: {:?}",
        inplace_items[0].reason()
    );

    // 4. Dual-format tracks (01.flac + 01.mp3) sharing 01.lrc move cleanly without
    //    self-colliding on 01.lrc.
    let (album_stay, stay_tracks) = managed.add_album("stay-lrc", 2).await;
    let (album_dual, dual_tracks) = managed.add_album("dual-fmt", 1).await;
    let flac_abs = managed.path(&dual_tracks[0]);
    let mp3_abs = flac_abs.with_extension("mp3");
    let fixture_mp3 = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/library/management_full.mp3");
    std::fs::copy(&fixture_mp3, &mp3_abs).expect("copy mp3 fixture");
    droppedneedle_library::test_support::save_tags(
        &mp3_abs,
        &[
            droppedneedle_library::tags::TagEdit::verbatim(
                droppedneedle_library::tags::TagField::Album,
                vec!["dual-fmt".to_owned()],
            ),
            droppedneedle_library::tags::TagEdit::verbatim(
                droppedneedle_library::tags::TagField::Title,
                vec!["dual-fmt 1".to_owned()],
            ),
            droppedneedle_library::tags::TagEdit::verbatim(
                droppedneedle_library::tags::TagField::MusicBrainzReleaseId,
                Vec::new(),
            ),
            droppedneedle_library::tags::TagEdit::verbatim(
                droppedneedle_library::tags::TagField::MusicBrainzReleaseGroupId,
                Vec::new(),
            ),
        ],
    )
    .expect("tag mp3 sibling");
    rescan(&managed.library).await;
    let mp3_rel = flac_abs
        .strip_prefix(&managed.music)
        .expect("strip prefix")
        .with_extension("mp3")
        .to_string_lossy()
        .replace('\\', "/");
    let mp3_track_id = managed
        .library
        .scan_store
        .track_at("music", &mp3_rel)
        .expect("query mp3")
        .expect("mp3 indexed");
    {
        let db = managed.db();
        db.execute(
            "UPDATE local_tracks SET local_album_id = ?1 WHERE id = ?2",
            rusqlite::params![&album_dual, &mp3_track_id],
        )
        .expect("attach mp3 to album_dual");
        db.execute(
            "INSERT OR REPLACE INTO local_track_external_identities \
             (local_track_id, provider, recording_mbid, release_mbid, release_track_mbid, \
              medium_position, release_track_position, decision_source, attempt_id, selected_at, \
              row_revision) \
             SELECT ?1, provider, recording_mbid, release_mbid, release_track_mbid, \
              medium_position, release_track_position, decision_source, attempt_id, selected_at, \
              row_revision \
             FROM local_track_external_identities WHERE local_track_id = ?2",
            rusqlite::params![&mp3_track_id, &dual_tracks[0]],
        )
        .expect("insert mp3 identity");
    }
    std::fs::write(flac_abs.with_extension("lrc"), b"[00:01.00] shared").expect("shared lrc");
    let (_, dual_items) = managed
        .preview(SelectionKind::Albums, &[&album_dual], "check-dual-lrc")
        .await;
    assert_eq!(dual_items.len(), 2);
    assert!(
        dual_items.iter().all(|item| item.eligibility.writes()),
        "dual-format tracks sharing 01.lrc must not self-collide: {:?}",
        dual_items
            .iter()
            .map(|i| (&i.eligibility, i.reason()))
            .collect::<Vec<_>>()
    );
    let sidecar_count: usize = dual_items.iter().map(|i| i.diff.sidecars.len()).sum();
    assert_eq!(
        sidecar_count, 1,
        "shared 01.lrc must be claimed exactly once"
    );

    // 5. Case-folded lrc_at_dest: existing case-variant sibling `.LRC` with matching
    //    bytes avoids generating a colliding `.lrc` and emits no warning.
    let scripted = Arc::new(ScriptedEnrichment {
        lyrics: Some(LyricsFound {
            plain: None,
            synced: Some("[00:01.00] hello\n".to_owned()),
        }),
        ..ScriptedEnrichment::default()
    });
    *scripted.relations.lock().expect("lock") =
        Some(droppedneedle_library::matching::model::ReleaseRelations::default());
    let lrc_managed = ManagedLibrary::scripted(
        "case-folded-lrc",
        |profile| {
            profile.genres.enabled = false;
            profile.artwork.embedded_enabled = false;
            profile.artwork.external_enabled = false;
            profile.enrichment.replaygain.enabled = false;
            profile.enrichment.lyrics.enabled = true;
            profile.enrichment.lyrics.write_plain = false;
            profile.enrichment.lyrics.write_synced = true;
            profile.organization.rename_enabled = false;
            profile.organization.move_enabled = false;
        },
        scripted.clone(),
    )
    .await;
    let (album_cf, cf_tracks) = lrc_managed.add_album("cf-lrc", 1).await;
    let cf_audio = lrc_managed.path(&cf_tracks[0]);
    std::fs::write(cf_audio.with_extension("LRC"), b"[00:01.00] hello\n").expect("upper LRC");
    let (_, cf_items) = lrc_managed
        .preview(SelectionKind::Albums, &[&album_cf], "check-cf-lrc")
        .await;
    assert!(
        cf_items[0].eligibility.writes(),
        "case-folded .LRC at destination must not cause collision block: {:?}",
        cf_items[0].reason()
    );
    assert!(
        cf_items[0].diff.generated.is_empty(),
        "must not generate duplicate .lrc beside existing .LRC: {:?}",
        cf_items[0].diff.generated
    );
    assert!(
        !cf_items[0]
            .facts
            .warnings
            .iter()
            .any(|w| w.contains("lyrics") || w.contains(".lrc")),
        "matching bytes in .LRC must emit no lyrics warning: {:?}",
        cf_items[0].facts.warnings
    );
    assert!(
        scripted.lyrics_asked.lock().expect("asked").is_empty(),
        "matching .LRC already satisfies synced lyrics, so LRCLIB is not asked"
    );

    // 6. Staying-track .lrc protection (plan_folder_sidecars must not steal a
    //    staying sibling track's direct-child .lrc when another track moves out).
    //    Pin a naming script where track 2 keeps its exact current path inside
    //    `stay-lrc` while track 1 moves to a subfolder.
    let stay_t1_abs = managed.path(&stay_tracks[0]);
    let stay_t2_abs = managed.path(&stay_tracks[1]);
    let stay_t2_rel = stay_t2_abs
        .strip_prefix(&managed.music)
        .expect("t2 rel")
        .to_string_lossy()
        .replace('\\', "/");
    let stay_t2_stem = stay_t2_abs
        .file_stem()
        .and_then(|s| s.to_str())
        .expect("t2 stem")
        .to_owned();
    std::fs::write(stay_t2_abs.with_extension("lrc"), b"[00:01.00] stay").expect("stay lrc");
    std::fs::write(stay_t1_abs.with_extension("lrc"), b"[00:01.00] move").expect("move lrc");
    managed.edit_settings(
        |settings: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagement| {
            let script_id = settings
                .profiles
                .iter()
                .find(|p| p.id == droppedneedle_library::management::settings::PICARD_ORGANIZER_PROFILE_ID)
                .expect("picard")
                .organization
                .naming_script_id
                .clone();
            if let Some(script) = settings.naming_scripts.iter_mut().find(|s| s.id == script_id) {
                // Track 2 keeps its exact current path in `stay-lrc/`; Track 1 moves into `moved-out/`.
                script.source = format!(
                    "{{conditional(eq(track, \"2\"), \"stay-lrc/{stay_t2_stem}\", \"moved-out/01 Track\")}}.{{ext}}"
                );
            }
        },
    );
    let (_, stay_items) = managed
        .preview(SelectionKind::Albums, &[&album_stay], "check-stay-lrc")
        .await;
    assert_eq!(stay_items.len(), 2);
    let t2_lrc_rel = std::path::Path::new(&stay_t2_rel)
        .with_extension("lrc")
        .to_string_lossy()
        .replace('\\', "/");
    let stolen = stay_items.iter().any(|item| {
        item.diff
            .sidecars
            .iter()
            .any(|s| s.source_relative_path == t2_lrc_rel)
    });
    assert!(
        !stolen,
        "plan_folder_sidecars must not steal staying track's .lrc ({t2_lrc_rel}): {:?}",
        stay_items
            .iter()
            .map(|i| &i.diff.sidecars)
            .collect::<Vec<_>>()
    );
}
