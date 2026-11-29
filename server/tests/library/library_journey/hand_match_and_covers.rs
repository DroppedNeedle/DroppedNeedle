use super::helpers::*;

// ---------------------------------------------------------------------------
// A file a scan adds to an album with an edition is placed by its own ids.
// ---------------------------------------------------------------------------

/// An album whose edition a person chose, in a folder managed
/// automatically, that the app never wrote: every file retagged to a new
/// album name with its MusicBrainz ids kept, and renamed. At that scan's
/// end, with no identification, each new file is on its old file's track
/// as the person's, the album is left unmanaged, and the play, star and
/// playlist entry are on the new files. The worker writes nothing, and a
/// second scan changes nothing.
#[tokio::test]
async fn a_chosen_edition_retagged_with_its_ids_is_placed_and_left_to_the_person() {
    let managed = ManagedLibrary::start("lib-place-retag-kept-ids", |_| {}).await;
    let (album, old) = managed.chosen_with_ids("chosen", 2).await;
    managed.activate().await;
    let db = managed.db();
    db.execute_batch(&format!(
        "INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
         track_name, artist_name, played_at) VALUES ('p1', 'admin', '{o1}', '{album}', \
         'One', 'A', 1767225600000); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('admin', 'track', '{o1}', 1); \
         INSERT INTO catalog_playlists (id, name, created_at, updated_at) VALUES ('list', 'List', 0, 0); \
         INSERT INTO catalog_playlist_tracks (id, playlist_id, position, track_name, artist_name, \
         album_name, album_id, track_source_id, library_file_id, source_type, created_at) \
         VALUES ('entry', 'list', 0, 'Two', 'A', 'Chosen', '{album}', '{o2}', '{o2}', \
         'local', 0);",
        o1 = old[0],
        o2 = old[1],
    ))
    .expect("people made things");
    let chosen = choice_row(&db, &album);

    let files = managed.retag_keeping_ids(&old).await;
    let new: Vec<String> = files.iter().map(|file| managed.row_at(file)).collect();
    for (index, track) in new.iter().enumerate() {
        assert!(!old.contains(track), "a new track row");
        assert_eq!(managed.album_of(track), album);
        let n = index as i64 + 1;
        assert_eq!(
            placed(&db, track),
            (
                Some(CHOSEN_REL.to_owned()),
                Some(format!("rt-{n}")),
                Some("manual".to_owned()),
                Some(1),
                Some(n)
            ),
            "placed at the scan's end"
        );
    }
    assert_eq!(choice_row(&db, &album), chosen, "the match is as it was");
    assert_eq!(managed.mark(&album).as_deref(), Some("retag_followed"));
    assert_eq!(holdings(&db, &new[0])[..2], [1, 1], "play and star");
    assert_eq!(holdings(&db, &new[1])[2], 1, "playlist entry");
    assert_eq!(continuations(&db), 1);

    let bytes: Vec<String> = files.iter().map(|file| file_sha256(file)).collect();
    managed.look(&album).await;
    assert_eq!(managed.mark(&album).as_deref(), Some("retag_followed"));
    let after: Vec<String> = files.iter().map(|file| file_sha256(file)).collect();
    assert_eq!(after, bytes, "nothing written");

    let actions = managed.count("SELECT COUNT(*) FROM library_catalog_actions");
    let revisions: Vec<i64> = new.iter().map(|track| placement(&db, track).2).collect();
    rescan(&managed.library).await;
    assert_eq!(
        managed.count("SELECT COUNT(*) FROM library_catalog_actions"),
        actions
    );
    let again: Vec<i64> = new.iter().map(|track| placement(&db, track).2).collect();
    assert_eq!(again, revisions, "placed once");
}

/// The same retag in a folder whose automatic management is off: the
/// album is marked at the scan's end, so a preview of it and another
/// album leaves it alone, and a preview of the album itself plans it with
/// the warning.
#[tokio::test]
async fn a_retag_placed_where_management_is_by_hand_is_left_out_of_wide_previews() {
    use droppedneedle_library::management::models::{Eligibility, SelectionKind};

    let managed = ManagedLibrary::start("lib-place-retag-by-hand", |_| {}).await;
    let (other, _) = managed.add_album("other", 1).await;
    let (album, old) = managed.chosen_with_ids("chosen", 2).await;
    managed.activate().await;
    managed.set_automatic(false, false);
    let files = managed.retag_keeping_ids(&old).await;
    assert_eq!(managed.mark(&album).as_deref(), Some("retag_followed"));
    let bytes: Vec<String> = files.iter().map(|file| file_sha256(file)).collect();

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album, &other], "both")
        .await;
    assert_eq!(items.len(), 3, "a file each");
    for item in &items {
        if item.album_id == album {
            assert_eq!(item.eligibility, Eligibility::Blocked);
            assert_eq!(item.reason().expect("a reason").code, "TAKEN_OVER");
        } else {
            assert_eq!(item.album_id, other);
            assert!(item.eligibility.writes(), "{:?}", item.facts);
        }
    }
    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "own")
        .await;
    assert_eq!(items.len(), 2);
    for item in &items {
        assert!(item.eligibility.writes(), "{:?}", item.facts);
        assert!(
            item.facts
                .warnings
                .iter()
                .any(|warning| warning.contains("Applying this preview overwrites those changes")),
            "{:?}",
            item.facts.warnings
        );
    }
    let after: Vec<String> = files.iter().map(|file| file_sha256(file)).collect();
    assert_eq!(after, bytes, "nothing written");
}

/// A second copy of a track beside its original is placed on the track once
/// the original is deleted, with its star, and nothing moves while both are
/// there. On a person's edition the copy is the person's, the original's id
/// opens it and the album is not left unmanaged; on the app's edition it is
/// the app's own, revisable.
#[tokio::test]
async fn a_copy_takes_the_place_of_a_deleted_original() {
    use droppedneedle_library::tags::save_tags;

    let case = "chosen edition";
    let managed = ManagedLibrary::start("lib-place-copy-chosen", |_| {}).await;
    let (album, tracks) = managed.chosen_with_ids("chosen", 2).await;
    managed.activate().await;
    let db = managed.db();
    let original = &tracks[1];
    std::fs::copy(
        managed.path(original),
        managed.music.join("chosen/02 copy.flac"),
    )
    .expect("copied");
    rescan(&managed.library).await;
    let copy = indexed_at(&managed.library, "chosen/02 copy.flac");
    assert_eq!(managed.album_of(&copy), album, "{case}");
    db.execute_batch(&format!(
        "INSERT INTO local_track_external_identities (local_track_id, provider, \
         recording_mbid, decision_source, selected_at) VALUES \
         ('{copy}', 'musicbrainz', 'rec-2', 'manual', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('admin', 'track', '{original}', 1);"
    ))
    .expect("left over with its recording");
    rescan(&managed.library).await;
    assert_eq!(
        placed(&db, &copy).1,
        None,
        "{case}: both there: nothing placed"
    );
    assert_eq!(holdings(&db, original)[1], 1, "{case}: nothing moves");
    assert_eq!(managed.mark(&album), None, "{case}");

    std::fs::remove_file(managed.path(original)).expect("original deleted");
    rescan(&managed.library).await;
    assert_eq!(
        placed(&db, &copy),
        (
            Some(CHOSEN_REL.to_owned()),
            Some("rt-2".to_owned()),
            Some("manual".to_owned()),
            Some(1),
            Some(2)
        ),
        "{case}"
    );
    assert_eq!(holdings(&db, &copy)[1], 1, "{case}");
    assert_eq!(holdings(&db, original)[1], 0, "{case}");
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM local_track_aliases WHERE alias = '{original}' \
             AND local_track_id = '{copy}'"
        )),
        1,
        "{case}: the original's id opens the copy"
    );
    assert_eq!(
        managed.mark(&album),
        None,
        "{case}: a finished scan saw both"
    );
    let runs = managed.automatic_runs().len();
    managed.look(&album).await;
    assert_eq!(managed.mark(&album), None, "{case}");
    let after = managed.automatic_runs();
    assert!(after.len() > runs, "{case}: the worker plans the album");
    assert_eq!(
        after.last().map(|run| run.0.as_str()),
        Some("succeeded"),
        "{case}"
    );

    let case = "automatic edition";
    let (scratch, library, music) = bare_library("lib-place-copy-automatic").await;
    for n in 1..=3 {
        let file = plant(&music, &format!("album/{n:02}.flac"), "flac_full_02.flac");
        save_tags(&file, &chosen_ids(n)).expect("ids written");
    }
    add_music_root(&library, &music).await;
    let old: Vec<String> = (1..=3)
        .map(|n| indexed_at(&library, &format!("album/{n:02}.flac")))
        .collect();
    let album = library
        .scan_store
        .album_for_track(&old[0])
        .unwrap()
        .expect("album");
    let db = scratch_db(&scratch);
    let mut recall = fitting_release(&library, &album);
    recall.releases[0].id = CHOSEN_REL.to_owned();
    scratch.identify.set_recall(recall);
    while library.identification.identify_tick().await > 0 {}
    let release_track = placement(&db, &old[1]).1.expect("original mapped");
    std::fs::copy(
        music.join("album/02.flac"),
        music.join("album/02 copy.flac"),
    )
    .expect("copied");
    rescan(&library).await;
    let copy = indexed_at(&library, "album/02 copy.flac");
    assert_eq!(
        library
            .scan_store
            .album_for_track(&copy)
            .unwrap()
            .as_deref(),
        Some(album.as_str()),
        "{case}"
    );
    db.execute_batch(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('listener', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'track', '{}', 1);",
        old[1]
    ))
    .expect("starred");
    rescan(&library).await;
    assert_eq!(
        placed(&db, &copy).1,
        None,
        "{case}: both there: nothing placed"
    );

    std::fs::remove_file(music.join("album/02.flac")).expect("original deleted");
    rescan(&library).await;
    let (_, on, source, _, _) = placed(&db, &copy);
    assert_eq!(on, Some(release_track), "{case}");
    assert_eq!(source.as_deref(), Some("automatic"), "{case}");
    assert_eq!(holdings(&db, &copy)[1], 1, "{case}");
    assert_eq!(holdings(&db, &old[1])[1], 0, "{case}");
}

/// 坂本龍一, credited "Ryuichi Sakamoto", in the recorded names lookup.
const SAKAMOTO: &str = "a7f7df4a-77d8-4f12-8acd-5c60c93f4de8";

/// 高谷史郎, credited "Shiro Takatani", with no aliases.
const TAKATANI: &str = "7493b80f-de18-4f9c-a7bd-08d1ea5adcff";

/// The names MusicBrainz answers for _async surround_, through the
/// production parser.
fn recorded_names() -> droppedneedle_library::matching::model::ArtistNames {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/musicbrainz/release_names_sakamoto.json");
    let wire: droppedneedle_providers::musicbrainz::MbRelease =
        serde_json::from_slice(&std::fs::read(path).expect("probe reads")).expect("probe decodes");
    droppedneedle_library::identify::sources::names_from_wire(&wire, 0)
}

/// The edition credited as _async surround_ is: the album to Ryuichi
/// Sakamoto + Shiro Takatani, every track to Sakamoto.
fn sakamoto_edition(release: &mut Release) {
    let artist = |id: &str, name: &str, sort: &str, join: &str| CreditedArtist {
        id: id.to_owned(),
        name: name.to_owned(),
        sort_name: Some(sort.to_owned()),
        join: join.to_owned(),
        disambiguation: None,
    };
    release.artists = vec![
        artist(SAKAMOTO, "Ryuichi Sakamoto", "Sakamoto, Ryūichi", " + "),
        artist(TAKATANI, "Shiro Takatani", "Takatani, Shiro", ""),
    ];
    for track in &mut release.tracks {
        track.artists = vec![artist(
            SAKAMOTO,
            "Ryuichi Sakamoto",
            "Sakamoto, Ryūichi",
            "",
        )];
    }
}

/// The Picard profile translating artist names to English, with every
/// artist field on replace.
fn translating(
    profile: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) {
    use droppedneedle_kernel::runtime_config::sections::FieldMode;
    use droppedneedle_library::management::enrich::ARTIST_FIELDS;
    profile.metadata.artist_credits.translate_names = true;
    profile.metadata.artist_credits.preferred_locales = vec!["en".to_owned()];
    for field in &mut profile.metadata.fields {
        if ARTIST_FIELDS.contains(&field.field.as_str()) {
            field.mode = FieldMode::Replace;
        }
    }
}

/// An ID3 file's `TXXX` values under `description`, read from its bytes.
fn id3_user_values(path: &Path, description: &str) -> Vec<Vec<String>> {
    use crate::library_tags::{id3_frames, id3_strings};
    id3_frames(path)
        .1
        .into_iter()
        .filter(|(id, _)| id == "TXXX")
        .map(|(_, payload)| id3_strings(&payload))
        .filter(|strings| strings.first().map(String::as_str) == Some(description))
        .map(|strings| strings[1..].to_vec())
        .collect()
}

/// Translating to English writes each artist field in every format's
/// home: the primary English alias with its sort name, and Shiro
/// Takatani, who has no alias, from his sort name. The album folder
/// follows the translated album artist; Undo puts names and paths back; a
/// second plan asks MusicBrainz nothing; and after a rescan the album and
/// its artist are the same rows.
#[tokio::test]
async fn a_translating_profile_writes_english_artist_names() {
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::management::service::ApplyRequest;
    use droppedneedle_library::tags::{TagField, read_fields};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted("lib-names", translating, scripted.clone()).await;
    *scripted.names.lock().expect("script") = Some(recorded_names());
    let v23 = clean_v23_mp3(&managed.scratch.to_path_buf().join("v23.mp3"));
    let fixtures = [
        "management_full.flac",
        "management_full.mp3",
        v23.as_str(),
        "management_full.m4a",
    ];
    let (album, tracks) = managed
        .add_album_from("names", &fixtures, sakamoto_edition)
        .await;
    // The files credit the edition's artists, with their MusicBrainz ids,
    // under the names as credited.
    for track in &tracks {
        use droppedneedle_library::tags::{TagEdit, save_tags};
        let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
        save_tags(
            &managed.path(track),
            &[
                TagEdit::verbatim(TagField::Artist, owned(&["Ryuichi Sakamoto"])),
                TagEdit::verbatim(TagField::Artists, owned(&["Ryuichi Sakamoto"])),
                TagEdit::verbatim(TagField::MusicBrainzArtistId, owned(&[SAKAMOTO])),
                TagEdit::verbatim(
                    TagField::AlbumArtist,
                    owned(&["Ryuichi Sakamoto + Shiro Takatani"]),
                ),
                TagEdit::verbatim(
                    TagField::AlbumArtists,
                    owned(&["Ryuichi Sakamoto", "Shiro Takatani"]),
                ),
                TagEdit::verbatim(
                    TagField::MusicBrainzAlbumArtistId,
                    owned(&[SAKAMOTO, TAKATANI]),
                ),
            ],
        )
        .expect("credited as the edition credits them");
    }
    rescan(&managed.library).await;
    let album_artist = |album: &str| -> String {
        managed
            .db()
            .query_row(
                "SELECT album_artist_id FROM local_albums WHERE id = ?1",
                [album],
                |row| row.get(0),
            )
            .expect("album row")
    };
    let artist_row = album_artist(&album);
    // The profile writes credits too: they come in the same lookup.
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));
    let before: Vec<(PathBuf, _)> = tracks
        .iter()
        .map(|track| {
            let path = managed.path(track);
            let tags = read_fields(track_file(&path)).expect("tags read");
            (path, tags)
        })
        .collect();

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album], "names")
        .await;
    assert_eq!(scripted.lookups.lock().expect("lookups").len(), 1);
    assert!(items.iter().all(|item| item.eligibility.writes()));
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");

    let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    for track in &tracks {
        let file = managed.path(track);
        let name = file.display().to_string();
        let rel = file.strip_prefix(&managed.music).expect("in the library");
        assert!(
            rel.starts_with("Ryūichi Sakamoto + Shiro Takatani"),
            "the folder follows the album artist: {name}"
        );
        let fields = read_fields(track_file(&file)).expect("tags read");
        let get = |field: TagField| fields.get(&field).cloned().unwrap_or_default();
        assert_eq!(
            get(TagField::Artist),
            owned(&["Ryūichi Sakamoto"]),
            "{name}"
        );
        assert_eq!(
            get(TagField::Artists),
            owned(&["Ryūichi Sakamoto"]),
            "{name}"
        );
        assert_eq!(
            get(TagField::ArtistSort),
            owned(&["Sakamoto, Ryūichi"]),
            "{name}"
        );
        assert_eq!(
            get(TagField::AlbumArtist),
            owned(&["Ryūichi Sakamoto + Shiro Takatani"]),
            "{name}"
        );
        assert_eq!(
            get(TagField::AlbumArtistSort),
            owned(&["Sakamoto, Ryūichi + Takatani, Shiro"]),
            "{name}"
        );
        if name.ends_with(".flac") {
            assert_eq!(
                crate::library_tags::vorbis_values(&file, "ALBUMARTISTS"),
                owned(&["Ryūichi Sakamoto", "Shiro Takatani"])
            );
        } else if file == managed.path(&tracks[2]) {
            // ID3v2.3 holds the list as one "/"-joined value.
            assert_eq!(
                id3_user_values(&file, "ALBUMARTISTS"),
                vec![owned(&["Ryūichi Sakamoto/Shiro Takatani"])]
            );
        } else if name.ends_with(".mp3") {
            assert_eq!(
                id3_user_values(&file, "ALBUMARTISTS"),
                vec![owned(&["Ryūichi Sakamoto", "Shiro Takatani"])]
            );
        } else {
            assert_eq!(
                crate::library_tags::mp4_freeform(&file, "ALBUMARTISTS"),
                owned(&["Ryūichi Sakamoto", "Shiro Takatani"]),
                "{name}"
            );
        }
    }

    // The names are on the stored edition: a second plan asks nothing.
    let (_, again) = managed
        .preview(SelectionKind::Albums, &[&album], "names-again")
        .await;
    assert_eq!(scripted.lookups.lock().expect("lookups").len(), 1);
    assert!(
        again
            .iter()
            .all(|item| item.diff.field_mutations.is_empty()),
        "nothing left to change"
    );

    // A rescan keeps the album and its artist.
    rescan(&managed.library).await;
    assert_eq!(
        managed
            .library
            .scan_store
            .album_for_track(&tracks[0])
            .unwrap()
            .as_deref(),
        Some(album.as_str())
    );
    assert_eq!(album_artist(&album), artist_row);

    // Undo puts the names and the paths back.
    let management = managed.management();
    let source = management.detail(&handle.job_id).expect("detail");
    let undo = management
        .undo_preview(
            &handle.job_id,
            source.job.row_revision,
            "names-undo",
            "admin",
        )
        .expect("undo preview queued");
    assert!(
        management_step(&managed.library).await,
        "undo planning runs"
    );
    let undo_detail = management.detail(&undo.job_id).expect("undo detail");
    assert!(
        undo_detail.ready_for_confirmation,
        "{:?}",
        undo_detail.stale_reasons
    );
    management
        .apply(
            &undo.job_id,
            ApplyRequest {
                preview_token: undo.preview_token.clone(),
                expected_row_revision: undo_detail.job.row_revision,
                idempotency_key: "names-undo-apply".to_owned(),
                confirmation: true,
            },
            "admin",
        )
        .expect("undo queued");
    assert!(management_step(&managed.library).await, "undo runs");
    // ID3v2.3 puts a list back as one "/"-joined value.
    let joined = |tags: &std::collections::BTreeMap<TagField, Vec<String>>| {
        tags.iter()
            .map(|(field, values)| (*field, values.join("/")))
            .collect::<Vec<_>>()
    };
    for (path, tags) in &before {
        let restored = read_fields(track_file(path)).expect("restored file reads");
        assert_eq!(
            joined(&restored),
            joined(tags),
            "{} is back",
            path.display()
        );
    }
}

/// The edition crediting 坂本龍一 alone, as MusicBrainz names him, on the
/// album and every track.
fn sakamoto_alone(release: &mut Release) {
    let sakamoto = CreditedArtist {
        id: SAKAMOTO.to_owned(),
        name: "坂本龍一".to_owned(),
        sort_name: Some("Sakamoto, Ryūichi".to_owned()),
        join: String::new(),
        disambiguation: None,
    };
    release.artists = vec![sakamoto.clone()];
    for track in &mut release.tracks {
        track.artists = vec![sakamoto.clone()];
    }
}

/// A download whose files carry no MusicBrainz artist ids, credited
/// "Ryuichi Sakamoto", matched to an edition crediting 坂本龍一. Planning
/// the translating run links the artist to MusicBrainz through his names;
/// the run writes his id and English name in one go, and after a rescan
/// the artist is the same record, with its favorite and play.
#[tokio::test]
async fn a_run_that_adds_ids_and_translates_keeps_the_artist() {
    use droppedneedle_catalog::local::store::LocalCatalog;
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::tags::{TagEdit, TagField, save_tags};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted("lib-names-link", translating, scripted.clone()).await;
    *scripted.names.lock().expect("script") = Some(recorded_names());
    let fixtures = [
        "management_full.flac",
        "management_full.mp3",
        "management_full.m4a",
    ];
    let (album, tracks) = managed
        .add_album_from("download", &fixtures, sakamoto_alone)
        .await;
    let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    for track in &tracks {
        save_tags(
            &managed.path(track),
            &[
                TagEdit::verbatim(TagField::Artist, owned(&["Ryuichi Sakamoto"])),
                TagEdit::verbatim(TagField::Artists, owned(&["Ryuichi Sakamoto"])),
                TagEdit::verbatim(TagField::ArtistSort, Vec::new()),
                TagEdit::verbatim(TagField::AlbumArtist, owned(&["Ryuichi Sakamoto"])),
                TagEdit::verbatim(TagField::AlbumArtists, owned(&["Ryuichi Sakamoto"])),
                TagEdit::verbatim(TagField::AlbumArtistSort, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzArtistId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, Vec::new()),
            ],
        )
        .expect("tagged without artist ids");
    }
    rescan(&managed.library).await;
    let db = managed.db();
    let rows_of_album = format!(
        "SELECT c.local_artist_id FROM local_track_artists c JOIN local_tracks t \
         ON t.id = c.local_track_id WHERE t.local_album_id = '{album}' \
         UNION ALL SELECT local_artist_id FROM local_album_artists WHERE local_album_id = '{album}' \
         UNION ALL SELECT album_artist_id FROM local_albums WHERE id = '{album}'"
    );
    let artist = texts(&db, &rows_of_album)[0].clone();
    assert_eq!(
        texts(&db, &rows_of_album),
        vec![artist.clone(); tracks.len() + 2]
    );
    let link = format!(
        "SELECT provider_artist_id || ' ' || decision_source \
         FROM local_artist_external_identities WHERE local_artist_id = '{artist}'"
    );
    assert_eq!(texts(&db, &link), Vec::<String>::new(), "no link yet");
    db.execute_batch(&format!(
        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('admin', 'artist', '{artist}', 1); \
         INSERT INTO library_play_history (id, user_id, local_artist_id, track_name, \
         artist_name, played_at) VALUES ('play-1', 'admin', '{artist}', 'Song', \
         'Ryuichi Sakamoto', 1767225600000);"
    ))
    .expect("favorite and play seeded");
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album], "download")
        .await;
    assert!(
        items.iter().all(|item| item.eligibility.writes()),
        "{:?}",
        items.iter().map(|item| &item.facts).collect::<Vec<_>>()
    );
    assert_eq!(
        texts(&db, &link),
        [format!("{SAKAMOTO} automatic")],
        "planning linked the artist"
    );
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let results = managed
        .management()
        .results(&handle.job_id, -1, 50, None)
        .expect("results");
    for item in &results.items {
        assert_eq!(
            item.work_state,
            ResultState::Succeeded,
            "{:?}",
            item.failure
        );
        assert!(
            item.failure
                .as_ref()
                .is_none_or(|failure| failure.code != "ALBUM_CHANGED"),
            "{:?}",
            item.failure
        );
    }

    rescan(&managed.library).await;
    assert_eq!(
        texts(&db, &rows_of_album),
        vec![artist.clone(); tracks.len() + 2]
    );
    assert_eq!(
        texts(
            &db,
            &format!("SELECT display_name FROM local_artists WHERE id = '{artist}'")
        ),
        ["Ryūichi Sakamoto"]
    );
    assert_eq!(
        texts(
            &db,
            "SELECT item_id FROM catalog_user_favorites WHERE item_kind = 'artist' \
             UNION ALL SELECT local_artist_id FROM library_play_history"
        ),
        vec![artist.clone(); 2]
    );
    let reader =
        droppedneedle_kernel::db::Db::open_for_tests(&managed.scratch.to_path_buf().join("app.db"))
            .expect("reader opens");
    let read = LocalCatalog::new(reader)
        .get_artist(&artist)
        .await
        .expect("artist reads")
        .expect("artist found");
    assert_eq!(read.artist_mbid.as_deref(), Some(SAKAMOTO));
    assert_eq!(
        texts(
            &db,
            &format!(
                "SELECT id FROM local_artists WHERE display_name = 'Ryūichi Sakamoto' \
                 AND retired_into_artist_id IS NULL AND id <> '{artist}'"
            )
        ),
        Vec::<String>::new()
    );
    let revision = format!("SELECT row_revision FROM local_artists WHERE id = '{artist}'");
    let before: i64 = db
        .query_row(&revision, [], |row| row.get(0))
        .expect("revision");
    rescan(&managed.library).await;
    let after: i64 = db
        .query_row(&revision, [], |row| row.get(0))
        .expect("revision");
    assert_eq!(after, before, "a rescan with nothing new");
}

/// One identify tick that matches an album links its artist to the
/// MusicBrainz artist the release credits, though its files carry no
/// artist id.
#[tokio::test]
async fn an_identified_album_links_its_artist() {
    use droppedneedle_library::tags::{TagEdit, TagField, save_tags};

    let (scratch, library, music) = bare_library("lib-identify-links").await;
    let file = plant(&music, "album/01.flac", "management_full.flac");
    save_tags(
        &file,
        &[
            TagEdit::verbatim(TagField::MusicBrainzArtistId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, Vec::new()),
        ],
    )
    .expect("no artist ids");
    add_music_root(&library, &music).await;
    let track = indexed_at(&library, "album/01.flac");
    let album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let release = tagged_release(&library.identify_store, &album);
    scratch.identify.set_recall(RecallResult {
        releases: vec![release.clone()],
        ..RecallResult::default()
    });
    assert_eq!(library.identification.identify_tick().await, 1);
    let db = scratch_db(&scratch);
    assert_eq!(
        texts(
            &db,
            &format!(
                "SELECT i.provider_artist_id || ' ' || i.decision_source \
                 FROM local_albums a JOIN local_artist_external_identities i \
                 ON i.local_artist_id = a.album_artist_id WHERE a.id = '{album}'"
            )
        ),
        [format!("{} automatic", release.artists[0].id)]
    );
}

/// An artist whose older files carry an id MusicBrainz has since merged
/// away. A newer album tagged with the current id lands on a second row.
/// Once the older album is matched to an edition crediting the current id,
/// MusicBrainz's answer about the old id joins the two rows into the
/// older one, which keeps its favorite and play and is linked to the
/// current id. A full rescan and a run that writes the current id into
/// the files keep it that way.
#[tokio::test]
async fn an_artist_whose_files_carry_a_merged_id_is_linked_and_kept() {
    use droppedneedle_library::identify::sources::ArtistAnswer;
    use droppedneedle_library::tags::save::{TagEdit, save_tags};
    use droppedneedle_library::tags::{TagField, read_fields};

    // Recorded from MusicBrainz on 2026-10-17: the first id answers with a
    // redirect to the second.
    const RETIRED: &str = "3ec87112-9081-467b-8327-e18286f1b020";
    const CURRENT: &str = "ffbcb0c1-37ad-4df8-a78d-e31bd590d7ea";
    let rig = Rig::start("lib-merged-artist-id").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let paused = rig.pause_identification().await;
    let music = app.config.root_app_dir.join("music");
    let one = |value: &str| vec![value.to_owned()];
    let tag = |file: &Path, number: usize, album: &str, id: &str, recording: &str| {
        let mut edits = vec![
            TagEdit::verbatim(TagField::Title, one(&format!("{album} {number}"))),
            TagEdit::verbatim(TagField::TrackNumber, one(&number.to_string())),
            TagEdit::verbatim(TagField::Album, one(album)),
            TagEdit::verbatim(TagField::Compilation, Vec::new()),
            TagEdit::verbatim(TagField::Artist, one("Artist X")),
            TagEdit::verbatim(TagField::Artists, one("Artist X")),
            TagEdit::verbatim(TagField::ArtistSort, Vec::new()),
            TagEdit::verbatim(TagField::AlbumArtist, one("Artist X")),
            TagEdit::verbatim(TagField::AlbumArtists, one("Artist X")),
            TagEdit::verbatim(TagField::AlbumArtistSort, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzArtistId, one(id)),
            TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, one(id)),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, one(recording)),
        ];
        if album == "Later" {
            edits.push(TagEdit::verbatim(
                TagField::MusicBrainzReleaseId,
                Vec::new(),
            ));
            edits.push(TagEdit::verbatim(
                TagField::MusicBrainzReleaseGroupId,
                Vec::new(),
            ));
        }
        save_tags(file, &edits).expect("fixture tagged");
    };
    let first = [
        ("first/01.flac", "management_full.flac"),
        ("first/02.mp3", "management_full.mp3"),
        ("first/03.m4a", "management_full.m4a"),
    ];
    for (index, (relative, fixture)) in first.iter().enumerate() {
        let recording = format!("30000000-0000-4000-8000-00000000010{}", index + 1);
        tag(
            &plant(&music, relative, fixture),
            index + 1,
            "First",
            RETIRED,
            &recording,
        );
    }
    app.add_library_folder("music", &music).await;
    let track = rig
        .scan_store
        .track_at("music", "first/01.flac")
        .unwrap()
        .expect("track indexed");
    let album = rig
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    let db = app.db();
    let text = |sql: &str| texts(&db, sql);
    let artist = text(&format!(
        "SELECT album_artist_id FROM local_albums WHERE id = '{album}'"
    ))[0]
        .clone();
    let user = text("SELECT id FROM auth_users WHERE role = 'admin'")[0].clone();
    app.seed(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('{user}', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('{user}', 'artist', '{artist}', 1); \
         INSERT INTO library_play_history (id, user_id, local_artist_id, track_name, \
         artist_name, played_at) VALUES ('play-1', '{user}', '{artist}', 'First 1', \
         'Artist X', 1767225600000);"
    ))
    .await;

    tag(
        &plant(&music, "later/01.flac", "management_full.flac"),
        1,
        "Later",
        CURRENT,
        "30000000-0000-4000-8000-000000000901",
    );
    app.scan_library().await;
    let later = rig
        .scan_store
        .track_at("music", "later/01.flac")
        .unwrap()
        .expect("later indexed");
    let later_rows = format!(
        "SELECT local_artist_id FROM local_track_artists WHERE local_track_id = '{later}' \
         UNION SELECT a.album_artist_id FROM local_albums a JOIN local_tracks t \
         ON t.local_album_id = a.id WHERE t.id = '{later}'"
    );
    let split = text(&later_rows);
    assert_eq!(split.len(), 1, "{split:?}");
    assert_ne!(split[0], artist, "the current id lands on a row of its own");
    let newer = split[0].clone();

    rig.identify.recall_from(|facts| {
        if facts.title != "First" {
            return RecallResult::default();
        }
        let mut release = tagged_from(facts);
        let credit = CreditedArtist {
            id: CURRENT.to_owned(),
            name: "Artist X".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        };
        release.artists = vec![credit.clone()];
        for track in &mut release.tracks {
            track.artists = vec![credit.clone()];
        }
        RecallResult {
            releases: vec![release],
            ..RecallResult::default()
        }
    });
    rig.identify
        .set_artist(RETIRED, ArtistAnswer::MergedInto(CURRENT.to_owned()));
    rig.identify.set_artist(
        CURRENT,
        ArtistAnswer::Current {
            disambiguation: None,
        },
    );
    rig.resume_identification(paused).await;
    let link = format!(
        "SELECT provider_artist_id || ' ' || decision_source \
         FROM local_artist_external_identities WHERE local_artist_id = '{artist}'"
    );
    let checks = "SELECT artist_mbid || ' ' || state || ' ' || COALESCE(canonical_mbid, '') \
                  FROM library_identify_artist_id_checks ORDER BY artist_mbid";
    app.until("the merged id is followed", || {
        let done = texts(&db, &link) == [format!("{CURRENT} automatic")]
            && texts(&db, checks).len() == 2
            && !texts(&db, checks)
                .iter()
                .any(|row| row.contains(" pending "));
        async move { done.then_some(()) }
    })
    .await;

    assert_eq!(
        text(checks),
        [
            format!("{RETIRED} merged {CURRENT}"),
            format!("{CURRENT} kept "),
        ]
    );
    let held_ids = format!(
        "SELECT artist_mbid FROM local_track_artists WHERE local_artist_id = '{artist}' \
         UNION SELECT artist_mbid FROM local_album_artists WHERE local_artist_id = '{artist}'"
    );
    assert_eq!(text(&held_ids), [CURRENT]);
    assert_eq!(
        text(&format!(
            "SELECT retired_into_artist_id FROM local_artists WHERE id = '{newer}'"
        )),
        [artist.as_str()]
    );
    assert_eq!(
        text(&format!(
            "SELECT kind FROM local_artist_aliases WHERE alias = '{newer}'"
        )),
        ["merged_artist"]
    );
    assert_eq!(text(&later_rows), [artist.as_str()]);
    assert_eq!(
        text(
            "SELECT CAST(count(*) AS TEXT) FROM library_catalog_actions \
             WHERE reason_code = 'AUTOMATIC_PROVIDER_PROVEN_ARTIST_CONVERGENCE'"
        ),
        ["1"]
    );
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/artists/{artist}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["artist_mbid"], json!(CURRENT), "{body}");
    let people_made = "SELECT item_id FROM catalog_user_favorites WHERE item_kind = 'artist' \
                       UNION ALL SELECT local_artist_id FROM library_play_history";
    assert_eq!(text(people_made), vec![artist.clone(); 2]);
    let asked = rig.identify.artists_asked();
    assert_eq!(
        asked.iter().filter(|id| id.as_str() == RETIRED).count(),
        1,
        "{asked:?}"
    );
    assert_eq!(
        asked.iter().filter(|id| id.as_str() == CURRENT).count(),
        1,
        "{asked:?}"
    );

    // A full rescan reads the old id in First's files again.
    let rows = "SELECT DISTINCT c.local_artist_id || ' ' || c.artist_mbid \
                FROM local_track_artists c JOIN local_tracks t ON t.id = c.local_track_id \
                WHERE t.availability = 'indexed' UNION SELECT DISTINCT local_artist_id || ' ' \
                || artist_mbid FROM local_album_artists \
                WHERE local_album_id IN (SELECT local_album_id FROM local_tracks)";
    let revision =
        format!("SELECT CAST(row_revision AS TEXT) FROM local_artists WHERE id = '{artist}'");
    let before = text(&revision);
    let (status, body) = app
        .call("GET", "/api/v3/settings/library", &headers, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let policy = body["policy_revision"].as_str().expect("policy").to_owned();
    let (status, body) = app
        .call(
            "POST",
            "/api/v3/library/scan/runs",
            &headers,
            Some(json!({
                "kind": "rescan_files",
                "scope_ids": ["music"],
                "expected_policy_revision": policy,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    app.scan_ended(body["run_id"].as_str().expect("run id"))
        .await;
    assert_eq!(text(rows), [format!("{artist} {CURRENT}")]);
    assert_eq!(text(&revision), before, "the rescan changes nothing");

    // A run that writes MusicBrainz's ids into First's files, once any
    // identification the rescan queued for it has ended.
    rig.identification_idle(&album).await;
    rig.write_edition_tags(&headers, &album).await;
    let written = read_fields(track_file(&music.join("first/01.flac"))).expect("fields read");
    assert_eq!(
        written[&TagField::MusicBrainzArtistId],
        vec![CURRENT.to_owned()]
    );
    app.scan_library().await;
    assert_eq!(text(rows), [format!("{artist} {CURRENT}")]);
    assert_eq!(
        text(&format!(
            "SELECT id FROM local_artists WHERE display_name = 'Artist X' \
             AND retired_into_artist_id IS NULL AND id <> '{artist}'"
        )),
        Vec::<String>::new()
    );
    rig.stop().await;
}

/// A custom edition under a release group credited to another artist is
/// refused while a person linked the album's artist, and sealed while the
/// link is the app's own, which a person has no other way to correct.
#[tokio::test]
async fn a_custom_edition_passes_over_the_apps_artist_link() {
    const GROUP: &str = "1c2d3e4f-5a6b-4c7d-8e9f-0a1b2c3d4e5f";
    const OTHER_GROUP: &str = "2c3d4e5f-6a7b-4c8d-9e0f-1a2b3c4d5e6f";
    const OTHER: &str = "0f6e7a1c-2b3d-4e5f-8a9b-1c2d3e4f5a6b";
    const LINKED: &str = "aaaaaaaa-0000-4000-8000-0000000000aa";

    let managed = ManagedLibrary::start("lib-custom-link", |_| {}).await;
    let (album, _) = managed
        .add_album_from("custom", &["management_full.flac"], |release| {
            release.release_group_id = if release.id == REL_1 {
                GROUP.to_owned()
            } else {
                OTHER_GROUP.to_owned()
            };
        })
        .await;
    let db = managed.db();
    let (release_id, revision, artist): (String, i64, String) = db
        .query_row(
            "SELECT i.release_mbid, i.row_revision, a.album_artist_id \
             FROM local_album_external_identities i JOIN local_albums a \
             ON a.id = i.local_album_id WHERE i.local_album_id = ?1",
            [&album],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("matched album");
    let mut release = managed
        .library
        .identify_store
        .release(&release_id, None)
        .unwrap()
        .expect("release on file");
    for credit in &mut release.artists {
        credit.id = OTHER.to_owned();
    }
    managed.scratch.identify.set_recall(RecallResult {
        releases: vec![release],
        ..RecallResult::default()
    });
    let link = |source: &str| {
        db.execute_batch(&format!(
            "DELETE FROM local_artist_external_identities WHERE local_artist_id = '{artist}'; \
             INSERT INTO local_artist_external_identities (local_artist_id, provider, \
             provider_artist_id, decision_source, selected_at) \
             VALUES ('{artist}', 'musicbrainz', '{LINKED}', '{source}', 1);"
        ))
        .expect("link set");
    };
    let operations = crate::common::library::operations(&managed.library);

    link("manual");
    let refused = operations
        .seal_custom_edition(&album, &release_id, revision, "admin")
        .await
        .expect_err("a person's link stands");
    let conflict = droppedneedle_library::reasons::CUSTOM_EDITION_ARTIST_CONFLICT;
    assert!(
        format!("{refused:?}").contains(conflict.message),
        "{refused:?}"
    );

    link("automatic");
    operations
        .seal_custom_edition(&album, &release_id, revision, "admin")
        .await
        .expect("sealed over the app's link");
    assert!(active_manifest(&db, &album).is_some());
}

/// While MusicBrainz is down a preview keeps the six artist tags, says
/// why, and writes the rest; an automatic look waits; once MusicBrainz
/// answers, waking the queue writes the translated names by itself.
#[tokio::test]
async fn translated_names_wait_for_musicbrainz() {
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::tags::{TagField, read_fields};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted("lib-names-down", translating, scripted.clone()).await;
    let (album, tracks) = managed
        .add_album_from("down", &["management_full.flac"], sakamoto_edition)
        .await;
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));
    let file = managed.path(&tracks[0]);
    let original = read_fields(track_file(&file)).expect("tags read");

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "names-down")
        .await;
    let item = &items[0];
    assert!(item.eligibility.writes(), "{:?}", item.facts);
    assert!(
        item.facts.warnings.contains(
            &"MusicBrainz artist names could not be read, so the file keeps its artist tags."
                .to_owned()
        ),
        "{:?}",
        item.facts.warnings
    );
    let changed: Vec<&str> = item
        .diff
        .field_mutations
        .iter()
        .map(|mutation| mutation.name.as_str())
        .collect();
    assert!(!changed.is_empty(), "the other fields are written");
    for field in droppedneedle_library::management::enrich::ARTIST_FIELDS {
        assert!(!changed.contains(&field), "{field} kept: {changed:?}");
    }

    managed.activate().await;
    let before = file_sha256(&file);
    managed.look(&album).await;
    assert_eq!(
        file_sha256(&file),
        before,
        "nothing written while it is down"
    );
    let waiting: String = managed
        .db()
        .query_row(
            "SELECT last_reason_code FROM library_management_automatic_queue \
             WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("the album waits");
    assert_eq!(waiting, "METADATA_UNAVAILABLE");

    *scripted.names.lock().expect("script") = Some(recorded_names());
    droppedneedle_library::management::automatic::wake(
        &managed.db(),
        Some("METADATA_UNAVAILABLE"),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs_f64(),
    )
    .expect("woken");
    managed.worker_looks().await;
    let fields = read_fields(track_file(&managed.path(&tracks[0]))).expect("tags read");
    assert_eq!(
        fields[&TagField::Artist],
        vec!["Ryūichi Sakamoto".to_owned()]
    );
    assert_ne!(
        fields.get(&TagField::Artist),
        original.get(&TagField::Artist)
    );
}

/// A path that reads the album's main artist waits while MusicBrainz's
/// artist names can't be read, rather than filing the album under its
/// whole credit and moving it back once they can.
#[tokio::test]
async fn a_path_reading_the_main_artist_waits_for_its_name() {
    use droppedneedle_kernel::runtime_config::sections::NamingScript;
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::management::settings as lm;
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed =
        ManagedLibrary::scripted("lib-main-artist-down", translating, scripted.clone()).await;
    const SCRIPT: &str = "7f3c2a1e-4b5d-4e6f-8a9b-0c1d2e3f4a5b";
    managed.edit_settings(|settings| {
        settings.naming_scripts.push(NamingScript {
            id: SCRIPT.to_owned(),
            name: "Main artist".to_owned(),
            source: "{primary_album_artist}/{album}/{title}.{ext}".to_owned(),
            ..NamingScript::default()
        });
        for profile in &mut settings.profiles {
            if profile.id == lm::PICARD_ORGANIZER_PROFILE_ID {
                profile.preset_origin = None;
                profile.organization.naming_script_id = SCRIPT.to_owned();
                profile.organization.multi_disc_naming_script_id = None;
            }
        }
    });
    let (album, tracks) = managed
        .add_album_from("down", &["management_full.flac"], sakamoto_edition)
        .await;
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "main-artist-down")
        .await;
    assert_eq!(
        items[0].reason().map(|reason| reason.code.as_str()),
        Some("METADATA_UNAVAILABLE"),
        "{:?}",
        items[0].dest_rel
    );
}

/// A profile writing credits and translated names asks MusicBrainz once
/// per album, for both parts together.
#[tokio::test]
async fn credits_and_names_come_in_one_lookup() {
    use droppedneedle_library::management::enrich::ExtrasWanted;
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted("lib-names-once", translating, scripted.clone()).await;
    let (album, tracks) = managed
        .add_album_from(
            "once",
            &["management_full.flac", "management_full.flac"],
            sakamoto_edition,
        )
        .await;
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));
    *scripted.names.lock().expect("script") = Some(recorded_names());

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "once")
        .await;
    assert!(items.iter().all(|item| item.eligibility.writes()));
    let lookups = scripted.lookups.lock().expect("lookups").clone();
    assert_eq!(
        lookups,
        vec![(
            ExtrasWanted {
                relations: true,
                names: true
            },
            false
        )]
    );
}

/// An album the app wrote, then left unmanaged by a person, whose files
/// are retagged outside the app to a new name with their MusicBrainz ids
/// removed and renamed in their folder: the new album is identified like
/// any other, and automatic management leaves its files alone. The two
/// are offered as a pair; the old album keeps its id, "leave unmanaged",
/// star and rows. "Manage it again" writes the new album, and a later scan
/// does not hold it again.
#[tokio::test]
async fn files_retagged_in_place_of_an_unmanaged_album_are_left_alone() {
    use droppedneedle_library::corrections::models::PairReason;
    use droppedneedle_library::removal::Mutations;

    let managed = ManagedLibrary::start("lib-hands-off-replaced", |_| {}).await;
    let (album, old) = managed.add_album("first", 2).await;
    managed.add_album("filler", 1).await;
    managed.activate().await;
    managed.look(&album).await;
    rescan(&managed.library).await;
    managed.worker_looks().await;
    assert!(
        managed.recorded(&old[0]).is_some(),
        "the app wrote the files"
    );
    crate::common::library::operations(&managed.library)
        .leave_unmanaged(&album, managed.edition_revision(&album), "admin")
        .expect("left unmanaged");
    let db = managed.db();
    db.execute_batch(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) \
         VALUES ('listener', 'Person', 'user', 1);",
    )
    .expect("listener seeds");
    db.execute(
        "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
         VALUES ('listener', 'album', ?1, 1)",
        [&album],
    )
    .expect("album starred");

    let new = managed.retag_by_hand(&old, None).await;
    let replacement = managed.album_of(&new[0]);
    assert_ne!(replacement, album, "an album row of its own");
    let bytes = managed.bytes(&new);
    managed.identify_and_confirm(&replacement).await;
    // A plan is made on one look and applied on the next.
    managed.look(&replacement).await;
    managed.worker_looks().await;

    assert_eq!(managed.bytes(&new), bytes, "nothing written");
    assert_eq!(
        managed.mark(&replacement).as_deref(),
        Some("replaced_hands_off")
    );
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_management_automatic_queue \
             WHERE local_album_id = '{replacement}' AND last_reason_code = 'TAKEN_OVER'"
        )),
        1,
        "parked"
    );
    let corrections = crate::common::library::services(&managed.library).corrections;
    let (listed, _) = corrections.retag_pairs(None, 100, 0).expect("pairs listed");
    let pairs: Vec<_> = listed
        .iter()
        .map(|pair| {
            (
                pair.old_album.id.clone(),
                pair.new_album.id.clone(),
                pair.reason,
            )
        })
        .collect();
    assert_eq!(
        pairs,
        vec![(
            album.clone(),
            replacement.clone(),
            PairReason::ReplacedHandsOff
        )]
    );
    let stepped_back = format!(
        "SELECT COUNT(*) FROM library_catalog_actions WHERE action_kind = \
         'management_stepped_back' AND local_album_id = '{replacement}' \
         AND reason_code = 'replaced_hands_off'"
    );
    assert_eq!(managed.count(&stepped_back), 1);
    assert_eq!(retired_into(&db, &album), None);
    assert_eq!(
        managed.count(&format!(
            "SELECT (SELECT COUNT(*) FROM library_management_exclusions \
             WHERE local_album_id = '{album}') + (SELECT COUNT(*) FROM catalog_user_favorites \
             WHERE item_kind = 'album' AND item_id = '{album}')"
        )),
        2,
        "the old album keeps its choice and its star"
    );
    for track in &old {
        assert_eq!(album_row(&db, track), album);
        assert_eq!(where_gone(&db, track).1, "missing");
    }

    let all_actions = "SELECT COUNT(*) FROM library_catalog_actions";
    let actions = managed.count(all_actions);
    rescan(&managed.library).await;
    managed.worker_looks().await;
    assert_eq!(
        managed.count(all_actions),
        actions,
        "a second scan writes nothing"
    );
    assert_eq!(
        corrections
            .retag_pairs(None, 100, 0)
            .expect("pairs listed")
            .1,
        1
    );

    assert!(
        Mutations::new(&managed.library)
            .hand_back_management(&replacement, "admin")
            .expect("hand-back answers")
    );
    managed.worker_looks().await;
    managed.worker_looks().await;
    assert_ne!(managed.bytes(&new), bytes, "written once handed back");
    rescan(&managed.library).await;
    managed.worker_looks().await;
    assert_eq!(managed.mark(&replacement), None, "not held again");
}

/// A custom edition whose files are retagged by hand and renamed into a
/// folder next to its own: the new album is held and offered as a pair.
/// Merging them retires the old album into the new one, drops the custom
/// edition with a review on the new album, and leaves it held.
#[tokio::test]
async fn a_custom_edition_replaced_by_hand_is_merged_by_a_person() {
    use droppedneedle_library::corrections::models::{PairJoinRequest, PairReason};

    let managed = ManagedLibrary::start("lib-hands-off-custom", |_| {}).await;
    // One file: the fixture's own track number would repeat on a second.
    let (album, old) = managed.add_album("first", 1).await;
    managed.add_album("filler", 1).await;
    managed.activate().await;
    // A custom edition is sealed under a real release group id.
    let group = "aaaaaaaa-0000-4000-8000-000000000001";
    managed
        .db()
        .execute(
            "UPDATE local_album_external_identities SET release_group_mbid = ?2 \
             WHERE local_album_id = ?1",
            [&album, group],
        )
        .expect("group id");
    let mut recall = ambiguous_recall(&managed.library.identify_store, &album);
    for release in &mut recall.releases {
        release.release_group_id = group.to_owned();
    }
    managed.scratch.identify.set_recall(recall);
    crate::common::library::operations(&managed.library)
        .seal_custom_edition(&album, REL_1, managed.edition_revision(&album), "admin")
        .await
        .expect("custom edition sealed");

    let new = managed.retag_by_hand(&old, Some("Retagged")).await;
    let replacement = managed.album_of(&new[0]);
    assert_ne!(replacement, album, "an album row of its own");
    managed.identify_and_confirm(&replacement).await;
    assert_eq!(
        managed.mark(&replacement).as_deref(),
        Some("replaced_hands_off")
    );
    let corrections = crate::common::library::services(&managed.library).corrections;
    let (listed, _) = corrections.retag_pairs(None, 100, 0).expect("pairs listed");
    assert_eq!(listed.len(), 1);
    let pair = &listed[0];
    assert_eq!(
        (pair.old_album.id.as_str(), pair.new_album.id.as_str()),
        (album.as_str(), replacement.as_str())
    );
    assert_eq!(pair.reason, PairReason::ReplacedHandsOff);
    assert!(
        pair.old_album
            .edition
            .as_ref()
            .is_some_and(|edition| edition.custom)
    );
    corrections
        .join_retag_pair(&PairJoinRequest {
            old_album_id: album.clone(),
            new_album_id: replacement.clone(),
            keep_edition_of: None,
            expected_identity_tokens: std::collections::BTreeMap::from([
                (album.clone(), pair.old_album.identity_token.clone()),
                (replacement.clone(), pair.new_album.identity_token.clone()),
            ]),
            actor: "admin".to_owned(),
        })
        .expect("joined");

    let db = managed.db();
    assert_eq!(retired_into(&db, &album), Some(replacement.clone()));
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_custom_edition_active WHERE local_album_id \
             IN ('{album}', '{replacement}')"
        )),
        0,
        "the custom edition is dropped"
    );
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_identify_reviews WHERE local_album_id = \
             '{replacement}' AND state = 'pending' AND reason_code = 'EDITION_CLEARED_CUSTOM'"
        )),
        1,
        "with a review on the album that stays"
    );
    assert_eq!(
        managed.mark(&replacement).as_deref(),
        Some("replaced_hands_off")
    );
    let bytes = managed.bytes(&new);
    managed.look(&replacement).await;
    managed.worker_looks().await;
    assert_eq!(managed.bytes(&new), bytes, "nothing written");
}

// ---------------------------------------------------------------------------
// A file matched to an edition track by hand.
// ---------------------------------------------------------------------------

/// The recording of the third track on the hand-match album's edition.
const THIRD_RECORDING: &str = "c3c3c3c3-3333-4333-8333-333333333333";

/// A three-track album whose third file went missing and whose new file
/// nothing places.
struct HandMatchAlbum {
    album: String,
    /// The release the files name, three tracks long.
    fit: Release,
    /// The files of tracks 1 and 2, and the third track's file that went.
    tracks: Vec<String>,
    /// The file that came instead: no recording or track id, an odd title.
    odd: String,
}

/// A three-file album in `music/{folder}`, identified as the release its
/// tags name and chosen by the owner. A listener plays and stars its third
/// track; then that file goes, and a file with the album's release ids but
/// no recording or track id and an odd title comes in its place.
async fn hand_match_album(rig: &Rig, folder: &str) -> HandMatchAlbum {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::{TagEdit, save_tags};

    let app = &rig.app;
    let music = app.config.root_app_dir.join("music");
    plant(&music, &format!("{folder}/01.flac"), "flac_full_01.flac");
    plant(&music, &format!("{folder}/02.flac"), "flac_full_02.flac");
    let third = plant(&music, &format!("{folder}/03.flac"), "flac_full_02.flac");
    save_tags(
        &third,
        &[
            TagEdit::verbatim(TagField::Title, vec!["Track 3".to_owned()]),
            TagEdit::verbatim(TagField::TrackNumber, vec!["3".to_owned()]),
            TagEdit::verbatim(
                TagField::MusicBrainzRecordingId,
                vec![THIRD_RECORDING.to_owned()],
            ),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
        ],
    )
    .expect("third track tagged");
    let paused_at = rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let tracks: Vec<String> = (1..=3)
        .map(|number| {
            rig.scan_store
                .track_at("music", &format!("{folder}/{number:02}.flac"))
                .unwrap()
                .expect("track indexed")
        })
        .collect();
    let album = rig
        .scan_store
        .album_for_track(&tracks[0])
        .unwrap()
        .expect("album");
    for track in &tracks {
        assert_eq!(
            rig.scan_store.album_for_track(track).unwrap().as_ref(),
            Some(&album)
        );
    }
    let fit = tagged_release(&rig.identify_store, &album);
    assert_eq!(fit.tracks.len(), 3);
    rig.identify.set_recall(RecallResult {
        releases: vec![fit.clone()],
        ..RecallResult::default()
    });
    rig.resume_identification(paused_at).await;
    rig.identified(&album, 1).await;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let revision = edition_revision(app, &headers, &album).await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/library/albums/{album}/edition"),
            &headers,
            Some(json!({"release_mbid": fit.id, "expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let listener = app.login_user("listener").await.user_id;
    app.seed(&format!(
        "INSERT OR IGNORE INTO auth_users (id, display_name, role, created_at) VALUES ('{listener}', 'Person', 'user', 1); \
         INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
             VALUES ('{listener}', 'track', '{}', 0); \
             INSERT INTO library_play_history (id, user_id, local_track_id, track_name, \
             artist_name, played_at) VALUES ('play-3', '{listener}', '{}', 'Track 3', \
             'Artist', 1767225600000);",
        tracks[2], tracks[2]
    ))
    .await;

    std::fs::remove_file(&third).expect("third file goes");
    let odd = plant(&music, &format!("{folder}/odd.flac"), "flac_full_02.flac");
    save_tags(
        &odd,
        &[
            TagEdit::verbatim(TagField::Title, vec!["Untitled Take".to_owned()]),
            TagEdit::verbatim(TagField::TrackNumber, vec!["9".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
        ],
    )
    .expect("odd file tagged");
    app.scan_library().await;
    let odd = rig
        .scan_store
        .track_at("music", &format!("{folder}/odd.flac"))
        .unwrap()
        .expect("odd file indexed");
    assert_eq!(
        rig.scan_store.album_for_track(&odd).unwrap().as_ref(),
        Some(&album)
    );
    let db = app.db();
    app.until("the album settles after the scan", || {
        let busy: i64 = db
            .query_row(
                "SELECT (SELECT COUNT(*) FROM library_identify_jobs \
                 WHERE state IN ('queued', 'running')) \
                 + (SELECT COUNT(*) FROM library_edition_remap_queue)",
                [],
                |row| row.get(0),
            )
            .expect("queues read");
        async move { (busy == 0).then_some(()) }
    })
    .await;
    HandMatchAlbum {
        album,
        fit,
        tracks,
        odd,
    }
}

/// One track identity row, if the file has one.
fn identity_of(db: &rusqlite::Connection, track: &str) -> Option<TrackRow> {
    use rusqlite::OptionalExtension as _;
    db.query_row(
        "SELECT recording_mbid, release_mbid, release_track_mbid, medium_position, \
         release_track_position, decision_source FROM local_track_external_identities \
         WHERE local_track_id = ?1",
        [track],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        },
    )
    .optional()
    .expect("identity reads")
}

/// The album's identity row: source, chooser and revision.
fn album_choice(db: &rusqlite::Connection, album: &str) -> (String, Option<String>, i64) {
    db.query_row(
        "SELECT decision_source, selected_by_user_id, row_revision \
         FROM local_album_external_identities WHERE local_album_id = ?1",
        [album],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .expect("album identity reads")
}

fn hand_match_row(db: &rusqlite::Connection, track: &str) -> Option<(String, String, bool)> {
    use rusqlite::OptionalExtension as _;
    db.query_row(
        "SELECT release_mbid, release_track_mbid, matched_by_user_id IS NOT NULL \
         FROM library_track_hand_matches WHERE local_track_id = ?1",
        [track],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .expect("hand matches read")
}

fn album_match_state(db: &rusqlite::Connection, album: &str) -> Option<String> {
    use rusqlite::OptionalExtension as _;
    db.query_row(
        "SELECT state FROM library_album_match_state WHERE local_album_id = ?1",
        [album],
        |row| row.get(0),
    )
    .optional()
    .expect("match state reads")
}

/// One management job as the operations page reads it.
async fn job_view(app: &TestApp, headers: &[(&str, &str)], job: &str) -> Value {
    let (status, body) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/previews/{job}"),
            headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// Wait for a management preview to be planned, apply it, and wait for
/// the write to succeed.
async fn run_management_job(app: &TestApp, headers: &[(&str, &str)], job: &str, token: &Value) {
    let ready = app
        .until("the preview is planned", || async {
            let view = job_view(app, headers, job).await;
            view["ready_for_confirmation"].as_bool()?.then_some(view)
        })
        .await;
    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/previews/{job}/apply"),
            headers,
            Some(json!({
                "preview_token": token,
                "expected_operation_row_revision": ready["operation_row_revision"],
                "idempotency_key": format!("apply-{job}"),
                "confirmation": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let state = app
        .until("the write ends", || async {
            let view = job_view(app, headers, job).await;
            let state = view["state"].as_str()?.to_owned();
            (!matches!(state.as_str(), "queued" | "running" | "ready")).then_some(state)
        })
        .await;
    assert_eq!(state, "succeeded");
}

/// One file of a plan, by id.
fn plan_file<'a>(plan: &'a Value, track: &str) -> &'a Value {
    plan["files"]
        .as_array()
        .expect("files")
        .iter()
        .find(|file| file["local_track_id"] == json!(track))
        .expect("file in the plan")
}

/// A curator matches a file nothing could place to the edition track whose
/// file went missing. The file then sits on that track as the person's
/// (the plan shows it matched by hand, the recycle bin refuses it), the
/// missing track's play and star move to it, the album is queued for
/// management and is not marked taken over. A scan and choosing the same
/// edition again keep the match. A tag edit written to the file after the
/// match holds "Undo match" back until that write is undone from History;
/// then "Undo match" puts the file back as it was, and the play and star
/// stay. On an edition the app picked, the match makes the edition the
/// person's, and the edition's own undo puts the album and the file back.
/// One carried from v2 already is a person's and keeps its source.
#[tokio::test]
async fn a_file_matched_by_hand_counts_as_its_track() {
    let rig = Rig::start("lib-hand-match").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let h = hand_match_album(&rig, "album-h").await;
    let db = app.db();
    let album = &h.album;
    let plan_uri = format!("/api/v3/library/albums/{album}/edition/plan");
    let file_uri = format!("/api/v3/library/albums/{album}/edition/files/{}", h.odd);
    let third = h.fit.tracks[2].id.clone();
    let plan = |uri: String| async move {
        let (status, body) = app.call("GET", &uri, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };

    let before = plan(plan_uri.clone()).await;
    assert_ne!(
        plan_file(&before, &h.odd)["fate"],
        json!("keep"),
        "{before}"
    );
    assert_eq!(
        before["tracks"][2]["local_track_id"],
        Value::Null,
        "{before}"
    );
    let prior = identity_of(&db, &h.odd);
    let release: String = db
        .query_row(
            "SELECT release_mbid FROM local_album_external_identities WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("album release");
    app.seed_with(
        "DELETE FROM library_management_automatic_queue WHERE local_album_id = ?1",
        [album],
    )
    .await;
    let carries = continuations(&db);

    let (status, body) = app
        .call(
            "PUT",
            &file_uri,
            &headers,
            Some(json!({
                "release_track_mbid": third,
                "expected_identity_revision": before["identity_revision"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let matched = identity_of(&db, &h.odd);
    assert_eq!(
        matched,
        Some((
            THIRD_RECORDING.to_owned(),
            Some(release.clone()),
            Some(third.clone()),
            Some(1),
            Some(3),
            "manual".to_owned(),
        ))
    );
    assert_eq!(
        hand_match_row(&db, &h.odd),
        Some((release.clone(), third.clone(), true))
    );
    let after = plan(plan_uri.clone()).await;
    let file = plan_file(&after, &h.odd);
    assert_eq!(
        (
            &file["fate"],
            &file["edition_position"],
            &file["matched_by_hand"],
            &file["match_written"]
        ),
        (&json!("keep"), &json!(3), &json!(true), &json!(false)),
        "{after}"
    );
    assert_eq!(after["missing_count"], json!(0), "{after}");
    assert_eq!(holdings(&db, &h.odd)[..2], [1, 1], "play and star moved");
    assert_eq!(holdings(&db, &h.tracks[2])[..2], [0, 0]);
    assert_eq!(continuations(&db), carries + 1);
    let count = |sql: &str| -> i64 {
        db.query_row(sql, [album], |row| row.get(0))
            .expect("count reads")
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM library_management_automatic_queue WHERE local_album_id = ?1"),
        1,
        "queued for management"
    );
    assert_eq!(
        count("SELECT COUNT(*) FROM library_album_takeovers WHERE local_album_id = ?1"),
        0,
        "not taken over"
    );
    assert_eq!(catalog_actions(&db, album, "track_matched"), 1);

    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album}/edition/extras/remove"),
            &headers,
            Some(json!({
                "track_ids": [h.odd],
                "expected_identity_revision": edition_revision(app, &headers, album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("FILE_KEEPS_ITS_PLACE"));

    // A scan, then the same edition chosen again: the match stays.
    app.scan_library().await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/library/albums/{album}/edition"),
            &headers,
            Some(json!({
                "release_mbid": h.fit.id,
                "expected_identity_revision": edition_revision(app, &headers, album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(identity_of(&db, &h.odd), matched);
    assert_eq!(
        plan_file(&plan(plan_uri.clone()).await, &h.odd)["matched_by_hand"],
        json!(true)
    );

    // A tag edit written to the file after the match: Undo match waits
    // until that write is undone from History.
    let page = "/api/v3/settings/library-management";
    let (status, saved) = app.call("GET", page, &headers, None).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let mut settings = saved.clone();
    let fields = settings.as_object_mut().expect("settings");
    fields.remove("settings_revision");
    fields.insert(
        "default_profile_id".to_owned(),
        json!(droppedneedle_library::management::settings::PICARD_ORGANIZER_PROFILE_ID),
    );
    let (status, body) = app
        .call(
            "PUT",
            page,
            &headers,
            Some(json!({
                "settings": settings,
                "expected_settings_revision": saved["settings_revision"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, editor) = app
        .call(
            "GET",
            &format!("/api/v3/library/management/tracks/{}/tag-editor", h.odd),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editor}");
    let (status, edit) = app
        .call(
            "POST",
            "/api/v3/library/management/tag-edit-previews",
            &headers,
            Some(json!({
                "local_track_id": h.odd,
                "mode": "save_override",
                "expected_settings_revision": editor["settings_revision"],
                "expected_policy_revision": editor["policy_revision"],
                "fields": [{"field_name": "title", "value": "Untitled Take (edited)"}],
                "idempotency_key": "hand-match-edit",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edit}");
    let edit_job = edit["job_id"].as_str().expect("edit job").to_owned();
    run_management_job(app, &headers, &edit_job, &edit["preview_token"]).await;
    assert_eq!(
        plan_file(&plan(plan_uri.clone()).await, &h.odd)["match_written"],
        json!(true)
    );
    let (status, body) = app
        .call(
            "DELETE",
            &format!(
                "{file_uri}?expected_identity_revision={}",
                edition_revision(app, &headers, album).await
            ),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("HAND_MATCH_WRITTEN"));
    let written = job_view(app, &headers, &edit_job).await;
    let (status, undo) = app
        .call(
            "POST",
            &format!("/api/v3/library/management/operations/{edit_job}/undo-preview"),
            &headers,
            Some(json!({
                "expected_operation_row_revision": written["operation_row_revision"],
                "idempotency_key": "hand-match-edit-undo",
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{undo}");
    let undo_job = undo["job_id"].as_str().expect("undo job").to_owned();
    run_management_job(app, &headers, &undo_job, &undo["preview_token"]).await;

    // Undo match: the file is back as it was; the play and star stay.
    let (status, body) = app
        .call(
            "DELETE",
            &format!(
                "{file_uri}?expected_identity_revision={}",
                edition_revision(app, &headers, album).await
            ),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(identity_of(&db, &h.odd), prior);
    assert_eq!(hand_match_row(&db, &h.odd), None);
    let undone = plan(plan_uri.clone()).await;
    let file = plan_file(&undone, &h.odd);
    assert_ne!(file["fate"], json!("keep"), "{undone}");
    assert_eq!(file["matched_by_hand"], json!(false));
    assert_eq!(holdings(&db, &h.odd)[..2], [1, 1], "play and star stay");
    let (status, body) = app
        .call(
            "DELETE",
            &format!(
                "{file_uri}?expected_identity_revision={}",
                edition_revision(app, &headers, album).await
            ),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], json!("NO_HAND_MATCH"));

    // An edition the app picked, left as a best guess.
    app.seed(&format!(
        "UPDATE local_album_external_identities SET decision_source = 'automatic', \
         selected_by_user_id = NULL, row_revision = row_revision + 1 \
         WHERE local_album_id = '{album}'; \
         UPDATE local_track_external_identities SET decision_source = 'automatic' \
         WHERE local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = '{album}'); \
         INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
         release_mbid, candidates_json, updated_at) \
         VALUES ('{album}', 'unconfirmed', 'CLOSE_CALL', '{release}', '[]', 1);"
    ))
    .await;
    let guessed = album_choice(&db, album);
    let before_guess = identity_of(&db, &h.odd);
    let revision = plan(plan_uri.clone()).await["identity_revision"].clone();
    let (status, body) = app
        .call(
            "PUT",
            &file_uri,
            &headers,
            Some(json!({"release_track_mbid": third, "expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["state"], json!("chosen"), "{body}");
    let chosen = album_choice(&db, album);
    assert_eq!(chosen.0, "manual");
    assert!(chosen.1.is_some(), "chosen by the curator");
    assert_eq!(album_match_state(&db, album), None);
    assert_eq!(catalog_actions(&db, album, "edition_confirmed"), 1);

    let (status, body) = app
        .call(
            "POST",
            &format!("/api/v3/library/albums/{album}/edition/undo"),
            &headers,
            Some(
                json!({"expected_identity_revision": edition_revision(app, &headers, album).await}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let back = album_choice(&db, album);
    assert_eq!((back.0.as_str(), &back.1), ("automatic", &guessed.1));
    assert_eq!(
        album_match_state(&db, album).as_deref(),
        Some("unconfirmed")
    );
    assert_eq!(identity_of(&db, &h.odd), before_guess);
    assert_eq!(
        plan_file(&plan(plan_uri.clone()).await, &h.odd)["matched_by_hand"],
        json!(false)
    );

    // An edition carried from v2.
    app.seed(&format!(
        "UPDATE local_album_external_identities SET decision_source = 'legacy_import', \
         selected_by_user_id = NULL, row_revision = row_revision + 1 \
         WHERE local_album_id = '{album}'; \
         DELETE FROM library_album_match_state WHERE local_album_id = '{album}';"
    ))
    .await;
    let revision = plan(plan_uri.clone()).await["identity_revision"].clone();
    let (status, body) = app
        .call(
            "PUT",
            &file_uri,
            &headers,
            Some(json!({"release_track_mbid": third, "expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let carried = album_choice(&db, album);
    assert_eq!(carried.0, "legacy_import", "v2's choice stays as it is");
    assert!(carried.1.is_none());
    rig.stop().await;
}

/// What a refused match must leave alone: the album's identity, its files'
/// rows, the record of matches, the takeover mark and the audit rows.
fn hand_match_world(db: &rusqlite::Connection, album: &str) -> (String, Vec<String>, [i64; 3]) {
    let identity: String = db
        .query_row(
            "SELECT decision_source || '|' || COALESCE(release_mbid, '') || '|' || row_revision \
             FROM local_album_external_identities WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("album identity reads");
    let rows = db
        .prepare(
            "SELECT t.id || '|' || COALESCE(i.release_mbid, '') || '|' || \
             COALESCE(i.release_track_mbid, '') || '|' || COALESCE(i.decision_source, '') || \
             '|' || COALESCE(i.row_revision, 0) FROM local_tracks t \
             LEFT JOIN local_track_external_identities i ON i.local_track_id = t.id \
             WHERE t.local_album_id = ?1 ORDER BY t.id",
        )
        .expect("rows prepare")
        .query_map([album], |row| row.get(0))
        .expect("rows read")
        .collect::<rusqlite::Result<Vec<String>>>()
        .expect("rows decode");
    let counts = [
        "SELECT COUNT(*) FROM library_track_hand_matches h \
         JOIN local_tracks t ON t.id = h.local_track_id WHERE t.local_album_id = ?1",
        "SELECT COUNT(*) FROM library_album_takeovers WHERE local_album_id = ?1",
        "SELECT COUNT(*) FROM library_catalog_actions WHERE local_album_id = ?1",
    ]
    .map(|sql| {
        db.query_row(sql, [album], |row| row.get(0))
            .expect("counts read")
    });
    (identity, rows, counts)
}

/// Every refusal of a match by hand, each with nothing changed: a stale
/// revision; a track another file holds by its stored row, and its twin, a
/// track the matcher places another file on that has no stored row; a file
/// already on a track; another album's file and a missing file; a track
/// not on the edition; a custom edition; "Leave unmanaged". A track only a
/// missing file holds can be taken. Choosing another edition ends the
/// match, so its undo then finds none to take back.
#[tokio::test]
async fn a_match_by_hand_is_refused_with_nothing_changed() {
    let rig = Rig::start("lib-hand-match-refusals").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let h = hand_match_album(&rig, "album-r").await;
    let music = app.config.root_app_dir.join("music");
    plant(&music, "elsewhere/01.flac", "flac_cjk_01.flac");
    app.scan_library().await;
    let elsewhere = rig
        .scan_store
        .track_at("music", "elsewhere/01.flac")
        .unwrap()
        .expect("another album's file");
    assert_ne!(
        rig.scan_store.album_for_track(&elsewhere).unwrap().as_ref(),
        Some(&h.album)
    );
    let db = app.db();
    let album = &h.album;
    let edition = format!("/api/v3/library/albums/{album}/edition");
    let revision = || async {
        let (status, body) = app.call("GET", &edition, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["identity_revision"].as_i64().expect("revision")
    };
    let put = |track: String, release_track: String, expected: i64| async move {
        app.call(
            "PUT",
            &format!("/api/v3/library/albums/{album}/edition/files/{track}"),
            &headers,
            Some(json!({
                "release_track_mbid": release_track,
                "expected_identity_revision": expected,
            })),
        )
        .await
    };
    let tracks = |n: usize| h.fit.tracks[n].id.clone();
    // The second file loses its stored row: the matcher still places it.
    app.seed_with(
        "DELETE FROM local_track_external_identities WHERE local_track_id = ?1",
        [&h.tracks[1]],
    )
    .await;

    let current = revision().await;
    let refusals: [(&str, String, String, i64, StatusCode, &str); 7] = [
        (
            "a stale revision",
            h.odd.clone(),
            tracks(2),
            current - 1,
            StatusCode::CONFLICT,
            "STALE_REVISION",
        ),
        (
            "a track another file holds",
            h.odd.clone(),
            tracks(0),
            current,
            StatusCode::CONFLICT,
            "EDITION_TRACK_TAKEN",
        ),
        (
            "a track the matcher gives another file",
            h.odd.clone(),
            tracks(1),
            current,
            StatusCode::CONFLICT,
            "EDITION_TRACK_TAKEN",
        ),
        (
            "a file already on a track",
            h.tracks[0].clone(),
            tracks(2),
            current,
            StatusCode::CONFLICT,
            "FILE_ALREADY_PLACED",
        ),
        (
            "another album's file",
            elsewhere.clone(),
            tracks(2),
            current,
            StatusCode::NOT_FOUND,
            "FILE_NOT_ON_ALBUM",
        ),
        (
            "a missing file",
            h.tracks[2].clone(),
            tracks(2),
            current,
            StatusCode::NOT_FOUND,
            "FILE_NOT_ON_ALBUM",
        ),
        (
            "a track not on the edition",
            h.odd.clone(),
            "not-a-track".to_owned(),
            current,
            StatusCode::BAD_REQUEST,
            "TRACK_NOT_ON_EDITION",
        ),
    ];
    for (case, track, release_track, expected, want, code) in refusals {
        let world = hand_match_world(&db, album);
        let (status, body) = put(track, release_track, expected).await;
        assert_eq!(status, want, "{case}: {body}");
        assert_eq!(body["error"]["code"], json!(code), "{case}: {body}");
        assert_eq!(
            hand_match_world(&db, album),
            world,
            "{case}: nothing changed"
        );
    }

    // A custom edition, then "Leave unmanaged": each undone afterwards.
    for (route, want, code) in [
        ("custom", StatusCode::CONFLICT, "CUSTOM_EDITION_KEEPS_FILES"),
        (
            "leave-unmanaged",
            StatusCode::BAD_REQUEST,
            "NO_EDITION_TO_PLAN",
        ),
    ] {
        let body = json!({
            "release_mbid": h.fit.id,
            "expected_identity_revision": revision().await,
        });
        let (status, sealed) = app
            .call("POST", &format!("{edition}/{route}"), &headers, Some(body))
            .await;
        assert_eq!(status, StatusCode::OK, "{route}: {sealed}");
        let world = hand_match_world(&db, album);
        let (status, refused) = put(h.odd.clone(), tracks(2), revision().await).await;
        assert_eq!(status, want, "{route}: {refused}");
        assert_eq!(refused["error"]["code"], json!(code), "{route}: {refused}");
        assert_eq!(
            hand_match_world(&db, album),
            world,
            "{route}: nothing changed"
        );
        let (status, undone) = app
            .call(
                "POST",
                &format!("{edition}/undo"),
                &headers,
                Some(json!({
                    "expected_identity_revision": edition_revision(app, &headers, album).await,
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{route}: {undone}");
    }

    // A track only a missing file holds is free.
    let (status, body) = put(h.odd.clone(), tracks(2), revision().await).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let file_uri = format!("{edition}/files/{}", h.odd);

    // Another edition chosen since: the match and its record end.
    let mut other = h.fit.clone();
    other.id = REL_2.to_owned();
    rig.identify.set_recall(RecallResult {
        releases: vec![h.fit.clone(), other.clone()],
        ..RecallResult::default()
    });
    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({
                "release_mbid": other.id,
                "expected_identity_revision": edition_revision(app, &headers, album).await,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let world = hand_match_world(&db, album);
    let current = edition_revision(app, &headers, album).await;
    let (status, body) = app
        .call(
            "DELETE",
            &format!("{file_uri}?expected_identity_revision={current}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], json!("NO_HAND_MATCH"));
    assert_eq!(hand_match_world(&db, album), world, "nothing changed");
    assert!(hand_match_row(&db, &h.odd).is_none(), "the record ended");
    rig.stop().await;
}

/// The release an album of junk-tagged files really is, and the release
/// the app guessed for them.
const JUNK_RIGHT: &str = "a1b2c3d4-0000-4000-8000-00000000a0a1";

const JUNK_GUESS: &str = "a1b2c3d4-0000-4000-8000-00000000a0a2";

/// A release of the junk album's three tracks, with the files' lengths:
/// `titles` per track, ids ending in `tag`.
fn junk_release(
    facts: &LocalAlbumFacts,
    tracks: &[String],
    tag: char,
    titles: [&str; 3],
) -> Release {
    Release {
        id: format!("a1b2c3d4-0000-4000-8000-00000000a0a{tag}"),
        release_group_id: format!("a1b2c3d4-0000-4000-8000-00000000b0b{tag}"),
        title: facts.title.clone(),
        artists: vec![CreditedArtist {
            id: "a1b2c3d4-0000-4000-8000-00000000c0c0".to_owned(),
            name: facts.album_artist_name.clone(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: tracks
            .iter()
            .enumerate()
            .map(|(index, track)| {
                let file = facts
                    .tracks
                    .iter()
                    .find(|file| file.local_track_id == *track)
                    .expect("file facts");
                ReleaseTrack {
                    isrcs: Vec::new(),
                    genres: Vec::new(),
                    id: format!("a1b2c3d4-0000-4000-8000-0000000{tag}d00{index}"),
                    recording_id: format!("a1b2c3d4-0000-4000-8000-0000000{tag}e00{index}"),
                    title: titles[index].to_owned(),
                    artists: Vec::new(),
                    disc: 1,
                    position: index as u32 + 1,
                    absolute_position: index as u32 + 1,
                    length_ms: file.duration_secs.map(|seconds| seconds * 1000),
                }
            })
            .collect(),
        ..Release::default()
    }
}

/// MusicBrainz with nothing to say, for the landing's reads of the library.
struct NoReleases;

impl droppedneedle_library::identify::sources::ReleaseSource for NoReleases {
    fn search<'a>(
        &'a self,
        _title: &'a str,
        _artist: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<
            Vec<droppedneedle_library::identify::sources::ReleaseHit>,
            droppedneedle_library::identify::sources::SourceError,
        >,
    > {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn release<'a>(
        &'a self,
        _mbid: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Option<Release>, droppedneedle_library::identify::sources::SourceError>,
    > {
        Box::pin(async { Ok(None) })
    }

    fn canonical_recording<'a>(
        &'a self,
        _mbid: &'a str,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Option<String>, droppedneedle_library::identify::sources::SourceError>,
    > {
        Box::pin(async { Ok(None) })
    }
}

/// A curator takes an album whose files are tagged only "Track 01" to
/// "Track 03", with no ids, to the release it really is, though no file
/// fits it. The app had guessed a release that placed the files. The plan
/// of the right release suggests each file's track by its number.
/// Choosing it is refused as before; "Use anyway" makes it the person's
/// edition with no file placed: every guessed track row goes, the album is
/// flagged as fitting no file, its "Looks wrong" mark is settled, and
/// "Looks right" has nothing to confirm. Each file then reaches its track
/// only by a match by hand, and undoing the only match flags the album
/// again. After a match an upgrade of the group finds no unmatched file to
/// replace by its guessed recording, and "Undo last change" puts the guess
/// back with its track rows and forgets the matches. Taken anyway again,
/// with the unconfirmed matches managed and the folder managed
/// automatically, the app writes nothing while a file is unmatched and
/// takes the album once the last one is.
#[tokio::test]
async fn a_curator_uses_an_edition_no_junk_tagged_file_fits() {
    use droppedneedle_acquire::landing::library::LibraryLanding;
    use droppedneedle_acquire::landing::ports::LandingLibrary as _;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::{TagEdit, save_tags};

    let rig = Rig::start("lib-junk-tagged").await;
    let app = &rig.app;
    let music = app.config.root_app_dir.join("music");
    for (number, fixture) in [
        (1, "flac_full_01.flac"),
        (2, "flac_full_02.flac"),
        (3, "flac_full_02.flac"),
    ] {
        let file = plant(&music, &format!("junk/{number:02}.flac"), fixture);
        save_tags(
            &file,
            &[
                TagEdit::verbatim(TagField::Title, vec![format!("Track {number:02}")]),
                TagEdit::verbatim(TagField::TrackNumber, vec![number.to_string()]),
                TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzArtistId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, Vec::new()),
            ],
        )
        .expect("junk tags saved");
    }
    let paused_at = rig.pause_identification().await;
    app.add_library_folder("music", &music).await;
    let tracks: Vec<String> = (1..=3)
        .map(|number| {
            rig.scan_store
                .track_at("music", &format!("junk/{number:02}.flac"))
                .unwrap()
                .expect("track indexed")
        })
        .collect();
    let album = rig
        .scan_store
        .album_for_track(&tracks[0])
        .unwrap()
        .expect("album");
    let facts = rig
        .identify_store
        .album_facts(&album)
        .unwrap()
        .expect("album facts");
    assert_eq!(facts.tracks.len(), 3, "one album of three files");
    let right = junk_release(
        &facts,
        &tracks,
        '1',
        ["Glass Harbour", "Northern Wire", "Quiet Engine"],
    );
    let guess = junk_release(&facts, &tracks, '2', ["Track 01", "Track 02", "Track 03"]);
    assert_eq!(
        (right.id.as_str(), guess.id.as_str()),
        (JUNK_RIGHT, JUNK_GUESS)
    );
    let pasted = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (offered, listed, late) = (guess.clone(), right.clone(), pasted.clone());
    rig.identify.recall_from(move |_| {
        let mut releases = vec![offered.clone()];
        if late.load(std::sync::atomic::Ordering::SeqCst) {
            releases.push(listed.clone());
        }
        RecallResult {
            releases,
            ..RecallResult::default()
        }
    });
    rig.resume_identification(paused_at).await;
    rig.identified(&album, 1).await;
    pasted.store(true, std::sync::atomic::Ordering::SeqCst);

    let db = app.db();
    let guessed: Vec<Option<TrackRow>> =
        tracks.iter().map(|track| identity_of(&db, track)).collect();
    for (row, track) in guessed.iter().zip(&guess.tracks) {
        assert_eq!(
            row.as_ref().map(|row| row.0.as_str()),
            Some(track.recording_id.as_str()),
            "the guess placed each file"
        );
    }
    let guessed_album = album_choice(&db, &album);

    let admin = app.login_admin().await;
    let admin = [("authorization", admin.as_str())];
    let curator = app.login_user("curator").await;
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/admin/users/{}/role", curator.user_id),
            &admin,
            Some(json!({"role": "trusted"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let headers = [("authorization", curator.authorization.as_str())];
    let edition = format!("/api/v3/library/albums/{album}/edition");

    let (status, plan) = app
        .call(
            "GET",
            &format!("{edition}/plan?release_mbid={JUNK_RIGHT}"),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["kept_count"], json!(0), "{plan}");
    for (track, release_track) in tracks.iter().zip(&right.tracks) {
        assert_eq!(
            plan_file(&plan, track)["suggested"]["release_track_mbid"],
            json!(release_track.id),
            "{plan}"
        );
    }

    let revision = edition_revision(app, &headers, &album).await;
    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({"release_mbid": JUNK_RIGHT, "expected_identity_revision": revision})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], json!("EDITION_FITS_NO_FILE"));
    assert_eq!(album_choice(&db, &album), guessed_album, "nothing changed");
    let (status, body) = app
        .call(
            "PUT",
            &format!("/api/v3/library/albums/{album}/looks-wrong"),
            &headers,
            Some(json!({"looks_wrong": true})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({
                "release_mbid": JUNK_RIGHT,
                "expected_identity_revision": revision,
                "use_anyway": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["retag_files"], json!([]), "{body}");
    assert_eq!(body["status"]["release_mbid"], json!(JUNK_RIGHT), "{body}");
    assert_eq!(
        body["status"]["reason"]["code"],
        json!("CHOSEN_EDITION_FITS_NO_FILE"),
        "{body}"
    );
    let (source, chooser, _) = album_choice(&db, &album);
    assert_eq!(
        (source.as_str(), chooser.as_deref()),
        ("manual", Some(curator.user_id.as_str()))
    );
    for track in &tracks {
        assert_eq!(identity_of(&db, track), None, "no guessed track survives");
    }
    assert_eq!(album_match_state(&db, &album).as_deref(), Some("unmatched"));
    let forced: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_catalog_actions WHERE local_album_id = ?1 \
             AND action_kind = 'edition_choice' AND json_extract(after_json, '$.use_anyway') = 1",
            [&album],
            |row| row.get(0),
        )
        .expect("audit reads");
    assert_eq!(forced, 1, "the audit says it was taken anyway");
    let marks: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_album_looks_wrong WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("marks read");
    assert_eq!(marks, 0, "taking the edition settles its Looks wrong marks");
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/confirm"),
            &headers,
            Some(json!({"expected_identity_revision": body["status"]["identity_revision"]})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], json!("NOTHING_TO_CONFIRM"));

    // Each match answers the revision the next one sends.
    let match_file = |index: usize, revision: &Value| {
        let uri = format!("{edition}/files/{}", tracks[index]);
        let body = json!({
            "release_track_mbid": right.tracks[index].id,
            "expected_identity_revision": revision,
        });
        async move { app.call("PUT", &uri, &headers, Some(body)).await }
    };
    let revision = json!(edition_revision(app, &headers, &album).await);
    let (status, body) = match_file(0, &revision).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["reason"]["code"], json!("CHOSEN"), "{body}");
    assert_eq!(
        identity_of(&db, &tracks[0]).map(|row| (row.2, row.5)),
        Some((Some(right.tracks[0].id.clone()), "manual".to_owned()))
    );

    // Undoing the only match flags the album again.
    let (status, body) = app
        .call(
            "DELETE",
            &format!(
                "{edition}/files/{}?expected_identity_revision={}",
                tracks[0], body["identity_revision"]
            ),
            &headers,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["reason"]["code"],
        json!("CHOSEN_EDITION_FITS_NO_FILE"),
        "{body}"
    );
    assert_eq!(identity_of(&db, &tracks[0]), None);
    let (status, body) = match_file(0, &body["identity_revision"]).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // An upgrade of the group: an unmatched file is no copy of the song
    // its guess named.
    let landing = LibraryLanding::new(
        &app.state().library,
        crate::common::library::every_priority(Arc::new(NoReleases)),
    );
    let group = right.release_group_id.as_str();
    for index in 1..3 {
        let copies = landing
            .owned_copies(
                group,
                None,
                JUNK_RIGHT,
                &right.tracks[index].id,
                &guess.tracks[index].recording_id,
            )
            .await
            .expect("copies read");
        assert!(
            copies
                .iter()
                .all(|copy| !tracks[1..].contains(&copy.track_id)),
            "{copies:?}"
        );
    }

    // "Undo last change" after a match: the guess is back.
    let (status, body) = app
        .call(
            "POST",
            &format!("{edition}/undo"),
            &headers,
            Some(json!({"expected_identity_revision": body["identity_revision"]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(album_choice(&db, &album).0, guessed_album.0);
    let restored: Vec<Option<TrackRow>> =
        tracks.iter().map(|track| identity_of(&db, track)).collect();
    assert_eq!(restored, guessed, "the guess's track rows are back");
    for track in &tracks {
        assert!(
            hand_match_row(&db, track).is_none(),
            "the matches are forgotten"
        );
    }

    // Taken anyway again, with the unconfirmed matches managed and the
    // folder managed automatically: nothing is written until every file
    // has its track.
    let (status, body) = app
        .call(
            "PUT",
            &edition,
            &headers,
            Some(json!({
                "release_mbid": JUNK_RIGHT,
                "expected_identity_revision": edition_revision(app, &headers, &album).await,
                "use_anyway": true,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let page = "/api/v3/settings/edition-preferences";
    let (status, mut preferences) = app.call("GET", page, &admin, None).await;
    assert_eq!(status, StatusCode::OK, "{preferences}");
    preferences["manage_unconfirmed"] = json!(true);
    let (status, body) = app.call("PUT", page, &admin, Some(preferences)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    activate_automatic_folder(app, &admin, false).await;
    let bytes = || -> Vec<Vec<u8>> {
        (1..=3)
            .map(|number| {
                std::fs::read(music.join(format!("junk/{number:02}.flac"))).expect("file reads")
            })
            .collect()
    };
    let before_bytes = bytes();
    let runs = || -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM library_management_job_snapshots s \
             WHERE EXISTS (SELECT 1 FROM json_each(s.selection_json, '$.ids') WHERE value = ?1)",
            [&album],
            |row| row.get(0),
        )
        .expect("runs read")
    };
    let runs_before = runs();
    let mut revision = json!(edition_revision(app, &headers, &album).await);
    for index in 0..2 {
        let (status, body) = match_file(index, &revision).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["files_by_itself"],
            json!(false),
            "a file is unmatched: {body}"
        );
        revision = body["identity_revision"].clone();
    }
    assert_eq!(runs(), runs_before, "nothing planned for the album");
    assert!(before_bytes == bytes(), "nothing written");
    let (status, body) = match_file(2, &revision).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["files_by_itself"],
        json!(true),
        "every file has its track: {body}"
    );
    rig.stop().await;
}

/// Each edition action sends the identity revision the page read. One read
/// before the album's edition changed is refused with `STALE_REVISION`, and
/// nothing changes: no choice, hand back, confirmation, undo, recycled
/// extra or undone match.
#[tokio::test]
async fn edition_actions_refuse_a_stale_revision() {
    let rig = Rig::start("lib-edition-stale").await;
    let app = &rig.app;
    let auth = app.login_admin().await;
    let headers = [("authorization", auth.as_str())];
    let h = hand_match_album(&rig, "album-s").await;
    let db = app.db();
    let album = &h.album;
    let edition = format!("/api/v3/library/albums/{album}/edition");
    let file_uri = format!("{edition}/files/{}", h.odd);
    let revision = || async {
        let (status, body) = app.call("GET", &edition, &headers, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["identity_revision"].as_i64().expect("revision")
    };
    let indexed = || -> i64 {
        db.query_row(
            "SELECT COUNT(*) FROM local_tracks WHERE local_album_id = ?1 \
             AND availability = 'indexed'",
            [album],
            |row| row.get(0),
        )
        .expect("tracks counted")
    };
    let refused = |case: &'static str, method: &'static str, uri: String, body: Option<Value>| {
        let (db, headers) = (&db, &headers);
        async move {
            let (world, files) = (hand_match_world(db, album), indexed());
            let (status, answer) = app.call(method, &uri, headers, body).await;
            assert_eq!(status, StatusCode::CONFLICT, "{case}: {answer}");
            assert_eq!(
                answer["error"]["code"],
                json!("STALE_REVISION"),
                "{case}: {answer}"
            );
            assert_eq!(
                hand_match_world(db, album),
                world,
                "{case}: nothing changed"
            );
            assert_eq!(indexed(), files, "{case}: no file recycled");
        }
    };

    let stale = revision().await - 1;
    let body = || Some(json!({"expected_identity_revision": stale}));
    refused(
        "choose",
        "PUT",
        edition.clone(),
        Some(json!({"release_mbid": h.fit.id, "expected_identity_revision": stale})),
    )
    .await;
    refused(
        "hand back",
        "DELETE",
        format!("{edition}?expected_identity_revision={stale}"),
        None,
    )
    .await;
    refused("confirm", "POST", format!("{edition}/confirm"), body()).await;
    refused("undo", "POST", format!("{edition}/undo"), body()).await;
    refused(
        "remove extras",
        "POST",
        format!("{edition}/extras/remove"),
        Some(json!({"track_ids": [h.odd], "expected_identity_revision": stale})),
    )
    .await;

    // A file matched by hand, then its undo sent with the revision read
    // before the match.
    let before = revision().await;
    let (status, body) = app
        .call(
            "PUT",
            &file_uri,
            &headers,
            Some(json!({
                "release_track_mbid": h.fit.tracks[2].id,
                "expected_identity_revision": before,
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = revision().await;
    let stale = if after == before { before - 1 } else { before };
    refused(
        "undo match",
        "DELETE",
        format!("{file_uri}?expected_identity_revision={stale}"),
        None,
    )
    .await;
    rig.stop().await;
}

/// Rewrite the total-sample count in a FLAC file's STREAMINFO so the file
/// reads `seconds` longer. The frames stay as they were.
fn lengthen_flac(path: &Path, seconds: f64) {
    let mut bytes = std::fs::read(path).expect("file reads");
    let stream = bytes
        .windows(4)
        .position(|window| window == b"fLaC")
        .expect("a FLAC stream");
    // After the marker and the block header: block and frame sizes (10
    // bytes), then sample rate (20 bits), channels (3), bits per sample
    // (5) and total samples (36).
    let at = stream + 8 + 10;
    let packed = u64::from_be_bytes(bytes[at..at + 8].try_into().expect("eight bytes"));
    let samples_mask = (1u64 << 36) - 1;
    let rate = packed >> 44;
    let samples = (packed & samples_mask) + (seconds * rate as f64) as u64;
    let packed = (packed & !samples_mask) | samples;
    bytes[at..at + 8].copy_from_slice(&packed.to_be_bytes());
    std::fs::write(path, bytes).expect("file writes");
}

/// A track re-ripped over the file the app wrote, with its title edited
/// by hand: its audio changed, so it is a new copy of the same recording,
/// not a hand edit. The scan forgets the app's record and says so in the
/// album's history; automatic management writes the edition into the
/// copy, and undoing that run gives the copy back as it came.
#[tokio::test]
async fn a_re_ripped_track_is_managed_again_and_undo_gives_it_back() {
    use droppedneedle_library::catalog_actions::history::HistoryKind;
    use droppedneedle_library::catalog_actions::history::album_history;
    use droppedneedle_library::publish::record::record;
    use droppedneedle_library::tags::read::read_scan_metadata;
    use droppedneedle_library::tags::{AudioFormat, TagField, read_fields, save_tags};

    let managed = ManagedLibrary::start("lib-new-copy", |_| {}).await;
    let (album, tracks) = managed.add_album("first", 2).await;
    managed.activate().await;
    managed.look(&album).await;
    let track = &tracks[0];
    let has_record = |track: &str| record(&managed.db(), track).expect("record reads").exists();
    assert!(
        tracks.iter().all(|track| has_record(track)),
        "the app wrote both files"
    );
    // The scan reads the app's write, which named the album anew.
    rescan(&managed.library).await;
    assert!(
        tracks.iter().all(|track| has_record(track)),
        "the app's own write"
    );
    let title =
        |path: &Path| read_fields(track_file(path)).expect("tags read")[&TagField::Title].clone();

    let file = managed.path(track);
    let before = read_scan_metadata(track_file(&file), AudioFormat::Flac)
        .expect("reads")
        .1
        .duration_seconds
        .expect("a length");
    let rip = managed.scratch.join("rip.flac");
    std::fs::copy(&file, &rip).expect("copied to scratch");
    save_tags(&rip, &[title_edit("First 1 (rip)")]).expect("retagged");
    lengthen_flac(&rip, 2.0);
    let after = read_scan_metadata(track_file(&rip), AudioFormat::Flac)
        .expect("reads")
        .1
        .duration_seconds
        .expect("a length");
    assert!((after - before - 2.0).abs() < 0.01, "{before} -> {after}");
    std::fs::copy(&rip, &file).expect("the copy put at the track's path");
    managed
        .db()
        .execute("DELETE FROM library_management_automatic_queue", [])
        .expect("queue emptied");
    rescan(&managed.library).await;

    assert!(!has_record(track), "the record is forgotten");
    assert!(has_record(&tracks[1]));
    let actions = "SELECT COUNT(*) FROM library_catalog_actions \
                   WHERE action_kind = 'new_copy_at_path'";
    assert_eq!(managed.count(actions), 1);
    let named: (String, String, f64, f64) = managed
        .db()
        .query_row(
            "SELECT a.local_album_id, json_extract(t.value, '$.track_id'), \
             json_extract(t.value, '$.before.seconds'), json_extract(t.value, '$.after.seconds') \
             FROM library_catalog_actions a, json_each(a.after_json, '$.tracks') t \
             WHERE a.action_kind = 'new_copy_at_path' AND a.reason_code = 'NEW_COPY_AT_PATH'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("one track named");
    assert_eq!(named, (album.clone(), track.clone(), before, after));
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after 1970")
        .as_secs_f64();
    let told: Vec<(HistoryKind, usize, Vec<String>)> =
        album_history(&managed.db(), &album, "admin", now)
            .expect("history reads")
            .expect("album live")
            .into_iter()
            .map(|entry| (entry.kind, entry.track_count, entry.track_titles))
            .collect();
    assert_eq!(
        told,
        vec![(
            HistoryKind::TracksNewCopy,
            1,
            vec!["First 1 (rip)".to_owned()]
        )]
    );
    assert_eq!(
        managed.count(&format!(
            "SELECT COUNT(*) FROM library_management_automatic_queue \
             WHERE local_album_id = '{album}' AND not_before_at < 1000000000000000000"
        )),
        1,
        "the album is queued"
    );

    let runs = managed.automatic_runs().len();
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album), None);
    let all = managed.automatic_runs();
    assert_eq!(all.len(), runs + 1, "one new run");
    assert_eq!(all.last().expect("a run").0, "succeeded");
    let file = managed.path(track);
    assert_eq!(title(&file), vec!["first 1".to_owned()]);
    let written = managed.recorded(track);
    assert!(written.is_some(), "the app recorded the bytes it placed");

    rescan(&managed.library).await;
    assert_eq!(
        managed.count(actions),
        1,
        "the app's own write is no new copy"
    );
    assert_eq!(managed.recorded(track), written);

    let management = managed.management();
    let (history, _) = management.history(Default::default()).expect("history");
    let run = history
        .iter()
        .find(|item| item.origin == "scan_discovered")
        .expect("the run")
        .job
        .id
        .clone();
    let detail = management.detail(&run).expect("detail");
    let undo = management
        .undo_preview(&run, detail.job.row_revision, "undo-new-copy", "admin")
        .expect("undo preview");
    assert!(
        management_step(&managed.library).await,
        "undo planning runs"
    );
    let undone = management_apply(&managed.library, &undo).await;
    assert_eq!(undone.job.state.as_str(), "succeeded");
    assert_eq!(
        title(&managed.path(track)),
        vec!["First 1 (rip)".to_owned()]
    );
    assert_eq!(managed.mark(&album).as_deref(), Some("run_undone"));
}

/// A library carried from v2: two albums matched to exact releases whose
/// documents the upgrade did not bring, their artist linked by v2. The
/// first sweep after the start keeps the link. Once identification runs,
/// an idle pass fetches each missing document once: the one MusicBrainz
/// has proves the artist on its album, and the album whose release it no
/// longer has is offered for identification again.
#[tokio::test]
async fn a_carried_library_fetches_its_release_documents_and_keeps_its_links() {
    use droppedneedle_library::identify::sources::ReleaseAnswer;

    const ARTIST: &str = "33333333-3333-4333-8333-333333333333";
    const GROUP: &str = "44444444-4444-4444-8444-444444444444";
    let rig = Rig::start("lib-carried-documents").await;
    let paused = rig.pause_identification().await;
    let music = rig.app.config.root_app_dir.join("music");
    plant(&music, "a/01.flac", "flac_full_01.flac");
    plant(&music, "b/01.flac", "flac_full_01.flac");
    rig.app.add_library_folder("music", &music).await;
    let store = &rig.scan_store;
    let track_a = store.track_at("music", "a/01.flac").unwrap().expect("a/01");
    let track_b = store.track_at("music", "b/01.flac").unwrap().expect("b/01");
    let album_a = store.album_for_track(&track_a).unwrap().expect("album a");
    let album_b = store.album_for_track(&track_b).unwrap().expect("album b");
    let db = rig.app.db();
    let text = |sql: &str| texts(&db, sql);
    let artist = text(&format!(
        "SELECT album_artist_id FROM local_albums WHERE id = '{album_a}'"
    ))[0]
        .clone();
    let credited = text(&format!(
        "SELECT COALESCE(credited_name, '') FROM local_album_artists \
         WHERE local_album_id = '{album_a}' AND position = 0"
    ))[0]
        .clone();
    drop(db);

    // The rows as the upgrade leaves them: matches, track mappings and the
    // artist's link carried, no release document, proof or queued job, and
    // no file artist ids on the carried credits.
    let Rig {
        app,
        identify,
        contrib,
        scan_store,
        identify_store,
        settled_at,
    } = rig;
    let (app, ()) = app
        .while_stopped(|config| {
            let db = droppedneedle_kernel::db::open_connection(&config.library_db_path)
                .expect("database opens");
            db.execute_batch(&format!(
                "DELETE FROM local_album_external_identities; \
                 DELETE FROM local_track_external_identities; \
                 DELETE FROM library_album_match_state; \
                 DELETE FROM library_identify_jobs; \
                 DELETE FROM library_artist_credit_proofs; \
                 DELETE FROM library_artist_reconciliation_state; \
                 DELETE FROM library_management_metadata_snapshots; \
                 DELETE FROM local_artist_external_identities; \
                 UPDATE local_album_artists SET artist_mbid = NULL; \
                 UPDATE local_track_artists SET artist_mbid = NULL; \
                 INSERT INTO local_album_external_identities (local_album_id, provider, \
                 release_group_mbid, release_mbid, decision_source, selected_at) VALUES \
                 ('{album_a}', 'musicbrainz', '{GROUP}', '{REL_1}', 'automatic', 1), \
                 ('{album_b}', 'musicbrainz', '{GROUP}', '{REL_2}', 'automatic', 1); \
                 INSERT INTO local_track_external_identities (local_track_id, provider, \
                 recording_mbid, release_mbid, release_track_mbid, decision_source, \
                 selected_at) VALUES \
                 ('{track_a}', 'musicbrainz', 'rec-1', '{REL_1}', 'rt-1', 'automatic', 1), \
                 ('{track_b}', 'musicbrainz', 'rec-1', '{REL_2}', 'rt-1', 'automatic', 1); \
                 INSERT INTO local_artist_external_identities (local_artist_id, provider, \
                 provider_artist_id, decision_source, selected_at) \
                 VALUES ('{artist}', 'musicbrainz', '{ARTIST}', 'automatic', 1);"
            ))
            .expect("carried rows seed");
        })
        .await;
    let rig = Rig {
        app,
        identify,
        contrib,
        scan_store,
        identify_store,
        settled_at,
    };
    let db = rig.app.db();
    let link = format!(
        "SELECT provider_artist_id || ' ' || decision_source \
         FROM local_artist_external_identities WHERE local_artist_id = '{artist}'"
    );
    let reasons = format!(
        "SELECT local_album_id || ' ' || state || ' ' || reason_code \
         FROM library_artist_reconciliation_state \
         WHERE local_album_id IN ('{album_a}', '{album_b}') ORDER BY local_album_id = '{album_b}'"
    );
    let waiting = vec![
        format!("{album_a} waiting_for_identity RELEASE_DOCUMENT_MISSING"),
        format!("{album_b} waiting_for_identity RELEASE_DOCUMENT_MISSING"),
    ];
    rig.app
        .until("the first sweep looks at both albums", || {
            let done = texts(&db, &reasons) == waiting;
            async move { done.then_some(()) }
        })
        .await;
    assert_eq!(texts(&db, &link), [format!("{ARTIST} automatic")]);

    let credit = CreditedArtist {
        id: ARTIST.to_owned(),
        name: credited.clone(),
        sort_name: None,
        join: String::new(),
        disambiguation: None,
    };
    rig.identify.set_document(
        REL_1,
        ReleaseAnswer::Found(Box::new(Release {
            id: REL_1.to_owned(),
            release_group_id: GROUP.to_owned(),
            title: "Album".to_owned(),
            artists: vec![credit.clone()],
            tracks: vec![ReleaseTrack {
                id: "rt-1".to_owned(),
                recording_id: "rec-1".to_owned(),
                title: "Song 1".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                artists: vec![credit],
                ..ReleaseTrack::default()
            }],
            ..Release::default()
        })),
    );
    rig.identify.set_document(REL_2, ReleaseAnswer::Missing);
    rig.resume_identification(paused).await;
    let proved = format!("{album_a} projected CREDITS_LINE_UP");
    let offered = format!(
        "SELECT local_album_id FROM library_identify_jobs WHERE local_album_id = '{album_b}'"
    );
    rig.app
        .until(
            "the documents are fetched, the album proved and the other offered",
            || {
                let done = texts(&db, &reasons).first() == Some(&proved)
                    && !texts(&db, &offered).is_empty();
                async move { done.then_some(()) }
            },
        )
        .await;
    assert_eq!(texts(&db, &link), [format!("{ARTIST} automatic")]);
    assert_eq!(
        texts(
            &db,
            &format!(
                "SELECT subject_kind || ' ' || artist_mbid FROM library_artist_credit_proofs \
                 WHERE local_artist_id = '{artist}' ORDER BY subject_kind"
            )
        ),
        [format!("album {ARTIST}"), format!("track {ARTIST}")]
    );
    let finished = format!(
        "SELECT state FROM library_identify_jobs WHERE local_album_id = '{album_b}' \
         AND state NOT IN ('queued', 'running')"
    );
    rig.app
        .until("the other album is identified again", || {
            let done = !texts(&db, &finished).is_empty();
            async move { done.then_some(()) }
        })
        .await;
    assert_eq!(
        texts(&db, &reasons).get(1),
        Some(&format!("{album_b} waiting_for_identity RELEASE_NOT_FOUND"))
    );
    let asked = rig.identify.documents_asked();
    assert_eq!(
        asked.iter().filter(|id| *id == REL_1).count(),
        1,
        "{asked:?}"
    );
    assert_eq!(
        asked.iter().filter(|id| *id == REL_2).count(),
        1,
        "{asked:?}"
    );
    rig.stop().await;
}

/// A small solid PNG of `colour`, standing in for a cover.
fn cover_png(colour: [u8; 3]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbImage::from_pixel(8, 8, image::Rgb(colour))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .expect("png");
    bytes
}

/// Scripted outside sources whose archive has `edition` as the matched
/// edition's own front, and another cover as the one the pages show.
fn edition_sources(
    edition: Result<Option<Vec<u8>>, String>,
) -> Arc<droppedneedle_library::test_support::ScriptedEnrichment> {
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::test_support::ScriptedEnrichment;
    let cover = |bytes: Vec<u8>| Cover {
        bytes,
        mime: "image/png".to_owned(),
    };
    Arc::new(ScriptedEnrichment {
        cover: Some(cover(cover_png([20, 200, 20]))),
        edition: std::sync::Mutex::new(Some(edition.map(|found| found.map(cover)))),
        ..Default::default()
    })
}

/// A profile that keeps albums where they are and writes cover files with
/// the edition's archive cover.
fn edition_cover_profile(
    profile: &mut droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) {
    profile.organization.rename_enabled = false;
    profile.organization.move_enabled = false;
    profile.artwork.embedded_enabled = false;
    profile.artwork.external_enabled = true;
    profile.artwork.use_edition_cover = true;
}

/// With the profile's edition cover on, an album matched to an accepted
/// release has its folder's one cover file replaced by the archive's front
/// for that release, in its own name and permission bits; the old one goes
/// to the recycle bin and a second run changes nothing. Undo puts the old
/// one back, and it stays the person's: a later "Restore originals" keeps
/// it. A run with the setting off leaves it alone, and "Restore originals"
/// after a replacement puts the album's first cover back.
#[tokio::test]
async fn the_edition_cover_replaces_a_cover_file_and_undo_and_restore_bring_it_back() {
    use std::os::unix::fs::PermissionsExt as _;
    let archive = cover_png([30, 30, 200]);
    let own = cover_png([200, 30, 30]);
    let sources = edition_sources(Ok(Some(archive.clone())));
    let managed =
        ManagedLibrary::scripted("lm-edition-cover", edition_cover_profile, sources.clone()).await;
    let (album, _) = managed.add_album("edition", 1).await;
    let cover = managed.music.join("edition/cover.png");
    std::fs::write(&cover, &own).unwrap();
    std::fs::set_permissions(&cover, std::fs::Permissions::from_mode(0o640)).unwrap();
    let held = || std::fs::read(&cover).expect("cover reads");

    let (run, generated) = managed.run_album(&album, "replace").await;
    assert_eq!(generated, ["edition/cover.png"]);
    assert_eq!(held(), archive, "the edition's cover replaced the file");
    assert_eq!(
        std::fs::metadata(&cover).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert_eq!(
        managed.binned(),
        std::slice::from_ref(&own),
        "the old one is in the bin"
    );
    assert_eq!(sources.edition_asks.lock().unwrap().len(), 1);
    let (_, generated) = managed.run_album(&album, "again").await;
    assert!(generated.is_empty(), "a second run changes nothing");

    let undo = managed.undo_run(&run, "undo").await;
    assert!(
        undo.iter()
            .flat_map(|item| &item.diff.generated)
            .any(|file| file.destination_relative_path == "edition/cover.png"),
        "the undo preview lists the cover it puts back"
    );
    assert_eq!(held(), own, "undo put the old cover back");

    managed.use_edition_cover(false);
    let (_, generated) = managed.run_album(&album, "off").await;
    assert!(generated.is_empty(), "with the setting off the cover stays");
    managed.restore_album(&album, "restore-after-undo").await;
    assert_eq!(held(), own, "the cover undo put back is kept");

    managed.use_edition_cover(true);
    managed.run_album(&album, "replace-again").await;
    assert_eq!(held(), archive);
    managed.restore_album(&album, "restore").await;
    assert_eq!(held(), own, "restore puts the album's first cover back");
}

/// The edition's cover never replaces a cover file where it may not: a best
/// guess or an album marked as looking wrong is never asked about, a shared
/// folder keeps its cover, an archive that cannot answer changes no file,
/// and a match marked wrong after its preview is refused at apply.
#[tokio::test]
async fn the_edition_cover_replaces_nothing_it_may_not() {
    use droppedneedle_kernel::runtime_config::sections::EditionPreferences;
    use droppedneedle_library::management::enrich::Cover;
    use droppedneedle_library::management::models::SelectionKind;
    let archive = cover_png([30, 30, 200]);
    let own = cover_png([200, 30, 30]);
    let sources = edition_sources(Ok(Some(archive.clone())));
    let managed = ManagedLibrary::scripted(
        "lm-edition-cover-left",
        edition_cover_profile,
        sources.clone(),
    )
    .await;
    let asks = || sources.edition_asks.lock().unwrap().len();

    let (guess, _) = managed.add_album("guess", 1).await;
    let (wrong, _) = managed.add_album("wrong", 1).await;
    let (shared, _) = managed.add_album("shared", 1).await;
    let (down, _) = managed.add_album("down", 1).await;
    let (late, late_tracks) = managed.add_album("late", 1).await;
    for folder in ["guess", "wrong", "shared", "down", "late"] {
        std::fs::write(managed.music.join(format!("{folder}/cover.png")), &own).unwrap();
    }
    let store = managed.library.settings.store();
    let mut preferences = store.get::<EditionPreferences>().expect("preferences read");
    preferences.manage_unconfirmed = true;
    store.save_blocking(preferences).expect("preferences saved");
    managed
        .library
        .scan_store
        .db()
        .run_sql(&format!(
            "INSERT INTO library_album_match_state (local_album_id, state, reason_code, \
             updated_at) VALUES ('{guess}', 'unconfirmed', 'LOW_CONFIDENCE', 0)"
        ))
        .expect("a best guess");
    managed
        .library
        .scan_store
        .db()
        .run_sql(&format!(
            "INSERT INTO library_album_looks_wrong (local_album_id, user_id, created_at) \
             VALUES ('{wrong}', 'admin', 1)"
        ))
        .expect("marked as looking wrong");
    managed
        .library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('other-artist', 'Other', 'other', 'person', 1, 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
             created_at, updated_at) VALUES ('other-album', 'music', 'other', 'Other', \
             'other', 'Other', 'other', 'other-artist', 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES ('other-track', 'other-album', 'music', \
             '/elsewhere/zz.flac', 'shared/zz.flac', 'other-hash', 1, 1, 's1', 'Other', \
             'other', 'Other', 'other', 'flac', 'indexed', 'scan', 1, 'automatic');",
        )
        .expect("another album in the folder");

    let (_, generated) = managed.run_album(&guess, "guess").await;
    assert!(generated.is_empty(), "best guess");
    assert_eq!(asks(), 0, "a best guess is never asked about");
    assert_eq!(
        std::fs::read(managed.music.join("guess/cover.png")).unwrap(),
        own,
        "best guess"
    );

    let (_, generated) = managed.run_album(&wrong, "wrong").await;
    assert!(generated.is_empty(), "looks wrong");
    assert_eq!(
        asks(),
        0,
        "an album marked as looking wrong is never asked about"
    );
    assert_eq!(
        std::fs::read(managed.music.join("wrong/cover.png")).unwrap(),
        own,
        "looks wrong"
    );

    let (_, generated) = managed.run_album(&shared, "shared").await;
    assert!(generated.is_empty(), "shared folder");
    assert_eq!(asks(), 1, "shared folder");
    assert_eq!(
        std::fs::read(managed.music.join("shared/cover.png")).unwrap(),
        own,
        "shared folder"
    );

    *sources.edition.lock().unwrap() = Some(Err("the archive answered 503".to_owned()));
    let (_, generated) = managed.run_album(&down, "down").await;
    assert!(generated.is_empty(), "archive down");
    assert_eq!(asks(), 2, "archive down");
    assert_eq!(
        std::fs::read(managed.music.join("down/cover.png")).unwrap(),
        own,
        "an archive that cannot answer changes no file"
    );
    assert_eq!(managed.binned(), Vec::<Vec<u8>>::new(), "archive down");

    *sources.edition.lock().unwrap() = Some(Ok(Some(Cover {
        bytes: archive,
        mime: "image/png".to_owned(),
    })));
    let track = managed.path(&late_tracks[0]);
    let before = file_sha256(&track);
    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&late], "late")
        .await;
    assert!(
        items
            .iter()
            .flat_map(|item| &item.diff.generated)
            .any(|file| file.destination_relative_path == "late/cover.png"),
        "the preview replaces the cover"
    );
    managed
        .library
        .scan_store
        .db()
        .run_sql(&format!(
            "INSERT INTO library_album_looks_wrong (local_album_id, user_id, created_at) \
             VALUES ('{late}', 'admin', 1)"
        ))
        .expect("marked as looking wrong");
    management_apply(&managed.library, &handle).await;
    let results = managed
        .management()
        .results(&handle.job_id, -1, 50, None)
        .expect("results");
    assert!(
        results.items.iter().any(|item| item
            .failure
            .as_ref()
            .is_some_and(|reason| reason.code == "MATCH_CHANGED")),
        "{:?}",
        results
            .items
            .iter()
            .map(|item| &item.failure)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        std::fs::read(managed.music.join("late/cover.png")).unwrap(),
        own,
        "marked wrong after the preview"
    );
    assert_eq!(file_sha256(&track), before, "the files are left alone");
}

/// Undo of a run that replaced a cover file someone has changed since
/// still undoes the run's tags, and leaves that cover as it is and says so.
#[tokio::test]
async fn undo_keeps_an_edited_edition_cover_and_still_undoes_the_tags() {
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::tags::{AudioFormat, TagField, read::read_tag_only};
    let archive = cover_png([30, 30, 200]);
    let own = cover_png([200, 30, 30]);
    let edited = cover_png([200, 200, 30]);
    let managed = ManagedLibrary::scripted(
        "lm-edition-cover-edited",
        edition_cover_profile,
        edition_sources(Ok(Some(archive.clone()))),
    )
    .await;
    let (album, tracks) = managed.add_album("edited", 1).await;
    managed
        .edit_outside(
            &tracks[0],
            TagEdit::verbatim(TagField::Title, vec!["A title of my own".to_owned()]),
        )
        .await;
    let cover = managed.music.join("edited/cover.png");
    std::fs::write(&cover, &own).unwrap();
    let track = managed.music.join("edited/01.flac");
    let title = || {
        read_tag_only(track_file(&track), AudioFormat::Flac)
            .expect("tags read")
            .title
    };
    let before = title();

    let (run, _) = managed.run_album(&album, "replace").await;
    assert_eq!(std::fs::read(&cover).unwrap(), archive);
    assert_ne!(title(), before, "the run wrote the release's title");
    std::fs::write(&cover, &edited).unwrap();

    let undo = managed.undo_run(&run, "undo").await;
    assert_eq!(title(), before, "the tags are undone");
    assert_eq!(
        std::fs::read(&cover).unwrap(),
        edited,
        "the edited cover stays"
    );
    assert!(
        undo.iter()
            .flat_map(|item| &item.facts.warnings)
            .any(|warning| warning.contains("edited/cover.png")),
        "the undo preview says so"
    );
}

/// "Restore originals" brings back the cover file the edition's cover
/// replaced even when that cover is no longer there (someone removed it,
/// or it moved with the album): the kept original goes back where nothing
/// stands.
#[tokio::test]
async fn restore_brings_the_replaced_cover_back_when_the_archive_cover_is_gone() {
    let archive = cover_png([30, 30, 200]);
    let own = cover_png([200, 30, 30]);
    let managed = ManagedLibrary::scripted(
        "lm-edition-cover-gone",
        edition_cover_profile,
        edition_sources(Ok(Some(archive.clone()))),
    )
    .await;
    let (album, _) = managed.add_album("gone", 1).await;
    let cover = managed.music.join("gone/cover.png");
    std::fs::write(&cover, &own).unwrap();

    managed.run_album(&album, "replace").await;
    assert_eq!(std::fs::read(&cover).unwrap(), archive);
    std::fs::remove_file(&cover).unwrap();

    managed.restore_album(&album, "restore").await;
    assert_eq!(
        std::fs::read(&cover).expect("the original cover is back"),
        own
    );
}

/// The scripted sources, with ListenBrainz's genres switched on and off
/// as the test goes: `None` while it cannot be reached.
struct FlakyGenres {
    scripted: Arc<droppedneedle_library::test_support::ScriptedEnrichment>,
    listenbrainz:
        std::sync::Mutex<Option<Vec<droppedneedle_library::management::genre::Candidate>>>,
    /// Run once at the next ListenBrainz read, while a run is planned.
    on_read: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl droppedneedle_library::management::enrich::EnrichmentPort for FlakyGenres {
    fn listenbrainz_genres<'a>(
        &'a self,
        _release_group_mbid: &'a str,
        _background: bool,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<droppedneedle_library::management::enrich::GenreAnswer, String>,
    > {
        use droppedneedle_library::management::enrich::GenreAnswer;
        if let Some(hook) = self.on_read.lock().expect("hook").take() {
            hook();
        }
        let answer = self
            .listenbrainz
            .lock()
            .expect("script")
            .clone()
            .map(GenreAnswer::Genres)
            .ok_or_else(|| "ListenBrainz is down".to_owned());
        Box::pin(async move { answer })
    }

    fn lastfm_genres<'a>(
        &'a self,
        artist: &'a str,
        album: &'a str,
        background: bool,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<droppedneedle_library::management::enrich::GenreAnswer, String>,
    > {
        self.scripted.lastfm_genres(artist, album, background)
    }

    fn lyrics<'a>(
        &'a self,
        query: &'a droppedneedle_library::management::enrich::LyricsQuery,
        background: bool,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Option<droppedneedle_library::management::enrich::LyricsFound>, String>,
    > {
        self.scripted.lyrics(query, background)
    }

    fn front_cover<'a>(
        &'a self,
        release_mbid: &'a str,
        release_group_mbid: &'a str,
        background: bool,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Option<droppedneedle_library::management::enrich::Cover>, String>,
    > {
        self.scripted
            .front_cover(release_mbid, release_group_mbid, background)
    }

    fn edition_cover<'a>(
        &'a self,
        release_mbid: &'a str,
        background: bool,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Option<droppedneedle_library::management::enrich::Cover>, String>,
    > {
        self.scripted.edition_cover(release_mbid, background)
    }

    fn release_extras<'a>(
        &'a self,
        release_mbid: &'a str,
        wants: droppedneedle_library::management::enrich::ExtrasWanted,
        background: bool,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<droppedneedle_library::matching::model::ReleaseExtras, String>,
    > {
        self.scripted
            .release_extras(release_mbid, wants, background)
    }

    fn acoustid_lookup<'a>(
        &'a self,
        prints: &'a [droppedneedle_library::management::enrich::AcoustIdPrint],
        background: bool,
    ) -> futures_util::future::BoxFuture<
        'a,
        droppedneedle_library::management::enrich::AcoustIdAnswer,
    > {
        self.scripted.acoustid_lookup(prints, background)
    }
}

/// `not_before_at` of an album left until something changes.
const LEFT_UNTIL_CHANGED: i64 = 1_000_000_000_000_000_000;

/// A library folder managed automatically, on a clock the test moves,
/// whose one album writes ListenBrainz genres. ListenBrainz starts down
/// when `listenbrainz_down`.
async fn flaky_genre_library(
    tag: &str,
    listenbrainz_down: bool,
) -> (
    ManagedLibrary,
    Arc<FlakyGenres>,
    Arc<droppedneedle_kernel::test_support::ManualClock>,
    String,
    Vec<String>,
) {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_kernel::runtime_config::sections::GenreSource;
    let scripted = Arc::new(droppedneedle_library::test_support::ScriptedEnrichment::default());
    let flaky = Arc::new(FlakyGenres {
        scripted: scripted.clone(),
        listenbrainz: std::sync::Mutex::new((!listenbrainz_down).then(rock)),
        on_read: std::sync::Mutex::new(None),
    });
    let clock = Arc::new(droppedneedle_kernel::test_support::ManualClock::at(
        droppedneedle_kernel::clock::SystemClock.now_ms(),
    ));
    let managed = ManagedLibrary::start_on(
        tag,
        |profile| {
            profile.genres.enabled = true;
            profile.genres.sources = vec![GenreSource::Listenbrainz];
        },
        Some(flaky.clone()),
        clock.clone(),
    )
    .await;
    let (album, tracks) = managed.add_album("first", 1).await;
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));
    managed.activate().await;
    (managed, flaky, clock, album, tracks)
}

fn rock() -> Vec<droppedneedle_library::management::genre::Candidate> {
    vec![droppedneedle_library::management::genre::Candidate {
        name: "Rock".to_owned(),
        count: Some(10),
        curated: true,
    }]
}

/// An automatic run that could not read ListenBrainz's genres writes the
/// album without them and leaves it not organized: a preview of the
/// folder plans it again, and it is run again by itself about an hour
/// later. The scan of the run's own writes neither runs it sooner nor
/// starts its count again. Once ListenBrainz answers, the retry writes
/// the genres and the album counts as organized.
#[tokio::test]
async fn an_automatic_run_that_missed_genres_is_retried_by_itself() {
    use droppedneedle_kernel::clock::Clock as _;
    use droppedneedle_library::tags::{TagField, read_fields};

    let (managed, flaky, clock, album, tracks) =
        flaky_genre_library("lib-missed-genres", true).await;
    let track = &tracks[0];
    managed.look(&album).await;
    assert_eq!(managed.automatic_runs().len(), 1, "the album was written");
    assert_eq!(managed.outcome(track).as_deref(), Some("managed"));
    let (code, tries, due) = managed.queue_row(&album).expect("the album waits");
    assert_eq!((code.as_deref(), tries), (Some("SOURCES_DEFERRED"), 0));
    let hour = 3_600_000;
    assert!(
        (due - clock.now_ms() - hour).abs() <= 1,
        "about an hour on: {}",
        due - clock.now_ms()
    );
    let skipped = managed.management().automatic_skipped(10).expect("skipped");
    assert_eq!(skipped[0].reason.code, "SOURCES_DEFERRED");
    let writes = managed
        .management()
        .writes_by_itself(&album)
        .expect("writes read");
    assert!(writes.by_itself);
    assert!(
        !writes.pending,
        "the album page does not show a write under way while the retry waits"
    );
    assert!(managed.folder_plans(&album, "missed").await);

    // The scan reads the run's writes and queues the album: the worker
    // looks, and leaves it until its retry is due.
    rescan(&managed.library).await;
    managed.worker_looks().await;
    clock.advance(hour - 60_000);
    managed.worker_looks().await;
    assert_eq!(managed.automatic_runs().len(), 1, "not run again yet");
    let (code, tries, again) = managed.queue_row(&album).expect("the album waits");
    assert_eq!((code.as_deref(), tries), (Some("SOURCES_DEFERRED"), 0));
    assert!((again - due).abs() <= 1, "still due at the hour");

    *flaky.listenbrainz.lock().expect("script") = Some(rock());
    clock.advance(60_000);
    managed.worker_looks().await;
    assert_eq!(managed.automatic_runs().len(), 2, "the retry ran");
    assert_eq!(
        read_fields(track_file(&managed.path(track))).expect("tags read")[&TagField::Genre],
        vec!["rock".to_owned()],
        "the retry wrote the genres"
    );
    assert_eq!(managed.outcome(track).as_deref(), Some("succeeded"));
    assert_eq!(managed.queue_row(&album), None, "nothing left to retry");
    rescan(&managed.library).await;
    managed.worker_looks().await;
    assert_eq!(managed.automatic_runs().len(), 2);
    assert!(
        !managed.folder_plans(&album, "organized").await,
        "the album counts as organized"
    );
}

/// While the genre source stays down, the album is run again about an
/// hour, six hours and a day after each run, then left until something
/// changes: nothing loops.
#[tokio::test]
async fn missed_genres_are_retried_three_times_then_left() {
    let (managed, _flaky, clock, album, tracks) =
        flaky_genre_library("lib-missed-genres-retries", true).await;
    managed.look(&album).await;
    let hour = 3_600_000;
    for (retry, wait) in [(1, hour), (2, 6 * hour), (3, 24 * hour)] {
        clock.advance(wait - 60_000);
        managed.worker_looks().await;
        assert_eq!(managed.automatic_runs().len(), retry, "retry {retry} waits");
        clock.advance(60_000);
        managed.worker_looks().await;
        assert_eq!(
            managed.automatic_runs().len(),
            retry + 1,
            "retry {retry} ran"
        );
        assert_eq!(managed.outcome(&tracks[0]).as_deref(), Some("managed"));
    }
    let (code, tries, due) = managed.queue_row(&album).expect("the album is listed");
    assert_eq!((code.as_deref(), tries), (Some("SOURCES_DEFERRED"), 3));
    assert_eq!(due, LEFT_UNTIL_CHANGED, "left until something changes");
    clock.advance(30 * 24 * hour);
    managed.worker_looks().await;
    assert_eq!(managed.automatic_runs().len(), 4, "nothing more");
}

/// A retry whose preview could not be applied when its planning ended
/// (the library was switched off meanwhile) is applied at the next look
/// once the library is back on, and spends no retry.
#[tokio::test]
async fn a_retry_planned_as_the_library_went_off_is_applied_once_it_is_back() {
    use droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary;
    use droppedneedle_library::tags::{TagField, read_fields};

    let (managed, flaky, clock, album, tracks) =
        flaky_genre_library("lib-missed-genres-off", true).await;
    managed.look(&album).await;
    let switch = {
        let store = managed.library.settings.store().clone();
        let core = managed.library.core.clone();
        move |on: bool| {
            store
                .update_secret_blocking::<TypedLibrary, String, _>(move |stored| {
                    let mut settings = stored.into_inner();
                    settings.enabled = on;
                    Ok(settings)
                })
                .expect("library switch saved");
            core.refresh_registry();
        }
    };
    let off = switch.clone();
    *flaky.listenbrainz.lock().expect("script") = Some(rock());
    *flaky.on_read.lock().expect("hook") = Some(Box::new(move || off(false)));
    clock.advance(3_600_000);
    managed.worker_looks().await;
    let genre = || read_fields(track_file(&managed.path(&tracks[0]))).expect("tags read");
    assert!(
        !genre()[&TagField::Genre].contains(&"rock".to_owned()),
        "nothing written while the library is off"
    );

    switch(true);
    managed.worker_looks().await;
    assert_eq!(
        genre()[&TagField::Genre],
        vec!["rock".to_owned()],
        "the retry's preview was applied"
    );
    assert_eq!(managed.outcome(&tracks[0]).as_deref(), Some("succeeded"));
    assert_eq!(managed.queue_row(&album), None);
}

/// A run whose only warnings are lasting ones (no AcoustID key) still
/// counts as organized: nothing is retried, and a preview of the folder
/// leaves the album out.
#[tokio::test]
async fn a_lasting_warning_still_counts_as_organized() {
    let (managed, _flaky, _clock, album, tracks) =
        flaky_genre_library("lib-lasting-warning", false).await;
    managed.strip_acoustid(&tracks).await;
    managed.seed_print(&tracks[0], None);
    managed.look(&album).await;
    let management = managed.management();
    let (history, _) = management.history(Default::default()).expect("history");
    let run = &history
        .iter()
        .find(|item| item.origin == "scan_discovered")
        .expect("the automatic run")
        .job
        .id;
    let items = management
        .items(run, -1, 100, &Default::default())
        .expect("items")
        .items;
    assert!(
        items[0]
            .facts
            .warnings
            .iter()
            .any(|warning| warning.contains("need an AcoustID key")),
        "{:?}",
        items[0].facts.warnings
    );
    assert!(items[0].diff.deferred_sources.is_empty());
    assert_eq!(managed.outcome(&tracks[0]).as_deref(), Some("succeeded"));
    assert_eq!(managed.queue_row(&album), None, "nothing to retry");
    assert!(!managed.folder_plans(&album, "organized").await);
}
