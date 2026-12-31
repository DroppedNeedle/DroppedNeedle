use super::helpers::*;

/// The values v2's own code gives for `managed_path_revision`, from a
/// scratch copy of its `_hash_file` and both formula sites (`main` at
/// cf7278a1) run on these fixtures. v3 must compute the same bytes, or
/// every album v2 managed would read as changed after an upgrade.
#[test]
fn v2_path_revision_matches_v2() {
    use droppedneedle_library::publish::record::v2_path_revision;
    let cases = [
        (
            "music",
            "Artist/Album/01 Track.flac",
            "management_full.flac",
            "658fe3ecf890e4dd1d30a9cf56df3c4cabb16b6afb8bd919b234b24cf450dc18",
        ),
        (
            "3f0c9a52-7d1e-4b0a-9c55-0d5a7e1b2c3d",
            "incoming/a.mp3",
            "mp3_full_01.mp3",
            "9f472d49af0a94bd220804a21fc007e8c7a10a966e1c592b70c8ecdf578f8cd7",
        ),
        (
            "music",
            "x.m4a",
            "m4a_full_01.m4a",
            "140c24909442ce3398474f4b775c28b52444c798cd128e76a0b272b82215700e",
        ),
        (
            "music",
            "Bj\u{f6}rk \u{2013} \u{dc}n\u{ef}code \u{2713}/\u{65e5}\u{672c}\u{8a9e}/01 \u{2013} tr\u{101}ck.flac",
            "management_full.flac",
            "10c3af7a12bde5ad2cc771b4c6f489cc60d772b1ead4ed43e487f59905ae8755",
        ),
    ];
    for (root, relative, fixture, expected) in cases {
        let file = file_sha256(&fixtures_dir().join(fixture));
        assert_eq!(
            v2_path_revision(root, relative, &file),
            expected,
            "{relative}"
        );
    }
}

/// A preview's file list and its results list split by scope: Changing
/// lists the files that are written and change something, Not changing
/// the files with nothing to change and the blocked ones, and each pages
/// through only its own files.
#[tokio::test]
async fn management_lists_split_into_changing_and_not_changing() {
    use droppedneedle_library::http::management::ManagementResultItemView;
    use droppedneedle_library::management::models::{
        ItemDiff, ItemFilter, ItemScope, ResultState, SelectionKind,
    };

    let managed = ManagedLibrary::start("lib-management-scope", |_| {}).await;
    let (album, _) = managed.add_album("scope", 3).await;
    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album], "scope-preview")
        .await;
    assert_eq!(items.len(), 3);
    assert!(
        items
            .iter()
            .all(|item| item.eligibility.writes() && item.diff.changes_anything()),
        "every file is planned to change"
    );
    management_apply(&managed.library, &handle).await;
    // One file planned with nothing to change and one blocked, as a
    // preview records them.
    let [changing, unchanged, blocked] = [0, 1, 2].map(|at| items[at].ordinal);
    let db = managed.db();
    db.execute(
        "UPDATE library_management_plan_items SET diff_json = ?3 WHERE job_id = ?1 AND ordinal = ?2",
        rusqlite::params![
            handle.job_id,
            unchanged,
            serde_json::to_string(&ItemDiff::default()).expect("diff")
        ],
    )
    .expect("no change planned");
    db.execute(
        "UPDATE library_management_plan_items SET eligibility = 'blocked', \
         reason_code = 'UNCONFIRMED_MATCH' WHERE job_id = ?1 AND ordinal = ?2",
        rusqlite::params![handle.job_id, blocked],
    )
    .expect("blocked");

    let management = managed.management();
    let plan = |scope: Option<ItemScope>| {
        let filter = ItemFilter {
            scope,
            ..ItemFilter::default()
        };
        let mut seen = Vec::new();
        let mut after = -1;
        loop {
            let page = management
                .items(&handle.job_id, after, 1, &filter)
                .expect("items page");
            seen.extend(page.items.iter().map(|item| item.ordinal));
            match page.next_after_ordinal {
                Some(next) => after = next,
                None => break seen,
            }
        }
    };
    let results = |scope: Option<ItemScope>| {
        let mut seen = Vec::new();
        let mut after = -1;
        loop {
            let page = management
                .results(&handle.job_id, after, 1, scope, false)
                .expect("results page");
            seen.extend(page.items.iter().map(|item| item.plan.ordinal));
            match page.next_after_ordinal {
                Some(next) => after = next,
                None => break seen,
            }
        }
    };
    for list in [&plan as &dyn Fn(Option<ItemScope>) -> Vec<i64>, &results] {
        assert_eq!(list(Some(ItemScope::Changing)), vec![changing]);
        assert_eq!(list(Some(ItemScope::NotChanging)), vec![unchanged, blocked]);
        assert_eq!(list(None), vec![changing, unchanged, blocked]);
    }

    // `failed=true` is empty until an album's work fails, then returns that
    // album's files with the stored failure reason independent of `scope`.
    let failed_only = |scope: Option<ItemScope>| {
        management
            .results(&handle.job_id, -1, 10, scope, true)
            .expect("failed results")
    };
    assert!(failed_only(None).items.is_empty());
    let result_json = serde_json::json!({
        "reason": {
            "code": "FOLDER_CASE_COLLISION",
            "message": "Folder X differs only in letter case from Y.",
            "action": "Review the album's folder names or start a new preview to use one spelling."
        }
    });
    db.execute(
        "UPDATE library_operation_work SET state = 'failed', failure_code = 'FOLDER_CASE_COLLISION', \
         result_json = ?2 WHERE job_id = ?1 AND ordinal = 0",
        rusqlite::params![
            handle.job_id,
            serde_json::to_string(&result_json).expect("result json")
        ],
    )
    .expect("mark work failed");
    let failed = failed_only(Some(ItemScope::Changing));
    assert_eq!(failed.items.len(), 3);
    for item in failed.items {
        assert_eq!(item.work_state, ResultState::Failed);
        let view = ManagementResultItemView::from(item);
        let reason = view.failure_reason.expect("failure reason view");
        assert_eq!(reason.code, "FOLDER_CASE_COLLISION");
        assert_eq!(
            reason.message,
            "Folder X differs only in letter case from Y."
        );
    }
}

/// Each change filter on a preview's file list lists exactly the files the
/// summary counts for that change, and the artist filter lists only files
/// on that artist's albums.
#[tokio::test]
async fn management_change_filters_list_what_the_summary_counts() {
    use droppedneedle_library::management::models::{
        GeneratedFile, ItemDiff, ItemFilter, SelectionKind, SidecarMove, Summary,
    };

    let managed = ManagedLibrary::start("lib-management-filters", |_| {}).await;
    let (kinds, _) = managed.add_album("kinds", 6).await;
    let (other, _) = managed.add_album("other", 1).await;
    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&kinds, &other], "filters-preview")
        .await;
    let ordinals: Vec<i64> = items
        .iter()
        .filter(|item| item.album_id == kinds)
        .map(|item| item.ordinal)
        .collect();
    assert_eq!(ordinals.len(), 6);
    let generated = |kind: &str| GeneratedFile {
        kind: kind.to_owned(),
        destination_relative_path: format!("kinds/{kind}"),
    };
    let diffs = [
        ItemDiff {
            tags_changed: true,
            ..ItemDiff::default()
        },
        ItemDiff {
            artwork_changed: true,
            ..ItemDiff::default()
        },
        ItemDiff {
            generated: vec![generated("artwork")],
            ..ItemDiff::default()
        },
        ItemDiff {
            sidecars: vec![SidecarMove {
                source_relative_path: "kinds/a.cue".to_owned(),
                destination_relative_path: "kinds/b.cue".to_owned(),
            }],
            ..ItemDiff::default()
        },
        ItemDiff::default(),
        ItemDiff {
            tags_changed: true,
            artwork_changed: true,
            ..ItemDiff::default()
        },
    ];
    let db = managed.db();
    for (ordinal, diff) in ordinals.iter().zip(&diffs) {
        db.execute(
            "UPDATE library_management_plan_items SET diff_json = ?3 WHERE job_id = ?1 AND ordinal = ?2",
            rusqlite::params![handle.job_id, ordinal, serde_json::to_string(diff).expect("diff")],
        )
        .expect("diff planned");
    }
    db.execute(
        "UPDATE library_management_plan_items SET eligibility = 'blocked', \
         reason_code = 'UNCONFIRMED_MATCH' WHERE job_id = ?1 AND ordinal = ?2",
        rusqlite::params![handle.job_id, ordinals[5]],
    )
    .expect("blocked");
    db.execute(
        "INSERT INTO local_artists (id, display_name, folded_name, normalized_name, kind, \
         created_at, updated_at, row_revision) \
         VALUES ('filter-artist', 'Filter Artist', 'filter artist', 'filter artist', 'person', 0, 0, 1)",
        [],
    )
    .expect("artist");
    db.execute(
        "UPDATE local_albums SET album_artist_id = 'filter-artist' WHERE id = ?1",
        [&other],
    )
    .expect("album artist");

    let management = managed.management();
    let list = |filter: ItemFilter| -> Vec<i64> {
        management
            .items(&handle.job_id, -1, 100, &filter)
            .expect("items page")
            .items
            .iter()
            .map(|item| item.ordinal)
            .collect()
    };
    let planned = management
        .items(&handle.job_id, -1, 100, &ItemFilter::default())
        .expect("items")
        .items;
    let counted = |count: fn(&Summary) -> i64| -> Vec<i64> {
        planned
            .iter()
            .filter(|item| {
                let mut summary = Summary::default();
                summary.count(item);
                count(&summary) == 1
            })
            .map(|item| item.ordinal)
            .collect()
    };
    type Count = fn(&Summary) -> i64;
    let kinds_of: [(&str, Count); 5] = [
        ("tags", |summary| summary.tag_change_count),
        ("path", |summary| summary.path_change_count),
        ("sidecars", |summary| summary.sidecar_change_count),
        ("artwork", |summary| summary.artwork_change_count),
        ("no_change", |summary| summary.no_change_count),
    ];
    for (kind, count) in kinds_of {
        let filter = ItemFilter {
            change_kind: Some(kind.to_owned()),
            ..ItemFilter::default()
        };
        assert_eq!(
            list(filter),
            counted(count),
            "{kind} lists what the summary counts"
        );
    }
    let artwork = ItemFilter {
        change_kind: Some("artwork".to_owned()),
        ..ItemFilter::default()
    };
    assert_eq!(list(artwork), vec![ordinals[1], ordinals[2]]);
    let artist = ItemFilter {
        artist_id: Some("filter-artist".to_owned()),
        ..ItemFilter::default()
    };
    let others: Vec<i64> = planned
        .iter()
        .filter(|item| item.album_id == other)
        .map(|item| item.ordinal)
        .collect();
    assert_eq!(others.len(), 1);
    assert_eq!(list(artist), others);
}

/// Automatic management settles album by album: catalog changes made for
/// other albums never hold one back. An album is looked at 30 s after it
/// was queued, while no identification job of its own is live and no scan
/// runs. Time is passed in, so nothing sleeps.
#[tokio::test]
async fn automatic_management_settles_per_album() {
    let managed = ManagedLibrary::start("lib-settle", |_| {}).await;
    let (ready, _) = managed.add_album("ready", 1).await;
    let (identifying, _) = managed.add_album("identifying", 1).await;
    let (late, _) = managed.add_album("late", 1).await;
    managed.activate().await;
    let start = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs_f64();
    managed
        .library
        .identification
        .queue_automatic_management(&ready);
    managed
        .library
        .identification
        .queue_automatic_management(&identifying);
    managed
        .db()
        .execute(
            "INSERT INTO library_identify_jobs (id, local_album_id, kind, priority, state, \
             input_revision, idempotency_key, created_at, updated_at) \
             VALUES ('live-job', ?1, 'automatic', 0, 'queued', 'r', 'live-job', 0, 0)",
            [&identifying],
        )
        .expect("live identification job");
    let mut settle = Settle::default();
    let queued = |album: &str| -> bool {
        managed
            .db()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM library_management_automatic_queue \
                 WHERE local_album_id = ?1 AND attempts = 0 AND last_reason_code IS NULL)",
                [album],
                |row| row.get(0),
            )
            .expect("queue read")
    };

    assert!(
        !step_at(&managed, &mut settle, start, 1.0).await,
        "nothing is looked at right after a start"
    );
    assert!(
        step_at(&managed, &mut settle, start, SETTLE_SECONDS + 5.0).await,
        "a due album is looked at while the catalog keeps moving"
    );
    while management_step(&managed.library).await {}
    assert!(!queued(&ready), "the due album was managed");
    assert_eq!(managed.automatic_runs().len(), 1);

    assert!(
        !step_at(&managed, &mut settle, start, SETTLE_SECONDS + 10.0).await,
        "an album with a live identification job waits"
    );
    assert!(queued(&identifying), "waiting spends no try");
    droppedneedle_library::management::automatic::queue(
        &managed.db(),
        &late,
        start + SETTLE_SECONDS + 11.0,
    )
    .expect("queued");
    assert!(
        !step_at(&managed, &mut settle, start, 2.0 * SETTLE_SECONDS + 10.0).await,
        "an album queued later waits its own window"
    );
    assert!(queued(&late));
    assert!(step_at(&managed, &mut settle, start, 2.0 * SETTLE_SECONDS + 12.0).await);
    while management_step(&managed.library).await {}
    assert!(
        !queued(&late),
        "the album was managed once its window passed"
    );
    assert!(queued(&identifying));

    managed
        .db()
        .execute(
            "UPDATE library_identify_jobs SET state = 'succeeded' WHERE id = 'live-job'",
            [],
        )
        .expect("identification done");
    let registry = managed.library.core.live_registry();
    managed
        .library
        .coordinator
        .request_run(&droppedneedle_library::scan::ScanRequest {
            kind: droppedneedle_library::scan::ScanKind::Incremental,
            trigger: droppedneedle_library::scan::ScanTrigger::Manual,
            scopes: registry.scheduled_root_scopes(),
            requested_by_user_id: None,
            policy_revision: registry.fingerprint().to_owned(),
        })
        .expect("scan requested");
    assert!(
        !step_at(&managed, &mut settle, start, 2.0 * SETTLE_SECONDS + 20.0).await,
        "a running scan holds every album back"
    );
    assert!(queued(&identifying));
    drain_scans(&managed.library).await;
    assert!(
        step_at(&managed, &mut settle, start, 2.0 * SETTLE_SECONDS + 30.0).await,
        "the album is looked at once the scan is done"
    );
}

/// One automatic step at `start + at`, after an identification seal for
/// some other album bumped the catalog revision.
async fn step_at(managed: &ManagedLibrary, settle: &mut Settle, start: f64, at: f64) -> bool {
    managed
        .db()
        .execute(
            "UPDATE library_catalog_revision SET value = value + 1 WHERE singleton = 1",
            [],
        )
        .expect("revision bumped");
    let management = managed.management();
    let mut state = std::mem::take(settle);
    let (state, looked) = tokio::task::spawn_blocking(move || {
        let looked = management.automatic_step_at(&mut state, start + at);
        (state, looked)
    })
    .await
    .expect("worker joins");
    *settle = state;
    looked.expect("automatic step")
}

/// An album in a folder set to Local metadata keeps its own tags: with an
/// edition someone chose and management on for its library folder,
/// neither a person's preview nor automatic management plans a write
/// there, and both say why. The same album in an ordinary folder is
/// managed.
#[tokio::test]
async fn management_leaves_a_folder_that_keeps_its_own_tags() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryPathRule, TypedLibrary,
    };
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    let managed = ManagedLibrary::start("lib-own-tags", |_| {}).await;
    let mut albums = Vec::new();
    for folder in ["own", "plain"] {
        let (album, tracks) = managed.add_album(folder, 1).await;
        let current: String = managed
            .db()
            .query_row(
                "SELECT release_mbid FROM local_album_external_identities \
                 WHERE local_album_id = ?1",
                [&album],
                |row| row.get(0),
            )
            .expect("edition");
        // The first album has REL_1 and REL_2; a later one's two editions
        // differ only in their second id group.
        let other = match current.as_str() {
            REL_1 => REL_2.to_owned(),
            REL_2 => REL_1.to_owned(),
            _ if current.contains("-0000-") => current.replacen("-0000-", "-0001-", 1),
            _ => current.replacen("-0001-", "-0000-", 1),
        };
        crate::common::library::operations(&managed.library)
            .choose_edition(
                &album,
                &other,
                shown_revision(&managed.library, &album),
                Some("admin"),
                false,
            )
            .await
            .expect("edition chosen");
        albums.push((album, tracks));
    }
    let [(own, own_tracks), (plain, plain_tracks)] =
        <[_; 2]>::try_from(albums).expect("two albums");
    managed
        .library
        .settings
        .store()
        .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
            let mut library = stored.into_inner();
            for root in &mut library.library_roots {
                root.rules.push(LibraryPathRule {
                    id: "own-rule".to_owned(),
                    relative_path: "own".to_owned(),
                    policy: IdentificationPolicy::LocalMetadata,
                });
            }
            Ok(library)
        })
        .expect("path rule saved");
    managed.library.core.refresh_registry();
    managed.activate().await;
    let own_file = managed.path(&own_tracks[0]);
    let own_before = file_sha256(&own_file);
    let plain_before = file_sha256(&managed.path(&plain_tracks[0]));

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&own], "own-preview")
        .await;
    assert!(!items.is_empty());
    for item in &items {
        assert_eq!(item.eligibility, Eligibility::Blocked);
        assert_eq!(
            item.reason().map(|reason| reason.code.as_str()),
            Some("LOCAL_METADATA")
        );
    }
    // A person's own edit of a tag there is the folder's own tags: it plans.
    let management = managed.management();
    let edit = management
        .submit_tag_edit(
            droppedneedle_library::management::tag_edit::TagEditRequest {
                local_track_id: own_tracks[0].clone(),
                mode: droppedneedle_library::management::models::TagEditMode::SaveOverride,
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed
                    .library
                    .core
                    .policy_revision()
                    .expect("policy revision"),
                fields: vec![("title".to_owned(), serde_json::json!("Typo Fixed"))],
                idempotency_key: Some("own-edit".to_owned()),
            },
            false,
            "admin",
        )
        .expect("edit preview");
    assert!(
        management_step(&managed.library).await,
        "edit planning runs"
    );
    let items = management
        .items(&edit.job_id, -1, 100, &Default::default())
        .expect("items")
        .items;
    assert!(
        items.iter().any(|item| item.eligibility.writes()),
        "a tag edit in the folder still plans: {:?}",
        items.iter().map(|item| item.reason()).collect::<Vec<_>>()
    );
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&plain], "plain-preview")
        .await;
    assert!(
        items
            .iter()
            .all(|item| item.eligibility.writes() && item.diff.changes_anything()),
        "the ordinary folder's album is planned"
    );

    managed.look(&own).await;
    assert!(
        managed
            .skipped_codes()
            .contains(&(own.clone(), "LOCAL_METADATA".to_owned()))
    );
    assert_eq!(managed.automatic_runs().len(), 0, "no run for the album");
    assert_eq!(file_sha256(&own_file), own_before, "its file is untouched");

    managed.look(&plain).await;
    let runs = managed.automatic_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].0, "succeeded");
    assert_ne!(
        file_sha256(&managed.path(&plain_tracks[0])),
        plain_before,
        "the ordinary folder's album is written"
    );
}

/// A run that writes files has the scan read them back once it ends: the
/// track shows the title and size it wrote, a preview made after that applies
/// rather than being refused as changed, and the scan of the app's own
/// write starts no run.
#[tokio::test]
async fn a_management_run_has_the_scan_read_what_it_wrote() {
    use droppedneedle_library::management::models::{SelectionKind, TagEditMode};
    use droppedneedle_library::management::tag_edit::TagEditRequest;
    use droppedneedle_library::tags::{TagField, read_fields};

    let managed = ManagedLibrary::start("lib-scan-after-run", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 1).await;
    managed.activate().await;
    let track = &tracks[0];
    let row = || -> (String, i64) {
        managed
            .db()
            .query_row(
                "SELECT title, file_size_bytes FROM local_tracks WHERE id = ?1",
                [track],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("track row")
    };
    managed.edit_outside(track, title_edit("Before")).await;
    assert_eq!(row().0, "Before");
    managed.library.dirty.clear(&managed.library.dirty.list());

    managed
        .apply(SelectionKind::Albums, &[&album], "retag")
        .await;
    let marked = managed.library.dirty.list();
    let size = std::fs::metadata(managed.path(track))
        .expect("file stat")
        .len();
    assert_eq!(
        row(),
        ("first 1".to_owned(), size as i64),
        "publish refreshed the edition's title and new size inline with no follow-up scan"
    );
    assert!(
        marked.is_empty(),
        "a cleanly settled publish leaves no dirty root mark: {marked:?}"
    );

    let runs = managed.automatic_runs().len();
    managed.worker_looks().await;
    assert_eq!(managed.automatic_runs().len(), runs, "no new run");

    let management = managed.management();
    let edit = tag_edit_preview(
        management
            .submit_tag_edit(
                TagEditRequest {
                    local_track_id: track.clone(),
                    mode: TagEditMode::SaveOverride,
                    expected_settings_revision: managed.settings_revision(),
                    expected_policy_revision: managed
                        .library
                        .core
                        .policy_revision()
                        .expect("policy revision"),
                    fields: vec![("title".to_owned(), serde_json::json!("Fixed"))],
                    idempotency_key: Some("edit-after-scan".to_owned()),
                },
                false,
                "admin",
            )
            .expect("edit preview"),
    );
    assert!(
        management_step(&managed.library).await,
        "edit planning runs"
    );
    let applied = management_apply(&managed.library, &edit).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert_eq!(
        read_fields(track_file(&managed.path(track))).expect("tags read")[&TagField::Title],
        vec!["Fixed".to_owned()],
        "the edit was written, not refused"
    );
}

/// An album the app matched by itself, its rows carrying what an upgrade
/// from v2 leaves on them (a matcher stamp, each file's disc and position),
/// is retagged by a run. The scan reads the files back, and identification,
/// asked again, finds the same release: the match keeps its revisions and
/// its automatic-edition undo, so the run's Undo still puts the files back,
/// and the scan after the Undo identifies the album again.
#[tokio::test]
async fn a_run_stays_undoable_after_identification_finds_the_same_release() {
    use droppedneedle_library::identify::models::IdentifyKind;
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::tags::{TagField, read_fields};
    use droppedneedle_library::test_support::save_tags;

    let managed = ManagedLibrary::start("lib-run-reidentified", |_| {}).await;
    let rel = "auto/01.flac";
    let file = plant(&managed.music, rel, "management_full.flac");
    // The fixture's release ids would name another album than the one
    // MusicBrainz is scripted to answer with.
    save_tags(
        &file,
        &[
            TagEdit::verbatim(TagField::Title, vec!["auto 1".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
        ],
    )
    .expect("track tagged");
    rescan(&managed.library).await;
    let track = managed
        .library
        .scan_store
        .track_at("music", rel)
        .unwrap()
        .expect("track indexed");
    let album = managed
        .library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let release = fitting_release(&managed.library, &album);
    managed.identify_and_drain(release).await;
    let held = || -> Vec<String> {
        let db = managed.db();
        let mut statement = db
            .prepare(
                "SELECT 'album ' || decision_source || ' ' || release_mbid || ' ' \
                 || row_revision FROM local_album_external_identities \
                 WHERE local_album_id = ?1 \
                 UNION ALL SELECT 'track ' || i.release_track_mbid || ' ' || i.row_revision \
                 FROM local_track_external_identities i JOIN local_tracks t \
                 ON t.id = i.local_track_id WHERE t.local_album_id = ?1 \
                 UNION ALL SELECT 'undo ' || id FROM library_automatic_edition_undo \
                 WHERE local_album_id = ?1",
            )
            .expect("query prepares");
        statement
            .query_map([&album], |row| row.get(0))
            .expect("query runs")
            .collect::<rusqlite::Result<_>>()
            .expect("rows read")
    };
    assert!(
        held()[0].starts_with(&format!("album automatic {REL_1} ")),
        "{:?}",
        held()
    );
    managed.activate().await;
    managed.edit_outside(&track, title_edit("Before")).await;
    while managed.library.identification.identify_tick().await > 0 {}
    managed
        .db()
        .execute_batch(&format!(
            "UPDATE local_album_external_identities \
             SET matcher_version = 'quiet-reconfirm-v1' WHERE local_album_id = '{album}'; \
             UPDATE local_track_external_identities SET medium_position = 1, \
             release_track_position = 1 WHERE local_track_id = '{track}';"
        ))
        .expect("rows stamped");
    managed.library.dirty.clear(&managed.library.dirty.list());
    let matched = held();

    let run = managed
        .apply(SelectionKind::Albums, &[&album], "retag")
        .await;
    let title = || {
        read_fields(track_file(&managed.path(&track))).expect("tags read")[&TagField::Title].clone()
    };
    assert_eq!(
        title(),
        vec!["auto 1".to_owned()],
        "the run wrote the edition"
    );
    for _ in 0..100 {
        managed.library.scans.supervisor_tick().await;
        if managed.library.coordinator.current().is_empty() {
            break;
        }
    }
    enqueue_identify(&managed.library, &album, IdentifyKind::Manual, "admin");
    let mut identified = 0;
    while managed.library.identification.identify_tick().await > 0 {
        identified += 1;
    }

    assert!(identified > 0, "the album was identified again");
    assert_eq!(held(), matched, "the same release changes nothing");
    managed.undo_run(&run, "undo").await;
    assert_eq!(title(), vec!["Before".to_owned()], "Undo put the file back");
    let jobs = || {
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = '{album}'"
        ))
    };
    let queued = jobs();
    rescan(&managed.library).await;
    assert_eq!(jobs(), queued + 1, "the undone album is identified again");
}

/// The app's own write sends no album back to identification. An album
/// the app matched by itself is retagged and filed by a run, and the scan
/// that reads the files back (their new release ID groups them as a new
/// album, which the old one follows) queues no identification, so
/// MusicBrainz is not asked again: the tags are the ones the app wrote
/// from the album's match. A file then changed outside the app sends the
/// album back.
#[tokio::test]
async fn the_apps_own_write_is_not_identified_again() {
    use droppedneedle_library::management::models::SelectionKind;

    let managed = ManagedLibrary::start("lib-own-write-not-identified", |_| {}).await;
    let (album, tracks) = managed.add_album("own", 2).await;
    managed.match_by_the_app(&album);
    let jobs = || {
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = '{album}'"
        ))
    };
    let (queued, bytes) = (jobs(), managed.bytes(&tracks));
    managed
        .apply(SelectionKind::Albums, &[&album], "retag")
        .await;
    assert_ne!(managed.bytes(&tracks), bytes, "the run wrote the files");
    rescan(&managed.library).await;
    assert_eq!(jobs(), queued, "the scan queues no identification");
    assert_eq!(
        managed.library.identification.identify_tick().await,
        0,
        "no identification runs, so MusicBrainz is not asked"
    );

    managed
        .edit_outside(&tracks[0], title_edit("Changed by hand"))
        .await;
    assert_eq!(jobs(), queued + 1, "the changed file is identified again");
}

/// A tag edit in the app writes a person's values, not the album's match:
/// a file whose MusicBrainz release ID was changed with the tag editor
/// sends its album back to identification on the next scan, as an edit
/// outside the app does.
#[tokio::test]
async fn a_tag_edit_in_the_app_is_identified_again() {
    use droppedneedle_library::management::models::TagEditMode;
    use droppedneedle_library::management::tag_edit::TagEditRequest;
    use droppedneedle_library::tags::{TagField, read_fields};

    let managed = ManagedLibrary::start("lib-tag-edit-identified", |_| {}).await;
    let (album, tracks) = managed.add_album("edited", 1).await;
    managed.match_by_the_app(&album);
    let jobs = || {
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = '{album}'"
        ))
    };
    let queued = jobs();
    let management = managed.management();
    let edit = tag_edit_preview(
        management
            .submit_tag_edit(
                TagEditRequest {
                    local_track_id: tracks[0].clone(),
                    mode: TagEditMode::WriteOnce,
                    expected_settings_revision: managed.settings_revision(),
                    expected_policy_revision: managed
                        .library
                        .core
                        .policy_revision()
                        .expect("policy revision"),
                    fields: vec![("musicbrainz_release_id".to_owned(), json!(REL_2))],
                    idempotency_key: Some("edit-release".to_owned()),
                },
                false,
                "admin",
            )
            .expect("edit preview"),
    );
    assert!(
        management_step(&managed.library).await,
        "edit planning runs"
    );
    let applied = management_apply(&managed.library, &edit).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert_eq!(
        read_fields(track_file(&managed.path(&tracks[0]))).expect("tags read")
            [&TagField::MusicBrainzReleaseId],
        vec![REL_2.to_owned()],
        "the edit was written"
    );
    rescan(&managed.library).await;
    assert_eq!(jobs(), queued + 1, "the edited album is identified again");
}

/// A file changed outside the app since its last scan holds what
/// identification has not read, even once a profile run writes over it:
/// the scan after the run sends its album back to identification.
#[tokio::test]
async fn a_run_over_a_file_changed_since_its_scan_is_identified_again() {
    use droppedneedle_library::management::models::SelectionKind;

    let managed = ManagedLibrary::start("lib-run-over-unscanned-edit", |_| {}).await;
    let (album, tracks) = managed.add_album("unscanned", 2).await;
    managed.match_by_the_app(&album);
    let jobs = || {
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = '{album}'"
        ))
    };
    let queued = jobs();
    droppedneedle_library::test_support::save_tags(
        &managed.path(&tracks[0]),
        &[title_edit("Changed before the run")],
    )
    .expect("retagged outside the app");
    managed
        .apply(SelectionKind::Albums, &[&album], "retag")
        .await;
    rescan(&managed.library).await;
    assert_eq!(jobs(), queued + 1, "the album is identified again");
}

/// A file the app wrote that is retagged outside it is the user's: the
/// next automatic run writes nothing, marks the album as taken over and
/// parks it, and never touches the album's match. The app's own write
/// never does that, and neither does a hand edit made before the app
/// ever wrote the file. A person's preview of the whole folder then
/// leaves the album alone, and a preview of the album itself warns.
#[tokio::test]
async fn a_hand_retag_takes_the_album_over() {
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::tags::{TagField, read_fields};

    let managed = ManagedLibrary::start("lib-takeover", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 1).await;
    let (other, _) = managed.add_album("second", 1).await;
    managed.activate().await;
    let track = &tracks[0];
    let title =
        |path: &Path| read_fields(track_file(path)).expect("tags read")[&TagField::Title].clone();

    // The app has never written this file: its first run goes ahead.
    managed.edit_outside(track, title_edit("Before")).await;
    managed.look(&album).await;
    let file = managed.path(track);
    assert_eq!(
        title(&file),
        vec!["first 1".to_owned()],
        "the edition's title"
    );
    assert_eq!(managed.mark(&album), None);

    // The scan sees the app's own write as a changed file. The worker
    // looks and finds the album as it left it.
    let runs = managed.automatic_runs().len();
    rescan(&managed.library).await;
    managed.worker_looks().await;
    assert_eq!(
        managed.mark(&album),
        None,
        "the app's own write never marks"
    );
    assert_eq!(managed.automatic_runs().len(), runs, "no new run");

    // Retagged by hand: the scan queues the album, and the worker steps
    // back from it.
    let identity = |album: &str| -> (String, String, i64) {
        managed
            .db()
            .query_row(
                "SELECT release_mbid, decision_source, row_revision \
                 FROM local_album_external_identities WHERE local_album_id = ?1",
                [album],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("match row")
    };
    let matched = identity(&album);
    managed.edit_outside(track, title_edit("By Hand")).await;
    let edited = file_sha256(&file);
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album).as_deref(), Some("files_changed"));
    assert_eq!(
        managed.automatic_runs().last(),
        Some(&(
            "succeeded".to_owned(),
            Some("FILES_CHANGED_OUTSIDE".to_owned())
        ))
    );
    assert_eq!(file_sha256(&file), edited, "nothing written");
    assert_eq!(identity(&album), matched, "the match is the same row");
    let skipped = managed.management().automatic_skipped(10).expect("skipped");
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].album_id, album);
    assert_eq!(skipped[0].reason.code, "TAKEN_OVER");
    let stepped_back = "SELECT COUNT(*) FROM library_catalog_actions \
                        WHERE action_kind = 'management_stepped_back'";
    assert_eq!(managed.count(stepped_back), 1);

    // Scanned and looked at again: still nothing written, said once.
    let runs = managed.automatic_runs().len();
    rescan(&managed.library).await;
    managed.look(&album).await;
    assert_eq!(file_sha256(&file), edited);
    assert_eq!(managed.automatic_runs().len(), runs);
    assert_eq!(managed.count(stepped_back), 1);

    // A preview of more than this one album leaves it alone and plans the
    // other one as before: the whole folder, or the two albums picked
    // from a list.
    assert_ne!(album, other);
    let whole_folder = managed
        .preview(SelectionKind::Roots, &["music"], "wide")
        .await;
    let both_picked = managed
        .preview(SelectionKind::Albums, &[&album, &other], "both")
        .await;
    for (_, items) in [whole_folder, both_picked] {
        for item in &items {
            if item.album_id == album {
                assert_eq!(item.eligibility, Eligibility::Blocked);
                assert_eq!(item.reason().expect("a reason").code, "TAKEN_OVER");
                assert!(item.fingerprint.is_empty(), "blocked before it was read");
            } else {
                assert_eq!(item.album_id, other);
                assert!(item.eligibility.writes(), "{:?}", item.facts);
            }
        }
        assert_eq!(items.len(), 2);
    }

    // A preview of the album itself plans, and says what applying does.
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "own")
        .await;
    assert!(items[0].eligibility.writes(), "{:?}", items[0].facts);
    assert!(items[0].diff.tags_changed);
    assert!(
        items[0]
            .facts
            .warnings
            .iter()
            .any(|warning| warning.contains("Applying this preview overwrites those changes")),
        "{:?}",
        items[0].facts.warnings
    );
    assert_eq!(file_sha256(&file), edited);
}

/// A preview of a whole folder leaves out the albums DroppedNeedle already
/// organized and that have not changed since, and says how many; the dry
/// run that turns automatic management on agrees. A file rewritten outside
/// with its size and modified time put back is planned again. "Include
/// already organized" plans every album, and a preview of one album
/// always plans it.
#[tokio::test]
async fn a_folder_preview_leaves_out_albums_already_organized() {
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};

    let managed = ManagedLibrary::start("lib-skip-organized", |_| {}).await;
    let (first, first_tracks) = managed.add_album("first", 2).await;
    let (second, _) = managed.add_album("second", 1).await;
    let (organize, items) = managed
        .preview(SelectionKind::Roots, &["music"], "organize")
        .await;
    assert_eq!(items.len(), 3);
    assert!(items.iter().all(|item| item.eligibility.writes()));
    management_apply(&managed.library, &organize).await;
    rescan(&managed.library).await;
    let summary = |job: &str| managed.management().detail(job).expect("detail").summary;

    let (again, items) = managed
        .preview(SelectionKind::Roots, &["music"], "again")
        .await;
    assert!(items.is_empty(), "{items:?}");
    let counted = summary(&again.job_id);
    assert_eq!(
        (counted.organized_album_count, counted.organized_file_count),
        (2, 3)
    );
    assert_eq!(counted.item_count, 0);

    let (dry_run, _) = managed.dry_run("dry-run", |_| {}).await;
    let detail = managed
        .management()
        .activation_detail(&dry_run.job_id)
        .expect("dry run detail");
    assert_eq!(detail.summary.organized_album_count, 2);
    assert_eq!(detail.summary.item_count, 0);
    assert!(detail.ready_for_confirmation, "{:?}", detail.stale_reasons);

    // Retagged outside with the same size, and its modified time put back:
    // only the change time says the file is not as the app left it.
    let file = managed.path(&first_tracks[0]);
    let before = std::fs::metadata(&file).expect("stat");
    droppedneedle_library::test_support::save_tags(&file, &[title_edit("FIRST 1")])
        .expect("retagged outside the app");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .expect("file opens")
        .set_modified(before.modified().expect("mtime"))
        .expect("mtime put back");
    let after = std::fs::metadata(&file).expect("stat");
    assert_eq!(after.len(), before.len(), "same size");
    assert_eq!(after.modified().ok(), before.modified().ok(), "same mtime");
    rescan(&managed.library).await;

    let (changed, items) = managed
        .preview(SelectionKind::Roots, &["music"], "changed")
        .await;
    assert_eq!(summary(&changed.job_id).organized_album_count, 1);
    assert!(items.iter().all(|item| item.album_id == first), "{items:?}");
    assert_eq!(items.len(), 2);
    let retagged = items
        .iter()
        .find(|item| item.track_id.as_deref() == Some(first_tracks[0].as_str()))
        .expect("the retagged file is planned");
    assert_eq!(retagged.eligibility, Eligibility::Blocked);
    assert_eq!(retagged.reason().expect("a reason").code, "CHANGED_OUTSIDE");

    let (everything, items) = managed
        .preview_with(SelectionKind::Roots, &["music"], "everything", true)
        .await;
    assert_eq!(summary(&everything.job_id).organized_album_count, 0);
    assert_eq!(items.len(), 3);
    assert!(items.iter().any(|item| item.album_id == second));

    let (alone, items) = managed
        .preview(SelectionKind::Albums, &[&second], "alone")
        .await;
    assert_eq!(summary(&alone.job_id).organized_album_count, 0);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].album_id, second);
}

/// A `.ttml` with timed lyrics stands in for the `.lrc` a run writes, and
/// counts as lyrics for "required", only where it will sit beside the
/// track once the run is done: named like the track's destination, or the
/// track's own while the track keeps its name and the `.ttml` stays or
/// travels with the album. A `.ttml` that can't be read or has no times,
/// one the album leaves behind, or a track renamed away from it, still
/// gets the `.lrc`.
#[tokio::test]
async fn a_ttml_beside_a_track_stands_in_for_its_lrc() {
    use droppedneedle_kernel::runtime_config::sections::{
        FieldMode, LibraryManagementRootOverrides,
    };
    use droppedneedle_library::management::enrich::LyricsFound;
    use droppedneedle_library::management::models::PlannedItem;
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let managed = ManagedLibrary::scripted(
        "lib-ttml-lrc",
        |profile| {
            let lyrics = &mut profile.enrichment.lyrics;
            lyrics.enabled = true;
            lyrics.write_plain = false;
            lyrics.write_synced = true;
            lyrics.required = true;
            // No credits are scripted here.
            for field in &mut profile.metadata.fields {
                if droppedneedle_library::management::enrich::CREDIT_FIELDS
                    .iter()
                    .any(|(name, _)| *name == field.field)
                {
                    field.mode = FieldMode::Disabled;
                }
            }
        },
        Arc::new(ScriptedEnrichment {
            lyrics: Some(LyricsFound {
                plain: None,
                synced: Some("[00:01.00]Placeholder words\n".to_owned()),
            }),
            ..Default::default()
        }),
    )
    .await;
    let (album, tracks) = managed.add_album("first", 3).await;
    let folder = managed.music.join("first");
    // Named with its extension in capitals, as lyrics are still read.
    std::fs::copy(
        fixtures_dir().join("lyrics_words.ttml"),
        folder.join("01.TTML"),
    )
    .expect("timed ttml");
    std::fs::write(
        folder.join("02.ttml"),
        "<tt xmlns=\"http://www.w3.org/ns/ttml\"><body><p begin=\"1s\">Placeholder",
    )
    .expect("malformed ttml");
    std::fs::write(
        folder.join("03.ttml"),
        "<tt xmlns=\"http://www.w3.org/ns/ttml\" \
         xmlns:itunes=\"http://music.apple.com/lyric-ttml-internal\" itunes:timing=\"None\">\
         <body><div><p begin=\"00:01.000\" end=\"00:02.000\">Placeholder words</p></div>\
         </body></tt>",
    )
    .expect("untimed ttml");
    let item = |items: &[PlannedItem], track: &str| -> PlannedItem {
        items
            .iter()
            .find(|item| item.track_id.as_deref() == Some(track))
            .cloned()
            .expect("item for the track")
    };
    // The `.lrc` the file's plan writes, from a plan that writes.
    let lrc = |items: &[PlannedItem], track: &str| -> Option<String> {
        let item = item(items, track);
        assert!(
            item.eligibility.writes(),
            "{:?} {:?}",
            item.reason(),
            item.facts
        );
        item.diff
            .generated
            .iter()
            .find(|file| file.kind == "lyrics")
            .map(|file| file.destination_relative_path.clone())
    };
    let organize = |rename: bool, moves: bool, sidecars: bool| LibraryManagementRootOverrides {
        rename_enabled: Some(rename),
        move_enabled: Some(moves),
        move_sidecars: Some(sidecars),
        ..Default::default()
    };

    let (_, items) = managed
        .preview_overridden(&album, "in place", organize(false, false, true))
        .await;
    assert_eq!(lrc(&items, &tracks[0]), None, "its .ttml stays beside it");
    assert_eq!(lrc(&items, &tracks[1]).as_deref(), Some("first/02.lrc"));
    assert_eq!(lrc(&items, &tracks[2]).as_deref(), Some("first/03.lrc"));

    let (_, items) = managed
        .preview_overridden(&album, "folder moves", organize(false, true, true))
        .await;
    assert_eq!(lrc(&items, &tracks[0]), None, "its .ttml travels with it");
    assert!(
        items.iter().any(|item| item
            .diff
            .sidecars
            .iter()
            .any(|sidecar| sidecar.source_relative_path == "first/01.TTML")),
        "{items:?}"
    );
    assert!(lrc(&items, &tracks[1]).is_some());

    let (_, items) = managed
        .preview_overridden(&album, "sidecars stay", organize(false, true, false))
        .await;
    assert!(lrc(&items, &tracks[0]).is_some(), "its .ttml stays behind");

    let (_, items) = managed
        .preview_overridden(&album, "renamed", organize(true, true, true))
        .await;
    let renamed_dest = item(&items, &tracks[0])
        .dest_rel
        .expect("renamed destination");
    let expected_ttml = Path::new(&renamed_dest)
        .with_extension("TTML")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        lrc(&items, &tracks[0]),
        None,
        "its .ttml renames alongside it"
    );
    assert!(
        items
            .iter()
            .any(|item| item.diff.sidecars.iter().any(|sidecar| {
                sidecar.source_relative_path == "first/01.TTML"
                    && sidecar.destination_relative_path == expected_ttml
            })),
        "expected first/01.TTML -> {expected_ttml} in {items:?}"
    );

    // With no lyrics to write (LRCLIB has no plain lyrics, and synced
    // ones are not written), "required" counts the travelling `.ttml` for
    // the album, but not for the file placed by itself.
    managed.edit_settings(|settings| {
        for profile in &mut settings.profiles {
            profile.enrichment.lyrics.write_plain = true;
            profile.enrichment.lyrics.write_synced = false;
        }
    });
    let (_, items) = managed
        .preview_overridden(&album, "required", organize(false, true, true))
        .await;
    let first = item(&items, &tracks[0]);
    assert_eq!(
        first.reason().map(|reason| reason.code.as_str()),
        Some("BUNDLE_BLOCKED")
    );
    for track in &tracks[1..] {
        assert_eq!(
            item(&items, track)
                .reason()
                .map(|reason| reason.code.as_str()),
            Some("METADATA_UNAVAILABLE")
        );
    }
}

fn tag_edit_preview(
    handle: droppedneedle_library::management::tag_edit::TagEditHandle,
) -> droppedneedle_library::management::models::PreviewHandle {
    droppedneedle_library::management::models::PreviewHandle {
        job_id: handle.job_id,
        preview_token: handle.preview_token,
        created_at: handle.created_at,
        expires_at: handle.expires_at,
        existing: handle.existing,
    }
}

/// Track-stem `.ttml` sidecars follow their owning tracks across disc
/// folders, so in a flat two-disc folder split into a folder per disc,
/// each `.ttml` lands beside its own disc's track and neither track
/// generates a redundant `.lrc`.
#[tokio::test]
async fn a_ttml_counts_only_where_the_folder_s_sidecars_go() {
    use droppedneedle_kernel::runtime_config::sections::{
        FieldMode, LibraryManagementRootOverrides,
    };
    use droppedneedle_library::management::enrich::LyricsFound;
    use droppedneedle_library::matching::model::ReleaseMedium;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::ScriptedEnrichment;
    use droppedneedle_library::test_support::save_tags;

    let managed = ManagedLibrary::scripted(
        "lib-ttml-discs",
        |profile| {
            let lyrics = &mut profile.enrichment.lyrics;
            lyrics.enabled = true;
            lyrics.write_plain = false;
            lyrics.write_synced = true;
            // No credits are scripted here.
            for field in &mut profile.metadata.fields {
                if droppedneedle_library::management::enrich::CREDIT_FIELDS
                    .iter()
                    .any(|(name, _)| *name == field.field)
                {
                    field.mode = FieldMode::Disabled;
                }
            }
        },
        Arc::new(ScriptedEnrichment {
            lyrics: Some(LyricsFound {
                plain: None,
                synced: Some("[00:01.00]Placeholder words\n".to_owned()),
            }),
            ..Default::default()
        }),
    )
    .await;
    let nth = managed.albums.replace(managed.albums.get() + 1);
    let mut relative = Vec::new();
    for disc in [1, 2] {
        let rel = format!("flat/0{disc}.flac");
        let file = plant(&managed.music, &rel, "management_full.flac");
        let mut edits = vec![
            TagEdit::verbatim(TagField::Title, vec![format!("flat {disc}")]),
            TagEdit::verbatim(TagField::DiscNumber, vec![disc.to_string()]),
            TagEdit::verbatim(TagField::TrackNumber, vec!["1".to_owned()]),
        ];
        if disc > 1 {
            edits.extend([
                TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            ]);
        }
        save_tags(&file, &edits).expect("track retagged");
        std::fs::copy(
            fixtures_dir().join("lyrics_words.ttml"),
            managed.music.join(format!("flat/0{disc}.ttml")),
        )
        .expect("timed ttml");
        relative.push(rel);
    }
    let (album, tracks) = managed
        .index_album(nth, &relative, |release| {
            release.media = [1, 2]
                .map(|position| ReleaseMedium {
                    position,
                    track_count: 1,
                    ..ReleaseMedium::default()
                })
                .to_vec();
        })
        .await;

    let (_, items) = managed
        .preview_overridden(
            &album,
            "split",
            LibraryManagementRootOverrides {
                rename_enabled: Some(false),
                move_enabled: Some(true),
                move_sidecars: Some(true),
                ..Default::default()
            },
        )
        .await;
    let planned: Vec<(String, Option<String>)> = tracks
        .iter()
        .map(|track| {
            let item = items
                .iter()
                .find(|item| item.track_id.as_deref() == Some(track.as_str()))
                .expect("item for the track");
            assert!(
                item.eligibility.writes(),
                "{:?} {:?}",
                item.reason(),
                item.facts
            );
            let lrc = item
                .diff
                .generated
                .iter()
                .find(|file| file.kind == "lyrics")
                .map(|file| file.destination_relative_path.clone());
            (item.dest_rel.clone().expect("a destination"), lrc)
        })
        .collect();
    let folder = |rel: &str| Path::new(rel).parent().map(Path::to_path_buf);
    assert_ne!(
        folder(&planned[0].0),
        folder(&planned[1].0),
        "a folder per disc: {planned:?}"
    );
    assert_eq!(planned[0].1, None, "disc 1 .ttml lands beside disc 1 track");
    assert_eq!(planned[1].1, None, "disc 2 .ttml lands beside disc 2 track");
    for (idx, (dest, _)) in planned.iter().enumerate() {
        let src = format!("flat/0{}.ttml", idx + 1);
        let expected_ttml = Path::new(dest)
            .with_extension("ttml")
            .to_string_lossy()
            .into_owned();
        assert!(
            items
                .iter()
                .any(|item| item.diff.sidecars.iter().any(|sidecar| {
                    sidecar.source_relative_path == src
                        && sidecar.destination_relative_path == expected_ttml
                })),
            "expected {src} -> {expected_ttml} in {items:?}"
        );
    }
}

/// An album organized while the default sidecar list had 27 patterns
/// stays organized once the upgrade adds `*.ttml` to an unedited list: a
/// folder preview leaves it out, and automatic management, on without a
/// new dry run, finds it already managed.
#[tokio::test]
async fn an_album_organized_under_the_older_sidecar_list_stays_organized() {
    use droppedneedle_kernel::runtime_config::sections::{
        DEFAULT_SIDECAR_PATTERNS, LibraryManagement,
    };
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::management::settings as lm;

    let current: Vec<String> = DEFAULT_SIDECAR_PATTERNS
        .iter()
        .map(ToString::to_string)
        .collect();
    let older: Vec<String> = current
        .iter()
        .filter(|pattern| *pattern != "*.ttml")
        .cloned()
        .collect();
    assert_eq!(older.len(), 27);
    let managed = ManagedLibrary::start("lib-organized-older-sidecars", |profile| {
        profile.organization.sidecar_patterns = older.clone();
    })
    .await;
    let (album, _) = managed.add_album("first", 2).await;
    let (organize, _) = managed
        .preview(SelectionKind::Roots, &["music"], "organize")
        .await;
    management_apply(&managed.library, &organize).await;
    rescan(&managed.library).await;
    managed.activate().await;

    // The upgrade: settings stored under the older preset catalog are
    // migrated by the next read.
    managed.edit_settings(|settings| settings.preset_catalog_version = 1);
    let stored: LibraryManagement = managed
        .library
        .settings
        .store()
        .get()
        .expect("settings read");
    let picard = stored
        .profiles
        .iter()
        .find(|profile| profile.id == lm::PICARD_ORGANIZER_PROFILE_ID)
        .expect("the profile");
    assert_eq!(picard.organization.sidecar_patterns, current);

    let (again, items) = managed
        .preview(SelectionKind::Roots, &["music"], "again")
        .await;
    assert!(items.is_empty(), "{items:?}");
    let summary = managed
        .management()
        .detail(&again.job_id)
        .expect("detail")
        .summary;
    assert_eq!(summary.organized_album_count, 1);

    managed.look(&album).await;
    assert!(managed.automatic_runs().is_empty());
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_management_automatic_queue \
             WHERE local_album_id = '{album}'"
        )),
        0,
        "looked at and found already managed, not parked"
    );
}

/// Albums already exactly as the profile wants, with no record of it (left
/// right by v2, another tool, or a run from before the record held what it
/// holds now): the first folder preview reads them, finds nothing to change
/// and records them, and the next leaves them all out.
#[tokio::test]
async fn a_folder_preview_records_albums_it_finds_already_right() {
    use droppedneedle_library::management::models::SelectionKind;

    let managed = ManagedLibrary::start("lib-record-organized", |profile| {
        // No genre source is attached here, and genres stay off so the
        // album is right as it stands.
        profile.genres.enabled = false;
    })
    .await;
    managed.add_album("first", 2).await;
    managed.add_album("second", 1).await;
    let (organize, _) = managed
        .preview(SelectionKind::Roots, &["music"], "organize")
        .await;
    management_apply(&managed.library, &organize).await;
    rescan(&managed.library).await;
    managed
        .db()
        .execute_batch(
            "DELETE FROM library_track_management_identity;
             DELETE FROM library_track_management_state;",
        )
        .expect("records forgotten");
    let summary = |job: &str| managed.management().detail(job).expect("detail").summary;

    let (first_look, items) = managed
        .preview(SelectionKind::Roots, &["music"], "first look")
        .await;
    assert_eq!(summary(&first_look.job_id).organized_album_count, 0);
    assert_eq!(items.len(), 3);
    assert!(
        items
            .iter()
            .all(|item| item.eligibility.writes() && !item.diff.changes_anything()),
        "{items:?}"
    );

    let (second_look, items) = managed
        .preview(SelectionKind::Roots, &["music"], "second look")
        .await;
    assert!(items.is_empty(), "{items:?}");
    let counted = summary(&second_look.job_id);
    assert_eq!(
        (counted.organized_album_count, counted.organized_file_count),
        (2, 3)
    );
}

/// A match taken off and chosen again starts its revisions again at 1, so
/// an album organized from one release and then matched to another can
/// carry the same revisions: the release it was written from tells them
/// apart, and a folder preview plans the album.
#[tokio::test]
async fn a_folder_preview_plans_an_album_matched_again_to_another_release() {
    use droppedneedle_library::management::models::SelectionKind;

    let managed = ManagedLibrary::start("lib-organized-rematch", |profile| {
        // No genre source is attached here, and genres stay off so the
        // album is right as it stands.
        profile.genres.enabled = false;
    })
    .await;
    let (album, _) = managed.add_album("first", 2).await;
    managed.add_album("second", 1).await;
    let release = || -> String {
        managed
            .db()
            .query_row(
                "SELECT release_mbid FROM local_album_external_identities \
                 WHERE local_album_id = ?1",
                [&album],
                |row| row.get(0),
            )
            .expect("edition")
    };
    let rematch = |key: &'static str, to: String| {
        let managed = &managed;
        let album = album.clone();
        async move {
            let mut db = managed.db();
            let tx = db.transaction().expect("transaction");
            droppedneedle_library::edition::choice::detach_by_person(
                &tx, &album, "DETACHED", "admin", 1.0,
            )
            .expect("match taken off");
            tx.commit().expect("committed");
            // The scripted MusicBrainz answers for the second album now:
            // it is told this album's editions again.
            managed
                .scratch
                .identify
                .set_recall(ambiguous_recall(&managed.library.identify_store, &album));
            crate::common::library::operations(&managed.library)
                .choose_edition(
                    &album,
                    &to,
                    shown_revision(&managed.library, &album),
                    Some("admin"),
                    false,
                )
                .await
                .expect("edition chosen");
            let (handle, items) = managed.preview(SelectionKind::Roots, &["music"], key).await;
            (handle, items)
        }
    };
    let (organize, _) = managed
        .preview(SelectionKind::Roots, &["music"], "organize")
        .await;
    management_apply(&managed.library, &organize).await;

    // Chosen again on its own release, then organized: its record now
    // holds revision 1 everywhere.
    let first = release();
    let (again, items) = rematch("again", first.clone()).await;
    if items.iter().any(|item| item.diff.changes_anything()) {
        management_apply(&managed.library, &again).await;
    }
    let (_, items) = managed
        .preview(SelectionKind::Roots, &["music"], "settled")
        .await;
    assert!(items.is_empty(), "{items:?}");

    // Taken off again and matched to the other release: revision 1 again.
    let other = if first == REL_1 { REL_2 } else { REL_1 };
    let (_, items) = rematch("other", other.to_owned()).await;
    let planned: Vec<_> = items.iter().filter(|item| item.album_id == album).collect();
    assert_eq!(planned.len(), 2, "{items:?}");
    assert!(planned.iter().any(|item| item.diff.changes_anything()));
}

/// What the app does not manage is not a takeover: a tag outside the
/// profile's fields is left in the file and recorded, a file moved by hand
/// is put back where the naming rules say, and a tag edit made in the app
/// is the app's own write.
#[tokio::test]
async fn unmanaged_changes_do_not_take_the_album_over() {
    use droppedneedle_library::management::models::TagEditMode;
    use droppedneedle_library::management::tag_edit::TagEditRequest;
    use droppedneedle_library::tags::TagEdit;
    use droppedneedle_library::tags::save::read_document;

    let managed = ManagedLibrary::start("lib-takeover-unmanaged", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 1).await;
    managed.activate().await;
    let track = &tracks[0];
    managed.look(&album).await;
    let file = managed.path(track);

    // A tag the profile does not manage.
    managed
        .edit_outside(
            track,
            TagEdit::native("vorbis:MOOD", vec!["Calm".to_owned()]),
        )
        .await;
    let edited = file_sha256(&file);
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album), None);
    assert_eq!(file_sha256(&file), edited, "the tag is left in the file");
    assert_eq!(managed.recorded(track), Some(edited), "and recorded");
    let mood = |path: &Path| {
        read_document(track_file(path))
            .expect("tags read")
            .native
            .get("vorbis:MOOD")
            .cloned()
    };

    // The edition changes in the app: the worker writes the file from it,
    // and the tag it does not manage is still there.
    let chosen: String = managed
        .db()
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("edition");
    let other = if chosen == REL_1 { REL_2 } else { REL_1 };
    crate::common::library::operations(&managed.library)
        .choose_edition(
            &album,
            other,
            shown_revision(&managed.library, &album),
            Some("admin"),
            false,
        )
        .await
        .expect("edition chosen");
    managed.look(&album).await;
    let last = managed.automatic_runs().pop().expect("a run");
    assert_eq!(last.0, "succeeded");
    assert_ne!(last.1.as_deref(), Some("MANAGEMENT_UNCHANGED"), "it wrote");
    let file = managed.path(track);
    assert_eq!(mood(&file), Some(vec!["Calm".to_owned()]));
    assert_eq!(managed.recorded(track), Some(file_sha256(&file)));
    assert_eq!(managed.mark(&album), None);

    // Moved by hand, tags untouched.
    let elsewhere = managed.music.join("elsewhere/moved.flac");
    std::fs::create_dir_all(elsewhere.parent().expect("parent")).expect("mkdir");
    std::fs::rename(&file, &elsewhere).expect("moved by hand");
    rescan(&managed.library).await;
    assert_eq!(managed.path(track), elsewhere, "the track follows the file");
    managed.look(&album).await;
    assert_eq!(managed.mark(&album), None);
    assert_eq!(managed.path(track), file, "put back by the naming rules");
    assert!(file.exists() && !elsewhere.exists());
    assert_eq!(mood(&file), Some(vec!["Calm".to_owned()]));

    // A tag edit made in the app.
    let management = managed.management();
    let edit = tag_edit_preview(
        management
            .submit_tag_edit(
                TagEditRequest {
                    local_track_id: track.clone(),
                    mode: TagEditMode::SaveOverride,
                    expected_settings_revision: managed.settings_revision(),
                    expected_policy_revision: managed
                        .library
                        .core
                        .policy_revision()
                        .expect("policy revision"),
                    fields: vec![("title".to_owned(), serde_json::json!("Edited In App"))],
                    idempotency_key: Some("edit".to_owned()),
                },
                false,
                "admin",
            )
            .expect("edit preview"),
    );
    assert!(
        management_step(&managed.library).await,
        "edit planning runs"
    );
    let applied = management_apply(&managed.library, &edit).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    rescan(&managed.library).await;
    managed.look(&album).await;
    assert_eq!(managed.mark(&album), None, "the app's own edit never marks");
    let file = managed.path(track);
    assert_eq!(managed.recorded(track), Some(file_sha256(&file)));
    assert_eq!(mood(&file), Some(vec!["Calm".to_owned()]));
}

/// An edition with every fact the split fields write: sort names, a disc
/// title, a first release date, a type, and an ISRC per track.
fn full_edition(release: &mut Release) {
    use droppedneedle_library::matching::model::ReleaseMedium;
    for artist in &mut release.artists {
        artist.sort_name = Some(format!("{}, Sorted", artist.name));
    }
    release.original_date = Some("1999".to_owned());
    release.primary_type = Some("Album".to_owned());
    release.media = vec![ReleaseMedium {
        position: 1,
        format: Some("CD".to_owned()),
        title: Some("Disc Title".to_owned()),
        track_count: release.tracks.len() as u32,
    }];
    for (index, track) in release.tracks.iter_mut().enumerate() {
        track.isrcs = vec![isrc(index)];
    }
}

fn isrc(index: usize) -> String {
    format!("GBAAA99{index:05}")
}

/// An MP3 whose ID3v2.3 tag also holds ID3v2.4 frames is managed like any
/// other file: its preview warns that it is saved as ID3v2.4, Apply
/// writes it so, and Undo and Restore originals put every value back in
/// the ID3v2.4 tag.
#[tokio::test]
async fn a_mixed_id3v23_file_is_saved_as_v24() {
    use crate::library_tags::{id3_frames, id3_txxx_values, mp3_audio_tail};
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::tags::read_fields;

    let managed = ManagedLibrary::start("lib-mixed-v23", |_| {}).await;
    let (album, tracks) = managed
        .add_untouched_album("mixed", "management_full_v23.mp3")
        .await;
    let file = || managed.path(&tracks[0]);
    let original = read_fields(track_file(&file())).expect("tags read");
    let audio = mp3_audio_tail(&std::fs::read(file()).expect("file reads")).to_vec();
    let saved_as_v24 = |what: &str| {
        assert_eq!(id3_frames(&file()).0, 4, "{what}");
        let bytes = std::fs::read(file()).expect("file reads");
        assert_eq!(mp3_audio_tail(&bytes), audio, "{what}: the audio");
        assert_eq!(
            id3_txxx_values(&file(), "CUSTOM_KEEP"),
            vec!["opaque local value".to_owned()],
            "{what}: an unrelated tag"
        );
    };

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album], "mixed")
        .await;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].eligibility,
        Eligibility::Warning,
        "{:?}",
        items[0].facts
    );
    assert!(items[0].diff.tags_changed);
    assert!(
        items[0].facts.warnings.iter().any(|warning| warning
            == "Its ID3v2.3 tag also holds newer ID3v2.4 tags, so it is saved as ID3v2.4."),
        "{:?}",
        items[0].facts.warnings
    );
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    saved_as_v24("applied");

    let management = managed.management();
    let detail = management.detail(&handle.job_id).expect("detail");
    let undo = management
        .undo_preview(&handle.job_id, detail.job.row_revision, "undo", "admin")
        .expect("undo preview");
    assert!(
        management_step(&managed.library).await,
        "undo planning runs"
    );
    let undone = management_apply(&managed.library, &undo).await;
    assert_eq!(undone.job.state.as_str(), "succeeded");
    assert_eq!(
        read_fields(track_file(&file())).expect("tags read"),
        original,
        "undone"
    );
    saved_as_v24("undone");

    let (handle, _) = managed
        .preview(SelectionKind::Albums, &[&album], "again")
        .await;
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let restore = management
        .create_restore_preview(
            restore_request_on(&managed.library, vec![album.clone()], "restore"),
            "admin",
        )
        .expect("restore preview");
    assert!(
        management_step(&managed.library).await,
        "restore planning runs"
    );
    let restored = management_apply(&managed.library, &restore).await;
    assert_eq!(
        restored.job.state.as_str(),
        "succeeded",
        "{:?}",
        restored.job.terminal_code
    );
    assert_eq!(
        read_fields(track_file(&file())).expect("tags read"),
        original,
        "restored"
    );
    saved_as_v24("restored");
}

/// A scrub's preview says, per file, how many tags it keeps as they are
/// because undo could not put them back exactly, and why: an ID3 frame
/// over 1 MB, an MP4 item that is not text. One the profile preserves
/// is not counted: the scrub would not have removed it anyway. A file no
/// save could keep whole is left out of the run with the reason: a FLAC
/// spelling a tag two ways.
#[tokio::test]
async fn a_scrub_preview_names_the_tags_it_keeps() {
    use crate::library_tags::{flac_inject_pairs, id3_inject_frames};
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let mut cover = Vec::new();
    image::RgbImage::from_pixel(8, 8, image::Rgb([30, 30, 200]))
        .write_to(
            &mut std::io::Cursor::new(&mut cover),
            image::ImageFormat::Png,
        )
        .expect("png");
    let managed = ManagedLibrary::scripted(
        "lib-kept-as-is",
        |profile| {
            profile.metadata.scrub_unmanaged_tags = true;
            profile.metadata.preserve_fields = vec!["id3:PRIV".to_owned()];
            profile.artwork.embedded_enabled = true;
        },
        Arc::new(ScriptedEnrichment {
            listenbrainz: None,
            lyrics: None,
            cover: Some(Cover {
                bytes: cover,
                mime: "image/png".to_owned(),
            }),
            ..Default::default()
        }),
    )
    .await;
    let (kept, kept_tracks) = managed
        .add_album_from(
            "kept",
            &["management_full.mp3", "management_full.m4a"],
            |_| {},
        )
        .await;
    let (spelled, spelled_tracks) = managed
        .add_album_from("spelled", &["management_full.flac"], |_| {})
        .await;
    let mut geob = b"\x00application/octet-stream\x00blob.bin\x00large\x00".to_vec();
    geob.extend((0..(1 << 20) + 4096).map(|index| (index % 251) as u8));
    let mut private = b"owner\0".to_vec();
    private.extend((0..(1 << 20) + 4096).map(|index| (index % 251) as u8));
    id3_inject_frames(
        &managed.path(&kept_tracks[0]),
        &[("GEOB", &geob), ("PRIV", &private)],
    );
    flac_inject_pairs(
        &managed.path(&spelled_tracks[0]),
        &[("Mood", "Calm"), ("MOOD", "Bright")],
    );
    rescan(&managed.library).await;

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&kept, &spelled], "kept")
        .await;
    let item = |track: &str| {
        items
            .iter()
            .find(|item| item.track_id.as_deref() == Some(track))
            .expect("item for the track")
    };
    for (track, note) in [
        (
            &kept_tracks[0],
            "1 tag kept as it is, since undo could not restore it exactly: GEOB (over 1 MB).",
        ),
        (
            &kept_tracks[1],
            "1 tag kept as it is, since undo could not restore it exactly: stik (not text).",
        ),
    ] {
        let item = item(track);
        assert_eq!(item.eligibility, Eligibility::Warning, "{:?}", item.facts);
        assert!(
            item.facts.warnings.iter().any(|warning| warning == note),
            "{:?}",
            item.facts.warnings
        );
    }
    let item = item(&spelled_tracks[0]);
    assert_eq!(item.eligibility, Eligibility::Blocked, "{:?}", item.facts);
    let reason = item.reason().expect("a reason");
    assert_eq!(reason.code, "WRITE_FAILED");
    assert!(
        reason.message.contains(
            "The file spells its MOOD tag more than one way (Mood, MOOD), so saving its tags would merge them."
        ),
        "{}",
        reason.message
    );
}

/// An artwork embed is refused only when the write would lose something:
/// a FLAC with two file icons, an MP3 with two play counters. Two identical
/// APICs are written, keeping the picture they hold, and undo gives the
/// file's pictures back.
#[tokio::test]
async fn an_artwork_embed_is_refused_only_when_it_would_lose_a_picture() {
    use crate::library_tags::id3_inject_frames;
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::tags::save::read_document;
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let mut cover = Vec::new();
    image::RgbImage::from_pixel(8, 8, image::Rgb([30, 30, 200]))
        .write_to(
            &mut std::io::Cursor::new(&mut cover),
            image::ImageFormat::Png,
        )
        .expect("png");
    let managed = ManagedLibrary::scripted(
        "lib-picture-guards",
        |profile| profile.artwork.embedded_enabled = true,
        Arc::new(ScriptedEnrichment {
            listenbrainz: None,
            lyrics: None,
            cover: Some(Cover {
                bytes: cover,
                mime: "image/png".to_owned(),
            }),
            ..Default::default()
        }),
    )
    .await;
    let (icons, icons_tracks) = managed
        .add_album_from("icons", &["management_two_icons.flac"], |_| {})
        .await;
    let (fronts, fronts_tracks) = managed
        .add_album_from("fronts", &["management_full.mp3"], |_| {})
        .await;
    let (counters, counters_tracks) = managed
        .add_album_from("counters", &["management_full.mp3"], |_| {})
        .await;
    let front = b"\0image/png\0\x03\0abc".as_slice();
    id3_inject_frames(
        &managed.path(&fronts_tracks[0]),
        &[("APIC", front), ("APIC", front)],
    );
    id3_inject_frames(
        &managed.path(&counters_tracks[0]),
        &[("PCNT", &[0, 0, 0, 1]), ("PCNT", &[0, 0, 0, 2])],
    );
    rescan(&managed.library).await;

    let (_, items) = managed
        .preview(
            SelectionKind::Albums,
            &[&icons, &fronts, &counters],
            "guards",
        )
        .await;
    let item = |track: &str| {
        items
            .iter()
            .find(|item| item.track_id.as_deref() == Some(track))
            .expect("item for the track")
    };
    assert_eq!(
        [&icons_tracks[0], &fronts_tracks[0], &counters_tracks[0]]
            .map(|track| item(track).eligibility == Eligibility::Blocked),
        [true, false, true],
        "refused: icons, fronts, counters"
    );
    let message = |track: &str| item(track).reason().expect("a reason").message.clone();
    assert!(
        message(&icons_tracks[0]).contains("two file icon pictures"),
        "{}",
        message(&icons_tracks[0])
    );
    assert!(
        message(&counters_tracks[0]).contains("two PCNT frames"),
        "{}",
        message(&counters_tracks[0])
    );

    // The run renames the file, so each read asks where it is now.
    let pictures = || {
        read_document(track_file(&managed.path(&fronts_tracks[0])))
            .expect("read")
            .pictures
    };
    let held = pictures();
    let run = managed
        .apply(SelectionKind::Albums, &[&fronts], "embed")
        .await;
    let written = pictures();
    assert_eq!(written[0].kind, 3);
    assert_ne!(written[0].data, b"abc");

    let management = managed.management();
    let detail = management.detail(&run).expect("detail");
    let undo = management
        .undo_preview(&run, detail.job.row_revision, "undo", "admin")
        .expect("undo preview");
    assert!(
        management_step(&managed.library).await,
        "undo planning runs"
    );
    let undone = management_apply(&managed.library, &undo).await;
    assert_eq!(undone.job.state.as_str(), "succeeded");
    assert_eq!(pictures(), held);
}

/// The Picard profile applied to one album in every writable format
/// writes each field in that format's own home: artist sort, album
/// artists, ISRC, disc subtitle, original date and release type. Comment,
/// set to replace with clear, removes the file's comment and leaves an
/// iTunNORM `COMM` alone. Turning artist sort off stops that tag only.
#[tokio::test]
async fn the_picard_profile_writes_its_fields_in_every_format() {
    use crate::library_tags::{id3_frames, id3_inject_frames};
    use droppedneedle_kernel::runtime_config::sections::{FieldMode, LibraryManagement};
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let managed = ManagedLibrary::start("lib-fields-formats", |profile| {
        for field in &mut profile.metadata.fields {
            if field.field == "comment" {
                field.clear_when_canonical_missing = true;
            }
        }
    })
    .await;
    let v23 = clean_v23_mp3(&managed.scratch.to_path_buf().join("v23.mp3"));
    let fixtures = [
        "management_full.flac",
        "management_full.mp3",
        v23.as_str(),
        "management_full.ogg",
        "management_full.opus",
        "management_full.m4a",
    ];
    let (album, tracks) = managed
        .add_album_from("formats", &fixtures, full_edition)
        .await;
    let itunnorm = b"\x00engiTunNORM\x00 00000A1B 00000C2D".to_vec();
    for track in &tracks {
        let file = managed.path(track);
        save_tags(
            &file,
            &[TagEdit::new(TagField::Comment, vec!["Ripped".to_owned()])],
        )
        .expect("comment planted");
        if std::fs::read(&file).expect("file reads")[..4] == *b"ID3\x04" {
            id3_inject_frames(&file, &[("COMM", &itunnorm)]);
        }
    }
    rescan(&managed.library).await;
    let apply = |key: &'static str| {
        let managed = &managed;
        let album = album.clone();
        async move {
            let (handle, items) = managed.preview(SelectionKind::Albums, &[&album], key).await;
            assert_eq!(items.len(), 6);
            for item in &items {
                assert!(item.eligibility.writes(), "{:?}", item.facts);
            }
            let applied = management_apply(&managed.library, &handle).await;
            assert_eq!(applied.job.state.as_str(), "succeeded");
        }
    };
    apply("every-field").await;

    let sort = vec!["Alpha, Sorted".to_owned()];
    for (index, track) in tracks.iter().enumerate() {
        let file = managed.path(track);
        let name = file.display();
        assert_eq!(native_values(&file, TagField::ArtistSort), sort, "{name}");
        assert_eq!(
            native_values(&file, TagField::AlbumArtists),
            vec!["Alpha".to_owned()],
            "{name}"
        );
        assert_eq!(
            native_values(&file, TagField::Isrc),
            vec![isrc(index)],
            "{name}"
        );
        assert_eq!(
            native_values(&file, TagField::DiscSubtitle),
            vec!["Disc Title".to_owned()],
            "{name}"
        );
        assert_eq!(
            native_values(&file, TagField::OriginalDate),
            vec!["1999".to_owned()],
            "{name}"
        );
        assert_eq!(
            native_values(&file, TagField::ReleaseType),
            vec!["album".to_owned()],
            "{name}"
        );
        assert!(
            native_values(&file, TagField::Comment).is_empty(),
            "{name}: the comment is cleared"
        );
        if std::fs::read(&file).expect("file reads")[..4] == *b"ID3\x04" {
            let comments: Vec<Vec<u8>> = id3_frames(&file)
                .1
                .into_iter()
                .filter(|(id, _)| id == "COMM")
                .map(|(_, payload)| payload)
                .collect();
            assert_eq!(comments, vec![itunnorm.clone()], "{name}: iTunNORM stays");
        }
    }

    // Artist sort off: a hand edit to it stays, while one to the ISRC
    // beside it is put back.
    let mut settings: LibraryManagement = managed.library.settings.store().get().expect("settings");
    for profile in &mut settings.profiles {
        for field in &mut profile.metadata.fields {
            if field.field == "artist_sort" {
                field.mode = FieldMode::Disabled;
            }
        }
    }
    managed
        .library
        .settings
        .store()
        .save_blocking(settings)
        .expect("settings saved");
    let by_hand = vec!["By Hand".to_owned()];
    for track in &tracks {
        save_tags(
            &managed.path(track),
            &[
                TagEdit::new(TagField::ArtistSort, by_hand.clone()),
                TagEdit::new(TagField::Isrc, vec!["XXHAND0000001".to_owned()]),
            ],
        )
        .expect("edited by hand");
    }
    rescan(&managed.library).await;
    apply("no-artist-sort").await;
    for (index, track) in tracks.iter().enumerate() {
        let file = managed.path(track);
        let name = file.display();
        assert_eq!(
            native_values(&file, TagField::ArtistSort),
            by_hand,
            "{name}"
        );
        assert_eq!(
            native_values(&file, TagField::Isrc),
            vec![isrc(index)],
            "{name}"
        );
    }
}

/// A managed field changed by hand after the app wrote the file is the
/// user's: an ISRC, and a picture where the profile manages pictures (and
/// nowhere else). The worker looks, marks the album and writes nothing.
#[tokio::test]
async fn a_hand_edit_of_a_managed_field_takes_the_album_over() {
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::tags::save::PictureSpec;
    use droppedneedle_library::tags::{TagEdit, TagField, read_fields};
    use droppedneedle_library::test_support::{ScriptedEnrichment, save_tags_with_pictures};

    let case = "isrc";
    let managed = ManagedLibrary::start("lib-takeover-isrc", |_| {}).await;
    let (album, tracks) = managed
        .add_album_from("first", &["management_full.flac"], full_edition)
        .await;
    managed.activate().await;
    let track = &tracks[0];
    managed.look(&album).await;
    let file = managed.path(track);
    assert_eq!(
        read_fields(track_file(&file)).expect("tags read")[&TagField::Isrc],
        vec![isrc(0)],
        "{case}: the app wrote the ISRC"
    );
    assert_eq!(managed.mark(&album), None, "{case}");

    managed
        .edit_outside(
            track,
            TagEdit::verbatim(TagField::Isrc, vec!["XXHAND0000001".to_owned()]),
        )
        .await;
    let edited = file_sha256(&file);
    managed.worker_looks().await;
    assert_eq!(
        managed.mark(&album).as_deref(),
        Some("files_changed"),
        "{case}"
    );
    assert_eq!(file_sha256(&file), edited, "{case}: nothing written");

    let png = |colour: [u8; 3]| {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(8, 8, image::Rgb(colour))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .expect("png");
        bytes
    };
    for (tag, artwork) in [("lib-takeover-art", true), ("lib-takeover-no-art", false)] {
        let managed = ManagedLibrary::scripted(
            tag,
            |profile| {
                profile.artwork.embedded_enabled = artwork;
                // No credits are scripted here.
                for field in &mut profile.metadata.fields {
                    if droppedneedle_library::management::enrich::CREDIT_FIELDS
                        .iter()
                        .any(|(name, _)| *name == field.field)
                    {
                        field.mode =
                            droppedneedle_kernel::runtime_config::sections::FieldMode::Disabled;
                    }
                }
            },
            Arc::new(ScriptedEnrichment {
                listenbrainz: None,
                lyrics: None,
                cover: Some(Cover {
                    bytes: png([30, 30, 200]),
                    mime: "image/png".to_owned(),
                }),
                ..Default::default()
            }),
        )
        .await;
        let (album, tracks) = managed.add_album("first", 1).await;
        managed.activate().await;
        managed.look(&album).await;
        let file = managed.path(&tracks[0]);

        save_tags_with_pictures(
            &file,
            &[],
            Some(&[PictureSpec {
                kind: 3,
                mime: "image/png".to_owned(),
                description: String::new(),
                data: png([200, 30, 30]),
                info: None,
            }]),
        )
        .expect("picture replaced outside the app");
        let edited = file_sha256(&file);
        rescan(&managed.library).await;
        managed.worker_looks().await;
        assert_eq!(
            managed.mark(&album).as_deref(),
            artwork.then_some("files_changed"),
            "picture, artwork managed: {artwork}"
        );
        assert_eq!(
            file_sha256(&file),
            edited,
            "picture, artwork managed: {artwork}: the picture is left alone"
        );
    }
}

/// A hand edit counts even when another file of the album cannot be
/// planned: the run ends with the album marked, and no preview waits for
/// a person to apply over the edit.
#[tokio::test]
async fn a_blocked_file_does_not_hide_a_hand_edit() {
    let managed = ManagedLibrary::start("lib-takeover-blocked", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 2).await;
    managed.activate().await;
    managed.look(&album).await;
    assert_eq!(managed.mark(&album), None);

    // The second file's match names a track the edition does not have.
    managed
        .db()
        .execute(
            "UPDATE local_track_external_identities SET release_track_mbid = 'no-such-track', \
             row_revision = row_revision + 1 WHERE local_track_id = ?1",
            [&tracks[1]],
        )
        .expect("mapping broken");
    managed
        .edit_outside(&tracks[0], title_edit("By Hand"))
        .await;
    let edited = file_sha256(&managed.path(&tracks[0]));
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album).as_deref(), Some("files_changed"));
    assert_eq!(
        managed.automatic_runs().last(),
        Some(&(
            "succeeded".to_owned(),
            Some("FILES_CHANGED_OUTSIDE".to_owned())
        ))
    );
    assert!(
        managed
            .automatic_runs()
            .iter()
            .all(|(state, _)| state == "succeeded"),
        "no automatic preview waits on the operations page"
    );
    assert_eq!(file_sha256(&managed.path(&tracks[0])), edited);
}

/// A file v2 tagged is recognised by the record v2 left: untouched, v3
/// goes on managing it; edited by hand since, the album is the user's.
/// A v2 row that holds no file hash is no record at all.
#[tokio::test]
async fn a_file_v2_wrote_is_recognised() {
    use droppedneedle_library::publish::record::v2_path_revision;

    let managed = ManagedLibrary::start("lib-takeover-v2", |_| {}).await;
    let (untouched, untouched_tracks) = managed.add_album("untouched", 1).await;
    let (edited, edited_tracks) = managed.add_album("edited", 1).await;
    let (recycled, recycled_tracks) = managed.add_album("recycled", 1).await;
    managed.activate().await;
    // What the upgrade carries over: v2's value, its outcome and no job.
    let v2_row = |track: &str, outcome: &str| {
        let file = managed.path(track);
        let relative = file
            .strip_prefix(&managed.music)
            .expect("under the root")
            .to_string_lossy()
            .into_owned();
        managed
            .db()
            .execute(
                "INSERT INTO library_track_management_state (local_track_id, managed_root_id, \
                 managed_path_revision, last_outcome, last_managed_at) \
                 VALUES (?1, 'music', ?2, ?3, 1)",
                rusqlite::params![
                    track,
                    v2_path_revision("music", &relative, &file_sha256(&file)),
                    outcome
                ],
            )
            .expect("v2 row");
    };
    v2_row(&untouched_tracks[0], "succeeded");
    v2_row(&edited_tracks[0], "succeeded");
    v2_row(&recycled_tracks[0], "recycled");

    let before = managed.path(&untouched_tracks[0]);
    managed.look(&untouched).await;
    let after = managed.path(&untouched_tracks[0]);
    assert_ne!(after, before, "the first run goes ahead");
    assert_eq!(managed.mark(&untouched), None);
    assert_eq!(
        managed.recorded(&untouched_tracks[0]),
        Some(file_sha256(&after))
    );

    managed
        .edit_outside(&edited_tracks[0], title_edit("By Hand"))
        .await;
    let file = managed.path(&edited_tracks[0]);
    let bytes = file_sha256(&file);
    managed.worker_looks().await;
    assert_eq!(managed.mark(&edited).as_deref(), Some("files_changed"));
    assert_eq!(managed.path(&edited_tracks[0]), file);
    assert_eq!(file_sha256(&file), bytes, "nothing written");

    managed
        .edit_outside(&recycled_tracks[0], title_edit("By Hand"))
        .await;
    let before = managed.path(&recycled_tracks[0]);
    managed.look(&recycled).await;
    assert_eq!(managed.mark(&recycled), None, "no record, so no takeover");
    assert_ne!(
        managed.path(&recycled_tracks[0]),
        before,
        "the run goes ahead"
    );
}

/// Undoing a profile run in a folder that is managed without asking
/// leaves the album unmanaged, whoever started the run: otherwise the
/// worker would do the same thing again half a minute later.
#[tokio::test]
async fn an_undone_run_is_not_done_again() {
    use droppedneedle_library::management::models::SelectionKind;

    let managed = ManagedLibrary::start("lib-takeover-undo", |_| {}).await;
    let (by_worker, worker_tracks) = managed.add_album("first", 1).await;
    let (by_person, person_tracks) = managed.add_album("second", 1).await;
    managed.activate().await;
    let management = managed.management();
    let undo = |job_id: String, key: &'static str| {
        let management = management.clone();
        let library = managed.library.clone();
        async move {
            let detail = management.detail(&job_id).expect("detail");
            let undo = management
                .undo_preview(&job_id, detail.job.row_revision, key, "admin")
                .expect("undo preview");
            assert!(management_step(&library).await, "undo planning runs");
            let undone = management_apply(&library, &undo).await;
            assert_eq!(undone.job.state.as_str(), "succeeded");
        }
    };

    // A run the worker started.
    managed.look(&by_worker).await;
    let (history, _) = management.history(Default::default()).expect("history");
    let run = history
        .iter()
        .find(|item| item.origin == "scan_discovered")
        .expect("an automatic run")
        .job
        .id
        .clone();
    undo(run, "undo-worker").await;
    let file = managed.path(&worker_tracks[0]);
    let bytes = file_sha256(&file);
    rescan(&managed.library).await;
    managed.look(&by_worker).await;
    assert_eq!(
        managed.path(&worker_tracks[0]),
        file,
        "the worker moves nothing"
    );
    assert_eq!(file_sha256(&file), bytes, "the worker writes nothing");
    assert_eq!(managed.mark(&by_worker).as_deref(), Some("run_undone"));

    // A run a person started, before the worker got to the album.
    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&by_person], "by-person")
        .await;
    assert!(
        items[0].eligibility.writes() && items[0].diff.changes_anything(),
        "{:?} {:?}",
        items[0].facts,
        items[0].diff
    );
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    undo(handle.job_id.clone(), "undo-person").await;
    let file = managed.path(&person_tracks[0]);
    let bytes = file_sha256(&file);
    rescan(&managed.library).await;
    managed.look(&by_person).await;
    assert_eq!(
        managed.path(&person_tracks[0]),
        file,
        "the worker moves nothing"
    );
    assert_eq!(file_sha256(&file), bytes, "the worker writes nothing");
    assert_eq!(managed.mark(&by_person).as_deref(), Some("run_undone"));
}

/// The app's step back goes with the tracks: a merge by hand carries it to
/// the album that stays, and a split gives it to the album made.
#[tokio::test]
async fn a_merge_and_a_split_carry_the_step_back() {
    let rig = Rig::start("lib-takeover-membership").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "a/01.flac", "flac_full_01.flac");
    plant(&music, "a/02.flac", "flac_full_02.flac");
    plant(&music, "b/01.flac", "flac_full_01.flac");
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    app.scan_library().await;
    let store = &rig.scan_store;
    let a2 = store.track_at("music", "a/02.flac").unwrap().expect("a/02");
    let b1 = store.track_at("music", "b/01.flac").unwrap().expect("b/01");
    let album_a = store.album_for_track(&a2).unwrap().expect("album a");
    let album_b = store.album_for_track(&b1).unwrap().expect("album b");
    let db = app.db();
    app.seed_with(
        "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
         VALUES (?1, 'retag_followed', 1234)",
        [&album_b],
    )
    .await;
    let marks = || -> Vec<(String, String, i64)> {
        let mut statement = db
            .prepare(
                "SELECT local_album_id, cause, noticed_at FROM library_album_takeovers \
                 ORDER BY local_album_id",
            )
            .expect("marks read");
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("marks")
            .collect::<Result<_, _>>()
            .expect("marks")
    };
    let correct = |preview: String, apply: String, selection: Value| async move {
        let (status, body) = app
            .call("POST", &preview, &headers, Some(selection.clone()))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mut request = selection;
        request["preview_token"] = body["preview_token"].clone();
        let (status, body) = app.call("POST", &apply, &headers, Some(request)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };

    correct(
        "/api/v3/library/albums/merge-preview".to_owned(),
        "/api/v3/library/albums/merge".to_owned(),
        json!({"track_ids": [b1], "target_album_id": album_a}),
    )
    .await;
    assert_eq!(
        marks(),
        vec![(album_a.clone(), "retag_followed".to_owned(), 1234)],
        "the mark moved to the album that stays"
    );

    let split = correct(
        format!("/api/v3/library/albums/{album_a}/split-preview"),
        format!("/api/v3/library/albums/{album_a}/split"),
        json!({"track_ids": [a2], "title": "Bonus"}),
    )
    .await;
    let made = split["target_album_id"].as_str().expect("new album");
    let mut expected = vec![
        (album_a.clone(), "retag_followed".to_owned(), 1234),
        (made.to_owned(), "retag_followed".to_owned(), 1234),
    ];
    expected.sort();
    assert_eq!(
        marks(),
        expected,
        "the album made by the split is marked too"
    );
    rig.stop().await;
}

/// "Manage it again" hands a taken-over album back: the files are
/// recorded as they are at that moment and the worker writes them from
/// the edition. The permission covers those bytes only: an edit made
/// while the run could not go ahead is protected like any other, and so
/// is one made after the app wrote the album again.
#[tokio::test]
async fn handing_an_album_back_lets_the_app_write_again() {
    use droppedneedle_library::removal::Mutations;
    use droppedneedle_library::tags::{TagField, read_fields};

    let managed = ManagedLibrary::start("lib-takeover-hand-back", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 2).await;
    managed.activate().await;
    managed.look(&album).await;
    let title =
        |path: &Path| read_fields(track_file(path)).expect("tags read")[&TagField::Title].clone();
    let hand_back = || {
        Mutations::new(&managed.library)
            .hand_back_management(&album, "admin")
            .expect("hand-back answers")
    };
    assert!(!hand_back(), "an album the app manages has nothing to lift");

    // The second file's match names a track the edition does not have, so
    // no run of the album can go ahead.
    let mapped: String = managed
        .db()
        .query_row(
            "SELECT release_track_mbid FROM local_track_external_identities \
             WHERE local_track_id = ?1",
            [&tracks[1]],
            |row| row.get(0),
        )
        .expect("mapping");
    let map_second = |release_track: &str| {
        managed
            .db()
            .execute(
                "UPDATE local_track_external_identities SET release_track_mbid = ?2, \
                 row_revision = row_revision + 1 WHERE local_track_id = ?1",
                [tracks[1].as_str(), release_track],
            )
            .expect("mapping set");
    };
    map_second("no-such-track");
    managed
        .edit_outside(&tracks[0], title_edit("By Hand"))
        .await;
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album).as_deref(), Some("files_changed"));

    assert!(hand_back());
    assert_eq!(managed.mark(&album), None);
    for track in &tracks {
        assert_eq!(
            managed.recorded(track),
            Some(file_sha256(&managed.path(track))),
            "the bytes as they are at the hand-back"
        );
    }
    assert_eq!(
        managed.count(
            "SELECT COUNT(*) FROM library_catalog_actions a JOIN auth_users u \
             ON u.id = a.actor_user_id WHERE a.action_kind = 'management_handed_back' \
             AND u.id = 'admin'"
        ),
        1
    );
    assert!(!hand_back(), "handed back once");

    // The run is blocked. The file is edited again meanwhile, and then the
    // block goes: that later edit was never handed over.
    managed.worker_looks().await;
    assert_eq!(title(&managed.path(&tracks[0])), vec!["By Hand".to_owned()]);
    managed.edit_outside(&tracks[0], title_edit("Again")).await;
    let edited = file_sha256(&managed.path(&tracks[0]));
    map_second(&mapped);
    managed.look(&album).await;
    assert_eq!(managed.mark(&album).as_deref(), Some("files_changed"));
    assert_eq!(
        file_sha256(&managed.path(&tracks[0])),
        edited,
        "nothing written"
    );

    // Handed back with nothing in the way: the worker writes the edition.
    assert!(hand_back());
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album), None);
    assert_eq!(title(&managed.path(&tracks[0])), vec!["first 1".to_owned()]);

    // And an edit after that takes the album over again.
    managed.edit_outside(&tracks[0], title_edit("Third")).await;
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album).as_deref(), Some("files_changed"));
    assert_eq!(title(&managed.path(&tracks[0])), vec!["Third".to_owned()]);
}

/// "Manage it again" spends v2's record on every track, a v2 row a later
/// in-app write carried included: a file that cannot be read then has no
/// record at all, never v2's stale one.
#[tokio::test]
async fn handing_back_spends_a_carried_v2_record() {
    use droppedneedle_library::publish::record::record;
    use droppedneedle_library::removal::Mutations;

    let managed = ManagedLibrary::start("lib-takeover-hand-back-v2", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 2).await;
    managed.activate().await;
    managed.look(&album).await;
    let db = managed.db();
    assert_eq!(
        db.execute(
            "UPDATE library_track_management_state SET written_sha256 = 'x', \
             managed_path_revision = 'v2', last_outcome = 'succeeded', \
             last_operation_job_id = NULL WHERE local_track_id = ?1",
            [&tracks[1]],
        )
        .expect("v2 row carried by a v3 write"),
        1
    );
    db.execute(
        "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
         VALUES (?1, 'files_changed', 1000)",
        [&album],
    )
    .expect("album marked");
    std::fs::remove_file(managed.path(&tracks[1])).expect("file gone");

    assert!(
        Mutations::new(&managed.library)
            .hand_back_management(&album, "admin")
            .expect("hand-back answers")
    );
    assert!(!record(&db, &tracks[1]).expect("record").exists());
    assert_eq!(
        managed.recorded(&tracks[0]),
        Some(file_sha256(&managed.path(&tracks[0])))
    );
}

/// Handing every album back at once only stamps them: no file is read in
/// the request. The worker then hands back one album a step, and a
/// restart in between loses none.
#[tokio::test]
async fn handing_every_album_back_takes_one_step_each() {
    use droppedneedle_library::management::automatic::Settle;
    use droppedneedle_library::management::service::Management;
    use droppedneedle_library::removal::Mutations;

    let (scratch, library, music) = bare_library("lib-takeover-hand-back-all").await;
    for folder in ["a", "b", "c"] {
        plant(&music, &format!("{folder}/01.flac"), "management_full.flac");
    }
    add_music_root(&library, &music).await;
    let db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db");
    db.execute_batch(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('admin', 'Admin', 'admin', 0); \
         INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
         SELECT id, 'files_changed', 1000 FROM local_albums; \
         DELETE FROM library_management_automatic_queue;",
    )
    .expect("three albums marked");
    let count = |sql: &str| -> i64 { db.query_row(sql, [], |row| row.get(0)).expect("count") };
    let recorded = "SELECT COUNT(*) FROM library_track_management_state \
                    WHERE written_sha256 IS NOT NULL";

    assert_eq!(
        Mutations::new(&library)
            .hand_back_all("admin")
            .expect("stamped"),
        3
    );
    assert_eq!(
        Mutations::new(&library)
            .hand_back_all("admin")
            .expect("stamped"),
        0
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM library_album_takeovers WHERE handed_back_at IS NOT NULL"),
        3,
        "still marked, waiting for their turn"
    );
    assert_eq!(count(recorded), 0, "no file was read");
    let waiting = Management::new(&library).takeovers(100).expect("waiting");
    assert_eq!((waiting.total, waiting.handing_back), (0, 3));

    drop(library);
    let library = open_library(&scratch).await;
    let management = Management::new(&library);
    let mut settle = Settle::default();
    for left in [2, 1, 0] {
        assert!(management.automatic_step(&mut settle).expect("worker step"));
        assert_eq!(count("SELECT COUNT(*) FROM library_album_takeovers"), left);
    }
    assert_eq!(count(recorded), 3);
    assert_eq!(
        count("SELECT COUNT(*) FROM library_management_automatic_queue"),
        3,
        "each album is queued for automatic management"
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM library_catalog_actions \
             WHERE action_kind = 'management_handed_back' AND actor_user_id = 'admin'"
        ),
        3,
        "said once per album, by the person who asked"
    );
    for folder in ["a", "b", "c"] {
        let sha: String = db
            .query_row(
                "SELECT s.written_sha256 FROM library_track_management_state s \
                 JOIN local_tracks t ON t.id = s.local_track_id WHERE t.relative_path = ?1",
                [format!("{folder}/01.flac")],
                |row| row.get(0),
            )
            .expect("recorded bytes");
        assert_eq!(sha, file_sha256(&music.join(format!("{folder}/01.flac"))));
    }
}

/// What the album page and Library Management read about an album left
/// unmanaged, and the two routes that hand albums back.
#[tokio::test]
async fn left_unmanaged_albums_read_back_and_hand_back() {
    let rig = Rig::start("lib-takeover-reads").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let music = app.config.root_app_dir.join("music");
    plant(&music, "a/01.flac", "flac_full_01.flac");
    rig.hold_identification().await;
    app.add_library_folder("music", &music).await;
    app.scan_library().await;
    let track = rig
        .scan_store
        .track_at("music", "a/01.flac")
        .unwrap()
        .expect("track");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let db = app.db();
    let mark = || {
        app.seed_with(
            "INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
             VALUES (?1, 'files_changed', 1234)",
            [&album],
        )
    };
    let album_url = format!("/api/v3/library/albums/{album}");
    let hold = || async {
        let (status, body) = app.call("GET", &album_url, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["id"], json!(album), "the album's own fields stay");
        body["management_hold"].clone()
    };
    assert_eq!(hold().await, Value::Null);

    mark().await;
    assert_eq!(
        hold().await,
        json!({
            "kind": "files_changed",
            "held_at": 1234,
            "exclusion_revision": null,
            "handing_back": false
        })
    );
    let (status, list) = app
        .call(
            "GET",
            "/api/v3/library/management/takeovers",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(list["total"], json!(1));
    assert_eq!(list["handing_back"], json!(0));
    assert_eq!(list["items"][0]["album_id"], json!(album));
    assert_eq!(list["items"][0]["cause"], json!("files_changed"));
    assert_eq!(list["items"][0]["noticed_at"], json!(1234));

    // A person's own choice is what the page shows when both are there.
    app.seed_with(
        "INSERT INTO library_management_exclusions (local_album_id, reason, \
         excluded_by_user_id, excluded_at) SELECT ?1, 'manual', id, 5000 FROM auth_users LIMIT 1",
        [&album],
    )
    .await;
    let own = hold().await;
    assert_eq!(own["kind"], json!("your_choice"));
    assert_eq!(own["held_at"], json!(5000));
    assert_eq!(own["exclusion_revision"], json!(1));
    app.seed("DELETE FROM library_management_exclusions").await;

    let hand_back = format!("/api/v3/library/albums/{album}/management/hand-back");
    let (status, body) = app.call("POST", &hand_back, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"handed_back": true}));
    let (status, body) = app.call("POST", &hand_back, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"handed_back": false}));
    assert_eq!(hold().await, Value::Null);

    // All at once: the route answers the count and the worker does the
    // rest.
    mark().await;
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/management/hand-back",
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"albums": 1}));
    // The app's own worker loop hands it back.
    app.until("the worker hands the album back", || {
        let left: i64 = db
            .query_row("SELECT COUNT(*) FROM library_album_takeovers", [], |row| {
                row.get(0)
            })
            .expect("marks read");
        async move { (left == 0).then_some(()) }
    })
    .await;
    assert_eq!(hold().await, Value::Null);
    rig.stop().await;
}

/// A hand-back that cannot read the album's files changes nothing: the
/// mark stays and nothing is recorded. Handed back all at once, the
/// worker then waits before it tries that album again, instead of
/// trying it on every step.
#[tokio::test]
async fn a_hand_back_that_cannot_read_the_files_keeps_the_mark() {
    use droppedneedle_library::management::automatic::Settle;
    use droppedneedle_library::management::service::Management;
    use droppedneedle_library::removal::{MutationError, Mutations};

    let (scratch, library, music) = bare_library("lib-takeover-hand-back-fails").await;
    let file = plant(&music, "a/01.flac", "management_full.flac");
    add_music_root(&library, &music).await;
    let db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db");
    db.execute_batch(
        "INSERT INTO auth_users (id, display_name, role, created_at) \
         VALUES ('admin', 'Admin', 'admin', 0); \
         INSERT INTO library_album_takeovers (local_album_id, cause, noticed_at) \
         SELECT id, 'files_changed', 1000 FROM local_albums;",
    )
    .expect("album marked");
    let album: String = db
        .query_row("SELECT id FROM local_albums", [], |row| row.get(0))
        .expect("album");
    // The share went away between the scan and the hand-back.
    std::fs::remove_file(&file).expect("file gone");
    let count = |sql: &str| -> i64 { db.query_row(sql, [], |row| row.get(0)).expect("count") };
    let recorded = "SELECT COUNT(*) FROM library_track_management_state \
                    WHERE written_sha256 IS NOT NULL";

    let refused = Mutations::new(&library).hand_back_management(&album, "admin");
    assert!(
        matches!(refused, Err(MutationError::Conflict(_))),
        "{refused:?}"
    );
    assert_eq!(count("SELECT COUNT(*) FROM library_album_takeovers"), 1);
    assert_eq!(count(recorded), 0);

    assert_eq!(
        Mutations::new(&library)
            .hand_back_all("admin")
            .expect("stamped"),
        1
    );
    let management = Management::new(&library);
    let mut settle = Settle::default();
    for _ in 0..3 {
        management.automatic_step(&mut settle).expect("worker step");
    }
    assert_eq!(
        count("SELECT hand_back_tries FROM library_album_takeovers"),
        1,
        "tried once, then it waits"
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM library_album_takeovers WHERE handed_back_at IS NOT NULL"),
        1,
        "still waiting for its turn"
    );
    assert_eq!(count(recorded), 0);
}

/// "Manage it again" always leads to a fresh look: no run made before the
/// hand-back answers for the album. Here the run is undone and the album
/// handed back with no scan in between, so nothing about its files has
/// changed in the catalog since the first run.
#[tokio::test]
async fn a_handed_back_album_is_looked_at_afresh() {
    use droppedneedle_library::removal::Mutations;

    let managed = ManagedLibrary::start("lib-takeover-afresh", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 1).await;
    managed.activate().await;
    let planted = managed.path(&tracks[0]);
    managed.look(&album).await;
    let placed = managed.path(&tracks[0]);
    assert_ne!(placed, planted);

    let management = managed.management();
    let (history, _) = management.history(Default::default()).expect("history");
    let run = history
        .iter()
        .find(|item| item.origin == "scan_discovered")
        .expect("an automatic run");
    let undo = management
        .undo_preview(&run.job.id, run.job.row_revision, "undo", "admin")
        .expect("undo preview");
    assert!(
        management_step(&managed.library).await,
        "undo planning runs"
    );
    let undone = management_apply(&managed.library, &undo).await;
    assert_eq!(undone.job.state.as_str(), "succeeded");
    assert_eq!(managed.path(&tracks[0]), planted);
    assert_eq!(managed.mark(&album).as_deref(), Some("run_undone"));

    assert!(
        Mutations::new(&managed.library)
            .hand_back_management(&album, "admin")
            .expect("hand-back answers")
    );
    managed.worker_looks().await;
    assert_eq!(managed.path(&tracks[0]), placed, "the run is done again");
    assert_eq!(managed.mark(&album), None);
}

/// The album tag in the file.
fn album_tag(path: &Path) -> Vec<String> {
    use droppedneedle_library::tags::{TagField, read_fields};
    read_fields(track_file(path)).expect("tags read")[&TagField::Album].clone()
}

const STEPPED_BACK: &str =
    "SELECT COUNT(*) FROM library_catalog_actions WHERE action_kind = 'management_stepped_back'";

/// The app's own write regroups an album too: the edition's title is not
/// the album tag in the files, so the run changes the album tag and the
/// next scan files them under a new name. With seven of the album's twelve
/// tracks gone for more than a day, that scan follows the album, and
/// nothing marks it.
#[tokio::test]
async fn the_apps_own_regroup_of_a_mostly_missing_album_is_followed_unmarked() {
    let managed = ManagedLibrary::start("lib-takeover-own-regroup", |_| {}).await;
    managed.add_album("first", 1).await;
    let (album, tracks) = managed.add_album("second", 12).await;
    managed
        .db()
        .execute(
            "INSERT INTO library_management_metadata_snapshots (id, provider, entity_kind, \
             entity_id, input_hash, canonical_payload_json, payload_sha256, fetched_at) \
             SELECT id || '-retitled', provider, entity_kind, entity_id, input_hash, \
             json_set(canonical_payload_json, '$.title', 'second (remastered)'), \
             lower(hex(randomblob(32))), fetched_at + 1 \
             FROM library_management_metadata_snapshots \
             WHERE json_extract(canonical_payload_json, '$.title') = 'second'",
            [],
        )
        .expect("edition retitled");
    managed.activate().await;
    for track in &tracks[5..] {
        std::fs::remove_file(managed.path(track)).expect("file removed");
    }
    rescan(&managed.library).await;
    managed
        .db()
        .execute(
            "UPDATE local_tracks SET missing_at = missing_at - 86401000 \
             WHERE availability = 'missing'",
            [],
        )
        .expect("gone a day");
    let key = || -> String {
        managed
            .db()
            .query_row(
                "SELECT grouping_key FROM local_albums WHERE id = ?1",
                [&album],
                |row| row.get(0),
            )
            .expect("album key")
    };
    let before = key();

    managed.look(&album).await;
    for track in &tracks[..5] {
        assert_eq!(
            managed.recorded(track),
            Some(file_sha256(&managed.path(track))),
            "the app wrote the file"
        );
        assert_eq!(album_tag(&managed.path(track)), vec!["second (remastered)"]);
    }
    rescan(&managed.library).await;
    managed.worker_looks().await;

    assert_ne!(key(), before, "the scan regrouped the files");
    for track in &tracks {
        assert_eq!(managed.album_of(track), album, "followed");
    }
    assert_eq!(managed.count("SELECT COUNT(*) FROM local_albums"), 2);
    assert_eq!(managed.count("SELECT COUNT(*) FROM library_retag_pairs"), 0);
    assert_eq!(
        managed.mark(&album),
        None,
        "the app's own write never marks"
    );
    assert_eq!(managed.count(STEPPED_BACK), 0);
}

/// An album whose edition a person chose, and whose files the app has
/// never written, retagged by hand to a new name in a folder managed
/// automatically: the scan follows it, and the worker leaves it unmanaged
/// (`retag_followed`) without writing anything, said once. Handed back,
/// the worker writes the edition and does not mark it again.
#[tokio::test]
async fn a_hand_renamed_album_with_a_chosen_edition_is_left_unmanaged() {
    use droppedneedle_library::removal::Mutations;

    let managed = ManagedLibrary::start("lib-takeover-renamed", |_| {}).await;
    managed.add_album("first", 1).await;
    let (album, tracks) = managed.add_album("second", 2).await;
    managed.activate().await;
    managed.rename_outside(&tracks, "Renamed").await;
    let bytes = || -> Vec<String> {
        tracks
            .iter()
            .map(|track| file_sha256(&managed.path(track)))
            .collect()
    };
    let edited = bytes();
    assert_eq!(managed.album_of(&tracks[0]), album, "followed");
    assert!(managed.stamped(&album));

    managed.worker_looks().await;
    assert_eq!(managed.mark(&album).as_deref(), Some("retag_followed"));
    assert!(!managed.stamped(&album), "one follow marks once");
    assert_eq!(managed.count(STEPPED_BACK), 1);
    assert_eq!(bytes(), edited, "nothing written");
    assert_eq!(album_tag(&managed.path(&tracks[0])), vec!["Renamed"]);
    let skipped = managed.management().automatic_skipped(10).expect("skipped");
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason.code, "TAKEN_OVER");

    // A scan of unchanged files and another look change nothing.
    rescan(&managed.library).await;
    managed.look(&album).await;
    assert_eq!(managed.count(STEPPED_BACK), 1);
    assert_eq!(bytes(), edited);

    assert!(
        Mutations::new(&managed.library)
            .hand_back_management(&album, "admin")
            .expect("hand-back answers")
    );
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album), None);
    assert_eq!(
        album_tag(&managed.path(&tracks[0])),
        vec!["second"],
        "the edition's tags written"
    );

    // The app's write regroups the files again: no stamp, no mark.
    rescan(&managed.library).await;
    managed.worker_looks().await;
    assert_eq!(managed.album_of(&tracks[0]), album);
    assert_eq!(managed.mark(&album), None, "not marked again");
    assert_eq!(managed.count(STEPPED_BACK), 1);
}

/// The same hand rename in a folder without automatic management marks
/// nothing: the worker drops the album, stamp and all. And in a folder
/// with it, a rename made in the app between the scan and the worker's
/// look does not cancel the stamp: the album is still left unmanaged and
/// its files keep the hand retag's tags.
#[tokio::test]
async fn a_hand_renamed_album_is_marked_only_where_the_folder_is_managed() {
    use droppedneedle_library::publish::planner::PlanKind;

    let manual = ManagedLibrary::start("lib-takeover-renamed-manual", |_| {}).await;
    manual.add_album("first", 1).await;
    let (album, tracks) = manual.add_album("second", 2).await;
    manual.worker_looks().await;
    manual.rename_outside(&tracks, "Renamed").await;
    assert_eq!(manual.album_of(&tracks[0]), album, "followed");
    assert!(
        manual.stamped(&album),
        "the scan cannot tell the folder apart"
    );
    manual.worker_looks().await;
    assert_eq!(manual.mark(&album), None);
    assert_eq!(
        manual.count("SELECT COUNT(*) FROM library_management_automatic_queue"),
        0,
        "the queue row is gone with its stamp"
    );

    let managed = ManagedLibrary::start("lib-takeover-renamed-moved", |_| {}).await;
    managed.add_album("first", 1).await;
    let (album, tracks) = managed.add_album("second", 2).await;
    managed.activate().await;
    managed.rename_outside(&tracks, "Renamed").await;
    assert!(managed.stamped(&album));
    let relative: String = managed
        .db()
        .query_row(
            "SELECT relative_path FROM local_tracks WHERE id = ?1",
            [&tracks[0]],
            |row| row.get(0),
        )
        .expect("track path");
    publish_one(
        &managed.library,
        PlanKind::Move,
        &album,
        &relative,
        Some("moved/01.flac"),
        &[],
    );
    assert!(managed.path(&tracks[0]).ends_with("moved/01.flac"));
    assert!(
        managed.recorded(&tracks[0]).is_some(),
        "the rename recorded the hand-retagged bytes as the app's"
    );

    managed.worker_looks().await;
    assert_eq!(managed.mark(&album).as_deref(), Some("retag_followed"));
    for track in &tracks {
        assert_eq!(album_tag(&managed.path(track)), vec!["Renamed"]);
    }
}

/// A person's rename or tag edit in the app over a file changed outside
/// does not take that change over: the app keeps its old record, so the
/// worker's next look leaves the album unmanaged and writes nothing. A
/// preview made before the change is refused when applied after it.
#[tokio::test]
async fn a_persons_write_over_a_hand_edit_leaves_it_the_users() {
    use droppedneedle_library::publish::planner::PlanKind;
    use droppedneedle_library::publish::session::PreviewItemInput;
    use droppedneedle_library::tags::{TagField, read_fields};

    let managed = ManagedLibrary::start("lib-takeover-own-write", |_| {}).await;
    let (renamed, renamed_tracks) = managed.add_album("first", 1).await;
    let (edited, edited_tracks) = managed.add_album("second", 1).await;
    let (stale, stale_tracks) = managed.add_album("third", 1).await;
    managed.activate().await;
    for album in [&renamed, &edited, &stale] {
        managed.look(album).await;
    }
    let title =
        |path: &Path| read_fields(track_file(path)).expect("tags read")[&TagField::Title].clone();

    // A managed tag changed by hand, then the file renamed in the app.
    let track = &renamed_tracks[0];
    managed.edit_outside(track, title_edit("By Hand")).await;
    managed.rename_in_app(&renamed, track, "moved/01.flac");
    let file = managed.path(track);
    let bytes = file_sha256(&file);
    managed.worker_looks().await;
    assert_eq!(managed.mark(&renamed).as_deref(), Some("files_changed"));
    assert_eq!(managed.path(track), file);
    assert_eq!(file_sha256(&file), bytes, "nothing written");
    assert_eq!(title(&file), vec!["By Hand".to_owned()]);

    // A tag edit of another field made in the app writes the edition's
    // whole tag set, so it puts the hand-edited title back itself, as its
    // preview showed. The app keeps its old record all the same, and the
    // worker's look then marks nothing: no managed tag differs any more.
    let track = &edited_tracks[0];
    managed.edit_outside(track, title_edit("By Hand")).await;
    let recorded = managed.recorded(track);
    publish_one(
        &managed.library,
        PlanKind::SamePath,
        &edited,
        &managed.relative(track),
        None,
        &[("date", "2001")],
    );
    assert_eq!(managed.recorded(track), recorded, "the old record kept");
    assert_eq!(title(&managed.path(track)), vec!["second 1".to_owned()]);
    managed.worker_looks().await;
    assert_eq!(managed.mark(&edited), None);
    assert_eq!(
        managed.recorded(track),
        Some(file_sha256(&managed.path(track))),
        "the worker's look took the bytes as the app's"
    );

    // A preview sealed before the hand edit.
    let track = &stale_tracks[0];
    let sealed = managed
        .library
        .publishing
        .plan_preview(
            PlanKind::Move,
            &stale,
            vec![PreviewItemInput {
                root_id: "music".to_owned(),
                rel_path: managed.relative(track),
                dest_rel: Some("moved/03.flac".to_owned()),
                managed_updates: Default::default(),
            }],
        )
        .expect("preview seals");
    managed.edit_outside(track, title_edit("By Hand")).await;
    let file = managed.path(track);
    let bytes = file_sha256(&file);
    assert!(
        managed
            .library
            .publishing
            .apply_preview(&sealed.token, None)
            .is_err()
    );
    assert_eq!(managed.path(track), file);
    assert_eq!(file_sha256(&file), bytes, "the file untouched");
}

/// A person's run of the whole profile over a hand edit writes every
/// managed field from the edition, so it records what it placed: a later
/// change of edition is the app's to write, and nothing marks the album.
#[tokio::test]
async fn a_persons_profile_run_takes_the_files_back() {
    use droppedneedle_library::management::models::SelectionKind;

    let managed = ManagedLibrary::start("lib-takeover-own-apply", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 1).await;
    managed.activate().await;
    managed.look(&album).await;
    let track = &tracks[0];
    managed.edit_outside(track, title_edit("By Hand")).await;
    managed.apply(SelectionKind::Albums, &[&album], "own").await;
    let file = managed.path(track);
    assert_eq!(managed.recorded(track), Some(file_sha256(&file)));

    let chosen: String = managed
        .db()
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("edition");
    let other = if chosen == REL_1 { REL_2 } else { REL_1 };
    crate::common::library::operations(&managed.library)
        .choose_edition(
            &album,
            other,
            shown_revision(&managed.library, &album),
            Some("admin"),
            false,
        )
        .await
        .expect("edition chosen");
    managed.look(&album).await;
    assert_eq!(managed.mark(&album), None);
    let last = managed.automatic_runs().pop().expect("a run");
    assert_eq!(last.1.as_deref(), Some("MANAGEMENT_APPLIED"), "it wrote");
}

/// A change only to what the app does not manage stays accepted through a
/// person's rename in the app and through the app's own runs: no mark, and
/// the record follows the bytes.
#[tokio::test]
async fn an_unmanaged_change_stays_accepted_through_every_write() {
    use droppedneedle_library::tags::TagEdit;
    use droppedneedle_library::tags::save::read_document;
    use droppedneedle_library::test_support::save_tags;

    let managed = ManagedLibrary::start("lib-takeover-unmanaged-write", |_| {}).await;
    let (moved, moved_tracks) = managed.add_album("first", 1).await;
    let (album, tracks) = managed.add_album("second", 1).await;
    managed.activate().await;
    managed.look(&album).await;
    managed.look(&moved).await;
    let calm = || TagEdit::native("vorbis:MOOD", vec!["Calm".to_owned()]);
    let mood = |path: &Path| {
        read_document(track_file(path))
            .expect("tags read")
            .native
            .get("vorbis:MOOD")
            .cloned()
    };

    // Changed by hand where the profile does not reach, then renamed in
    // the app.
    let track = &tracks[0];
    managed.edit_outside(track, calm()).await;
    managed.rename_in_app(&album, track, "moved/01.flac");
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album), None);
    let file = managed.path(track);
    assert_eq!(
        managed.recorded(track),
        Some(file_sha256(&file)),
        "the bytes as found"
    );
    assert_eq!(mood(&file), Some(vec!["Calm".to_owned()]));

    // What the app wants changes: the worker writes, and marks nothing.
    let chosen: String = managed
        .db()
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("edition");
    // The album's two editions differ only in their second id group.
    let other = if chosen.contains("-0000-") {
        chosen.replacen("-0000-", "-0001-", 1)
    } else {
        chosen.replacen("-0001-", "-0000-", 1)
    };
    crate::common::library::operations(&managed.library)
        .choose_edition(
            &album,
            &other,
            shown_revision(&managed.library, &album),
            Some("admin"),
            false,
        )
        .await
        .expect("edition chosen");
    managed.look(&album).await;
    let last = managed.automatic_runs().pop().expect("a run");
    assert_eq!(last.0, "succeeded");
    assert_ne!(last.1.as_deref(), Some("MANAGEMENT_UNCHANGED"), "it wrote");
    assert_eq!(managed.mark(&album), None);
    let file = managed.path(track);
    assert_eq!(managed.recorded(track), Some(file_sha256(&file)));
    assert_eq!(mood(&file), Some(vec!["Calm".to_owned()]));

    // Moved by hand and changed where the profile does not reach: the
    // worker puts the file back and records the bytes it placed.
    let track = &moved_tracks[0];
    let placed = managed.path(track);
    save_tags(&placed, &[calm()]).expect("changed outside the app");
    let elsewhere = managed.music.join("elsewhere/moved.flac");
    std::fs::create_dir_all(elsewhere.parent().expect("parent")).expect("mkdir");
    std::fs::rename(&placed, &elsewhere).expect("moved by hand");
    rescan(&managed.library).await;
    assert_eq!(managed.path(track), elsewhere, "the track follows the file");
    managed.look(&moved).await;
    assert_eq!(managed.path(track), placed, "put back by the naming rules");
    assert_eq!(managed.mark(&moved), None);
    assert_eq!(managed.recorded(track), Some(file_sha256(&placed)));
    assert_eq!(mood(&placed), Some(vec!["Calm".to_owned()]));
}

/// A file retagged and renamed together comes back as a new track row
/// with no record, beside the row of the file the app wrote, and is placed
/// on the old row's track by its ids at that scan's end, with the old
/// row's history. It still counts as changed since the app wrote it: the
/// album is left unmanaged and nothing is written. Files that only went
/// away mark nothing.
#[tokio::test]
async fn a_file_retagged_and_renamed_together_is_still_the_users() {
    use droppedneedle_library::removal::Mutations;
    use droppedneedle_library::tags::{TagEdit, TagField};
    use droppedneedle_library::test_support::save_tags;

    let managed = ManagedLibrary::start("lib-takeover-retag-rename", |_| {}).await;
    let (whole, whole_tracks) = managed.add_album("first", 2).await;
    let (one, one_tracks) = managed.add_album("second", 2).await;
    let (pruned, pruned_tracks) = managed.add_album("third", 2).await;
    managed.activate().await;
    for album in [&whole, &one, &pruned] {
        managed.look(album).await;
    }
    // The scan after the app's own write files each album under the
    // release it wrote.
    rescan(&managed.library).await;
    managed.worker_looks().await;
    let retag_and_rename = |track: &str, edit: TagEdit, to: &str| -> PathBuf {
        let from = managed.path(track);
        save_tags(&from, &[edit]).expect("retagged outside the app");
        let to = managed.music.join(to);
        std::fs::create_dir_all(to.parent().expect("parent")).expect("mkdir");
        std::fs::rename(&from, &to).expect("renamed by hand");
        to
    };

    let old_paths: Vec<PathBuf> = whole_tracks.iter().map(|t| managed.path(t)).collect();
    let edition_tag = album_tag(&old_paths[0]);
    managed
        .db()
        .execute(
            "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
             VALUES ('admin', 'track', ?1, 1)",
            [&whole_tracks[0]],
        )
        .expect("track starred");
    // Every file of the album: its release kept, the album retitled.
    let files: Vec<PathBuf> = whole_tracks
        .iter()
        .enumerate()
        .map(|(index, track)| {
            retag_and_rename(
                track,
                TagEdit::verbatim(TagField::Album, vec!["Retagged".to_owned()]),
                &format!("retagged/{:02}.flac", index + 1),
            )
        })
        .collect();
    // One file of another album retitled and renamed, the rest untouched.
    let retitled = retag_and_rename(&one_tracks[0], title_edit("By Hand"), "second/by-hand.flac");
    // One file of a third album deleted, none added.
    std::fs::remove_file(managed.path(&pruned_tracks[1])).expect("file removed");
    rescan(&managed.library).await;
    while managed.library.identification.identify_tick().await > 0 {}
    let new_row = |file: &Path| -> String {
        let relative = file
            .strip_prefix(&managed.music)
            .expect("under the root")
            .to_string_lossy()
            .into_owned();
        managed
            .library
            .scan_store
            .track_at("music", &relative)
            .unwrap()
            .expect("track indexed")
    };
    let db = managed.db();
    for (old, file) in whole_tracks.iter().zip(&files) {
        let track = new_row(file);
        assert!(!whole_tracks.contains(&track), "a new track row");
        assert_eq!(managed.album_of(&track), whole, "beside the old rows");
        assert_eq!(managed.recorded(&track), None);
        let on = placement(&db, &track).1;
        assert!(on.is_some(), "placed at the scan's end");
        assert_eq!(on, placement(&db, old).1, "on the old row's track");
    }
    assert_eq!(managed.mark(&whole), None, "the check of the bytes tells");
    assert_eq!(holdings(&db, &new_row(&files[0]))[1], 1, "the star follows");
    assert_eq!(managed.album_of(&new_row(&retitled)), one);
    let bytes =
        |paths: &[PathBuf]| -> Vec<String> { paths.iter().map(|p| file_sha256(p)).collect() };
    let whole_bytes = bytes(&files);
    let one_bytes = bytes(std::slice::from_ref(&retitled));

    // The worker counts the placed rows as changed and steps back.
    for album in [&whole, &one, &pruned] {
        managed.look(album).await;
    }
    assert_eq!(managed.mark(&whole).as_deref(), Some("files_changed"));
    assert_eq!(bytes(&files), whole_bytes, "nothing written");
    assert_eq!(album_tag(&files[0]), vec!["Retagged"]);
    assert_eq!(managed.mark(&one).as_deref(), Some("files_changed"));
    assert_eq!(bytes(std::slice::from_ref(&retitled)), one_bytes);
    assert_eq!(
        managed.mark(&pruned),
        None,
        "files that went away mark nothing"
    );

    let missing_at = |track: &str| -> (String, Option<f64>) {
        managed
            .db()
            .query_row(
                "SELECT availability, missing_at FROM local_tracks WHERE id = ?1",
                [track],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("old row")
    };
    let gone: Vec<(String, Option<f64>)> = whole_tracks.iter().map(|t| missing_at(t)).collect();
    assert!(
        gone.iter()
            .all(|(state, since)| state == "missing" && since.is_some())
    );
    managed
        .db()
        .execute(
            "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
             VALUES ('admin', 'album', ?1, 1)",
            [&whole],
        )
        .expect("album favorited");

    // Handed back: the rows left behind lose their record with it, so the
    // album is not marked again. The naming rules lead the files back to
    // the paths their old rows hold: those rows give the paths up and
    // stay missing under their own ids.
    let runs = managed.automatic_runs().len();
    assert!(
        Mutations::new(&managed.library)
            .hand_back_management(&whole, "admin")
            .expect("hand-back answers")
    );
    managed.worker_looks().await;
    assert_eq!(managed.mark(&whole), None);
    let after = managed.automatic_runs();
    assert!(after.len() > runs, "the hand-back runs");
    for run in &after[runs..] {
        assert_eq!(run.0, "succeeded", "{after:?}");
        assert_ne!(run.1.as_deref(), Some("MANAGEMENT_PARTIAL"), "{after:?}");
    }
    for ((old, path), before) in whole_tracks.iter().zip(&old_paths).zip(&gone) {
        let new = new_row(path);
        assert_ne!(&new, old, "the old row is off its path");
        assert_eq!(managed.album_of(&new), whole);
        assert_eq!(album_tag(path), edition_tag);
        assert_eq!(
            &missing_at(old),
            before,
            "still missing, since the same day"
        );
        assert_ne!(&managed.path(old), path);
    }
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM catalog_user_favorites WHERE item_kind = 'album' \
             AND item_id = '{whole}'"
        )),
        1,
        "the album keeps its id and its favourite"
    );
    rescan(&managed.library).await;
    managed.look(&whole).await;
    assert_eq!(managed.mark(&whole), None, "not marked again");
}

/// An import that brings back a track the app wrote and that went missing
/// marks nothing: the app wrote the new file too.
#[tokio::test]
async fn an_import_in_place_of_a_missing_track_marks_nothing() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};

    let managed = ManagedLibrary::start("lib-takeover-import-missing", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 2).await;
    managed.activate().await;
    managed.set_automatic(true, true);
    managed.look(&album).await;
    rescan(&managed.library).await;
    managed.worker_looks().await;
    std::fs::remove_file(managed.path(&tracks[1])).expect("file removed");
    rescan(&managed.library).await;

    let release_mbid: String = managed
        .db()
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("edition");
    let release = managed
        .library
        .identify_store
        .release(&release_mbid, None)
        .unwrap()
        .expect("release stored");
    let source = managed.scratch.to_path_buf().join("incoming/02.flac");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
    std::fs::copy(fixtures_dir().join("management_full.flac"), &source).expect("download planted");
    let imported = managed
        .library
        .imports
        .import_download_joined(
            &DownloadImport {
                task_id: "task-1".to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                release,
                files: vec![ImportSource {
                    path: source,
                    track: 1,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                require_tag_write: false,
            },
            None,
        )
        .expect("imported");
    rescan(&managed.library).await;
    managed.look(&album).await;
    managed.look(&imported.album_id).await;
    assert_eq!(managed.mark(&album), None);
    assert_eq!(managed.mark(&imported.album_id), None);
    assert_eq!(managed.count(STEPPED_BACK), 0);
}

/// An import onto an album whose match cannot be read leaves the album's
/// identity alone: the person's album row and the flag stay as they were.
/// The file still lands on its track as the person's, and the album is
/// offered to identification instead.
#[tokio::test]
async fn an_import_that_cannot_read_the_albums_match_leaves_it_alone() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};

    let (scratch, library, _, at_rest, _) = album_at_rest("lib-import-unreadable-match", 3).await;
    let db = scratch_db(&scratch);
    identify_and_drain(
        &library,
        &scratch.identify,
        fitting_release(&library, &at_rest),
    )
    .await;
    let payload: String = db
        .query_row(
            "SELECT canonical_payload_json FROM library_management_metadata_snapshots \
             WHERE entity_kind = 'release' AND entity_id = ?1 \
             ORDER BY fetched_at DESC LIMIT 1",
            [REL_1],
            |row| row.get(0),
        )
        .expect("release stored");
    let release: Release = serde_json::from_str(&payload).expect("release decodes");
    let import = |task: &str, tracks: &[usize]| {
        let files = tracks
            .iter()
            .map(|&track| {
                let source = scratch
                    .to_path_buf()
                    .join(format!("incoming/{task}/{track}.flac"));
                std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
                std::fs::copy(fixtures_dir().join("flac_full_02.flac"), &source)
                    .expect("download planted");
                ImportSource {
                    path: source,
                    track,
                    replaces: Vec::new(),
                    set_aside: false,
                }
            })
            .collect();
        library
            .imports
            .import_download_joined(
                &DownloadImport {
                    task_id: task.to_owned(),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release: release.clone(),
                    files,
                    extras: Vec::new(),
                    actor: None,
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
            )
            .expect("imported")
    };
    let relative = |path: &Path| {
        path.strip_prefix(scratch.to_path_buf().join("music"))
            .expect("under the root")
            .to_string_lossy()
            .into_owned()
    };
    let first = import("task-1", &[0, 1, 2]);
    let album = first.album_id.clone();
    let missing = indexed_at(&library, &relative(&first.paths[1]));
    std::fs::remove_file(&first.paths[1]).expect("file deleted");
    rescan(&library).await;

    // A person's match holding a value the reader cannot decode (text that
    // is not UTF-8), and an unsure flag on the album.
    db.execute_batch(&format!(
        "UPDATE local_album_external_identities SET decision_source = 'manual', \
         release_group_mbid = CAST(X'FF' AS TEXT) WHERE local_album_id = '{album}'; \
         INSERT OR REPLACE INTO library_album_match_state (local_album_id, state, \
         reason_code, release_mbid, candidates_json, updated_at) \
         VALUES ('{album}', 'unconfirmed', 'EDITION_UNCERTAIN', '{REL_1}', '[]', 1);"
    ))
    .expect("match made unreadable");
    let identity = |db: &rusqlite::Connection| -> Vec<String> {
        db.prepare(
            "SELECT 'album ' || hex(release_group_mbid) || ' ' || quote(release_mbid) || ' ' \
             || decision_source || ' ' || row_revision || ' ' || selected_at \
             FROM local_album_external_identities WHERE local_album_id = ?1 \
             UNION ALL SELECT 'track ' || local_track_id || ' ' || recording_mbid || ' ' \
             || quote(release_track_mbid) || ' ' || decision_source || ' ' || row_revision \
             || ' ' || selected_at FROM local_track_external_identities \
             WHERE local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?1) \
             UNION ALL SELECT 'flag ' || state || ' ' || reason_code \
             FROM library_album_match_state WHERE local_album_id = ?1 ORDER BY 1",
        )
        .expect("prepare")
        .query_map([album.as_str()], |row| row.get(0))
        .expect("query")
        .collect::<rusqlite::Result<_>>()
        .expect("rows")
    };
    let before = identity(&db);
    assert_eq!(
        before.len(),
        5,
        "album, three tracks and the flag: {before:?}"
    );

    let again = import("task-2", &[1]);
    assert_eq!(again.album_id, album, "the download joins the album");
    assert!(again.paths[0].is_file(), "the file is in place");
    assert_eq!(
        indexed_at(&library, &relative(&again.paths[0])),
        missing,
        "it takes the missing track's id"
    );

    let placed = format!("track {missing} ");
    let without_selected_at = |row: &str| {
        row.rsplit_once(' ')
            .map_or(row, |(rest, _)| rest)
            .to_owned()
    };
    let expected: Vec<String> = before
        .iter()
        .map(|row| {
            if row.starts_with(&placed) {
                without_selected_at(&row.replacen(" automatic ", " manual ", 1))
            } else {
                row.clone()
            }
        })
        .collect();
    let after: Vec<String> = identity(&db)
        .iter()
        .map(|row| {
            if row.starts_with(&placed) {
                without_selected_at(row)
            } else {
                row.clone()
            }
        })
        .collect();
    // A joined file on a person's edition is placed as the person's, as Get missing tracks places it.
    assert_eq!(after, expected, "only the placed track's row changes");
    let live_jobs: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_identify_jobs WHERE local_album_id = ?1 \
             AND state IN ('queued', 'deferred', 'running')",
            [&album],
            |row| row.get(0),
        )
        .expect("jobs");
    assert!(live_jobs > 0, "the album is offered to identification");
}

/// An imported file and a management preview with the same naming script
/// give the file the same path, so Library Management never moves what an
/// import placed: for the default import script, Picard's single-disc
/// script, an `{initial}` one and one naming the file's stream values, with a
/// title long enough to be cut, plus a folder profile with custom path
/// compatibility settings and an unreadable `library_management` row.
#[tokio::test]
async fn import_and_management_name_a_file_alike() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        DEFAULT_NAMING_SCRIPT, TypedLibrary,
    };
    use droppedneedle_kernel::runtime_config::sections::{
        ExtensionCase, LibraryManagementRootAssignment, NamingScript,
    };
    use droppedneedle_library::import::{DownloadImport, ImportError, ImportOrigin, ImportSource};
    use droppedneedle_library::management::models::{ItemFilter, SelectionKind};
    use droppedneedle_library::management::service::Management;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::matching::model::ReleaseMedium;

    let scripts = [
        DEFAULT_NAMING_SCRIPT.to_owned(),
        lm::PICARD_STANDARD_NAMING_SOURCE.to_owned(),
        lm::legacy_template_to_script(
            "{initial}/{albumartist}/[{year}] {album}/{disc:02d}-{track:02d} {title}.{ext}",
        )
        .script,
        "{albumartist}/{album} {bit_depth}-{sample_rate} {bitrate} {quality} {codec}/{title}.{ext}"
            .to_owned(),
    ];
    let (scratch, library, music) = bare_library("lib-import-naming-alike").await;
    std::fs::create_dir_all(&music).expect("music folder");
    add_music_root(&library, &music).await;
    library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO auth_users (id, display_name, role, created_at) \
             VALUES ('admin', 'Admin', 'admin', 0)",
        )
        .expect("admin row");
    let mut settings = lm::initial_settings();
    let picard = lm::picard_style_organizer_profile();
    for (n, script) in scripts.iter().enumerate() {
        settings.naming_scripts.push(NamingScript {
            id: format!("script-{n}"),
            name: format!("Script {n}"),
            source: script.clone(),
            ..NamingScript::default()
        });
        let mut profile = picard.clone();
        profile.id = format!("profile-{n}");
        profile.name = format!("Profile {n}");
        profile.preset_origin = None;
        profile.organization.naming_script_id = format!("script-{n}");
        profile.organization.multi_disc_naming_script_id = None;
        settings.profiles.push(profile);
    }
    let settings = library
        .settings
        .store()
        .save_blocking(settings)
        .expect("settings saved");
    let management = Management::new(&library);

    for (n, script) in scripts.iter().enumerate() {
        let script = script.clone();
        library
            .settings
            .store()
            .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
                let mut library = stored.into_inner();
                library.naming_script = script;
                Ok(library)
            })
            .expect("import script saved");
        let artist = CreditedArtist {
            id: format!("{n}0000000-0000-4000-8000-00000000000a"),
            name: "The Golden Band".to_owned(),
            sort_name: Some("Golden Band, The".to_owned()),
            join: String::new(),
            disambiguation: None,
        };
        let track = ReleaseTrack {
            id: format!("{n}0000000-0000-4000-8000-00000000000b"),
            recording_id: format!("{n}0000000-0000-4000-8000-00000000000c"),
            title: format!("Song {n} {}", "x".repeat(240)),
            disc: 1,
            position: 1,
            absolute_position: 1,
            ..ReleaseTrack::default()
        };
        let release = Release {
            id: format!("{n}0000000-0000-4000-8000-00000000000d"),
            release_group_id: format!("{n}0000000-0000-4000-8000-00000000000e"),
            title: format!("Golden {n}"),
            artists: vec![artist],
            date: Some("2001-02-03".to_owned()),
            original_date: Some("1999-01-01".to_owned()),
            media: vec![ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                track_count: 1,
                ..ReleaseMedium::default()
            }],
            tracks: vec![track],
            ..Release::default()
        };
        let source = scratch.to_path_buf().join(format!("incoming/{n}/01.flac"));
        std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
        std::fs::copy(fixtures_dir().join("flac_full_02.flac"), &source).expect("download planted");
        let imported = library
            .imports
            .import_download_joined(
                &DownloadImport {
                    task_id: format!("task-{n}"),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release,
                    files: vec![ImportSource {
                        path: source,
                        track: 0,
                        replaces: Vec::new(),
                        set_aside: false,
                    }],
                    extras: Vec::new(),
                    actor: None,
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
            )
            .expect("imported");
        let placed = imported.paths[0]
            .strip_prefix(&music)
            .expect("under the root")
            .to_string_lossy()
            .into_owned();

        let handle = management
            .create_preview(
                preview_request_on(
                    &library,
                    SelectionKind::Albums,
                    vec![imported.album_id.clone()],
                    Some(format!("profile-{n}")),
                    format!("alike-{n}"),
                ),
                "admin",
            )
            .expect("preview queued");
        assert!(management_step(&library).await, "planning runs");
        let page = management
            .items(&handle.job_id, -1, 100, &ItemFilter::default())
            .expect("items page");
        let item = page
            .items
            .iter()
            .find(|item| item.source_rel == placed)
            .expect("the imported file is planned");
        assert_eq!(
            item.dest_rel.as_deref(),
            Some(placed.as_str()),
            "{:?}",
            item.facts.reason
        );
    }

    let mut settings = settings;
    settings.naming_scripts.push(NamingScript {
        id: "script-compat".to_owned(),
        name: "Script compat".to_owned(),
        source: "{albumartist}/{album}/{title}.{ext}".to_owned(),
        ..NamingScript::default()
    });
    let mut compat_profile = picard.clone();
    compat_profile.id = "profile-compat".to_owned();
    compat_profile.name = "Profile compat".to_owned();
    compat_profile.preset_origin = None;
    compat_profile.organization.naming_script_id = "script-compat".to_owned();
    compat_profile.organization.multi_disc_naming_script_id = None;
    compat_profile
        .organization
        .compatibility
        .separator_replacement = "-".to_owned();
    compat_profile.organization.compatibility.extension_case = ExtensionCase::Upper;
    settings.profiles.push(compat_profile);
    settings
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            profile_id: Some("profile-compat".to_owned()),
            enabled: true,
            ..LibraryManagementRootAssignment::default()
        });
    library
        .settings
        .store()
        .save_blocking(settings)
        .expect("compat settings saved");
    library
        .settings
        .store()
        .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
            let mut library = stored.into_inner();
            library.naming_script = "{albumartist}/{album}/{title}.{ext}".to_owned();
            Ok(library)
        })
        .expect("compat import script saved");

    let compat_release = Release {
        id: "f0000000-0000-4000-8000-00000000000d".to_owned(),
        release_group_id: "f0000000-0000-4000-8000-00000000000e".to_owned(),
        title: "Why: Waste Time?".to_owned(),
        artists: vec![CreditedArtist {
            id: "f0000000-0000-4000-8000-00000000000a".to_owned(),
            name: "Alpha".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            track_count: 1,
            ..ReleaseMedium::default()
        }],
        tracks: vec![ReleaseTrack {
            id: "f0000000-0000-4000-8000-00000000000b".to_owned(),
            recording_id: "f0000000-0000-4000-8000-00000000000c".to_owned(),
            title: "Together?".to_owned(),
            disc: 1,
            position: 1,
            absolute_position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };
    let compat_source = scratch.to_path_buf().join("incoming/compat/01.flac");
    std::fs::create_dir_all(compat_source.parent().expect("parent")).expect("mkdir");
    std::fs::copy(fixtures_dir().join("flac_full_02.flac"), &compat_source)
        .expect("download planted");
    let compat_imported = library
        .imports
        .import_download_joined(
            &DownloadImport {
                task_id: "task-compat".to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                release: compat_release.clone(),
                files: vec![ImportSource {
                    path: compat_source,
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                require_tag_write: false,
            },
            None,
        )
        .expect("compat imported");
    let compat_placed = compat_imported.paths[0]
        .strip_prefix(&music)
        .expect("under the root")
        .to_string_lossy()
        .into_owned();
    assert_eq!(compat_placed, "Alpha/Why- Waste Time-/Together-.FLAC");
    let compat_handle = management
        .create_preview(
            preview_request_on(
                &library,
                SelectionKind::Albums,
                vec![compat_imported.album_id.clone()],
                Some("profile-compat".to_owned()),
                "alike-compat",
            ),
            "admin",
        )
        .expect("compat preview queued");
    assert!(management_step(&library).await, "compat planning runs");
    let compat_page = management
        .items(&compat_handle.job_id, -1, 100, &ItemFilter::default())
        .expect("compat items page");
    let compat_item = compat_page
        .items
        .iter()
        .find(|item| item.source_rel == compat_placed)
        .expect("the compat imported file is planned");
    assert_eq!(
        compat_item.dest_rel.as_deref(),
        Some(compat_placed.as_str()),
        "{:?}",
        compat_item.facts.reason
    );

    library
        .settings
        .store()
        .replace_stored_for_test("library_management", r#"{"profiles":"corrupt"}"#)
        .expect("corrupt library_management");
    let unreadable_source = scratch.to_path_buf().join("incoming/unreadable/01.flac");
    std::fs::create_dir_all(unreadable_source.parent().expect("parent")).expect("mkdir");
    std::fs::copy(fixtures_dir().join("flac_full_02.flac"), &unreadable_source)
        .expect("download planted");
    let err = library
        .imports
        .import_download_joined(
            &DownloadImport {
                task_id: "task-unreadable".to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                release: Release {
                    id: "e0000000-0000-4000-8000-00000000000d".to_owned(),
                    release_group_id: "e0000000-0000-4000-8000-00000000000e".to_owned(),
                    title: "Unreadable Album".to_owned(),
                    tracks: vec![ReleaseTrack {
                        id: "e0000000-0000-4000-8000-00000000000b".to_owned(),
                        recording_id: "e0000000-0000-4000-8000-00000000000c".to_owned(),
                        ..compat_release.tracks[0].clone()
                    }],
                    artists: vec![CreditedArtist {
                        id: "e0000000-0000-4000-8000-00000000000a".to_owned(),
                        ..compat_release.artists[0].clone()
                    }],
                    ..compat_release
                },
                files: vec![ImportSource {
                    path: unreadable_source,
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                require_tag_write: false,
            },
            None,
        )
        .expect_err("unreadable library_management must fail closed");
    assert!(
        matches!(err, ImportError::LocalFault(_)),
        "expected LocalFault for unreadable library_management, got {err:?}"
    );
}

/// Add an Excluded path rule at `relative` to the `music` library folder.
fn exclude_path(library: &LibrarySetup, relative: &str) {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryPathRule, TypedLibrary,
    };
    let relative = relative.to_owned();
    library
        .settings
        .store()
        .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
            let mut settings = stored.into_inner();
            let music = settings
                .library_roots
                .iter_mut()
                .find(|root| root.id == "music")
                .ok_or_else(|| "no music folder".to_owned())?;
            music.rules.push(LibraryPathRule {
                id: "excluded".to_owned(),
                relative_path: relative,
                policy: IdentificationPolicy::Excluded,
            });
            Ok(settings)
        })
        .expect("rule saved");
}

/// A file staging cannot write stays a local fault, for a person to look at:
/// only a joined album that moved reads as the library having changed.
#[tokio::test]
async fn a_file_staging_cannot_read_is_a_local_fault() {
    use droppedneedle_library::import::{DownloadImport, ImportError, ImportOrigin, ImportSource};

    let (scratch, library, music) = bare_library("lib-import-unreadable").await;
    std::fs::create_dir_all(&music).expect("music folder");
    add_music_root(&library, &music).await;
    let source = scratch.to_path_buf().join("incoming/01.flac");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
    std::fs::write(&source, b"not audio").expect("download planted");
    let release = Release {
        id: "70000000-0000-4000-8000-00000000001d".to_owned(),
        release_group_id: "70000000-0000-4000-8000-00000000001e".to_owned(),
        title: "Golden".to_owned(),
        artists: vec![CreditedArtist {
            id: "70000000-0000-4000-8000-00000000001a".to_owned(),
            name: "Artist".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: vec![ReleaseTrack {
            id: "70000000-0000-4000-8000-00000000001b".to_owned(),
            recording_id: "70000000-0000-4000-8000-00000000001c".to_owned(),
            title: "Song".to_owned(),
            disc: 1,
            position: 1,
            absolute_position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };
    let refused = library
        .imports
        .import_download_joined(
            &DownloadImport {
                task_id: "task-1".to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                release,
                files: vec![ImportSource {
                    path: source.clone(),
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                require_tag_write: false,
            },
            None,
        )
        .expect_err("the file does not read");
    assert!(matches!(refused, ImportError::LocalFault(_)), "{refused:?}");
    assert!(source.is_file(), "the download stays");
}

/// An import never places a file where a path rule leaves files out, the
/// rule matching whatever the letter case: with one library folder it
/// fails as a naming script fault and places nothing; with another
/// folder it lands there.
#[tokio::test]
async fn an_import_never_lands_under_an_excluded_path() {
    use droppedneedle_library::import::{DownloadImport, ImportError, ImportOrigin, ImportSource};
    use droppedneedle_library::matching::model::ReleaseMedium;

    let (scratch, library, music) = bare_library("lib-import-excluded-path").await;
    std::fs::create_dir_all(&music).expect("music folder");
    add_music_root(&library, &music).await;
    // The import script files the release under `Live/`.
    exclude_path(&library, "LIVE");
    let release = Release {
        id: "70000000-0000-4000-8000-00000000000d".to_owned(),
        release_group_id: "70000000-0000-4000-8000-00000000000e".to_owned(),
        title: "Golden".to_owned(),
        artists: vec![CreditedArtist {
            id: "70000000-0000-4000-8000-00000000000a".to_owned(),
            name: "Live".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2001-02-03".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            track_count: 1,
            ..ReleaseMedium::default()
        }],
        tracks: vec![ReleaseTrack {
            id: "70000000-0000-4000-8000-00000000000b".to_owned(),
            recording_id: "70000000-0000-4000-8000-00000000000c".to_owned(),
            title: "Song".to_owned(),
            disc: 1,
            position: 1,
            absolute_position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };
    let import = |task: &str| {
        let source = scratch
            .to_path_buf()
            .join(format!("incoming/{task}/01.flac"));
        std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
        std::fs::copy(fixtures_dir().join("flac_full_02.flac"), &source).expect("download planted");
        library.imports.import_download_joined(
            &DownloadImport {
                task_id: task.to_owned(),
                origin: ImportOrigin::Download,
                staging: None,
                release: release.clone(),
                files: vec![ImportSource {
                    path: source,
                    track: 0,
                    replaces: Vec::new(),
                    set_aside: false,
                }],
                extras: Vec::new(),
                actor: None,
                holders: Vec::new(),
                require_tag_write: false,
            },
            None,
        )
    };

    let refused = import("task-1").expect_err("no folder takes the file");
    let ImportError::NamingScript(detail) = &refused else {
        panic!("not a naming script fault: {refused:?}");
    };
    assert!(detail.starts_with("Live/"), "{detail}");
    assert!(snapshot_tree(&music).is_empty(), "nothing placed");

    // A second folder that keeps its own tags: the file goes there, as it
    // came, though the first folder's own policy is automatic tags.
    let second = scratch.join("second");
    std::fs::create_dir_all(&second).expect("second folder");
    library
        .scans
        .add_root(
            Some("second".to_owned()),
            second.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::LocalMetadata,
        )
        .expect("second root adds");
    let imported = import("task-2").expect("imported");
    assert!(
        imported.paths[0].starts_with(second.join("Live")),
        "{:?}",
        imported.paths
    );
    assert_eq!(imported.tags_kept, 1);
    assert!(snapshot_tree(&music).is_empty(), "nothing under the rule");
}

/// A management preview is refused where files are left out: it never moves
/// a file under a path rule that excludes it, the rule matching whatever
/// the letter case, and a folder set to Excluded takes no management even
/// where a path rule inside it includes files again.
#[tokio::test]
async fn a_preview_is_refused_where_files_are_left_out() {
    use droppedneedle_kernel::runtime_config::secret_sections::{
        IdentificationPolicy, LibraryPathRule, TypedLibrary,
    };
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};

    let case = "excluded path";
    let managed = ManagedLibrary::start("lib-preview-excluded-path", |_| {}).await;
    let (album, _) = managed.add_album("first", 1).await;
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "before")
        .await;
    assert!(
        items[0].eligibility.writes(),
        "{case}: {:?}",
        items[0].facts
    );
    let dest = items[0].dest_rel.clone().expect("a destination");
    let top = dest.split('/').next().expect("a folder");
    assert_ne!(top, "first", "{case}: the file moves to another folder");

    exclude_path(&managed.library, &top.to_uppercase());
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "after")
        .await;
    assert_eq!(items[0].eligibility, Eligibility::Blocked, "{case}");
    assert_eq!(
        items[0].reason().expect("a reason").code,
        "ROOT_READ_ONLY",
        "{case}"
    );

    let case = "excluded folder";
    let managed = ManagedLibrary::start("lib-preview-excluded-folder", |_| {}).await;
    let (album, _) = managed.add_album("Keep", 1).await;
    managed
        .library
        .settings
        .store()
        .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
            let mut settings = stored.into_inner();
            let music = settings
                .library_roots
                .iter_mut()
                .find(|root| root.id == "music")
                .ok_or_else(|| "no music folder".to_owned())?;
            music.policy = IdentificationPolicy::Excluded;
            music.rules.push(LibraryPathRule {
                id: "keep".to_owned(),
                relative_path: "Keep".to_owned(),
                policy: IdentificationPolicy::Automatic,
            });
            Ok(settings)
        })
        .expect("folder saved");
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "after")
        .await;
    assert_eq!(items[0].eligibility, Eligibility::Blocked, "{case}");
    assert_eq!(
        items[0].reason().expect("a reason").code,
        "ROOT_UNAVAILABLE",
        "{case}"
    );
}

/// "Get missing tracks" for the second track of `album`: a download of it
/// joined to the album's edition.
fn join_second_track(
    managed: &ManagedLibrary,
    album: &str,
) -> Result<droppedneedle_library::import::ImportedAlbum, droppedneedle_library::import::ImportError>
{
    use droppedneedle_library::import::{DownloadImport, ImportJoin, ImportOrigin, ImportSource};
    let release_mbid: String = managed
        .db()
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("edition");
    let release = managed
        .library
        .identify_store
        .release(&release_mbid, None)
        .unwrap()
        .expect("release stored");
    let source = managed.scratch.to_path_buf().join("incoming/02.flac");
    std::fs::create_dir_all(source.parent().expect("parent")).expect("mkdir");
    std::fs::copy(fixtures_dir().join("management_full.flac"), &source).expect("download planted");
    managed.library.imports.import_download_joined(
        &DownloadImport {
            task_id: "task-1".to_owned(),
            origin: ImportOrigin::Download,
            staging: None,
            release,
            files: vec![ImportSource {
                path: source,
                track: 1,
                replaces: Vec::new(),
                set_aside: false,
            }],
            extras: Vec::new(),
            actor: None,
            holders: Vec::new(),
            require_tag_write: false,
        },
        Some(ImportJoin {
            album_id: album.to_owned(),
            release_mbid,
            replaced: Vec::new(),
        }),
    )
}

/// "Get missing tracks" places the file beside the album's files: with an
/// Excluded rule over the path the naming script gives but not the album's
/// own folder, and with the copy in a later library folder than the one a
/// download goes to (staged there too).
#[tokio::test]
async fn a_join_lands_beside_its_copy() {
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;

    let case = "excluded rendered path";
    let managed = ManagedLibrary::start("lib-import-join-excluded-render", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 2).await;
    std::fs::remove_file(managed.path(&tracks[1])).expect("file removed");
    rescan(&managed.library).await;
    // The import script files the album under its release artist's
    // folder.
    let release_mbid: String = managed
        .db()
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("edition");
    let artist = managed
        .library
        .identify_store
        .release(&release_mbid, None)
        .unwrap()
        .expect("release stored")
        .artists[0]
        .name
        .clone();
    exclude_path(&managed.library, &artist);

    let imported = join_second_track(&managed, &album).expect("imported");
    assert_eq!(
        imported.paths[0].parent(),
        Some(managed.music.join("first").as_path()),
        "{case}: {:?}",
        imported.paths
    );
    assert!(
        !managed.music.join(&artist).exists(),
        "{case}: nothing under the rule"
    );

    let case = "copy in a later library folder";
    let managed = ManagedLibrary::start("lib-import-join-other-folder", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 2).await;
    std::fs::remove_file(managed.path(&tracks[1])).expect("file removed");
    rescan(&managed.library).await;
    let front = managed.scratch.to_path_buf().join("front");
    std::fs::create_dir_all(&front).expect("front folder");
    managed
        .library
        .scans
        .add_root(
            Some("front".to_owned()),
            front.to_string_lossy().into_owned(),
            droppedneedle_library::scan::EffectivePolicy::Automatic,
        )
        .expect("front root adds");
    managed
        .library
        .settings
        .store()
        .update_secret_blocking::<TypedLibrary, String, _>(|stored| {
            let mut settings = stored.into_inner();
            settings.library_roots.rotate_right(1);
            Ok(settings)
        })
        .expect("front folder first");
    assert_eq!(
        managed.library.core.live_registry().roots()[0].id,
        "front",
        "{case}"
    );

    let imported = join_second_track(&managed, &album).expect("imported");
    assert_eq!(
        imported.paths[0].parent(),
        Some(managed.music.join("first").as_path()),
        "{case}: {:?}",
        imported.paths
    );
    let roots: Vec<(String, String)> = managed
        .db()
        .prepare(
            "SELECT DISTINCT source_root, dest_root FROM library_publish_journal \
             WHERE bundle_id = ?1",
        )
        .expect("prepare")
        .query_map([&imported.bundle_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .collect::<rusqlite::Result<_>>()
        .expect("rows");
    assert_eq!(
        roots,
        vec![("music".to_owned(), "music".to_owned())],
        "{case}"
    );
    assert!(
        snapshot_tree(&front).is_empty(),
        "{case}: nothing in the first folder"
    );
}

/// "Get missing tracks" placing a file on the edition a person chose takes
/// that choice's Undo away: its record knows nothing of the new file and
/// would take it off its track. A scan that joins nothing leaves the Undo.
#[tokio::test]
async fn a_placed_download_takes_the_edition_choice_undo_away() {
    let managed = ManagedLibrary::start("lib-import-join-choice-undo", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 2).await;
    std::fs::remove_file(managed.path(&tracks[1])).expect("file removed");
    rescan(&managed.library).await;
    let current = managed
        .library
        .identify_store
        .album_identity(&album)
        .expect("identity reads")
        .and_then(|identity| identity.release_mbid)
        .expect("an edition");
    let other = if current == REL_1 { REL_2 } else { REL_1 };
    crate::common::library::operations(&managed.library)
        .choose_edition(
            &album,
            other,
            shown_revision(&managed.library, &album),
            Some("admin"),
            false,
        )
        .await
        .expect("another edition chosen");
    let undo_available = || {
        droppedneedle_library::identity::reads::undo_available(&managed.db(), &album)
            .expect("reads")
    };
    rescan(&managed.library).await;
    assert!(undo_available(), "a scan that joins nothing keeps the Undo");

    let imported = join_second_track(&managed, &album).expect("imported");
    let relative = imported.paths[0]
        .strip_prefix(&managed.music)
        .expect("in the library")
        .to_string_lossy()
        .into_owned();
    let track = managed
        .library
        .scan_store
        .track_at("music", &relative)
        .unwrap()
        .expect("track indexed");
    let placed: Option<String> = managed
        .db()
        .query_row(
            "SELECT release_mbid FROM local_track_external_identities \
             WHERE local_track_id = ?1",
            [&track],
            |row| row.get(0),
        )
        .expect("the file's match");
    assert_eq!(placed.as_deref(), Some(other), "the file is on the edition");
    assert!(!undo_available(), "the choice's Undo is gone");
}

/// A file v2 tagged, changed by hand since, then renamed in the app: the
/// rename keeps v2's record, so the worker still leaves the album to the
/// user.
#[tokio::test]
async fn a_rename_in_the_app_keeps_v2s_record() {
    use droppedneedle_library::publish::record::v2_path_revision;

    let managed = ManagedLibrary::start("lib-takeover-v2-renamed", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 1).await;
    managed.activate().await;
    let track = &tracks[0];
    managed
        .db()
        .execute(
            "INSERT INTO library_track_management_state (local_track_id, managed_root_id, \
             managed_path_revision, last_outcome, last_managed_at) \
             VALUES (?1, 'music', ?2, 'succeeded', 1)",
            rusqlite::params![
                track,
                v2_path_revision(
                    "music",
                    &managed.relative(track),
                    &file_sha256(&managed.path(track))
                ),
            ],
        )
        .expect("v2 row");
    managed.edit_outside(track, title_edit("By Hand")).await;
    managed.rename_in_app(&album, track, "moved/01.flac");
    let file = managed.path(track);
    let bytes = file_sha256(&file);
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album).as_deref(), Some("files_changed"));
    assert_eq!(file_sha256(&file), bytes, "nothing written");
}

/// A profile preview or a restore of the originals over two albums, one
/// with a hand edit the worker has not looked at yet: that album's files
/// are blocked and, in a folder managed automatically, the album is left
/// unmanaged; the other album plans. The album by itself plans.
#[tokio::test]
async fn a_wide_job_never_writes_over_an_unnoticed_hand_edit() {
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};

    for case in ["profile preview", "restore preview"] {
        let tag = if case == "profile preview" {
            "lib-takeover-wide-unnoticed"
        } else {
            "lib-takeover-wide-restore"
        };
        let managed = ManagedLibrary::start(tag, |_| {}).await;
        let (album, tracks) = managed.add_album("first", 1).await;
        let (other, _) = managed.add_album("second", 1).await;
        managed.activate().await;
        managed.look(&album).await;
        managed.look(&other).await;
        managed
            .edit_outside(&tracks[0], title_edit("By Hand"))
            .await;
        let file = managed.path(&tracks[0]);
        let bytes = file_sha256(&file);

        // The other album is already organized: included, so it plans.
        let items = if case == "profile preview" {
            managed
                .preview_with(SelectionKind::Albums, &[&album, &other], "both", true)
                .await
                .1
        } else {
            managed.restore_preview(&[&album, &other], "both").await
        };
        assert_eq!(items.len(), 2, "{case}");
        for item in &items {
            if item.album_id == album {
                assert_eq!(item.eligibility, Eligibility::Blocked, "{case}");
                assert_eq!(
                    item.reason().expect("a reason").code,
                    "CHANGED_OUTSIDE",
                    "{case}"
                );
            } else {
                assert!(item.eligibility.writes(), "{case}: {:?}", item.facts);
            }
        }
        assert_eq!(
            managed.mark(&album).as_deref(),
            Some("files_changed"),
            "{case}"
        );

        if case == "profile preview" {
            let (_, items) = managed
                .preview(SelectionKind::Albums, &[&album], "own")
                .await;
            assert!(
                items[0].eligibility.writes(),
                "{case}: {:?}",
                items[0].facts
            );
            assert!(items[0].diff.tags_changed, "{case}");
            assert_eq!(file_sha256(&file), bytes, "{case}");
        } else {
            let items = managed.restore_preview(&[&album], "own").await;
            assert!(
                items[0].eligibility.writes(),
                "{case}: {:?}",
                items[0].facts
            );
        }
    }
}

/// In a folder managed by hand, a person's run of an album over a hand edit
/// takes the files back: a wide preview before it blocks the album and
/// leaves it unmarked, and after a change of edition plans it again.
/// Undoing that run puts the hand edit back with the app's record from
/// before, so a wide preview after a change of edition still blocks it.
#[tokio::test]
async fn a_persons_run_over_a_hand_edit_in_a_manual_folder() {
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::tags::{TagField, read_fields};

    for case in ["run kept", "run undone"] {
        let tag = if case == "run kept" {
            "lib-takeover-wide-manual"
        } else {
            "lib-takeover-undo-hand-edit"
        };
        let managed = ManagedLibrary::start(tag, |_| {}).await;
        let (other, _) = managed.add_album("first", 1).await;
        let (album, tracks) = managed.add_album("second", 1).await;
        managed.worker_looks().await;
        managed
            .apply(SelectionKind::Albums, &[&album], "album")
            .await;
        managed
            .apply(SelectionKind::Albums, &[&other], "other")
            .await;
        managed
            .edit_outside(&tracks[0], title_edit("By Hand"))
            .await;

        if case == "run kept" {
            let (_, items) = managed
                .preview(SelectionKind::Albums, &[&album, &other], "both")
                .await;
            for item in items.iter().filter(|item| item.album_id == album) {
                assert_eq!(item.eligibility, Eligibility::Blocked, "{case}");
                assert_eq!(
                    item.reason().expect("a reason").code,
                    "CHANGED_OUTSIDE",
                    "{case}"
                );
            }
            assert_eq!(
                managed.mark(&album),
                None,
                "{case}: nothing is managed by itself here"
            );
        }

        let run = managed.apply(SelectionKind::Albums, &[&album], "own").await;
        if case == "run undone" {
            let management = managed.management();
            let detail = management.detail(&run).expect("detail");
            let undo = management
                .undo_preview(&run, detail.job.row_revision, "undo", "admin")
                .expect("undo preview");
            assert!(
                management_step(&managed.library).await,
                "{case}: undo planning runs"
            );
            let undone = management_apply(&managed.library, &undo).await;
            assert_eq!(undone.job.state.as_str(), "succeeded", "{case}");
            let file = managed.path(&tracks[0]);
            assert_eq!(
                read_fields(track_file(&file)).expect("tags read")[&TagField::Title],
                vec!["By Hand".to_owned()],
                "{case}: the hand edit is back"
            );
        }

        let chosen: String = managed
            .db()
            .query_row(
                "SELECT release_mbid FROM local_album_external_identities \
                 WHERE local_album_id = ?1",
                [&album],
                |row| row.get(0),
            )
            .expect("edition");
        // The album's two editions differ only in their second id group.
        let edition = if chosen.contains("-0000-") {
            chosen.replacen("-0000-", "-0001-", 1)
        } else {
            chosen.replacen("-0001-", "-0000-", 1)
        };
        crate::common::library::operations(&managed.library)
            .choose_edition(
                &album,
                &edition,
                shown_revision(&managed.library, &album),
                Some("admin"),
                false,
            )
            .await
            .expect("edition chosen");
        let (_, items) = managed
            .preview(SelectionKind::Albums, &[&album, &other], "after")
            .await;
        for item in items.iter().filter(|item| item.album_id == album) {
            if case == "run kept" {
                assert!(item.eligibility.writes(), "{case}: {:?}", item.facts);
                assert!(item.diff.tags_changed, "{case}");
            } else {
                assert_eq!(item.eligibility, Eligibility::Blocked, "{case}");
                assert_eq!(
                    item.reason().expect("a reason").code,
                    "CHANGED_OUTSIDE",
                    "{case}"
                );
            }
        }
    }
}

/// An automatic run the worker started for an album, its queue row gone,
/// is still a write to come until it has run.
#[tokio::test]
async fn an_open_automatic_run_is_a_write_to_come() {
    let managed = ManagedLibrary::start("lib-automatic-writing", |_| {}).await;
    let (album, _) = managed.add_album("first", 1).await;
    managed.activate().await;
    let management = managed.management();
    let writes = || management.writes_by_itself(&album).expect("writes read");
    managed
        .library
        .identification
        .queue_automatic_management(&album);
    assert!(writes().by_itself);
    assert!(writes().pending, "queued");
    assert!(automatic_next(&managed.library).await);
    let queued: bool = managed
        .db()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM library_management_automatic_queue \
             WHERE local_album_id = ?1)",
            [&album],
            |row| row.get(0),
        )
        .expect("queue read");
    assert!(!queued, "the worker took the row");
    assert!(writes().pending, "the run is open");
    while management_step(&managed.library).await {}
    assert!(!writes().pending, "the run is done");
    assert!(writes().by_itself);
}

/// An automatic run that was waiting to be planned when a scan followed
/// its album across a hand retag and stamped it writes nothing: its plan
/// treats the stamp as the mark it is about to become.
#[tokio::test]
async fn a_run_planned_after_the_stamp_writes_nothing() {
    let managed = ManagedLibrary::start("lib-takeover-stamp-plan", |_| {}).await;
    managed.add_album("first", 1).await;
    let (album, tracks) = managed.add_album("second", 2).await;
    managed.activate().await;
    managed
        .library
        .identification
        .queue_automatic_management(&album);
    assert!(automatic_next(&managed.library).await);
    managed.rename_outside(&tracks, "Renamed").await;
    assert!(managed.stamped(&album));
    let bytes: Vec<String> = tracks
        .iter()
        .map(|track| file_sha256(&managed.path(track)))
        .collect();

    while management_step(&managed.library).await {}
    assert_eq!(managed.mark(&album).as_deref(), Some("retag_followed"));
    assert!(!managed.stamped(&album));
    assert_eq!(
        managed.automatic_runs().last(),
        Some(&("succeeded".to_owned(), Some("TAKEN_OVER".to_owned())))
    );
    for (track, before) in tracks.iter().zip(&bytes) {
        assert_eq!(
            &file_sha256(&managed.path(track)),
            before,
            "nothing written"
        );
        assert_eq!(album_tag(&managed.path(track)), vec!["Renamed"]);
    }
}

/// A folder that manages only acquisitions by itself can still write a
/// hand-renamed album later (a download into it), so the album is marked
/// rather than dropped with its stamp.
#[tokio::test]
async fn a_stamp_is_kept_where_the_folder_writes_other_albums() {
    let managed = ManagedLibrary::start("lib-takeover-renamed-acquisitions", |_| {}).await;
    managed.add_album("first", 1).await;
    let (album, tracks) = managed.add_album("second", 2).await;
    managed.activate().await;
    managed.set_automatic(false, true);
    managed.rename_outside(&tracks, "Renamed").await;
    assert!(managed.stamped(&album));
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album).as_deref(), Some("retag_followed"));
    assert_eq!(album_tag(&managed.path(&tracks[0])), vec!["Renamed"]);
    let skipped = managed.management().automatic_skipped(10).expect("skipped");
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].reason.code, "TAKEN_OVER");
}

/// Cleanly settled `from_match` profile applies do not mark roots dirty,
/// while cleanly settled `from_match == false` manual tag-edit jobs mark the
/// root dirty and wake `"scan"` so re-identification runs even when the folder
/// watcher is disabled.
#[tokio::test]
async fn management_marks_dirty_for_non_from_match_tag_edit_but_not_profile_apply() {
    use droppedneedle_library::management::models::{SelectionKind, TagEditMode};
    use droppedneedle_library::management::tag_edit::TagEditRequest;

    let managed = ManagedLibrary::start("lib-dirty-from-match", |_| {}).await;
    let (album, tracks) = managed.add_album("dirtycheck", 1).await;
    managed.match_by_the_app(&album);

    // 1) Clean `from_match == true` profile apply leaves `dirty` empty.
    managed.library.dirty.clear(&["music".to_owned()]);
    managed
        .apply(SelectionKind::Albums, &[&album], "retag-clean")
        .await;
    assert!(
        managed.library.dirty.is_empty(),
        "cleanly settled from_match apply must not mark roots dirty, got {:?}",
        managed.library.dirty.list()
    );

    // 2) Clean `from_match == false` manual tag-edit job marks the root dirty
    //    and notifies "scan".
    managed.library.dirty.clear(&["music".to_owned()]);
    let scan_before = managed.library.wakeups.revision("scan");
    let management = managed.management();
    let edit = tag_edit_preview(
        management
            .submit_tag_edit(
                TagEditRequest {
                    local_track_id: tracks[0].clone(),
                    mode: TagEditMode::WriteOnce,
                    expected_settings_revision: managed.settings_revision(),
                    expected_policy_revision: managed
                        .library
                        .core
                        .policy_revision()
                        .expect("policy revision"),
                    fields: vec![("musicbrainz_release_id".to_owned(), json!(REL_2))],
                    idempotency_key: Some("edit-marks-dirty".to_owned()),
                },
                false,
                "admin",
            )
            .expect("edit preview"),
    );
    assert!(management_step(&managed.library).await);
    let applied = management_apply(&managed.library, &edit).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert!(
        managed.library.dirty.list().contains(&"music".to_owned()),
        "non-from_match management tag edit must mark root dirty for scan"
    );
    assert!(
        managed.library.wakeups.revision("scan") > scan_before,
        "non-from_match management tag edit must notify scan wakeup"
    );
}

/// Granular import toggles on `TypedLibrary` survive `policy::normalize`, keep
/// original tags untouched when `import_write_tags` is false while still
/// recording MusicBrainz identity, skip sidecars when `import_move_sidecars` is
/// false, and embed/write cover art when enabled.
#[tokio::test]
async fn import_write_tags_false_keeps_original_tags_while_recording_musicbrainz_identity() {
    use droppedneedle_library::import::{
        DownloadImport, ImportOrigin, ImportSource, SidecarSource,
    };
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseTrack};
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::read_document_bytes;
    use droppedneedle_library::test_support::ScriptedEnrichment;

    // Build a valid tiny 2x2 PNG image in memory for artwork toggle checks.
    let mut png_bytes = Vec::new();
    let img = image::RgbImage::from_pixel(2, 2, image::Rgb([30, 120, 210]));
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .expect("encode png");

    let scripted = Arc::new(ScriptedEnrichment {
        cover: Some(Cover {
            bytes: png_bytes,
            mime: "image/png".to_owned(),
        }),
        ..ScriptedEnrichment::default()
    });
    let managed =
        ManagedLibrary::scripted("lib-import-granular-toggles", |_| {}, scripted.clone()).await;

    // 1) policy::normalize preserves all 4 granular import toggles.
    let mut lib_settings = (**managed.library.settings.library.read().expect("lib")).clone();
    lib_settings.import_write_tags = false;
    lib_settings.import_embed_artwork = true;
    lib_settings.import_external_cover = true;
    lib_settings.import_move_sidecars = false;
    let normalized = droppedneedle_library::policy::normalize(&lib_settings).expect("normalize");
    assert!(!normalized.import_write_tags);
    assert!(normalized.import_embed_artwork);
    assert!(normalized.import_external_cover);
    assert!(!normalized.import_move_sidecars);

    managed
        .library
        .settings
        .store()
        .save_secret_blocking(normalized)
        .expect("save toggles");

    // 2) Import with `import_write_tags = false`, `import_move_sidecars = false`,
    //    `import_embed_artwork = true`, `import_external_cover = true`.
    let src_dir = managed.scratch.join("incoming-toggles");
    std::fs::create_dir_all(&src_dir).expect("mkdir");
    let src_audio = src_dir.join("01.flac");
    std::fs::copy(fixtures_dir().join("flac_full_01.flac"), &src_audio).expect("copy audio");
    let src_sidecar = src_dir.join("booklet.txt");
    std::fs::write(&src_sidecar, b"liner notes").expect("write sidecar");
    let src_bytes = std::fs::read(&src_audio).expect("read src audio");
    let original_title = read_document_bytes(&src_audio, &src_bytes)
        .expect("read src title")
        .values
        .get(&TagField::Title)
        .cloned()
        .unwrap_or_default();

    let release = Release {
        id: "rel-granular-1".to_owned(),
        release_group_id: "rg-granular-1".to_owned(),
        title: "Completely Different Release Title".to_owned(),
        artists: vec![CreditedArtist {
            id: "art-granular-1".to_owned(),
            name: "Different Artist".to_owned(),
            sort_name: Some("Artist, Different".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2024".to_owned()),
        tracks: vec![ReleaseTrack {
            id: "rt-granular-1".to_owned(),
            recording_id: "rec-granular-1".to_owned(),
            title: "Completely Different Track Title".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };

    let imported = tokio::task::spawn_blocking({
        let imports = managed.library.imports.clone();
        let release = release.clone();
        move || {
            imports.import_with_sidecars(
                &DownloadImport {
                    task_id: "task-granular-1".to_owned(),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release,
                    files: vec![ImportSource {
                        path: src_audio,
                        track: 0,
                        replaces: Vec::new(),
                        set_aside: false,
                    }],
                    extras: Vec::new(),
                    actor: None,
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
                &|path| std::fs::File::open(path),
                &[SidecarSource {
                    path: src_sidecar,
                    rel: "booklet.txt".to_owned(),
                }],
            )
        }
    })
    .await
    .expect("spawn_blocking import")
    .expect("import succeeds");
    assert_eq!(imported.paths.len(), 1);
    let landed = &imported.paths[0];

    // Original text tags were NOT overwritten because `import_write_tags == false`.
    let landed_bytes = std::fs::read(landed).expect("read landed bytes");
    let landed_tags = read_document_bytes(landed, &landed_bytes).expect("read landed tags");
    assert_eq!(
        landed_tags
            .values
            .get(&TagField::Title)
            .cloned()
            .unwrap_or_default(),
        original_title,
        "import_write_tags=false must preserve original text tags"
    );
    // Embedded artwork WAS written because `import_embed_artwork == true`.
    assert!(
        !landed_tags.pictures.is_empty(),
        "import_embed_artwork=true must embed front cover"
    );
    // External cover WAS written beside the track in a dedicated album folder.
    let album_folder = landed.parent().expect("album folder");
    assert!(
        album_folder.join("cover.png").exists(),
        "import_external_cover=true must write cover.png beside imported track"
    );
    // Sidecar was NOT moved because `import_move_sidecars == false`.
    assert!(
        !album_folder.join("booklet.txt").exists(),
        "import_move_sidecars=false must not move sidecars"
    );
    // MusicBrainz identity WAS still recorded in SQLite.
    let mbid: String = managed
        .db()
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [&imported.album_id],
            |row| row.get(0),
        )
        .expect("album identity recorded");
    assert_eq!(mbid, "rel-granular-1");
}

/// A standard import keeps the archive cover on disk but embeds a smaller
/// front cover when the original exceeds FLAC's 24-bit picture block limit.
#[tokio::test]
async fn standard_import_publishes_oversized_cover_as_smaller_flac_art_and_original_sidecar() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseTrack};
    use droppedneedle_library::tags::AudioFormat;
    use droppedneedle_library::tags::save::{raw_header::core_audio_digest, read_document_bytes};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    // Deterministic noisy pixels produce a valid, incompressible PNG larger
    // than the FLAC picture block limit, without a downloaded fixture.
    let mut state = 0x1234_5678_u32;
    let image = image::RgbImage::from_fn(2500, 2500, |_, _| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        image::Rgb([(state >> 16) as u8, (state >> 8) as u8, state as u8])
    });
    let mut cover_bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut cover_bytes),
            image::ImageFormat::Png,
        )
        .expect("encode archive cover");
    assert!(cover_bytes.len() > 0xff_ffff && cover_bytes.len() < 20 * 1024 * 1024);

    let scripted = Arc::new(ScriptedEnrichment {
        cover: Some(Cover {
            bytes: cover_bytes.clone(),
            mime: "image/png".to_owned(),
        }),
        ..ScriptedEnrichment::default()
    });
    let managed = ManagedLibrary::scripted("lib-import-oversized-cover", |_| {}, scripted).await;
    managed.set_automatic(false, false);
    let mut settings = (**managed.library.settings.library.read().expect("lib")).clone();
    settings.import_write_tags = false;
    settings.import_embed_artwork = true;
    settings.import_external_cover = true;
    settings.import_move_sidecars = false;
    managed
        .library
        .settings
        .store()
        .save_secret_blocking(
            droppedneedle_library::policy::normalize(&settings).expect("normalize"),
        )
        .expect("save toggles");

    let incoming = managed.scratch.join("incoming-cover");
    std::fs::create_dir_all(&incoming).expect("mkdir");
    let source = incoming.join("01.flac");
    std::fs::copy(fixtures_dir().join("management_full.flac"), &source).expect("copy audio");
    let original_bytes = std::fs::read(&source).expect("read original");
    let before = read_document_bytes(&source, &original_bytes).expect("original tags");
    let original_audio = core_audio_digest(AudioFormat::Flac, &original_bytes).expect("audio");

    let release = Release {
        id: "rel-oversized-cover".to_owned(),
        release_group_id: "rg-oversized-cover".to_owned(),
        title: "Oversized Cover Album".to_owned(),
        artists: vec![CreditedArtist {
            id: "art-oversized-cover".to_owned(),
            name: "Example Artist".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: vec![ReleaseTrack {
            id: "rt-oversized-cover".to_owned(),
            recording_id: "rec-oversized-cover".to_owned(),
            title: "Different Title".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };
    let imported = tokio::task::spawn_blocking({
        let imports = managed.library.imports.clone();
        move || {
            imports.import_with_sidecars(
                &DownloadImport {
                    task_id: "task-oversized-cover".to_owned(),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release,
                    files: vec![ImportSource {
                        path: source,
                        track: 0,
                        replaces: Vec::new(),
                        set_aside: false,
                    }],
                    extras: Vec::new(),
                    actor: None,
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
                &|path| std::fs::File::open(path),
                &[],
            )
        }
    })
    .await
    .expect("spawn_blocking import")
    .expect("oversized archive cover must not abort the import");
    assert_eq!(imported.paths.len(), 1);

    let landed = &imported.paths[0];
    let landed_bytes = std::fs::read(landed).expect("read imported FLAC");
    let after = read_document_bytes(landed, &landed_bytes).expect("read imported tags");
    assert_eq!(after.values, before.values);
    assert_eq!(after.native, before.native);
    assert_eq!(
        core_audio_digest(AudioFormat::Flac, &landed_bytes).expect("audio"),
        original_audio
    );
    let front = after
        .pictures
        .iter()
        .find(|picture| picture.kind == 3)
        .expect("embedded front cover");
    assert_eq!(front.mime, "image/jpeg");
    let resized = image::load_from_memory(&front.data).expect("decode embedded art");
    assert_eq!((resized.width(), resized.height()), (1200, 1200));
    assert!(front.data.len() + 32 + front.mime.len() <= 0xff_ffff);
    assert_eq!(
        std::fs::read(landed.parent().expect("album folder").join("cover.png"))
            .expect("external cover"),
        cover_bytes
    );
}

/// Importing into a root with active, current automatic management applies
/// that root's pinned profile in a single write/move, records the managed
/// state, and causes the automatic queue to skip with `ALREADY_MANAGED` and
/// zero second write or move.
#[tokio::test]
async fn import_into_auto_managed_root_writes_and_moves_once_and_automatic_skips_already_managed() {
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};
    use droppedneedle_library::matching::model::ReleaseRelations;
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseTrack};
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::read_document_bytes;
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let scripted = Arc::new(ScriptedEnrichment::default());
    *scripted.relations.lock().expect("relations") = Some(ReleaseRelations::default());
    let managed = ManagedLibrary::scripted(
        "lib-import-single-pass",
        |profile| {
            disable_artwork_and_genres(profile);
            profile.organization.move_enabled = true;
            profile.organization.rename_enabled = true;
        },
        scripted,
    )
    .await;

    // Give the management profile a distinct naming script and activate
    // `automatic_acquisitions: true` on `music` via preflight confirmation.
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_library::management::activation::{
        ActivationConfirm, ActivationPreflightProof, ActivationPreflightRequest,
    };
    use droppedneedle_library::management::settings as lm;

    managed.edit_settings(|settings| {
        if let Some(script) = settings
            .naming_scripts
            .iter_mut()
            .find(|script| script.id == lm::PICARD_NAMING_SCRIPT_ID)
        {
            script.source = "Managed/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned();
            script.revision = "rev-managed-single-pass".to_owned();
        }
    });
    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let mut proposed = current.settings.clone();
    proposed.root_assignments.retain(|a| a.root_id != "music");
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            enabled: true,
            profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
            automatic_scan_discovered: false,
            automatic_acquisitions: true,
            automatic_drop_imports: true,
            ..LibraryManagementRootAssignment::default()
        });
    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let management = managed.management();
    let preflight = tokio::task::spawn_blocking({
        let management = management.clone();
        let proposed = proposed.clone();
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
    .expect("preflight succeeds");
    management
        .confirm_activation(
            ActivationConfirm {
                settings: proposed,
                proofs: Vec::new(),
                preflight_proofs: vec![ActivationPreflightProof {
                    root_id: preflight.root_id,
                    preflight_token: preflight.preflight_token,
                    proposed_settings_revision: preflight.proposed_settings_revision,
                    profile_revision: preflight.profile_revision,
                    naming_revision: preflight.naming_revision,
                    root_policy_revision: preflight.root_policy_revision,
                    expires_at: Some(preflight.expires_at),
                }],
                expected_settings_revision: current.settings_revision,
                confirmation: true,
                organize_existing: false,
            },
            "admin",
        )
        .expect("confirm activation");

    let src_dir = managed.scratch.join("incoming-single-pass");
    std::fs::create_dir_all(&src_dir).expect("mkdir");
    let src_audio = src_dir.join("01.flac");
    std::fs::copy(fixtures_dir().join("flac_full_01.flac"), &src_audio).expect("copy audio");

    let release = Release {
        id: "rel-single-pass-1".to_owned(),
        release_group_id: "rg-single-pass-1".to_owned(),
        title: "Single Pass Album".to_owned(),
        artists: vec![CreditedArtist {
            id: "art-single-pass-1".to_owned(),
            name: "Single Pass Artist".to_owned(),
            sort_name: Some("Artist, Single Pass".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2025".to_owned()),
        tracks: vec![ReleaseTrack {
            id: "rt-single-pass-1".to_owned(),
            recording_id: "rec-single-pass-1".to_owned(),
            title: "First Track".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };

    let imported = tokio::task::spawn_blocking({
        let imports = managed.library.imports.clone();
        move || {
            imports.import_download_joined(
                &DownloadImport {
                    task_id: "task-single-pass-1".to_owned(),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release,
                    files: vec![ImportSource {
                        path: src_audio,
                        track: 0,
                        replaces: Vec::new(),
                        set_aside: false,
                    }],
                    extras: Vec::new(),
                    actor: Some("non-existent-actor".to_owned()),
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
            )
        }
    })
    .await
    .expect("spawn_blocking single-pass import")
    .expect("single-pass import succeeds");
    assert_eq!(imported.paths.len(), 1);
    let landed = &imported.paths[0];
    let rel = landed
        .strip_prefix(&managed.music)
        .expect("under music root")
        .to_string_lossy()
        .replace('\\', "/");
    assert_eq!(
        rel, "Managed/Single Pass Artist/Single Pass Album/01 - First Track.flac",
        "single-pass import must place file directly using the root's pinned management profile"
    );
    let landed_bytes = std::fs::read(landed).expect("read landed bytes");
    let tags = read_document_bytes(landed, &landed_bytes).expect("read landed tags");
    assert_eq!(
        tags.values
            .get(&TagField::Title)
            .cloned()
            .unwrap_or_default(),
        vec!["First Track".to_owned()]
    );
    let sha_after_import = file_sha256(landed);
    let runs_before_tick = managed.automatic_runs().len();

    // Let the automatic worker tick look at the imported album: it must see
    // ALREADY_MANAGED and spawn ZERO second apply job or file rewrite.
    managed.look(&imported.album_id).await;
    assert_eq!(
        managed.automatic_runs().len(),
        runs_before_tick,
        "automatic worker must not start a second apply job after single-pass import"
    );
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_management_automatic_queue \
             WHERE local_album_id = '{}'",
            imported.album_id
        )),
        0,
        "album must be cleared from automatic queue as ALREADY_MANAGED"
    );
    assert!(landed.exists(), "file stayed at its single-pass path");
    assert_eq!(
        file_sha256(landed),
        sha_after_import,
        "file was not rewritten a second time"
    );
    assert_eq!(
        managed.count(
            "SELECT COUNT(*) FROM library_operation_jobs j \
             JOIN library_management_job_snapshots s ON s.job_id = j.id \
             WHERE s.mode = 'automatic_apply' AND j.state = 'succeeded' \
             AND j.requested_by_user_id IS NULL"
        ),
        1,
        "single-pass import must record its completed job with requested_by_user_id = NULL even when actor is not a user id"
    );
}

/// When a single-pass auto-managed import has `use_edition_cover = true` and a
/// cover sidecar is moved from the download folder, single-pass defers the
/// managed mark so automatic management follows up to replace the sidecar with
/// the edition cover.
#[tokio::test]
async fn single_pass_import_with_use_edition_cover_and_cover_sidecar_defers_to_automatic() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_library::import::{
        DownloadImport, ImportOrigin, ImportSource, SidecarSource,
    };
    use droppedneedle_library::management::activation::{
        ActivationConfirm, ActivationPreflightProof, ActivationPreflightRequest,
    };
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::matching::model::ReleaseRelations;
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseTrack};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    // Distinct red 4x4 PNG for the scripted edition cover.
    let mut edition_png = Vec::new();
    let img = image::RgbImage::from_pixel(4, 4, image::Rgb([220, 20, 40]));
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut edition_png),
            image::ImageFormat::Png,
        )
        .expect("encode edition png");

    // Distinct blue 4x4 PNG for the incoming download sidecar cover.
    let mut sidecar_png = Vec::new();
    let img_sidecar = image::RgbImage::from_pixel(4, 4, image::Rgb([20, 60, 220]));
    image::DynamicImage::ImageRgb8(img_sidecar)
        .write_to(
            &mut std::io::Cursor::new(&mut sidecar_png),
            image::ImageFormat::Png,
        )
        .expect("encode sidecar png");

    let scripted = Arc::new(ScriptedEnrichment {
        cover: Some(Cover {
            bytes: edition_png.clone(),
            mime: "image/png".to_owned(),
        }),
        ..ScriptedEnrichment::default()
    });
    *scripted.edition.lock().expect("edition") = Some(Ok(Some(Cover {
        bytes: edition_png.clone(),
        mime: "image/png".to_owned(),
    })));
    *scripted.relations.lock().expect("relations") = Some(ReleaseRelations::default());

    let managed = ManagedLibrary::scripted(
        "lib-import-edition-cover-sidecar",
        |profile| {
            profile.genres.enabled = false;
            profile.artwork.embedded_enabled = false;
            profile.artwork.external_enabled = true;
            profile.artwork.use_edition_cover = true;
            profile.organization.move_enabled = true;
            profile.organization.rename_enabled = true;
            profile.organization.move_sidecars = true;
        },
        scripted,
    )
    .await;

    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let mut proposed = current.settings.clone();
    proposed.root_assignments.retain(|a| a.root_id != "music");
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            enabled: true,
            profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
            automatic_scan_discovered: false,
            automatic_acquisitions: true,
            automatic_drop_imports: true,
            ..LibraryManagementRootAssignment::default()
        });
    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let management = managed.management();
    let preflight = tokio::task::spawn_blocking({
        let management = management.clone();
        let proposed = proposed.clone();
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
    .expect("preflight succeeds");
    management
        .confirm_activation(
            ActivationConfirm {
                settings: proposed,
                proofs: Vec::new(),
                preflight_proofs: vec![ActivationPreflightProof {
                    root_id: preflight.root_id,
                    preflight_token: preflight.preflight_token,
                    proposed_settings_revision: preflight.proposed_settings_revision,
                    profile_revision: preflight.profile_revision,
                    naming_revision: preflight.naming_revision,
                    root_policy_revision: preflight.root_policy_revision,
                    expires_at: Some(preflight.expires_at),
                }],
                expected_settings_revision: current.settings_revision,
                confirmation: true,
                organize_existing: false,
            },
            "admin",
        )
        .expect("confirm activation");

    let src_dir = managed.scratch.join("incoming-edition-cover-sidecar");
    std::fs::create_dir_all(&src_dir).expect("mkdir");
    let src_audio = src_dir.join("01.flac");
    std::fs::copy(fixtures_dir().join("flac_full_01.flac"), &src_audio).expect("copy audio");
    let src_cover = src_dir.join("cover.png");
    std::fs::write(&src_cover, &sidecar_png).expect("write cover sidecar");

    let release = Release {
        id: "rel-edition-cover-sidecar-1".to_owned(),
        release_group_id: "rg-edition-cover-sidecar-1".to_owned(),
        title: "Edition Cover Album".to_owned(),
        artists: vec![CreditedArtist {
            id: "art-edition-cover-1".to_owned(),
            name: "Edition Cover Artist".to_owned(),
            sort_name: Some("Artist, Edition Cover".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2025".to_owned()),
        tracks: vec![ReleaseTrack {
            id: "rt-edition-cover-1".to_owned(),
            recording_id: "rec-edition-cover-1".to_owned(),
            title: "First Track".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };

    let imported = tokio::task::spawn_blocking({
        let imports = managed.library.imports.clone();
        move || {
            imports.import_with_sidecars(
                &DownloadImport {
                    task_id: "task-edition-cover-sidecar-1".to_owned(),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release,
                    files: vec![ImportSource {
                        path: src_audio,
                        track: 0,
                        replaces: Vec::new(),
                        set_aside: false,
                    }],
                    extras: Vec::new(),
                    actor: Some("non-existent-actor".to_owned()),
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
                &|path| std::fs::File::open(path),
                &[SidecarSource {
                    path: src_cover,
                    rel: "cover.png".to_owned(),
                }],
            )
        }
    })
    .await
    .expect("spawn_blocking import")
    .expect("import succeeds");

    // Single-pass must NOT have marked the album managed yet because the moved
    // cover.png sidecar prevented replacing with the edition cover in-band.
    assert_eq!(
        managed.count(
            "SELECT COUNT(*) FROM library_operation_jobs j \
             JOIN library_management_job_snapshots s ON s.job_id = j.id \
             WHERE s.mode = 'automatic_apply' AND j.state = 'succeeded'"
        ),
        0,
        "single-pass must defer to automatic management when use_edition_cover is blocked by a moved cover sidecar"
    );

    // Let automatic management follow up and replace cover.png with the edition cover.
    managed.look(&imported.album_id).await;
    while management_step(&managed.library).await {}
    let album_folder = imported.paths[0].parent().expect("album folder");
    let final_cover = std::fs::read(album_folder.join("cover.png")).expect("read final cover");
    assert_ne!(
        final_cover, sidecar_png,
        "automatic follow-up must replace the moved sidecar with the edition cover"
    );
}

/// Pure ID3v2.3 MP3 carrying split dates (`TYER`/`TDAT`/`TIME`), `TORY`,
/// `TXXX:ARTISTSORT`, `IPLS` (musician performer + named producer),
/// `TCON=(24)`, `TSRC="US1/US2"`, and `CUSTOM_KEEP`, matched to a 3-album-artist
/// release. Preview warns with the multi-value ID3v2.4 upgrade note; Apply
/// upgrades to ID3v2.4 with NUL-separated `ALBUMARTISTS` and MBIDs, preserves
/// audio and `CUSTOM_KEEP`, and links all 3 separate artists; Undo and Baseline
/// Restore Originals both succeed cleanly in ID3v2.4 with no `TMCL`/`TIPL`
/// performer duplication.
#[tokio::test]
async fn organizing_pure_v23_multi_artist_mp3_upgrades_to_v24_and_links_artists() {
    use crate::library_tags::{
        id3_frames, id3_people, id3_text_values, id3_txxx_values, id3v23_raw, mp3_audio_tail,
    };
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::matching::CreditedArtist;
    use droppedneedle_library::tags::read_fields;

    let u1 = "10000000-0000-4000-8000-0000000000a1";
    let u2 = "10000000-0000-4000-8000-0000000000a2";
    let u3 = "10000000-0000-4000-8000-0000000000a3";
    let latin1 = |parts: &[&str]| -> Vec<u8> {
        let mut p = vec![0u8];
        p.extend_from_slice(parts.join("\0").as_bytes());
        p
    };

    let managed = ManagedLibrary::start("lib-pure-v23-multi", |profile| {
        tags_only_profile(profile);
    })
    .await;

    let audio =
        mp3_audio_tail(&std::fs::read(fixtures_dir().join("management_full.mp3")).expect("read"))
            .to_vec();
    let ipls = latin1(&["piano", "Alan Menken", "producer", "Howard Ashman"]);
    let mut raw = id3v23_raw(&[
        ("TIT2", &latin1(&["Arabian Nights"])),
        ("TPE1", &latin1(&["Alan Menken"])),
        ("TALB", &latin1(&["Aladdin"])),
        ("TPE2", &latin1(&["Alan Menken, Howard Ashman & Tim Rice"])),
        ("TRCK", &latin1(&["1/1"])),
        ("TYER", &latin1(&["1992"])),
        ("TDAT", &latin1(&["2511"])),
        ("TIME", &latin1(&["1230"])),
        ("TORY", &latin1(&["1992"])),
        ("TXXX", &latin1(&["ARTISTSORT", "Menken, Alan"])),
        ("IPLS", &ipls),
        ("TCON", &latin1(&["(24)"])),
        ("TSRC", &latin1(&["US1/US2"])),
        ("TXXX", &latin1(&["CUSTOM_KEEP", "opaque local value"])),
    ]);
    raw.extend_from_slice(&audio);

    let rel = "aladdin/01.mp3".to_owned();
    let dest = managed.music.join(&rel);
    std::fs::create_dir_all(dest.parent().expect("parent")).expect("mkdir");
    std::fs::write(&dest, &raw).expect("pure v2.3 written");
    assert!(
        droppedneedle_library::tags::save::id3_lands_as_v23(track_file(&dest)).expect("v23 check")
    );

    let album_artists = vec![
        CreditedArtist {
            id: u1.to_owned(),
            name: "Alan Menken".to_owned(),
            sort_name: Some("Menken, Alan".to_owned()),
            join: ", ".to_owned(),
            disambiguation: None,
        },
        CreditedArtist {
            id: u2.to_owned(),
            name: "Howard Ashman".to_owned(),
            sort_name: Some("Ashman, Howard".to_owned()),
            join: " & ".to_owned(),
            disambiguation: None,
        },
        CreditedArtist {
            id: u3.to_owned(),
            name: "Tim Rice".to_owned(),
            sort_name: Some("Rice, Tim".to_owned()),
            join: String::new(),
            disambiguation: None,
        },
    ];
    let (album, tracks) = managed
        .index_album(0, std::slice::from_ref(&rel), |release| {
            release.original_date = Some("1992-11-25".to_owned());
            release.date = Some("1992-11-25".to_owned());
            release.artists = album_artists.clone();
            for track in &mut release.tracks {
                track.artists = vec![album_artists[0].clone()];
            }
        })
        .await;

    let file = || managed.path(&tracks[0]);
    let original = read_fields(track_file(&file())).expect("original fields read");
    assert_eq!(id3_frames(&file()).0, 3);

    let assert_v24_preserved = |what: &str| {
        assert_eq!(id3_frames(&file()).0, 4, "{what}");
        let bytes = std::fs::read(file()).expect("file reads");
        assert_eq!(mp3_audio_tail(&bytes), audio, "{what}: audio");
        assert_eq!(
            id3_txxx_values(&file(), "CUSTOM_KEEP"),
            vec!["opaque local value".to_owned()],
            "{what}: CUSTOM_KEEP"
        );
        assert_eq!(
            id3_text_values(&file(), "TCON"),
            vec!["(24)".to_owned()],
            "{what}: TCON"
        );
    };
    let assert_no_performer_duplication = |what: &str| {
        let tmcl = id3_people(&file(), "TMCL");
        let tipl = id3_people(&file(), "TIPL");
        let piano_count = tmcl
            .iter()
            .chain(&tipl)
            .filter(|(role, name)| role == "piano" && name == "Alan Menken")
            .count();
        assert_eq!(
            piano_count, 1,
            "{what}: musician performer must not duplicate across TMCL ({tmcl:?}) and TIPL ({tipl:?})"
        );
        let producer_count = tipl
            .iter()
            .filter(|(role, name)| role == "producer" && name == "Howard Ashman")
            .count();
        assert_eq!(producer_count, 1, "{what}: producer in TIPL ({tipl:?})");
    };

    // Preview warns that the pure ID3v2.3 file upgrades to ID3v2.4.
    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album], "pure-v23-multi")
        .await;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].eligibility,
        Eligibility::Warning,
        "{:?}",
        items[0].facts
    );
    assert!(
        items[0].facts.warnings.iter().any(|w| w
            == "This write saves tags with multiple values, which only ID3v2.4 can keep \
                separate, so the file is saved as ID3v2.4."),
        "{:?}",
        items[0].facts.warnings
    );

    // Apply upgrades to ID3v2.4 with separate ALBUMARTISTS + MBIDs.
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded", "{:?}", applied.job);
    assert_v24_preserved("applied");
    assert_no_performer_duplication("applied");
    assert_eq!(
        id3_txxx_values(&file(), "ALBUMARTISTS"),
        vec![
            "Alan Menken".to_owned(),
            "Howard Ashman".to_owned(),
            "Tim Rice".to_owned(),
        ]
    );
    assert_eq!(
        id3_txxx_values(&file(), "MusicBrainz Album Artist Id"),
        vec![u1.to_owned(), u2.to_owned(), u3.to_owned()]
    );
    assert_eq!(
        id3_text_values(&file(), "TDOR"),
        vec!["1992-11-25".to_owned()]
    );

    // Catalog album credits split to 3 separate linked artists (zero slash-joined rows).
    managed
        .library
        .identify_store
        .sweep_artist_links()
        .expect("artist link sweep");
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM local_album_artists WHERE local_album_id = '{album}'"
        )),
        3
    );
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM local_album_artists c \
             JOIN local_artist_external_identities e ON e.local_artist_id = c.local_artist_id \
             WHERE c.local_album_id = '{album}' \
               AND e.provider = 'musicbrainz' \
               AND e.provider_artist_id IN ('{u1}', '{u2}', '{u3}')"
        )),
        3,
        "all 3 album artists must be linked to MusicBrainz"
    );
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM local_artists WHERE display_name LIKE '%/%'"),
        0,
        "no slash-joined Local-only artist row may exist"
    );

    // Undo restores all original field values cleanly in ID3v2.4.
    let management = managed.management();
    let detail = management.detail(&handle.job_id).expect("detail");
    let undo = management
        .undo_preview(
            &handle.job_id,
            detail.job.row_revision,
            "undo-pure-v23",
            "admin",
        )
        .expect("undo preview");
    assert!(
        management_step(&managed.library).await,
        "undo planning runs"
    );
    let undone = management_apply(&managed.library, &undo).await;
    assert_eq!(undone.job.state.as_str(), "succeeded", "{:?}", undone.job);
    assert_eq!(
        read_fields(track_file(&file())).expect("undone fields read"),
        original,
        "undone"
    );
    assert_v24_preserved("undone");
    assert_no_performer_duplication("undone");

    // Re-apply, then Baseline Restore Originals succeeds cleanly in ID3v2.4.
    let (again, _) = managed
        .preview(SelectionKind::Albums, &[&album], "pure-v23-again")
        .await;
    let applied_again = management_apply(&managed.library, &again).await;
    assert_eq!(applied_again.job.state.as_str(), "succeeded");

    let restore = management
        .create_restore_preview(
            restore_request_on(&managed.library, vec![album.clone()], "restore-pure-v23"),
            "admin",
        )
        .expect("restore preview");
    assert!(
        management_step(&managed.library).await,
        "restore planning runs"
    );
    let restored = management_apply(&managed.library, &restore).await;
    assert_eq!(
        restored.job.state.as_str(),
        "succeeded",
        "{:?}",
        restored.job.terminal_code
    );
    assert_eq!(
        read_fields(track_file(&file())).expect("restored fields read"),
        original,
        "restored"
    );
    assert_v24_preserved("restored");
    assert_no_performer_duplication("restored");
}

/// Re-organizing a pure ID3v2.3 MP3 that already holds slash-joined
/// `ALBUMARTISTS` and `MusicBrainz Album Artist Id` heals its tags into
/// ID3v2.4 NUL-separated values in a single pass, with zero changes on Pass 2.
#[tokio::test]
async fn organizing_already_slashed_v23_mp3_heals_tags_to_v24() {
    use crate::library_tags::{id3_frames, id3_txxx_values, id3v23_raw, mp3_audio_tail};
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::matching::CreditedArtist;

    let u1 = "20000000-0000-4000-8000-000000000001";
    let u2 = "20000000-0000-4000-8000-000000000002";
    let u3 = "20000000-0000-4000-8000-000000000003";
    let latin1 = |parts: &[&str]| -> Vec<u8> {
        let mut p = vec![0u8];
        p.extend_from_slice(parts.join("\0").as_bytes());
        p
    };

    let managed = ManagedLibrary::start("lib-slashed-v23-heal", |profile| {
        tags_only_profile(profile);
    })
    .await;

    let audio =
        mp3_audio_tail(&std::fs::read(fixtures_dir().join("management_full.mp3")).expect("read"))
            .to_vec();
    let mut raw = id3v23_raw(&[
        ("TIT2", &latin1(&["Arabian Nights"])),
        ("TPE1", &latin1(&["Alan Menken"])),
        ("TALB", &latin1(&["Aladdin"])),
        ("TPE2", &latin1(&["Alan Menken, Howard Ashman & Tim Rice"])),
        ("TRCK", &latin1(&["1/1"])),
        ("TYER", &latin1(&["1992"])),
        (
            "TXXX",
            &latin1(&["ALBUMARTISTS", "Alan Menken/Howard Ashman/Tim Rice"]),
        ),
        (
            "TXXX",
            &latin1(&["MusicBrainz Album Artist Id", &format!("{u1}/{u2}/{u3}")]),
        ),
    ]);
    raw.extend_from_slice(&audio);

    let rel = "slashed/01.mp3".to_owned();
    let dest = managed.music.join(&rel);
    std::fs::create_dir_all(dest.parent().expect("parent")).expect("mkdir");
    std::fs::write(&dest, &raw).expect("slashed v2.3 written");

    let album_artists = vec![
        CreditedArtist {
            id: u1.to_owned(),
            name: "Alan Menken".to_owned(),
            sort_name: None,
            join: ", ".to_owned(),
            disambiguation: None,
        },
        CreditedArtist {
            id: u2.to_owned(),
            name: "Howard Ashman".to_owned(),
            sort_name: None,
            join: " & ".to_owned(),
            disambiguation: None,
        },
        CreditedArtist {
            id: u3.to_owned(),
            name: "Tim Rice".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        },
    ];
    let (album, tracks) = managed
        .index_album(0, std::slice::from_ref(&rel), |release| {
            release.date = Some("1992".to_owned());
            release.artists = album_artists.clone();
            for track in &mut release.tracks {
                track.artists = vec![album_artists[0].clone()];
            }
        })
        .await;

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album], "heal-pass-1")
        .await;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].eligibility,
        Eligibility::Warning,
        "{:?}",
        items[0].facts
    );
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");

    let file = managed.path(&tracks[0]);
    assert_eq!(id3_frames(&file).0, 4);
    assert_eq!(
        id3_txxx_values(&file, "ALBUMARTISTS"),
        vec![
            "Alan Menken".to_owned(),
            "Howard Ashman".to_owned(),
            "Tim Rice".to_owned(),
        ]
    );
    assert_eq!(
        id3_txxx_values(&file, "MusicBrainz Album Artist Id"),
        vec![u1.to_owned(), u2.to_owned(), u3.to_owned()]
    );

    // Pass 2 finds nothing left to change.
    let (_, pass2) = managed
        .preview(SelectionKind::Albums, &[&album], "heal-pass-2")
        .await;
    assert!(
        !pass2[0].diff.tags_changed,
        "pass 2 must have zero tag churn: {:?}",
        pass2[0].diff.field_mutations
    );
}

/// A pure ID3v2.3 MP3 with an EOF ID3v1 trailer and `normalize_tags: true`
/// surfaces the ID3v2.4 upgrade preview warning on multi-valued edits, restores
/// the exact original raw bytes on Undo, and blocks cleanly at preview when a
/// `LINK` frame is present.
#[tokio::test]
async fn organizing_pure_v23_with_trailer_and_normalize_tags_warns_and_refuses_link() {
    use crate::library_tags::{id3_frames, id3_txxx_values, id3v23_raw, mp3_audio_tail};
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::matching::CreditedArtist;

    let u1 = "30000000-0000-4000-8000-000000000001";
    let u2 = "30000000-0000-4000-8000-000000000002";
    let latin1 = |parts: &[&str]| -> Vec<u8> {
        let mut p = vec![0u8];
        p.extend_from_slice(parts.join("\0").as_bytes());
        p
    };

    let managed = ManagedLibrary::start("lib-norm-v23-multi", |profile| {
        tags_only_profile(profile);
        profile.metadata.normalize_tags = true;
    })
    .await;

    let audio =
        mp3_audio_tail(&std::fs::read(fixtures_dir().join("management_full.mp3")).expect("read"))
            .to_vec();
    let mut id3v1 = vec![0u8; 128];
    id3v1[0..3].copy_from_slice(b"TAG");

    let build_v23_with_trailer = |extra_link: bool| -> Vec<u8> {
        let link = b"TIT2https://example.invalid/\0ref".to_vec();
        let mut frames: Vec<(&str, Vec<u8>)> = vec![
            ("TIT2", latin1(&["Track One"])),
            ("TPE1", latin1(&["Artist A & Artist B"])),
            ("TALB", latin1(&["Trailer Album"])),
            ("TPE2", latin1(&["Artist A & Artist B"])),
            ("TRCK", latin1(&["1/1"])),
            ("TYER", latin1(&["2020"])),
        ];
        if extra_link {
            frames.push(("LINK", link));
        }
        let refs: Vec<(&str, &[u8])> = frames.iter().map(|(id, p)| (*id, p.as_slice())).collect();
        let mut bytes = id3v23_raw(&refs);
        bytes.extend_from_slice(&audio);
        bytes.extend_from_slice(&id3v1);
        bytes
    };

    let two_artists = vec![
        CreditedArtist {
            id: u1.to_owned(),
            name: "Artist A".to_owned(),
            sort_name: None,
            join: " & ".to_owned(),
            disambiguation: None,
        },
        CreditedArtist {
            id: u2.to_owned(),
            name: "Artist B".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        },
    ];

    // 1. Clean pure v2.3 + ID3v1 trailer: preview warns about v2.4 upgrade,
    // Apply upgrades to v2.4, and Undo restores exact original raw bytes.
    let original_bytes = build_v23_with_trailer(false);
    let rel1 = "trailer-ok/01.mp3".to_owned();
    let path1 = managed.music.join(&rel1);
    std::fs::create_dir_all(path1.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path1, &original_bytes).expect("written");

    let (album1, tracks1) = managed
        .index_album(0, std::slice::from_ref(&rel1), |release| {
            release.artists = two_artists.clone();
            for track in &mut release.tracks {
                track.artists = two_artists.clone();
            }
        })
        .await;

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album1], "norm-multi-ok")
        .await;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].eligibility,
        Eligibility::Warning,
        "{:?}",
        items[0].facts
    );
    assert!(
        items[0].facts.warnings.iter().any(|w| w
            == "This write saves tags with multiple values, which only ID3v2.4 can keep \
                separate, so the file is saved as ID3v2.4."),
        "{:?}",
        items[0].facts.warnings
    );

    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded", "{:?}", applied.job);
    let file1 = managed.path(&tracks1[0]);
    assert_eq!(id3_frames(&file1).0, 4);
    assert_eq!(
        id3_txxx_values(&file1, "ALBUMARTISTS"),
        vec!["Artist A".to_owned(), "Artist B".to_owned()]
    );

    let management = managed.management();
    let detail = management.detail(&handle.job_id).expect("detail");
    let undo = management
        .undo_preview(
            &handle.job_id,
            detail.job.row_revision,
            "undo-norm",
            "admin",
        )
        .expect("undo preview");
    assert!(
        management_step(&managed.library).await,
        "undo planning runs"
    );
    let undone = management_apply(&managed.library, &undo).await;
    assert_eq!(undone.job.state.as_str(), "succeeded", "{:?}", undone.job);
    assert_eq!(
        std::fs::read(&file1).expect("read restored"),
        original_bytes,
        "Undo must restore exact original v2.3 + ID3v1 trailer bytes"
    );

    // 2. Pure v2.3 + ID3v1 trailer + LINK frame: blocks at preview instead of failing mid-Apply.
    let managed_link = ManagedLibrary::start("lib-norm-v23-multi-link", |profile| {
        tags_only_profile(profile);
        profile.metadata.normalize_tags = true;
    })
    .await;
    let link_bytes = build_v23_with_trailer(true);
    let rel2 = "trailer-link/01.mp3".to_owned();
    let path2 = managed_link.music.join(&rel2);
    std::fs::create_dir_all(path2.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path2, &link_bytes).expect("written");

    let (album2, _) = managed_link
        .index_album(0, std::slice::from_ref(&rel2), |release| {
            release.artists = two_artists.clone();
            for track in &mut release.tracks {
                track.artists = two_artists.clone();
            }
        })
        .await;

    let (_, link_items) = managed_link
        .preview(SelectionKind::Albums, &[&album2], "norm-multi-link")
        .await;
    assert_eq!(link_items.len(), 1);
    assert_eq!(
        link_items[0].eligibility,
        Eligibility::Blocked,
        "{:?}",
        link_items[0].facts
    );
    let reason = link_items[0].reason().expect("blocked reason");
    assert!(reason.message.contains("LINK"), "{reason:?}");
    assert_eq!(
        std::fs::read(&path2).expect("read untouched"),
        link_bytes,
        "blocked LINK file must remain untouched on disk"
    );

    // 3. Mixed ID3v2.3 (existing multi-valued TXXX) + EOF ID3v1 trailer +
    // `normalize_tags: true`: `id3_lands_as_v23` is false, yet preview still
    // warns on the v2.4 upgrade and blocks cleanly when a LINK frame is present.
    let build_mixed_v23_with_trailer = |extra_link: bool| -> Vec<u8> {
        let link = b"TIT2https://example.invalid/\0ref".to_vec();
        let mut frames: Vec<(&str, Vec<u8>)> = vec![
            ("TIT2", latin1(&["Track One"])),
            ("TPE1", latin1(&["Artist A & Artist B"])),
            ("TALB", latin1(&["Trailer Album"])),
            ("TPE2", latin1(&["Artist A & Artist B"])),
            ("TRCK", latin1(&["1/1"])),
            ("TYER", latin1(&["2020"])),
            ("TXXX", latin1(&["ARTISTS", "Artist A", "Artist B"])),
        ];
        if extra_link {
            frames.push(("LINK", link));
        }
        let refs: Vec<(&str, &[u8])> = frames.iter().map(|(id, p)| (*id, p.as_slice())).collect();
        let mut bytes = id3v23_raw(&refs);
        bytes.extend_from_slice(&audio);
        bytes.extend_from_slice(&id3v1);
        bytes
    };

    let managed_mixed = ManagedLibrary::start("lib-norm-mixed-v23-ok", |profile| {
        tags_only_profile(profile);
        profile.metadata.normalize_tags = true;
    })
    .await;
    let mixed_bytes = build_mixed_v23_with_trailer(false);
    let rel3 = "trailer-mixed-ok/01.mp3".to_owned();
    let path3 = managed_mixed.music.join(&rel3);
    std::fs::create_dir_all(path3.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path3, &mixed_bytes).expect("written");
    assert!(
        !droppedneedle_library::tags::save::id3_lands_as_v23(track_file(&path3))
            .expect("mixed v23 check")
    );
    let (album3, tracks3) = managed_mixed
        .index_album(0, std::slice::from_ref(&rel3), |release| {
            release.artists = two_artists.clone();
            for track in &mut release.tracks {
                track.artists = two_artists.clone();
            }
        })
        .await;
    let (mixed_handle, mixed_items) = managed_mixed
        .preview(SelectionKind::Albums, &[&album3], "norm-mixed-ok")
        .await;
    assert_eq!(mixed_items.len(), 1);
    assert_eq!(
        mixed_items[0].eligibility,
        Eligibility::Warning,
        "{:?}",
        mixed_items[0].facts
    );
    assert!(
        mixed_items[0].facts.warnings.iter().any(|w| w
            == "Its ID3v2.3 tag holds tags with multiple values, which only ID3v2.4 can keep \
                separate, so it is saved as ID3v2.4."),
        "{:?}",
        mixed_items[0].facts.warnings
    );
    let mixed_applied = management_apply(&managed_mixed.library, &mixed_handle).await;
    assert_eq!(
        mixed_applied.job.state.as_str(),
        "succeeded",
        "{:?}",
        mixed_applied.job
    );
    assert_eq!(id3_frames(&managed_mixed.path(&tracks3[0])).0, 4);

    let managed_mixed_link = ManagedLibrary::start("lib-norm-mixed-v23-link", |profile| {
        tags_only_profile(profile);
        profile.metadata.normalize_tags = true;
    })
    .await;
    let mixed_link_bytes = build_mixed_v23_with_trailer(true);
    let rel4 = "trailer-mixed-link/01.mp3".to_owned();
    let path4 = managed_mixed_link.music.join(&rel4);
    std::fs::create_dir_all(path4.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path4, &mixed_link_bytes).expect("written");
    let (album4, _) = managed_mixed_link
        .index_album(0, std::slice::from_ref(&rel4), |release| {
            release.artists = two_artists.clone();
            for track in &mut release.tracks {
                track.artists = two_artists.clone();
            }
        })
        .await;
    let (_, mixed_link_items) = managed_mixed_link
        .preview(SelectionKind::Albums, &[&album4], "norm-mixed-link")
        .await;
    assert_eq!(mixed_link_items.len(), 1);
    assert_eq!(
        mixed_link_items[0].eligibility,
        Eligibility::Blocked,
        "{:?}",
        mixed_link_items[0].facts
    );
    let mixed_reason = mixed_link_items[0].reason().expect("blocked reason");
    assert!(mixed_reason.message.contains("LINK"), "{mixed_reason:?}");
    assert_eq!(
        std::fs::read(&path4).expect("read untouched"),
        mixed_link_bytes,
        "blocked mixed-v2.3 LINK file must remain untouched on disk"
    );

    // With Repair tags off, the mixed-v2.3 LINK file is still readable for
    // planning and blocks with the writer's LINK refusal instead of FILE_UNREADABLE.
    managed_mixed_link.edit_settings(|s| {
        s.profiles
            .iter_mut()
            .for_each(|p| p.metadata.normalize_tags = false);
    });
    let (_, off_items) = managed_mixed_link
        .preview(SelectionKind::Albums, &[&album4], "norm-mixed-link-off")
        .await;
    assert_eq!(off_items[0].eligibility, Eligibility::Blocked);
    let off_reason = off_items[0].reason().expect("blocked reason");
    assert_eq!(off_reason.code, "WRITE_FAILED");
    assert!(off_reason.message.contains("LINK"), "{off_reason:?}");
    assert_eq!(
        std::fs::read(&path4).expect("read untouched"),
        mixed_link_bytes,
        "blocked mixed-v2.3 LINK file must remain untouched on disk"
    );
}

/// Edit Tags setting multi-valued `album_artists` and `genre` on a pure ID3v2.3
/// MP3 surfaces the ID3v2.4 upgrade warning at preview, applies cleanly as
/// ID3v2.4, and refuses cleanly at preview on a `LINK` frame.
#[tokio::test]
async fn edit_tags_multi_value_on_pure_v23_warns_applies_and_refuses_link() {
    use crate::library_tags::{
        id3_frames, id3_text_values, id3_txxx_values, id3v23_raw, mp3_audio_tail,
    };
    use droppedneedle_library::management::models::{Eligibility, ManagementError, TagEditMode};
    use droppedneedle_library::management::tag_edit::TagEditRequest;

    let latin1 = |parts: &[&str]| -> Vec<u8> {
        let mut p = vec![0u8];
        p.extend_from_slice(parts.join("\0").as_bytes());
        p
    };
    let managed = ManagedLibrary::start("lib-edit-tags-v23", |profile| {
        tags_only_profile(profile);
    })
    .await;

    let audio =
        mp3_audio_tail(&std::fs::read(fixtures_dir().join("management_full.mp3")).expect("read"))
            .to_vec();

    // 1. Clean pure ID3v2.3 MP3: Edit Tags warns and upgrades to ID3v2.4.
    let mut clean_raw = id3v23_raw(&[
        ("TIT2", &latin1(&["Song One"])),
        ("TPE1", &latin1(&["Solo Artist"])),
        ("TALB", &latin1(&["Edit Album"])),
        ("TPE2", &latin1(&["Solo Artist"])),
        ("TRCK", &latin1(&["1/1"])),
        ("TYER", &latin1(&["2021"])),
    ]);
    clean_raw.extend_from_slice(&audio);
    let rel1 = "edit-ok/01.mp3".to_owned();
    let path1 = managed.music.join(&rel1);
    std::fs::create_dir_all(path1.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path1, &clean_raw).expect("written");
    let (_, tracks1) = managed
        .index_album(0, std::slice::from_ref(&rel1), |_| {})
        .await;

    let management = managed.management();
    let policy = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let edit_handle = tag_edit_preview(
        management
            .submit_tag_edit(
                TagEditRequest {
                    local_track_id: tracks1[0].clone(),
                    mode: TagEditMode::WriteOnce,
                    expected_settings_revision: managed.settings_revision(),
                    expected_policy_revision: policy.clone(),
                    fields: vec![
                        (
                            "album_artists".to_owned(),
                            serde_json::json!(["Alan Menken", "Howard Ashman"]),
                        ),
                        (
                            "genre".to_owned(),
                            serde_json::json!(["Soundtrack", "Musical"]),
                        ),
                    ],
                    idempotency_key: Some("edit-tags-v23-ok".to_owned()),
                },
                false,
                "admin",
            )
            .expect("tag edit preview created"),
    );
    assert!(
        management_step(&managed.library).await,
        "edit planning runs"
    );
    let items = management
        .items(&edit_handle.job_id, -1, 100, &Default::default())
        .expect("items")
        .items;
    assert_eq!(items.len(), 1);
    assert_eq!(
        items[0].eligibility,
        Eligibility::Warning,
        "{:?}",
        items[0].facts
    );
    assert!(
        items[0].facts.warnings.iter().any(|w| w
            == "This write saves tags with multiple values, which only ID3v2.4 can keep \
                separate, so the file is saved as ID3v2.4."),
        "{:?}",
        items[0].facts.warnings
    );

    let applied = management_apply(&managed.library, &edit_handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded", "{:?}", applied.job);
    let file1 = managed.path(&tracks1[0]);
    assert_eq!(id3_frames(&file1).0, 4);
    assert_eq!(
        id3_txxx_values(&file1, "ALBUMARTISTS"),
        vec!["Alan Menken".to_owned(), "Howard Ashman".to_owned()]
    );
    assert_eq!(
        id3_text_values(&file1, "TCON"),
        vec!["Soundtrack".to_owned(), "Musical".to_owned()]
    );

    // 2. Pure ID3v2.3 MP3 with a LINK frame: Edit Tags refuses at preview and
    // refuses direct apply with Conflict, leaving the file untouched.
    let managed_link = ManagedLibrary::start("lib-edit-tags-v23-link", |profile| {
        tags_only_profile(profile);
    })
    .await;
    let link = b"TIT2https://example.invalid/\0ref".to_vec();
    let mut link_raw = id3v23_raw(&[
        ("TIT2", &latin1(&["Song Two"])),
        ("TPE1", &latin1(&["Link Artist"])),
        ("TALB", &latin1(&["Link Album"])),
        ("TPE2", &latin1(&["Link Artist"])),
        ("TRCK", &latin1(&["1/1"])),
        ("TYER", &latin1(&["2021"])),
        ("LINK", &link),
    ]);
    link_raw.extend_from_slice(&audio);
    let rel2 = "edit-link/01.mp3".to_owned();
    let path2 = managed_link.music.join(&rel2);
    std::fs::create_dir_all(path2.parent().expect("parent")).expect("mkdir");
    std::fs::write(&path2, &link_raw).expect("written");
    let (_, tracks2) = managed_link
        .index_album(0, std::slice::from_ref(&rel2), |_| {})
        .await;

    let management_link = managed_link.management();
    let policy_link = managed_link
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let link_preview = management_link
        .submit_tag_edit(
            TagEditRequest {
                local_track_id: tracks2[0].clone(),
                mode: TagEditMode::WriteOnce,
                expected_settings_revision: managed_link.settings_revision(),
                expected_policy_revision: policy_link.clone(),
                fields: vec![(
                    "album_artists".to_owned(),
                    serde_json::json!(["Alan Menken", "Howard Ashman"]),
                )],
                idempotency_key: Some("edit-tags-v23-link-preview".to_owned()),
            },
            false,
            "admin",
        )
        .expect("link preview created");
    assert!(
        management_step(&managed_link.library).await,
        "link planning runs"
    );
    let link_items = management_link
        .items(&link_preview.job_id, -1, 100, &Default::default())
        .expect("items")
        .items;
    assert_eq!(link_items.len(), 1);
    assert_eq!(
        link_items[0].eligibility,
        Eligibility::Blocked,
        "{:?}",
        link_items[0].facts
    );
    assert!(
        link_items[0]
            .reason()
            .expect("blocked reason")
            .message
            .contains("LINK")
    );

    let immediate = management_link.submit_tag_edit(
        TagEditRequest {
            local_track_id: tracks2[0].clone(),
            mode: TagEditMode::WriteOnce,
            expected_settings_revision: managed_link.settings_revision(),
            expected_policy_revision: policy_link,
            fields: vec![(
                "album_artists".to_owned(),
                serde_json::json!(["Alan Menken", "Howard Ashman"]),
            )],
            idempotency_key: Some("edit-tags-v23-link-direct".to_owned()),
        },
        true,
        "admin",
    );
    match immediate {
        Err(ManagementError::Conflict(message)) => {
            assert!(message.contains("LINK"), "{message}");
        }
        other => panic!("expected Conflict naming LINK, got {other:?}"),
    }
    assert_eq!(
        std::fs::read(&path2).expect("read untouched"),
        link_raw,
        "LINK file must stay untouched"
    );
}

fn solid_png(dim: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::new();
    image::RgbImage::from_pixel(dim, dim, image::Rgb(rgb))
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("png");
    out
}

fn write_fixture_at(root: &std::path::Path, rel: &str, bytes: &[u8]) -> std::path::PathBuf {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().expect("p")).expect("mkdir");
    std::fs::write(&p, bytes).expect("write");
    p
}

async fn apply_album_ok(
    managed: &ManagedLibrary,
    album: &str,
    key: &str,
) -> (
    droppedneedle_library::management::models::PreviewHandle,
    Vec<droppedneedle_library::management::models::PlannedItem>,
) {
    use droppedneedle_library::management::models::SelectionKind;
    let (h, items) = managed.preview(SelectionKind::Albums, &[album], key).await;
    assert!(items.iter().all(|it| it.eligibility.writes()), "{items:?}");
    let applied = management_apply(&managed.library, &h).await;
    assert_eq!(applied.job.state.as_str(), "succeeded", "{:?}", applied.job);
    (h, items)
}

/// Repair tags plans damaged files from their repaired bytes across organize,
/// Restore originals, Undo, two-tag MP3s, layout-only restore, mixed-case FLAC,
/// divergent APE-split MP3, unrepairable refusals, and imports.
#[tokio::test(flavor = "multi_thread")]
async fn repair_tags_plans_from_healed_header_for_organize_and_import() {
    use crate::library_tags::{
        comment_block, flac_blocks, flac_from_blocks, id3_syncsafe, id3v23_raw, mp3_audio_tail,
    };
    use droppedneedle_kernel::runtime_config::sections as cfg;
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};
    use droppedneedle_library::management::enrich::{Cover, LyricsFound};
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};
    use droppedneedle_library::tags::save::read_document;
    use droppedneedle_library::tags::{TagField, TrackFile};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let cat = |p: &[&[u8]]| p.concat();
    let front = solid_png(24, [10, 200, 10]);
    let back = solid_png(8, [10, 10, 200]);
    let small = solid_png(8, [200, 10, 10]);
    let f24 = |id: &[u8; 4], p: &[u8]| cat(&[id, &id3_syncsafe(p.len()), &[0, 0], p]);
    let u8f = |id: &[u8; 4], s: &str| f24(id, &cat(&[b"\x03", s.as_bytes()]));
    let txxx = |d: &str, v: &str| f24(b"TXXX", &cat(&[b"\x03", d.as_bytes(), &[0], v.as_bytes()]));
    let apic = |k: u8, d: &str, b: &[u8]| {
        f24(
            b"APIC",
            &cat(&[b"\x00image/png\0", &[k], d.as_bytes(), &[0], b]),
        )
    };
    let wrap =
        |v: u8, fl: u8, b: &[u8]| cat(&[&[b'I', b'D', b'3', v, 0, fl], &id3_syncsafe(b.len()), b]);
    let unsync = |raw: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(raw.len() + 32);
        for (i, &b) in raw.iter().enumerate() {
            out.push(b);
            if b == 0xFF && raw.get(i + 1).copied().is_none_or(|n| n == 0 || n >= 0xE0) {
                out.push(0);
            }
        }
        out
    };
    let texts = |list: &str| -> Vec<u8> {
        list.split(';')
            .flat_map(|kv| {
                let (id, v) = kv.split_once('=').unwrap();
                u8f(id.as_bytes().try_into().unwrap(), v)
            })
            .collect()
    };
    let core = |title: &str, album: &str, trck: &str, pics: bool| -> Vec<u8> {
        let mut out = texts(&format!(
            "TIT2={title};TPE1=Orig Artist;TALB={album};TPE2=Orig Artist;TRCK={trck};TCON=File Genre;TPUB=Orig Label"
        ));
        out.extend(f24(b"USLT", b"\x03eng\0Orig Lyrics"));
        out.extend(txxx("REPLAYGAIN_TRACK_GAIN", "-9.99 dB"));
        out.extend(txxx("REPLAYGAIN_TRACK_PEAK", "0.999999"));
        if pics {
            out.extend(apic(3, "front", &front));
            out.extend(apic(4, "back", &back));
        }
        out
    };
    let mp3_base = std::fs::read(fixtures_dir().join("management_full.mp3")).expect("read mp3");
    let audio = mp3_audio_tail(&mp3_base);
    let um = |t, a, n, pics| wrap(4, 0x80, &unsync(&core(t, a, n, pics)));
    let mp3_unsync = cat(&[&um("Orig Title MP3", "Orig Album", "1/2", true), audio]);
    let pad = vec![0u8; 65552];
    let mp3_huge_pad = cat(&[
        &um("Huge Pad Track", "Huge Pad Album", "1/1", true),
        &pad,
        audio,
    ]);
    let e2 = wrap(
        4,
        0,
        &core("Orig Title Empty", "Two Tag Album", "1/2", true),
    );
    let mp3_empty_first = cat(&[&wrap(2, 0, &[]), &e2, audio]);
    let s1 = um("Orig Title Cover2", "Two Tag Album", "2/2", false);
    let mp3_second_cover = cat(&[&s1, &wrap(4, 0, &apic(3, "front", &front)), audio]);
    let bad_hdr = wrap(4, 0, &[0xFF, 0xFE, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    let mp3_corrupt = cat(&[&bad_hdr, audio]);

    let ape_t1 =
        texts("TIT2=First Title;TPE1=Orig Artist;TALB=Ape Split;TPE2=Orig Artist;TRCK=1/1");
    let (vlen, asize): (u32, u32) = (65536 - 76, 65536 - 32);
    let mut aval = vec![0u8; vlen as usize];
    aval[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    let mut ape = b"APETAGEX".to_vec();
    for w in [2000u32, asize, 1, 0x8000_0000, 0, 0, vlen, 2] {
        ape.extend(w.to_le_bytes());
    }
    ape.extend(cat(&[b"PAD\0", &aval, &[0u8; 32]]));
    let mut t2 = u8f(b"TCON", "Hidden Genre");
    t2.resize(65 * 1024, 0);
    let t1_wrap = wrap(4, 0x80, &unsync(&ape_t1));
    let mp3_ape_split = cat(&[&t1_wrap, &ape, &wrap(4, 0, &t2), audio]);

    let flac_raw = std::fs::read(fixtures_dir().join("management_full.flac")).expect("read flac");
    let (blocks, flac_audio) = flac_blocks(&flac_raw);
    let si = blocks.into_iter().find(|(k, _)| *k == 0).expect("si").1;
    let pic = |k: u32, d: &str, dim: u32, b: &[u8]| {
        let mut p = cat(&[&k.to_be_bytes(), &9u32.to_be_bytes(), b"image/png"]);
        p.extend((d.len() as u32).to_be_bytes());
        p.extend(d.as_bytes());
        for w in [dim, dim, 24, 0, b.len() as u32] {
            p.extend(w.to_be_bytes());
        }
        p.extend(b);
        p
    };
    let vc = |v, list: &str| comment_block(v, &list.split(';').collect::<Vec<_>>());
    let b1 = vc(
        "v1",
        "GENRE=File Genre;LYRICS=Orig Lyrics;LABEL=Orig Label;REPLAYGAIN_TRACK_GAIN=-9.99 dB;REPLAYGAIN_TRACK_PEAK=0.999999",
    );
    let flac_of = |album: &str| {
        let b2 = vc(
            "v2",
            &format!(
                "TITLE=Orig Title FLAC;ARTIST=Orig Artist;ALBUM={album};ALBUMARTIST=Orig Artist;TRACKNUMBER=2"
            ),
        );
        flac_from_blocks(
            &[
                (0, si.clone()),
                (4, b1.clone()),
                (4, b2),
                (6, pic(3, "front", 24, &front)),
                (6, pic(4, "back", 8, &back)),
            ],
            &flac_audio,
        )
    };
    let flac_two = flac_of("Orig Album");
    let mixed = vc(
        "v1",
        "TITLE=Mixed Case;ARTIST=Orig Artist;ALBUM=Mixed Album;ALBUMARTIST=Orig Artist;TRACKNUMBER=1;GENRE=Rock;genre=Alt",
    );
    let flac_mixed_body = flac_from_blocks(&[(0, si.clone()), (4, mixed)], &flac_audio);
    let flac_mixed_id3 = cat(&[&id3v23_raw(&[("TIT2", b"\x00Legacy")]), &flac_mixed_body]);

    let mf = |f: &str, mode| cfg::ManagedField {
        field: f.into(),
        mode,
        ..Default::default()
    };
    let enrich = Arc::new(ScriptedEnrichment {
        lyrics: Some(LyricsFound {
            plain: Some("Fetched Lyrics".into()),
            synced: None,
        }),
        cover: Some(Cover {
            bytes: small.clone(),
            mime: "image/png".into(),
        }),
        ..Default::default()
    });
    let managed = ManagedLibrary::scripted(
        "repair-tags-healed",
        |p| {
            p.metadata.enabled = true;
            p.metadata.normalize_tags = true;
            p.metadata.relationships.enabled = false;
            p.metadata.fields = vec![
                mf("title", cfg::FieldMode::FillMissing),
                mf("label", cfg::FieldMode::Merge),
                mf("date", cfg::FieldMode::Replace),
            ];
            (p.genres.enabled, p.genres.mode) = (true, cfg::GenreMode::FillMissing);
            p.genres.sources = vec![cfg::GenreSource::Musicbrainz];
            p.enrichment.lyrics.enabled = true;
            (
                p.enrichment.lyrics.write_plain,
                p.enrichment.lyrics.write_synced,
            ) = (true, false);
            p.enrichment.lyrics.preserve_existing = true;
            p.enrichment.replaygain.enabled = true;
            p.enrichment.replaygain.mode = cfg::ReplayGainMode::FillMissing;
            p.enrichment.replaygain.album_aware = false;
            p.artwork.embedded_enabled = true;
            p.artwork.never_replace_with_smaller = true;
            p.artwork.external_enabled = false;
            (p.organization.move_enabled, p.organization.rename_enabled) = (false, true);
        },
        enrich,
    )
    .await;
    let doc_at = |p: &std::path::Path| read_document(TrackFile::new(&managed.music, p)).expect("d");
    let canonical = |r: &mut droppedneedle_library::matching::Release| {
        (r.labels, r.date) = (vec!["Canonical Label".into()], Some("2022".into()));
        r.genres = vec![droppedneedle_library::matching::Genre {
            name: "Rock".into(),
            count: Some(5),
        }];
        for (i, tr) in r.tracks.iter_mut().enumerate() {
            (tr.id, tr.title) = (
                format!("{}-rt-{i}", r.id),
                format!("Canonical {}", tr.title),
            );
        }
    };

    // 1. Organize + Apply + Restore originals preview + Undo on unsync MP3 + two-block FLAC.
    let rg_pow = (100.0 * 10f64.powf((-23.0 + 0.691) / 10.0)).to_le_bytes();
    let rg_blocks = cat(&[b"\x01\x2f", &100u32.to_le_bytes(), &rg_pow]);
    let rels = ["org/01.mp3".to_owned(), "org/02.flac".to_owned()];
    let disks = [
        write_fixture_at(&managed.music, &rels[0], &mp3_unsync),
        write_fixture_at(&managed.music, &rels[1], &flac_two),
    ];
    let (album, tracks) = managed.index_album(0, &rels, canonical).await;
    for tid in &tracks {
        managed.db().execute("INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version) SELECT id, stat_revision, 'measured', 0.25, ?2, 1000, 2 FROM local_tracks WHERE id = ?1", rusqlite::params![tid, rg_blocks]).expect("seed loudness");
    }
    let (h, _) = apply_album_ok(&managed, &album, "p-both").await;
    for (tid, want) in tracks.iter().zip(["Orig Title MP3", "Orig Title FLAC"]) {
        let after_path = managed.path(tid);
        assert!(after_path.to_string_lossy().contains(want));
        let after = doc_at(&after_path);
        let val = |f| after.values.get(&f).cloned().unwrap_or_default();
        assert_eq!(val(TagField::Title), [want]);
        assert_eq!(val(TagField::Genre), ["File Genre"]);
        assert_eq!(val(TagField::Label), ["Orig Label", "Canonical Label"]);
        assert_eq!(val(TagField::Lyrics), ["Orig Lyrics"]);
        assert_eq!(val(TagField::ReplayGainTrackGain), ["-9.99 dB"]);
        assert_eq!(after.pictures.len(), 2);
        assert_eq!(
            (&after.pictures[0].data, &after.pictures[1].data),
            (&front, &back)
        );
    }
    let rprev = managed.restore_preview(&[&album], "r-both").await;
    assert_eq!(rprev.len(), 2);
    for item in &rprev {
        let muts = &item.diff.field_mutations;
        let lbl = muts.iter().find(|m| m.name == "label").expect("label");
        assert_eq!(lbl.after, serde_json::json!("Orig Label"));
        assert!(
            muts.iter()
                .all(|m| !(m.name == "genre" && m.after.is_null()))
        );
    }
    managed.undo_run(&h.job_id, "u-both").await;
    assert_eq!(std::fs::read(&disks[0]).expect("mp3"), mp3_unsync);
    assert_eq!(std::fs::read(&disks[1]).expect("flac"), flac_two);
    rescan(&managed.library).await;
    managed.library.identification.identify_tick().await;

    // 2. Empty first tag before second tag + first tag without cover and second tag with cover.
    let two_rels = ["two/01.mp3".to_owned(), "two/02.mp3".to_owned()];
    write_fixture_at(&managed.music, &two_rels[0], &mp3_empty_first);
    write_fixture_at(&managed.music, &two_rels[1], &mp3_second_cover);
    let (two_album, two_tracks) = managed.index_album(1, &two_rels, canonical).await;
    apply_album_ok(&managed, &two_album, "p-two").await;
    for (tid, want, npics) in [
        (&two_tracks[0], "Orig Title Empty", 2),
        (&two_tracks[1], "Orig Title Cover2", 1),
    ] {
        let d = doc_at(&managed.path(tid));
        assert_eq!(d.values.get(&TagField::Title), Some(&vec![want.into()]));
        assert_eq!(
            d.values.get(&TagField::Genre),
            Some(&vec!["File Genre".into()])
        );
        assert_eq!((d.pictures.len(), &d.pictures[0].data), (npics, &front));
    }

    // 3. Unhealable MP3 and >64 KiB padding MP3 are blocked in preview and untouched on disk.
    for (idx, rel, bytes) in [
        (2u32, "bad/corrupt.mp3", &mp3_corrupt),
        (3u32, "bad/huge_pad.mp3", &mp3_huge_pad),
    ] {
        let disk = write_fixture_at(&managed.music, rel, bytes);
        rescan(&managed.library).await;
        managed.db().execute("UPDATE local_tracks SET title='Bad Track', artist_name='Bad Artist', album_title=?2, track_number=1, disc_number=1 WHERE relative_path=?1", rusqlite::params![rel, format!("Bad Album {idx}")]).expect("seed");
        let (bad_album, _) = managed.index_album(idx, &[rel.to_owned()], |_| {}).await;
        let (_, bad) = managed
            .preview(
                SelectionKind::Albums,
                &[&bad_album],
                &format!("p-bad-{idx}"),
            )
            .await;
        assert_eq!(bad[0].eligibility, Eligibility::Blocked);
        assert_eq!(bad[0].reason().expect("reason").code, "FILE_UNREADABLE");
        assert_eq!(std::fs::read(&disk).expect("untouched"), *bytes);
    }

    // 4. Layout-only repair restores exact original bytes; second restore is a no-op.
    managed.edit_settings(|s| {
        for p in &mut s.profiles {
            p.metadata.fields = vec![mf("title", cfg::FieldMode::FillMissing)];
            (
                p.genres.enabled,
                p.enrichment.lyrics.enabled,
                p.enrichment.replaygain.enabled,
            ) = (false, false, false);
            (
                p.artwork.embedded_enabled,
                p.artwork.external_enabled,
                p.organization.rename_enabled,
            ) = (false, false, false);
        }
    });
    let l_mp3 = cat(&[&um("Orig Title MP3", "Layout Album", "1/2", true), audio]);
    let l_flac = flac_of("Layout Album");
    let lrels = ["layout/01.mp3".to_owned(), "layout/02.flac".to_owned()];
    let ldisks = [
        write_fixture_at(&managed.music, &lrels[0], &l_mp3),
        write_fixture_at(&managed.music, &lrels[1], &l_flac),
    ];
    let (lalbum, _) = managed.index_album(4, &lrels, |_| {}).await;
    let (_, litems) = apply_album_ok(&managed, &lalbum, "p-layout").await;
    assert!(litems.iter().all(|it| it.diff.field_mutations.is_empty()));
    assert_ne!(std::fs::read(&ldisks[0]).expect("mp3"), l_mp3);
    assert_ne!(std::fs::read(&ldisks[1]).expect("flac"), l_flac);
    managed.restore_album(&lalbum, "r-layout-1").await;
    assert_eq!(std::fs::read(&ldisks[0]).expect("mp3"), l_mp3);
    assert_eq!(std::fs::read(&ldisks[1]).expect("flac"), l_flac);
    let r2 = managed.restore_preview(&[&lalbum], "r-layout-2").await;
    assert_eq!(r2.len(), 2);
    assert!(
        r2.iter()
            .all(|it| !it.diff.changes_anything() && it.desired.plan.is_none())
    );
    rescan(&managed.library).await;
    managed.library.identification.identify_tick().await;

    // 5. Leading-ID3 FLAC with mixed-case keys (GENRE, genre): no-edit repairs; edit blocks.
    let frel = "mixed/01.flac".to_owned();
    let fdisk = write_fixture_at(&managed.music, &frel, &flac_mixed_id3);
    let (falbum, _) = managed
        .index_album(5, std::slice::from_ref(&frel), |r| {
            r.tracks[0].title = "Canonical Title".into();
        })
        .await;
    let (fh, _) = apply_album_ok(&managed, &falbum, "p-mixed-no-edit").await;
    assert_eq!(std::fs::read(&fdisk).expect("healed"), flac_mixed_body);
    managed.undo_run(&fh.job_id, "u-mixed").await;
    assert_eq!(std::fs::read(&fdisk).expect("undone"), flac_mixed_id3);
    managed.edit_settings(|s| {
        s.profiles
            .iter_mut()
            .for_each(|p| p.metadata.fields = vec![mf("title", cfg::FieldMode::Replace)]);
    });
    let (_, fitems) = managed
        .preview(SelectionKind::Albums, &[&falbum], "p-mixed-edit")
        .await;
    assert_eq!(fitems[0].eligibility, Eligibility::Blocked);
    let freason = fitems[0].reason().expect("reason");
    assert_eq!(freason.code, "WRITE_FAILED");
    assert!(freason.message.contains("GENRE"), "{freason:?}");
    assert_eq!(std::fs::read(&fdisk).expect("untouched"), flac_mixed_id3);
    rescan(&managed.library).await;
    managed.library.identification.identify_tick().await;

    // 6. Damaged ID3 + 64 KiB APE + second ID3 (> 64 KiB): refused in preview or run, untouched.
    managed.edit_settings(|s| {
        for p in &mut s.profiles {
            p.metadata.fields = vec![mf("title", cfg::FieldMode::FillMissing)];
            p.genres.enabled = true;
        }
    });
    let arel = ["ape-split/01.mp3".to_owned()];
    let adisk = write_fixture_at(&managed.music, &arel[0], &mp3_ape_split);
    let (aalbum, _) = managed.index_album(6, &arel, canonical).await;
    let (ah, aitems) = managed
        .preview(SelectionKind::Albums, &[&aalbum], "p-ape")
        .await;
    if aitems[0].eligibility.writes() {
        let applied = management_apply(&managed.library, &ah).await;
        assert_ne!(applied.job.state.as_str(), "succeeded");
    }
    assert_eq!(std::fs::read(&adisk).expect("untouched"), mp3_ape_split);

    // 7. Already-original unsync file at renamed path + generated cover still restores path and cover.
    managed.edit_settings(|s| {
        for p in &mut s.profiles {
            p.genres.enabled = false;
            p.artwork.external_enabled = true;
            p.organization.rename_enabled = true;
        }
    });
    let m_mp3 = cat(&[&um("Orig Title MP3", "Moved Album", "1/1", true), audio]);
    let mrel = ["moved/01.mp3".to_owned()];
    let orig_disk = write_fixture_at(&managed.music, &mrel[0], &m_mp3);
    let (malbum, mtracks) = managed.index_album(7, &mrel, |_| {}).await;
    apply_album_ok(&managed, &malbum, "p-move").await;
    let renamed = managed.path(&mtracks[0]);
    let cover_path = renamed.parent().expect("dir").join("cover.png");
    assert!(renamed != orig_disk && cover_path.exists());
    std::fs::write(&renamed, &m_mp3).expect("restore orig bytes at renamed path");
    managed.restore_album(&malbum, "r-moved-orig").await;
    assert_eq!(std::fs::read(&orig_disk).expect("restored"), m_mp3);
    assert!(!renamed.exists() && !cover_path.exists());

    // 8. Single-pass download import of unsynchronised MP3 keeps its genre under FillMissing.
    managed.edit_settings(|s| {
        for p in &mut s.profiles {
            (p.genres.enabled, p.artwork.external_enabled) = (true, false);
        }
    });
    managed.activate().await;
    managed.edit_settings(|s| {
        s.root_assignments.iter_mut().for_each(|a| {
            if a.root_id == "music" {
                a.automatic_acquisitions = true;
            }
        });
    });
    let mut rel = managed
        .library
        .identify_store
        .release(REL_1, None)
        .unwrap()
        .expect("rel");
    (rel.id, rel.release_group_id, rel.title) = (REL_1.into(), REL_2.into(), "Imported".into());
    rel.tracks.truncate(1);
    let src = write_fixture_at(&managed.scratch, "dl-unsync/01.mp3", &mp3_unsync);
    let imports = managed.library.imports.clone();
    let req = DownloadImport {
        task_id: "task-unsync".into(),
        origin: ImportOrigin::Download,
        staging: None,
        release: rel,
        files: vec![ImportSource {
            path: src,
            track: 0,
            replaces: vec![],
            set_aside: false,
        }],
        extras: vec![],
        actor: None,
        holders: Vec::new(),
        require_tag_write: false,
    };
    let receipt = tokio::task::spawn_blocking(move || imports.import_download_joined(&req, None))
        .await
        .unwrap()
        .expect("import");
    assert_eq!(
        doc_at(&receipt.paths[0]).values.get(&TagField::Genre),
        Some(&vec!["File Genre".into()])
    );
}

/// Undo and Restore originals on a file with a raw-header restore plan ignore
/// the live before-state, so an opaque field or tab-MIME picture never blocks
/// restoring the exact original bytes.
#[tokio::test]
async fn raw_header_undo_and_restore_ignore_unreadable_live_tags() {
    use crate::library_tags::{id3v23_raw, mp3_audio_tail};

    let cat = |parts: &[&[u8]]| parts.concat();
    let audio =
        mp3_audio_tail(&std::fs::read(fixtures_dir().join("management_full.mp3")).expect("read"))
            .to_vec();
    let mut id3v1 = vec![0u8; 128];
    id3v1[..3].copy_from_slice(b"TAG");
    let png = solid_png(8, [10, 200, 10]);
    let build = |title: &str, comms: &[&str], mime: &str, trailer: &[u8]| {
        let mut owned: Vec<(&str, Vec<u8>)> = [
            ("TIT2", title),
            ("TPE1", "Orig Artist"),
            ("TALB", "Orig Album"),
            ("TPE2", "Orig Artist"),
            ("TRCK", "1/1"),
        ]
        .into_iter()
        .map(|(id, s)| (id, cat(&[b"\x00", s.as_bytes()])))
        .collect();
        let apic = cat(&[b"\x00", mime.as_bytes(), b"\x00\x03front\x00", &png]);
        owned.push(("APIC", apic));
        for c in comms {
            owned.push(("COMM", cat(&[b"\x00eng\x00", c.as_bytes()])));
        }
        let refs: Vec<(&str, &[u8])> = owned.iter().map(|(id, p)| (*id, p.as_slice())).collect();
        cat(&[&id3v23_raw(&refs), &audio, trailer])
    };
    let orig = build("Orig Title", &["Orig Comment"], "image/png", &id3v1);
    let tab_mime = build("Edited Title", &["Orig Comment"], "image/png\t", &[]);
    let opaque = build("Edited Title", &["One", "Two"], "image/png", &[]);

    let managed = ManagedLibrary::start("raw-header-restore-unreadable-live", |p| {
        (
            p.metadata.enabled,
            p.metadata.normalize_tags,
            p.genres.enabled,
        ) = (true, true, false);
        (p.artwork.embedded_enabled, p.artwork.external_enabled) = (false, false);
        (p.organization.move_enabled, p.organization.rename_enabled) = (false, false);
    })
    .await;
    let rel = ["restore-live/01.mp3".to_owned()];
    let disk = write_fixture_at(&managed.music, &rel[0], &orig);
    let (album, tracks) = managed
        .index_album(0, &rel, |r| r.tracks[0].title = "Canonical Title".into())
        .await;

    // 1. Restore originals (`publish_plans`) with a tab in the live picture's MIME type.
    apply_album_ok(&managed, &album, "repair-1").await;
    std::fs::write(&disk, &tab_mime).expect("tab mime");
    managed.restore_album(&album, "restore-tab-mime").await;
    assert_eq!(std::fs::read(&disk).expect("read"), orig);

    // 2. Direct `baseline_restore` with an opaque live field (two `COMM` frames).
    apply_album_ok(&managed, &album, "repair-2").await;
    std::fs::write(&disk, &opaque).expect("opaque comm");
    let (svc, ids) = (managed.library.publishing.clone(), tracks.clone());
    tokio::task::spawn_blocking(move || svc.baseline_restore(&ids))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(&disk).expect("read"), orig);

    // 3. Direct `undo_bundle` when the repaired file holds an opaque `COMM` field.
    apply_album_ok(&managed, &album, "repair-3").await;
    let bid: String = managed.db().query_row("SELECT bundle_id FROM library_publish_snapshots WHERE track_id = ?1 ORDER BY rowid DESC LIMIT 1", [&tracks[0]], |r| r.get(0)).expect("bid");
    std::fs::write(&disk, &opaque).expect("opaque comm undo");
    let sha = file_sha256(&disk);
    let q = "UPDATE library_publish_journal SET staged_sha256 = ?1 WHERE bundle_id = ?2";
    managed
        .db()
        .execute(q, rusqlite::params![sha, bid])
        .expect("sync sha");
    let svc = managed.library.publishing.clone();
    tokio::task::spawn_blocking(move || svc.undo_bundle(&bid, None))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(std::fs::read(&disk).expect("read"), orig);
}

/// Single-pass adoption of a FLAC carrying a leading ID3v2 prefix with
/// `normalize_tags: true`, tag writes, and embedded cover art prepares
/// `planned_before` via `prepare_document_for_write`, heals the container,
/// embeds cover art, and skips undo snapshot persistence for adoptions.
#[tokio::test]
async fn single_pass_adopt_normalize_tags_verifies_planned_before_and_skips_snapshots() {
    use droppedneedle_kernel::runtime_config::sections::LibraryManagementRootAssignment;
    use droppedneedle_library::import::{DownloadImport, ImportOrigin, ImportSource};
    use droppedneedle_library::management::activation::{
        ActivationConfirm, ActivationPreflightProof, ActivationPreflightRequest,
    };
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::matching::model::ReleaseRelations;
    use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseTrack};
    use droppedneedle_library::tags::{self, TagField};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let mut cover_png = Vec::new();
    let img = image::RgbImage::from_pixel(4, 4, image::Rgb([40, 180, 90]));
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut cover_png),
            image::ImageFormat::Png,
        )
        .expect("encode cover png");

    let scripted = Arc::new(ScriptedEnrichment {
        cover: Some(Cover {
            bytes: cover_png.clone(),
            mime: "image/png".to_owned(),
        }),
        ..ScriptedEnrichment::default()
    });
    *scripted.relations.lock().expect("relations") = Some(ReleaseRelations::default());

    let managed = ManagedLibrary::scripted(
        "lib-adopt-norm-single-pass",
        |profile| {
            profile.metadata.enabled = true;
            profile.metadata.normalize_tags = true;
            profile.genres.enabled = false;
            profile.enrichment.lyrics.enabled = false;
            profile.enrichment.replaygain.enabled = false;
            profile.artwork.embedded_enabled = true;
            profile.artwork.external_enabled = false;
            profile.organization.move_enabled = true;
            profile.organization.rename_enabled = true;
        },
        scripted,
    )
    .await;

    let current = managed
        .library
        .management_settings
        .get_settings()
        .expect("get settings");
    let mut proposed = current.settings.clone();
    proposed.root_assignments.retain(|a| a.root_id != "music");
    proposed
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music".to_owned(),
            enabled: true,
            profile_id: Some(lm::PICARD_ORGANIZER_PROFILE_ID.to_owned()),
            automatic_scan_discovered: false,
            automatic_acquisitions: true,
            automatic_drop_imports: true,
            ..LibraryManagementRootAssignment::default()
        });
    let policy_rev = managed
        .library
        .core
        .policy_revision()
        .expect("policy revision");
    let management = managed.management();
    let preflight = tokio::task::spawn_blocking({
        let management = management.clone();
        let proposed = proposed.clone();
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
    .expect("preflight succeeds");
    management
        .confirm_activation(
            ActivationConfirm {
                settings: proposed,
                proofs: Vec::new(),
                preflight_proofs: vec![ActivationPreflightProof {
                    root_id: preflight.root_id,
                    preflight_token: preflight.preflight_token,
                    proposed_settings_revision: preflight.proposed_settings_revision,
                    profile_revision: preflight.profile_revision,
                    naming_revision: preflight.naming_revision,
                    root_policy_revision: preflight.root_policy_revision,
                    expires_at: Some(preflight.expires_at),
                }],
                expected_settings_revision: current.settings_revision,
                confirmation: true,
                organize_existing: false,
            },
            "admin",
        )
        .expect("confirm activation");

    // Prepend a leading ID3v2.3 prefix to a FLAC so single-pass sets `normalize_tags: true`.
    let flac_bytes = std::fs::read(fixtures_dir().join("flac_full_01.flac")).expect("read flac");
    let frame_body = b"\x00Legacy";
    let frame_len = frame_body.len() as u32;
    let tag_size = 10 + frame_len;
    let mut prefixed = Vec::with_capacity(10 + tag_size as usize + flac_bytes.len());
    prefixed.extend_from_slice(b"ID3\x03\x00\x00");
    prefixed.push(((tag_size >> 21) & 0x7f) as u8);
    prefixed.push(((tag_size >> 14) & 0x7f) as u8);
    prefixed.push(((tag_size >> 7) & 0x7f) as u8);
    prefixed.push((tag_size & 0x7f) as u8);
    prefixed.extend_from_slice(b"TIT2");
    prefixed.extend_from_slice(&frame_len.to_be_bytes());
    prefixed.extend_from_slice(&[0, 0]);
    prefixed.extend_from_slice(frame_body);
    prefixed.extend_from_slice(&flac_bytes);

    let src_dir = managed.scratch.join("incoming-adopt-norm");
    std::fs::create_dir_all(&src_dir).expect("mkdir");
    let src_audio = src_dir.join("01.flac");
    std::fs::write(&src_audio, &prefixed).expect("write prefixed flac");

    let release = Release {
        id: "rel-adopt-norm-1".to_owned(),
        release_group_id: "rg-adopt-norm-1".to_owned(),
        title: "Healed Single Pass Album".to_owned(),
        artists: vec![CreditedArtist {
            id: "art-adopt-norm-1".to_owned(),
            name: "Healed Artist".to_owned(),
            sort_name: Some("Artist, Healed".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2025".to_owned()),
        tracks: vec![ReleaseTrack {
            id: "rt-adopt-norm-1".to_owned(),
            recording_id: "rec-adopt-norm-1".to_owned(),
            title: "Healed Track".to_owned(),
            disc: 1,
            position: 1,
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };

    let imported = tokio::task::spawn_blocking({
        let imports = managed.library.imports.clone();
        move || {
            imports.import_with_sidecars(
                &DownloadImport {
                    task_id: "task-adopt-norm-1".to_owned(),
                    origin: ImportOrigin::Download,
                    staging: None,
                    release,
                    files: vec![ImportSource {
                        path: src_audio,
                        track: 0,
                        replaces: Vec::new(),
                        set_aside: false,
                    }],
                    extras: Vec::new(),
                    actor: Some("non-existent-actor".to_owned()),
                    holders: Vec::new(),
                    require_tag_write: false,
                },
                None,
                &|path| std::fs::File::open(path),
                &[],
            )
        }
    })
    .await
    .expect("spawn_blocking import")
    .expect("single-pass adopt with normalize_tags + cover art succeeds");

    let landed_bytes = std::fs::read(&imported.paths[0]).expect("read landed file");
    assert!(
        landed_bytes.starts_with(b"fLaC"),
        "leading ID3v2 prefix must be healed on single-pass adopt"
    );
    let landed_doc = tags::read_document(track_file(&imported.paths[0])).expect("read landed doc");
    assert_eq!(
        landed_doc.values.get(&TagField::Title),
        Some(&vec!["Healed Track".to_owned()])
    );
    assert!(
        !landed_doc.pictures.is_empty(),
        "embedded cover art must land during single-pass adopt with normalize_tags"
    );
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_publish_snapshots"),
        0,
        "adoptions must skip undo snapshot persistence"
    );
}
