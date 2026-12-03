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
    droppedneedle_library::tags::save_tags(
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

    // 2. Explicit fetch_online: true DOES perform live enrichment calls.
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
    let _ = live_handle;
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
    droppedneedle_library::tags::save_tags(&path_b, &[title_edit("Changed Mid-Flight")])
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
    droppedneedle_library::tags::save_tags(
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
    droppedneedle_library::tags::save_tags(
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
    droppedneedle_library::tags::save_tags(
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
    use droppedneedle_kernel::runtime_config::sections::LibraryManagement;
    use droppedneedle_library::management::models::{Selection, SelectionKind};
    use droppedneedle_library::management::service::PreviewRequest;
    use droppedneedle_library::management::settings as lm;

    let managed = ManagedLibrary::start("stale-rules-only-preview", |_| {}).await;
    let (stale_1, _) = managed.add_album("Stale Rules One", 1).await;
    let (stale_2, _) = managed.add_album("Stale Rules Two", 1).await;
    let (waiting_album, _) = managed.add_album("Waiting Unorganized", 1).await;
    let (excluded_stale, _) = managed.add_album("Excluded Stale", 1).await;

    // Organize stale_1, stale_2, and excluded_stale under the current profile.
    let (org_handle, _) = managed
        .preview(
            SelectionKind::Albums,
            &[&stale_1, &stale_2, &excluded_stale],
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

    // Edit the assigned profile so stale_1 and stale_2 follow older rules.
    managed.edit_settings(|settings: &mut LibraryManagement| {
        if let Some(profile) = settings
            .profiles
            .iter_mut()
            .find(|p| p.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        {
            profile.metadata.scrub_unmanaged_tags = !profile.metadata.scrub_unmanaged_tags;
        }
    });

    // Overview reports exactly 2 stale-rules albums globally and per root.
    let overview = managed.management().overview().expect("overview");
    assert_eq!(overview.stale_rules_albums, 2);
    assert_eq!(overview.roots.len(), 1);
    assert_eq!(overview.roots[0].stale_rules_albums, 2);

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
                profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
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
    assert_eq!(detail.summary.bundle_count, 2);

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
        std::collections::BTreeSet::from([stale_1, stale_2]),
        "stale_rules_only must plan only the non-excluded, non-taken-over stale albums"
    );
    assert!(!planned_albums.contains(&waiting_album));
    assert!(!planned_albums.contains(&excluded_stale));
}

#[tokio::test]
async fn deferred_fingerprint_apply_safety_and_undo() {
    use droppedneedle_library::management::models::{
        Selection, SelectionKind, UndoMode, UndoOutcome, UndoRequest,
    };
    use droppedneedle_library::management::service::PreviewRequest;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::management::takeover;

    let managed = ManagedLibrary::start("deferred-fp-safety", |_| {}).await;
    let (album_a, tracks_a) = managed.add_album("Deferred Clean Album", 1).await;
    let (album_b, tracks_b) = managed.add_album("Deferred Mutated Album", 1).await;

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
    }

    // 2. Modify Album B on disk AFTER preview and BEFORE apply -> must be rejected!
    let rel_b: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&tracks_b[0]],
            |row| row.get(0),
        )
        .expect("rel_b");
    let path_b = managed.music.join(&rel_b);
    droppedneedle_library::tags::save_tags(&path_b, &[title_edit("Tampered After Preview")])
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

    droppedneedle_library::tags::save_tags(&path, &[title_edit(&edited_title)])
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
