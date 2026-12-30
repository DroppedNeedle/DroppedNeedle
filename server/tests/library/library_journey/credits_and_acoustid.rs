use super::helpers::*;

/// The Picard profile writes MusicBrainz credits in every format's home
/// from a recorded answer: composer, performer with the instrument (and
/// the performing orchestra), producer, work and work id, and the other
/// roles: engineer, mixer and writer. M4A says it cannot hold a
/// performer. The credits are fetched once and kept on the stored
/// edition: a second plan asks MusicBrainz nothing and changes nothing.
#[tokio::test]
async fn the_picard_profile_writes_musicbrainz_credits() {
    use crate::library_tags::{
        id3_frames, id3_people, id3_txxx_values, mp4_freeform, vorbis_key_values,
    };
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::tags::{TagField, read_fields};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted("lib-credits", |_| {}, scripted.clone()).await;
    let v23 = clean_v23_mp3(&managed.scratch.to_path_buf().join("v23.mp3"));
    let formats = [
        "management_full.flac",
        "management_full.mp3",
        v23.as_str(),
        "management_full.m4a",
    ];
    let fixtures: Vec<&str> = formats
        .iter()
        .chain(formats.iter())
        .chain(formats.iter())
        .copied()
        .collect();
    let (album, tracks) = managed.add_album_from("credits", &fixtures, |_| {}).await;
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |n| match n {
            0..4 => concerto_credits(),
            4..8 => remix_credits(),
            _ => engineered_credits(),
        }));

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album], "credits")
        .await;
    assert_eq!(scripted.lookups.lock().expect("calls").len(), 1);
    for item in &items {
        assert!(item.eligibility.writes(), "{:?}", item.facts);
        let homeless = item
            .facts
            .warnings
            .iter()
            .any(|warning| warning.starts_with("\"performer\" cannot hold"));
        assert!(
            !homeless || item.facts.audio_format == "m4a",
            "{:?}",
            item.facts.warnings
        );
    }
    let homeless = items
        .iter()
        .filter(|item| {
            item.facts
                .warnings
                .iter()
                .any(|warning| warning.starts_with("\"performer\" cannot hold"))
        })
        .count();
    assert_eq!(
        homeless, 1,
        "only the concerto's M4A has a performer to refuse"
    );
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");

    let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    for (index, track) in tracks.iter().enumerate() {
        let file = managed.path(track);
        let name = file.display().to_string();
        let fields = read_fields(track_file(&file)).expect("tags read");
        let get = |field: TagField| fields.get(&field).cloned().unwrap_or_default();
        let m4a = name.ends_with(".m4a");
        if index < 4 {
            assert_eq!(
                get(TagField::Composer),
                owned(&["Ludwig van Beethoven"]),
                "{name}"
            );
            assert_eq!(
                get(TagField::Conductor),
                owned(&["Herbert von Karajan"]),
                "{name}"
            );
            let performer = if m4a {
                vec![]
            } else {
                owned(&["Glenn Gould (piano)", "Berliner Philharmoniker (orchestra)"])
            };
            assert_eq!(get(TagField::Performer), performer, "{name}");
            let musicians = vec![
                ("piano".to_owned(), "Glenn Gould".to_owned()),
                ("orchestra".to_owned(), "Berliner Philharmoniker".to_owned()),
            ];
            match index {
                0 => assert_eq!(vorbis_key_values(&file, "PERFORMER"), performer),
                1 => assert_eq!(id3_people(&file, "TMCL"), musicians),
                2 => {
                    assert_eq!(id3_frames(&file).0, 3, "{name}: single-valued stays v2.3");
                    assert_eq!(id3_people(&file, "IPLS"), musicians);
                }
                _ => {}
            }
            assert_eq!(
                get(TagField::Work),
                owned(&[
                    "Concerto for Piano and Orchestra no. 3 in C minor, op. 37: I. Allegro con brio"
                ]),
                "{name}"
            );
            assert_eq!(
                get(TagField::MusicBrainzWorkId),
                owned(&["d6843235-961a-37ab-85a4-a0e7e027f752"]),
                "{name}"
            );
        } else if index < 8 {
            // Multiple composers upgrade the pure v2.3 file to ID3v2.4 so
            // every format keeps each credit separate.
            assert_eq!(
                get(TagField::Producer),
                owned(&["Lady Gaga", "RedOne"]),
                "{name}"
            );
            assert_eq!(
                get(TagField::Remixer),
                owned(&["The Sound of Arrows"]),
                "{name}"
            );
            assert_eq!(
                get(TagField::Composer),
                owned(&["Lady Gaga", "RedOne"]),
                "{name}"
            );
            if index == 6 {
                assert_eq!(
                    id3_frames(&file).0,
                    4,
                    "{name}: multi-composer upgrades to v2.4"
                );
            }
            assert_eq!(get(TagField::Work), owned(&["Alejandro"]), "{name}");
        } else {
            // "Release credits" style writes the work's writers as
            // credited there.
            let writers = [
                "Beyoncé Knowles",
                "LaShawn Daniels",
                "Lazonate Franklin",
                "Rodney Jerkins",
                "Lady Gaga",
            ];
            let (engineer, mixer) = ("Beyoncé", "Lady Gaga");
            match index {
                8 => {
                    assert_eq!(vorbis_key_values(&file, "ENGINEER"), owned(&[engineer]));
                    assert_eq!(vorbis_key_values(&file, "MIXER"), owned(&[mixer]));
                    assert_eq!(vorbis_key_values(&file, "WRITER"), owned(&writers));
                }
                9 | 10 => {
                    // Five writers in `TXXX:Writer` upgrade the pure v2.3 track
                    // (index 10) to ID3v2.4 alongside the existing v2.4 track.
                    assert_eq!(id3_frames(&file).0, 4, "{name}");
                    let pairs = id3_people(&file, "TIPL");
                    for pair in [("engineer", engineer), ("mix", mixer)] {
                        assert!(
                            pairs.contains(&(pair.0.to_owned(), pair.1.to_owned())),
                            "{name}: {pairs:?}"
                        );
                    }
                    assert_eq!(id3_txxx_values(&file, "Writer"), owned(&writers), "{name}");
                }
                _ => {
                    assert_eq!(mp4_freeform(&file, "ENGINEER"), owned(&[engineer]));
                    assert_eq!(mp4_freeform(&file, "MIXER"), owned(&[mixer]));
                    assert_eq!(mp4_freeform(&file, "writer"), owned(&writers));
                }
            }
            assert_eq!(get(TagField::Performer), owned(&[]), "{name}");
        }
    }

    // The credits are on the stored edition now; a second plan asks
    // nothing and finds nothing to change.
    let (_, again) = managed
        .preview(SelectionKind::Albums, &[&album], "credits-again")
        .await;
    assert_eq!(scripted.lookups.lock().expect("calls").len(), 1);
    assert_eq!(again.len(), tracks.len());
    for item in &again {
        assert!(
            item.diff.field_mutations.is_empty(),
            "{:?}: {:?}",
            item.track_id,
            item.diff.field_mutations
        );
    }
}

/// While MusicBrainz is down an automatic look writes nothing and the
/// album waits, saying why; a look once it answers writes the credits by
/// itself. A composer edited by hand after that is the user's: the
/// worker marks the album and writes nothing.
#[tokio::test]
async fn automatic_credits_wait_for_musicbrainz_and_respect_a_hand_edit() {
    use droppedneedle_library::tags::{TagEdit, TagField, read_fields};
    use droppedneedle_library::test_support::ScriptedEnrichment;

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted("lib-credits-auto", |_| {}, scripted.clone()).await;
    let (album, tracks) = managed
        .add_album_from("first", &["management_full.flac"], |_| {})
        .await;
    managed.activate().await;
    let file = managed.path(&tracks[0]);
    let before = file_sha256(&file);
    // The dry run was a person's; the worker's lookups come after it.
    let asked_by_people = scripted.lookups.lock().expect("calls").len();

    managed.look(&album).await;
    assert_eq!(
        file_sha256(&file),
        before,
        "nothing written while it is down"
    );
    assert!(managed.automatic_runs().is_empty());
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

    // However long MusicBrainz stays down, the album is never parked: the
    // worker keeps looking by itself.
    managed
        .db()
        .execute(
            "UPDATE library_management_automatic_queue SET attempts = 7, not_before_at = 0 \
             WHERE local_album_id = ?1",
            [&album],
        )
        .expect("many tries");
    managed.worker_looks().await;
    let (attempts, not_before): (i64, i64) = managed
        .db()
        .query_row(
            "SELECT attempts, not_before_at FROM library_management_automatic_queue \
             WHERE local_album_id = ?1",
            [&album],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the album still waits");
    assert_eq!(attempts, 8);
    assert!(
        not_before < 1_000_000_000_000_000,
        "not parked: {not_before}"
    );

    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));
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
    let file = managed.path(&tracks[0]);
    assert_eq!(
        read_fields(track_file(&file)).expect("tags read")[&TagField::Composer],
        vec!["Ludwig van Beethoven".to_owned()],
        "the credits are written once MusicBrainz answers"
    );
    assert!(
        scripted
            .lookups
            .lock()
            .expect("calls")
            .iter()
            .skip(asked_by_people)
            .all(|(_, background)| *background),
        "automatic lookups wait behind people's"
    );
    assert_eq!(managed.mark(&album), None);

    managed
        .edit_outside(
            &tracks[0],
            TagEdit::verbatim(TagField::Composer, vec!["By Hand".to_owned()]),
        )
        .await;
    let edited = file_sha256(&file);
    managed.worker_looks().await;
    assert_eq!(managed.mark(&album).as_deref(), Some("files_changed"));
    assert_eq!(file_sha256(&file), edited, "nothing written");
}

/// Grafting fetched credits and artist names onto a stored edition keeps
/// everything else in it, every row it answers to, and when it was
/// fetched, so an old tracklist never reads as fresh.
#[tokio::test]
async fn grafted_credits_keep_the_stored_edition() {
    let (_scratch, library, _music) = bare_library("lib-graft-credits").await;
    let store = &library.identify_store;
    let release = Release {
        id: "rel-new".to_owned(),
        title: "Kept".to_owned(),
        old_ids: vec!["rel-old".to_owned()],
        tracks: vec![ReleaseTrack {
            id: "ed4f20f0-61cf-439d-9c64-1d9acb043cbb".to_owned(),
            recording_id: "33ea7e59-3691-4414-92d3-6bce48d5d9cc".to_owned(),
            title: "Allegro".to_owned(),
            artists: vec![CreditedArtist {
                id: "gould".to_owned(),
                name: "Glenn Gould".to_owned(),
                ..CreditedArtist::default()
            }],
            ..ReleaseTrack::default()
        }],
        ..Release::default()
    };
    store
        .save_release(&release, droppedneedle_kernel::db::Lane::Background)
        .unwrap();
    let db = droppedneedle_kernel::db::open_connection(&_scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    let times = || -> Vec<(String, f64, Option<f64>)> {
        let mut statement = db
            .prepare(
                "SELECT entity_id, fetched_at, expires_at \
                 FROM library_management_metadata_snapshots ORDER BY entity_id",
            )
            .expect("prepared");
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("rows")
            .collect::<rusqlite::Result<_>>()
            .expect("rows read")
    };
    let saved = times();
    assert_eq!(saved.len(), 2);

    let mut fetched = droppedneedle_library::matching::model::ReleaseRelations {
        fetched_at_ms: 42,
        ..Default::default()
    };
    fetched
        .tracks
        .insert(release.tracks[0].id.clone(), concerto_credits());
    fetched
        .tracks
        .insert("not-on-this-edition".to_owned(), remix_credits());
    let artist = |name: &str| droppedneedle_library::matching::model::ArtistName {
        name: name.to_owned(),
        ..Default::default()
    };
    let names = droppedneedle_library::matching::model::ArtistNames {
        fetched_at_ms: 43,
        artists: [
            ("gould".to_owned(), artist("Glenn Gould")),
            ("stranger".to_owned(), artist("Not credited here")),
        ]
        .into(),
    };
    let grafted = store
        .graft_extras(
            "rel-new",
            &droppedneedle_library::matching::model::ReleaseExtras {
                relations: Some(fetched),
                names: Some(names),
            },
        )
        .unwrap()
        .expect("grafted");
    assert_eq!(times(), saved, "fetched and expiry times are kept");
    for id in ["rel-new", "rel-old"] {
        let found = store.release(id, None).unwrap().expect("document found");
        assert_eq!(found, grafted);
        assert_eq!(found.title, "Kept");
        assert_eq!(found.old_ids, vec!["rel-old".to_owned()]);
        let relations = found.recording_relations.expect("credits stored");
        assert_eq!(relations.fetched_at_ms, 42);
        assert_eq!(
            relations.tracks.keys().collect::<Vec<_>>(),
            vec![&release.tracks[0].id],
            "only the edition's own tracks take credits"
        );
        let names = found.artist_names.expect("names stored");
        assert_eq!(names.fetched_at_ms, 43);
        assert_eq!(
            names.artists.keys().collect::<Vec<_>>(),
            vec!["gould"],
            "only artists the edition credits are kept"
        );
    }
}

/// Two editions, `R` and `R2`, of made-up album `n` titled `title`: the
/// same three recordings, each edition with its own track ids.
fn sibling_editions(n: u32, title: &str) -> (Release, Release) {
    const TITLES: [&str; 3] = ["Airbag", "Paranoid Android", "Subterranean Homesick Alien"];
    let edition = |letter: char| Release {
        id: format!("5e1a0000-000{n}-4000-8000-00000000000{letter}"),
        release_group_id: format!("5e1a0000-000{n}-4000-8000-0000000000ff"),
        title: title.to_owned(),
        artists: vec![CreditedArtist {
            id: "a74b1b7f-71a5-4011-9441-d0b5e4122711".to_owned(),
            name: "Radiohead".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        }],
        tracks: TITLES
            .iter()
            .enumerate()
            .map(|(index, title)| ReleaseTrack {
                isrcs: Vec::new(),
                genres: Vec::new(),
                id: format!("5e1a0000-000{n}-4000-8000-0000000{letter}{index:04}"),
                recording_id: format!("5e1a0000-000{n}-4000-8000-0000000d{index:04}"),
                title: (*title).to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: index as u32 + 1,
                absolute_position: index as u32 + 1,
                length_ms: None,
            })
            .collect(),
        ..Release::default()
    };
    (edition('a'), edition('b'))
}

/// One file per track of `release` in `folder`, tagged as that release
/// with its recordings (when `recordings`) and the given track ids.
fn plant_edition(
    music: &Path,
    folder: &str,
    album: &str,
    release: &Release,
    track_ids: &[String],
    recordings: bool,
) {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;
    for (index, track) in release.tracks.iter().enumerate() {
        let file = plant(
            music,
            &format!("{folder}/{:02}.flac", index + 1),
            "flac_full_01.flac",
        );
        let recording = if recordings {
            vec![track.recording_id.clone()]
        } else {
            Vec::new()
        };
        save_tags(
            &file,
            &[
                TagEdit::verbatim(TagField::Title, vec![track.title.clone()]),
                TagEdit::verbatim(TagField::Album, vec![album.to_owned()]),
                TagEdit::verbatim(TagField::TrackNumber, vec![(index + 1).to_string()]),
                TagEdit::verbatim(TagField::MusicBrainzReleaseId, vec![release.id.clone()]),
                TagEdit::verbatim(
                    TagField::MusicBrainzReleaseGroupId,
                    vec![release.release_group_id.clone()],
                ),
                TagEdit::verbatim(TagField::MusicBrainzRecordingId, recording),
                TagEdit::verbatim(
                    TagField::MusicBrainzReleaseTrackId,
                    vec![track_ids[index].clone()],
                ),
            ],
        )
        .expect("file tagged");
    }
}

/// The track ids of `release`, with track 2's taken from `other`.
fn stray_second(release: &Release, other: &Release) -> Vec<String> {
    let mut ids: Vec<String> = release
        .tracks
        .iter()
        .map(|track| track.id.clone())
        .collect();
    ids[1] = other.tracks[1].id.clone();
    ids
}

/// A file whose release and recording ids name edition R and whose track
/// id is R2's is matched to R by its recording: the plan says so, and the
/// Picard profile writes R's track id into it, after which the plan has
/// nothing to say. A file naming R with R2's track id and no recording id
/// is not placed on R, and the plan says why.
#[tokio::test]
async fn a_track_id_from_another_edition_is_corrected() {
    use droppedneedle_library::edition::plan::EditionPlan;
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::tags::TagField;

    let managed = ManagedLibrary::start("lib-stray-track-id", |_| {}).await;
    let library = &managed.library;
    let (r, r2) = sibling_editions(1, "Stray Ids");
    plant_edition(
        &managed.music,
        "stray",
        "Stray Ids",
        &r,
        &stray_second(&r, &r2),
        true,
    );
    rescan(library).await;
    let tracks: Vec<String> = (1..=3)
        .map(|n| {
            library
                .scan_store
                .track_at("music", &format!("stray/{n:02}.flac"))
                .unwrap()
                .expect("track indexed")
        })
        .collect();
    let album = library
        .scan_store
        .album_for_track(&tracks[0])
        .unwrap()
        .expect("album");
    let scripted = &managed.scratch.identify;
    scripted.set_recall(RecallResult {
        releases: vec![r.clone(), r2.clone()],
        ..RecallResult::default()
    });
    assert_eq!(library.identification.identify_tick().await, 1);
    let identity = library
        .identify_store
        .album_identity(&album)
        .unwrap()
        .expect("identity");
    assert_eq!(identity.release_mbid.as_deref(), Some(r.id.as_str()));

    let ops = crate::common::library::operations(library);
    let notes = |plan: &EditionPlan| -> Vec<(String, &'static str, Option<&'static str>)> {
        let mut notes: Vec<_> = plan
            .files
            .iter()
            .map(|file| {
                (
                    file.local_track_id.clone(),
                    file.fate.as_str(),
                    file.note.map(|note| note.code),
                )
            })
            .collect();
        notes.sort();
        notes
    };
    let mut expected = vec![
        (tracks[0].clone(), "keep", None),
        (tracks[1].clone(), "keep", Some("TRACK_ID_CORRECTED")),
        (tracks[2].clone(), "keep", None),
    ];
    expected.sort();
    let plan = ops.edition_plan(&album, Some(&r.id)).await.expect("plan");
    assert_eq!(notes(&plan), expected);

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album], "stray-ids")
        .await;
    assert!(
        items.iter().all(|item| item.eligibility.writes()),
        "{:?}",
        items.iter().map(|item| &item.facts).collect::<Vec<_>>()
    );
    let applied = management_apply(library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert_eq!(
        native_values(
            &managed.path(&tracks[1]),
            TagField::MusicBrainzReleaseTrackId
        ),
        vec![r.tracks[1].id.clone()]
    );
    rescan(library).await;
    let plan = ops.edition_plan(&album, Some(&r.id)).await.expect("plan");
    assert!(
        plan.files.iter().all(|file| file.note.is_none()),
        "{plan:?}"
    );

    // One file naming R with R2's track id and nothing to match it by: the
    // album is contradictory, and the plan of R says why the file is off it.
    let mut lone = r.clone();
    lone.tracks.truncate(2);
    lone.tracks.remove(0);
    let ids = vec![r2.tracks[1].id.clone()];
    plant_edition(
        &managed.music,
        "lone",
        "Stray Ids Extra",
        &lone,
        &ids,
        false,
    );
    rescan(library).await;
    let track = library
        .scan_store
        .track_at("music", "lone/01.flac")
        .unwrap()
        .expect("track indexed");
    let lone_album = library
        .scan_store
        .album_for_track(&track)
        .unwrap()
        .expect("album");
    scripted.set_recall(RecallResult {
        releases: vec![r.clone()],
        ..RecallResult::default()
    });
    library.identification.identify_tick().await;
    assert!(
        library
            .identify_store
            .album_identity(&lone_album)
            .unwrap()
            .is_none()
    );
    let plan = ops
        .edition_plan(&lone_album, Some(&r.id))
        .await
        .expect("plan");
    let file = &plan.files[0];
    assert_ne!(file.fate.as_str(), "keep", "{plan:?}");
    assert_eq!(file.note.map(|note| note.code), Some("TRACK_ID_ELSEWHERE"));
}

/// What the migration tool leaves after committing a v2 import. The
/// one-time re-checks run only on such a database.
fn carried_from_v2(db: &rusqlite::Connection) {
    db.execute(
        "INSERT INTO import_runs (id, instance_id, exported_at, exit_code, \
         entity_counts, applied_at) VALUES ('import-1', 'v2-instance', \
         1767225600000, 'OK', '{}', 1767225601000)",
        [],
    )
    .expect("import recorded");
}

/// After an upgrade, albums the old rule may have left on the wrong
/// edition because one file's track id named another are identified once
/// more, by themselves: an automatic identity on another edition (A)
/// moves to the edition its files name, keeping its album and tracks, its
/// history tells the move, and the edition it replaced can be undone. A
/// person's edition (B), a match a person took off (C) and an album
/// already on its files' edition (D) are left alone. It happens once.
#[tokio::test]
async fn albums_an_older_matcher_misplaced_are_looked_at_once() {
    use droppedneedle_library::http::history::album_history_view;

    let (scratch, library, music) = bare_library("lib-track-id-relook").await;
    let editions: Vec<(Release, Release)> = (1..=4)
        .map(|n| sibling_editions(n, &format!("Relook {n}")))
        .collect();
    for (index, (r, r2)) in editions.iter().enumerate() {
        let ids = if index == 3 {
            r.tracks.iter().map(|track| track.id.clone()).collect()
        } else {
            stray_second(r, r2)
        };
        let folder = format!("album-{index}");
        plant_edition(&music, &folder, &r.title, r, &ids, true);
    }
    add_music_root(&library, &music).await;
    let album = |index: usize| {
        let track = library
            .scan_store
            .track_at("music", &format!("album-{index}/01.flac"))
            .unwrap()
            .expect("track indexed");
        library
            .scan_store
            .album_for_track(&track)
            .unwrap()
            .expect("album")
    };
    let (a, b, c, d) = (album(0), album(1), album(2), album(3));
    // C's editions are never offered, so it ends unmatched.
    let releases = editions
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != 2)
        .flat_map(|(_, (r, r2))| [r.clone(), r2.clone()])
        .collect();
    scratch.identify.set_recall(RecallResult {
        releases,
        ..RecallResult::default()
    });
    assert_eq!(library.identification.identify_tick().await, 4);

    // What the older matcher and people left behind.
    let db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    let on_r2 = |album: &str, r2: &Release, source: &str| {
        db.execute(
            "UPDATE local_album_external_identities SET release_mbid = ?2, \
             decision_source = ?3 WHERE local_album_id = ?1",
            rusqlite::params![album, r2.id, source],
        )
        .expect("identity moved");
        db.execute(
            "UPDATE local_track_external_identities SET release_mbid = ?2, \
             release_track_mbid = replace(release_track_mbid, '-0000000a', '-0000000b') \
             WHERE local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?1)",
            rusqlite::params![album, r2.id],
        )
        .expect("tracks moved");
    };
    on_r2(&a, &editions[0].1, "automatic");
    on_r2(&b, &editions[1].1, "automatic");
    // The older matcher left C unmatched, its edition vetoed by the stray
    // track id; that release's document has since aged out.
    let (c_release, c_other) = &editions[2];
    let c_tracks: Vec<String> = {
        let mut stmt = db
            .prepare("SELECT id FROM local_tracks WHERE local_album_id = ?1 ORDER BY track_number")
            .expect("tracks read");
        stmt.query_map([&c], |row| row.get(0))
            .expect("tracks read")
            .collect::<Result<_, _>>()
            .expect("tracks read")
    };
    let vetoed = json!([{
        "candidate_key": c_release.id,
        "release_group_mbid": c_release.release_group_id,
        "release_mbid": c_release.id,
        "album_title": c_release.title,
        "album_artist_name": "Radiohead",
        "track_evidence": c_tracks.iter().enumerate().map(|(index, track)| {
            let stray = index == 1;
            json!({
                "local_track_id": track,
                "classification": if stray { "contradictory" } else { "supported" },
                "evidence_kinds": [if stray { "release_track_mbid_conflict" } else { "embedded_id" }],
                "recording_mbid": (!stray).then(|| c_release.tracks[index].recording_id.clone()),
                "release_track_mbid": (!stray).then(|| c_release.tracks[index].id.clone()),
            })
        }).collect::<Vec<_>>(),
        "score": 0.0,
        "reason_code": "CONFLICTING_TRACK_EVIDENCE",
    }]);
    assert_ne!(c_other.tracks[1].id, c_release.tracks[1].id);
    db.execute(
        "INSERT OR REPLACE INTO library_album_match_state \
         (local_album_id, state, reason_code, candidates_json, updated_at) \
         VALUES (?1, 'unmatched', 'CONFLICTING_TRACK_EVIDENCE', ?2, 0)",
        rusqlite::params![c, vetoed.to_string()],
    )
    .expect("old verdict planted");
    let sorted = |mut albums: Vec<String>| {
        albums.sort();
        albums
    };
    let set =
        || droppedneedle_library::repairs::store::track_id_backfill_albums(&db).expect("set reads");
    assert_eq!(set(), sorted(vec![a.clone(), b.clone(), c.clone()]));
    on_r2(&b, &editions[1].1, "manual");
    db.execute(
        "UPDATE library_album_match_state SET reason_code = 'DETACHED_BY_PERSON' \
         WHERE local_album_id = ?1",
        [&c],
    )
    .expect("match taken off");
    let track_ids = |album: &str| -> Vec<String> {
        let mut stmt = db
            .prepare("SELECT id FROM local_tracks WHERE local_album_id = ?1 ORDER BY id")
            .expect("tracks read");
        stmt.query_map([album], |row| row.get(0))
            .expect("tracks read")
            .collect::<Result<_, _>>()
            .expect("tracks read")
    };
    assert_eq!(set(), vec![a.clone()]);
    let a_tracks = track_ids(&a);
    let queued = || -> Vec<String> {
        let mut stmt = db
            .prepare(
                "SELECT local_album_id FROM library_identify_jobs \
                 WHERE state = 'queued' ORDER BY local_album_id",
            )
            .expect("queue reads");
        stmt.query_map([], |row| row.get(0))
            .expect("queue reads")
            .collect::<Result<_, _>>()
            .expect("queue reads")
    };
    assert!(queued().is_empty());

    carried_from_v2(&db);
    let repairs = crate::common::library::repair_worker(&library);
    droppedneedle_library::repairs::tick(&repairs, "worker").await;
    assert_eq!(queued(), vec![a.clone()]);
    assert_eq!(library.identification.identify_tick().await, 1);

    let release_of = |album: &str| {
        library
            .identify_store
            .album_identity(album)
            .unwrap()
            .map(|identity| {
                (
                    identity.release_mbid,
                    identity.decision_source.as_str().to_owned(),
                )
            })
    };
    let named =
        |index: usize, source: &str| Some((Some(editions[index].0.id.clone()), source.to_owned()));
    assert_eq!(release_of(&a), named(0, "automatic"));
    assert_eq!(
        release_of(&b),
        Some((Some(editions[1].1.id.clone()), "manual".to_owned()))
    );
    assert_eq!(release_of(&c), None);
    assert_eq!(release_of(&d), named(3, "automatic"));
    assert_eq!(track_ids(&a), a_tracks);
    let undo: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_automatic_edition_undo \
             WHERE local_album_id = ?1 AND consumed_at IS NULL",
            [&a],
            |row| row.get(0),
        )
        .expect("undo reads");
    assert_eq!(undo, 1, "the replaced edition can be undone");
    // The album's history tells the move; a first match is no change.
    let ops = crate::common::library::operations(&library);
    let history = |album: &str| {
        let view = album_history_view(&ops, album, "listener").expect("history reads");
        serde_json::to_value(
            view.items
                .iter()
                .map(|entry| entry.kind)
                .collect::<Vec<_>>(),
        )
        .expect("history serializes")
    };
    assert_eq!(history(&a), json!(["edition_changed"]));
    assert_eq!(history(&d), json!([]));

    // The next start looks no more.
    let restarted = crate::common::library::repair_worker(&library);
    droppedneedle_library::repairs::tick(&restarted, "worker").await;
    assert!(queued().is_empty());
}

/// v2 carried some matches with a release group and no edition. Until it
/// has one, the album's status says the edition is not chosen yet. After
/// the upgrade such a match the app made (A) is identified once more, by
/// itself, and lands on the edition its files fit, which can be undone. A
/// group a person chose (B) is left alone. It happens once per database.
#[tokio::test]
async fn albums_matched_to_a_group_only_get_an_edition_once() {
    use droppedneedle_library::edition::status::edition_status;

    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let (scratch, library, music) = bare_library("lib-group-only-relook").await;
    let editions: Vec<Release> = (1..=2)
        .map(|n| sibling_editions(n, &format!("Group Only {n}")).0)
        .collect();
    // Files tagged with their release group and recordings, no release.
    for (index, release) in editions.iter().enumerate() {
        for (number, track) in release.tracks.iter().enumerate() {
            let file = plant(
                &music,
                &format!("album-{index}/{:02}.flac", number + 1),
                "flac_full_01.flac",
            );
            save_tags(
                &file,
                &[
                    TagEdit::verbatim(TagField::Title, vec![track.title.clone()]),
                    TagEdit::verbatim(TagField::Album, vec![release.title.clone()]),
                    TagEdit::verbatim(TagField::Artist, vec!["Radiohead".to_owned()]),
                    TagEdit::verbatim(TagField::AlbumArtist, vec!["Radiohead".to_owned()]),
                    TagEdit::verbatim(TagField::TrackNumber, vec![(number + 1).to_string()]),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
                    TagEdit::verbatim(
                        TagField::MusicBrainzReleaseGroupId,
                        vec![release.release_group_id.clone()],
                    ),
                    TagEdit::verbatim(
                        TagField::MusicBrainzRecordingId,
                        vec![track.recording_id.clone()],
                    ),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                ],
            )
            .expect("file tagged");
        }
    }
    add_music_root(&library, &music).await;
    let album = |index: usize| {
        let track = library
            .scan_store
            .track_at("music", &format!("album-{index}/01.flac"))
            .unwrap()
            .expect("track indexed");
        library
            .scan_store
            .album_for_track(&track)
            .unwrap()
            .expect("album")
    };
    let (a, b) = (album(0), album(1));
    scratch.identify.set_recall(RecallResult {
        releases: editions.clone(),
        ..RecallResult::default()
    });
    assert_eq!(library.identification.identify_tick().await, 2);

    // What v2 carried: the group only, with no track matches.
    let db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    let group_only = |album: &str, source: &str| {
        db.execute(
            "UPDATE local_album_external_identities SET release_mbid = NULL, \
             decision_source = ?2 WHERE local_album_id = ?1",
            rusqlite::params![album, source],
        )
        .expect("identity carried");
        db.execute(
            "DELETE FROM local_track_external_identities WHERE local_track_id IN \
             (SELECT id FROM local_tracks WHERE local_album_id = ?1)",
            [album],
        )
        .expect("tracks carried");
    };
    group_only(&a, "embedded");
    group_only(&b, "manual");
    let reason = |album: &str| {
        let status = edition_status(&db, album)
            .expect("status reads")
            .expect("album known");
        (status.reason.code, status.reason.message)
    };
    let (code, message) = reason(&a);
    assert_eq!(code, "EDITION_NOT_CHOSEN");
    assert!(message.starts_with("Edition not chosen yet"), "{message}");
    assert_eq!(reason(&b).0, "CHOSEN");
    let queued = || -> Vec<String> {
        let mut stmt = db
            .prepare(
                "SELECT local_album_id FROM library_identify_jobs \
                 WHERE state = 'queued' ORDER BY local_album_id",
            )
            .expect("queue reads");
        stmt.query_map([], |row| row.get(0))
            .expect("queue reads")
            .collect::<Result<_, _>>()
            .expect("queue reads")
    };
    assert!(queued().is_empty());

    // A database no v2 import was committed into has nothing to re-check.
    droppedneedle_library::repairs::tick(
        &crate::common::library::repair_worker(&library),
        "worker",
    )
    .await;
    assert!(queued().is_empty());
    let marked: bool = db
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM library_operation_jobs \
             WHERE idempotency_key = 'group-only-edition:v1:backfill')",
            [],
            |row| row.get(0),
        )
        .expect("marker reads");
    assert!(!marked, "nothing is marked done");
    carried_from_v2(&db);
    let repairs = crate::common::library::repair_worker(&library);
    droppedneedle_library::repairs::tick(&repairs, "worker").await;
    assert_eq!(queued(), vec![a.clone()]);
    assert_eq!(library.identification.identify_tick().await, 1);

    let release_of = |album: &str| {
        library
            .identify_store
            .album_identity(album)
            .unwrap()
            .map(|identity| {
                (
                    identity.release_mbid,
                    identity.decision_source.as_str().to_owned(),
                )
            })
    };
    assert_eq!(
        release_of(&a),
        Some((Some(editions[0].id.clone()), "automatic".to_owned()))
    );
    assert_eq!(release_of(&b), Some((None, "manual".to_owned())));
    assert_eq!(reason(&a).0, "SUPPORTED");
    let undo: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_automatic_edition_undo \
             WHERE local_album_id = ?1 AND consumed_at IS NULL",
            [&a],
            |row| row.get(0),
        )
        .expect("undo reads");
    assert_eq!(undo, 1, "the edition it got can be undone");

    // The next start looks no more, even at a group-only match.
    group_only(&a, "embedded");
    let restarted = crate::common::library::repair_worker(&library);
    droppedneedle_library::repairs::tick(&restarted, "worker").await;
    assert!(queued().is_empty());
}

/// v2 carried some matches from its older catalog as a release group with
/// no edition, stamped as imported though no person chose them. After the
/// upgrade such a match (C) is identified once more and, when its files
/// surely fit one edition of that same group, gets that edition: it keeps
/// its source and group, the album page says DroppedNeedle found it, and
/// its Undo holds for good. One whose files fit its group but whose tags
/// name another, on every file (E) or on one (H), is not even looked up.
/// One whose files fit an edition recall puts in another group (G), and
/// one that names an edition already (F), stay exactly as they were.
#[tokio::test]
async fn a_v2_carried_group_only_match_gets_the_edition_its_files_fit() {
    use droppedneedle_library::edition::status::edition_status;
    use droppedneedle_library::identify::models::IdentifyKind;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let (scratch, library, music) = bare_library("lib-carried-group-only").await;
    const ANOTHER_GROUP: &str = "5e1a0000-0009-4000-8000-0000000000ff";
    const MOVED_GROUP: &str = "5e1a0000-0008-4000-8000-0000000000ff";
    let editions: Vec<Release> = (1..=5)
        .map(|n| sibling_editions(n, &format!("Carried {n}")).0)
        .collect();
    // Files tagged with their recordings and no release. E's name another
    // group, G's none, and only H's first file names another group.
    for (index, release) in editions.iter().enumerate() {
        for (number, track) in release.tracks.iter().enumerate() {
            let group = match (index, number) {
                (1, _) | (4, 0) => vec![ANOTHER_GROUP.to_owned()],
                (2, _) | (4, _) => Vec::new(),
                _ => vec![release.release_group_id.clone()],
            };
            let file = plant(
                &music,
                &format!("album-{index}/{:02}.flac", number + 1),
                "flac_full_01.flac",
            );
            save_tags(
                &file,
                &[
                    TagEdit::verbatim(TagField::Title, vec![track.title.clone()]),
                    TagEdit::verbatim(TagField::Album, vec![release.title.clone()]),
                    TagEdit::verbatim(TagField::Artist, vec!["Radiohead".to_owned()]),
                    TagEdit::verbatim(TagField::AlbumArtist, vec!["Radiohead".to_owned()]),
                    TagEdit::verbatim(TagField::TrackNumber, vec![(number + 1).to_string()]),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, group),
                    TagEdit::verbatim(
                        TagField::MusicBrainzRecordingId,
                        vec![track.recording_id.clone()],
                    ),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                ],
            )
            .expect("file tagged");
        }
    }
    add_music_root(&library, &music).await;
    let album = |index: usize| {
        let track = library
            .scan_store
            .track_at("music", &format!("album-{index}/01.flac"))
            .unwrap()
            .expect("track indexed");
        library
            .scan_store
            .album_for_track(&track)
            .unwrap()
            .expect("album")
    };
    let (c, e, g, f, h) = (album(0), album(1), album(2), album(3), album(4));
    scratch.identify.set_recall(RecallResult {
        releases: editions.clone(),
        ..RecallResult::default()
    });
    assert_eq!(library.identification.identify_tick().await, 5);

    // What v2 carried. C: its group, with its files' recordings carried as
    // imported too. E and H: the group their files fit. G: a group recall
    // answers for with the one its files fit. F: an edition.
    let db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    let carried = |album: &str, group: &str| {
        db.execute(
            "UPDATE local_album_external_identities SET release_mbid = NULL, \
             release_group_mbid = ?2, decision_source = 'legacy_import' \
             WHERE local_album_id = ?1",
            rusqlite::params![album, group],
        )
        .expect("identity carried");
    };
    carried(&c, &editions[0].release_group_id);
    db.execute(
        "UPDATE local_track_external_identities SET release_mbid = NULL, \
         release_track_mbid = NULL, medium_position = NULL, release_track_position = NULL, \
         decision_source = 'legacy_import' WHERE local_track_id IN \
         (SELECT id FROM local_tracks WHERE local_album_id = ?1)",
        [&c],
    )
    .expect("tracks carried");
    carried(&e, &editions[1].release_group_id);
    carried(&g, MOVED_GROUP);
    carried(&h, &editions[4].release_group_id);
    for album in [&e, &g, &h] {
        db.execute(
            "DELETE FROM local_track_external_identities WHERE local_track_id IN \
             (SELECT id FROM local_tracks WHERE local_album_id = ?1)",
            [album],
        )
        .expect("tracks carried");
    }
    for album in [&c, &e, &g, &h, &f] {
        db.execute(
            "DELETE FROM library_album_match_state WHERE local_album_id = ?1",
            [album],
        )
        .expect("no flag carried");
    }
    scratch
        .identify
        .moved_groups
        .lock()
        .expect("script")
        .insert(MOVED_GROUP.to_owned(), editions[2].release_group_id.clone());
    db.execute(
        "UPDATE local_album_external_identities SET decision_source = 'legacy_import' \
         WHERE local_album_id = ?1",
        [&f],
    )
    .expect("identity carried");
    let row = |album: &str| -> Vec<rusqlite::types::Value> {
        db.query_row(
            "SELECT * FROM local_album_external_identities WHERE local_album_id = ?1",
            [album],
            |row| {
                (0..row.as_ref().column_count())
                    .map(|column| row.get(column))
                    .collect()
            },
        )
        .expect("identity reads")
    };
    let kept: Vec<_> = [&e, &g, &h, &f]
        .into_iter()
        .map(|album| row(album))
        .collect();
    let revision = |album: &str| -> i64 {
        db.query_row(
            "SELECT row_revision FROM local_album_external_identities WHERE local_album_id = ?1",
            [album],
            |row| row.get(0),
        )
        .expect("revision reads")
    };
    let before = revision(&c);
    let queued = || -> Vec<String> {
        let mut stmt = db
            .prepare(
                "SELECT local_album_id FROM library_identify_jobs \
                 WHERE state = 'queued' ORDER BY local_album_id",
            )
            .expect("queue reads");
        stmt.query_map([], |row| row.get(0))
            .expect("queue reads")
            .collect::<Result<_, _>>()
            .expect("queue reads")
    };
    assert!(queued().is_empty());

    carried_from_v2(&db);
    droppedneedle_library::repairs::tick(
        &crate::common::library::repair_worker(&library),
        "worker",
    )
    .await;
    let mut expected = vec![c.clone(), e.clone(), g.clone(), h.clone()];
    expected.sort();
    assert_eq!(queued(), expected);
    scratch.identify.recalled.lock().expect("recalled").clear();
    assert_eq!(library.identification.identify_tick().await, 4);
    let mut recalled = scratch.identify.recalled.lock().expect("recalled").clone();
    recalled.sort();
    let mut looked_up = vec![c.clone(), g.clone()];
    looked_up.sort();
    assert_eq!(
        recalled, looked_up,
        "files naming another group are not looked up"
    );

    let release_of = |album: &str| {
        library
            .identify_store
            .album_identity(album)
            .unwrap()
            .map(|identity| {
                (
                    identity.release_group_mbid,
                    identity.release_mbid,
                    identity.decision_source.as_str().to_owned(),
                )
            })
    };
    assert_eq!(
        release_of(&c),
        Some((
            Some(editions[0].release_group_id.clone()),
            Some(editions[0].id.clone()),
            "legacy_import".to_owned()
        ))
    );
    assert_eq!(revision(&c), before + 1);
    let now: Vec<_> = [&e, &g, &h, &f]
        .into_iter()
        .map(|album| row(album))
        .collect();
    assert_eq!(now, kept, "the other carried matches are untouched");
    let status = edition_status(&db, &c)
        .expect("status reads")
        .expect("album known");
    assert_eq!(status.reason.code, "CARRIED_EDITION_FOUND");
    let actions: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM library_catalog_actions WHERE local_album_id = ?1 \
             AND action_kind = 'automatic_exact_edition' AND reason_code = 'CARRIED_EDITION_FOUND'",
            [&c],
            |row| row.get(0),
        )
        .expect("actions read");
    assert_eq!(actions, 1);
    let undo_at: i64 = db
        .query_row(
            "SELECT expected_identity_revision FROM library_edition_choice_undo \
             WHERE local_album_id = ?1",
            [&c],
            |row| row.get(0),
        )
        .expect("the album page can undo it");
    assert_eq!(undo_at, before + 1);
    assert_eq!(
        remap_row(&db, &c).map(|row| row.0),
        Some("place_only".to_owned())
    );

    // The files are placed on the edition in the background.
    assert!(
        crate::common::library::operations(&library)
            .remap_next()
            .await
            .expect("remap step"),
        "the placement was handled"
    );
    let unplaced: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM local_tracks t WHERE t.local_album_id = ?1 \
             AND t.availability = 'indexed' AND NOT EXISTS (SELECT 1 \
             FROM local_track_external_identities i WHERE i.local_track_id = t.id \
             AND i.release_mbid = ?2 AND i.release_track_mbid IS NOT NULL)",
            rusqlite::params![c, editions[0].id],
            |row| row.get(0),
        )
        .expect("placements read");
    assert_eq!(unplaced, 0, "every file is on a track of the edition");

    // Undo on the album page takes it back, and nothing fills it again.
    crate::common::library::operations(&library)
        .undo_edition_choice(&c, shown_revision(&library, &c), "curator", None)
        .expect("the found edition can be undone");
    let group_only = Some((
        Some(editions[0].release_group_id.clone()),
        None,
        "legacy_import".to_owned(),
    ));
    assert_eq!(release_of(&c), group_only);
    enqueue_identify(&library, &c, IdentifyKind::Manual, "admin");
    assert_eq!(library.identification.identify_tick().await, 1);
    assert_eq!(release_of(&c), group_only);

    // The next start looks no more.
    droppedneedle_library::repairs::tick(
        &crate::common::library::repair_worker(&library),
        "worker",
    )
    .await;
    assert!(queued().is_empty());
    let marked: bool = db
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM library_operation_jobs \
             WHERE idempotency_key = 'carried-group-only-edition:v1:backfill')",
            [],
            |row| row.get(0),
        )
        .expect("marker reads");
    assert!(marked);
}

/// Before matching read the release group the files' tags name, an album
/// whose files all name one group could be confirmed on a release of
/// another. After the upgrade such a match the app made (A) is identified
/// once more, by itself, and comes back as a guess saying the files name
/// another group. The same shape a person chose, now (B) or in v2 (C), is
/// left alone. It happens once per database.
#[tokio::test]
async fn albums_confirmed_before_the_newer_rules_are_checked_once() {
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    const NAMED_GROUP: &str = "5e1a0000-0009-4000-8000-0000000000ee";
    let (scratch, library, music) = bare_library("lib-older-confirmations").await;
    let editions: Vec<Release> = (1..=3)
        .map(|n| sibling_editions(n, &format!("Older {n}")).0)
        .collect();
    for (index, release) in editions.iter().enumerate() {
        for (number, track) in release.tracks.iter().enumerate() {
            let file = plant(
                &music,
                &format!("album-{index}/{:02}.flac", number + 1),
                "flac_full_01.flac",
            );
            save_tags(
                &file,
                &[
                    TagEdit::verbatim(TagField::Title, vec![track.title.clone()]),
                    TagEdit::verbatim(TagField::Album, vec![release.title.clone()]),
                    TagEdit::verbatim(TagField::Artist, vec!["Radiohead".to_owned()]),
                    TagEdit::verbatim(TagField::AlbumArtist, vec!["Radiohead".to_owned()]),
                    TagEdit::verbatim(TagField::TrackNumber, vec![(number + 1).to_string()]),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
                    TagEdit::verbatim(
                        TagField::MusicBrainzReleaseGroupId,
                        vec![NAMED_GROUP.to_owned()],
                    ),
                    TagEdit::verbatim(
                        TagField::MusicBrainzRecordingId,
                        vec![track.recording_id.clone()],
                    ),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                ],
            )
            .expect("file tagged");
        }
    }
    add_music_root(&library, &music).await;
    let album = |index: usize| {
        let track = library
            .scan_store
            .track_at("music", &format!("album-{index}/01.flac"))
            .unwrap()
            .expect("track indexed");
        library
            .scan_store
            .album_for_track(&track)
            .unwrap()
            .expect("album")
    };
    let (a, b, c) = (album(0), album(1), album(2));
    scratch.identify.set_recall(RecallResult {
        releases: editions.clone(),
        ..RecallResult::default()
    });
    assert_eq!(library.identification.identify_tick().await, 3);

    // What an older matcher left: every match confirmed outside the group
    // the files name, B chosen by a person and C carried from v2.
    let db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    db.execute("DELETE FROM library_album_match_state", [])
        .expect("older confirmation planted");
    for (album, source) in [(&b, "manual"), (&c, "legacy_import")] {
        db.execute(
            "UPDATE local_album_external_identities SET decision_source = ?2 \
             WHERE local_album_id = ?1",
            rusqlite::params![album, source],
        )
        .expect("person's match planted");
    }
    let queued = || -> Vec<String> {
        let mut stmt = db
            .prepare(
                "SELECT local_album_id FROM library_identify_jobs \
                 WHERE state = 'queued' ORDER BY local_album_id",
            )
            .expect("queue reads");
        stmt.query_map([], |row| row.get(0))
            .expect("queue reads")
            .collect::<Result<_, _>>()
            .expect("queue reads")
    };
    assert!(queued().is_empty());

    carried_from_v2(&db);
    let repairs = crate::common::library::repair_worker(&library);
    droppedneedle_library::repairs::tick(&repairs, "worker").await;
    assert_eq!(queued(), vec![a.clone()]);
    assert_eq!(library.identification.identify_tick().await, 1);

    let flag = |album: &str| {
        library
            .identify_store
            .match_flag(album)
            .unwrap()
            .map(|flag| flag.reason_code)
    };
    assert_eq!(flag(&a), Some("NAMED_GROUP_DIFFERS".to_owned()));
    let identity = library
        .identify_store
        .album_identity(&a)
        .unwrap()
        .expect("guess kept");
    assert_eq!(
        (identity.release_mbid, identity.decision_source.as_str()),
        (Some(editions[0].id.clone()), "automatic")
    );
    assert_eq!(flag(&b), None);
    assert_eq!(flag(&c), None);

    // The next start looks no more.
    db.execute("DELETE FROM library_album_match_state", [])
        .expect("older confirmation planted");
    let restarted = crate::common::library::repair_worker(&library);
    droppedneedle_library::repairs::tick(&restarted, "worker").await;
    assert!(queued().is_empty());
}

/// An album the app confirmed on a vinyl edition while its files' barcode,
/// catalog number, media and country are the CD's, and no file carries a
/// MusicBrainz release ID (A), is identified once more after the upgrade,
/// but only once its files' edition tags have been read, and moves to the
/// CD. The move can be undone, and the undone album is not moved again.
/// The same files carrying the vinyl's release ID (B) keep the vinyl: the
/// release ID outranks the barcode.
#[tokio::test]
async fn an_album_moves_to_the_edition_its_barcode_names_once() {
    use droppedneedle_library::edition::decisions::live_automatic_edition_undo;
    use droppedneedle_library::edition::decisions::undo_automatic_edition;
    use droppedneedle_library::identify::models::IdentifyKind;
    use droppedneedle_library::matching::ReleaseMedium;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let (scratch, library, music) = bare_library("lib-edition-ids").await;
    let (mut vinyl, mut cd) = sibling_editions(4, "Astral Weeks");
    for (release, media, country, barcode, catalog) in [
        (&mut vinyl, "12\" Vinyl", "GB", "5012345678900", "WS 1768"),
        (&mut cd, "CD", "US", "075992717625", "W2 1768"),
    ] {
        release.media = vec![ReleaseMedium {
            position: 1,
            format: Some(media.to_owned()),
            title: None,
            track_count: 3,
        }];
        release.country = Some(country.to_owned());
        release.barcode = Some(barcode.to_owned());
        release.catalog_numbers = vec![catalog.to_owned()];
    }
    for (folder, release_id) in [("album-a", ""), ("album-b", vinyl.id.as_str())] {
        for (number, track) in vinyl.tracks.iter().enumerate() {
            let file = plant(
                &music,
                &format!("{folder}/{:02}.flac", number + 1),
                "flac_full_01.flac",
            );
            let tag = |field, value: &str| TagEdit::verbatim(field, vec![value.to_owned()]);
            save_tags(
                &file,
                &[
                    tag(TagField::Title, &track.title),
                    tag(TagField::Album, "Astral Weeks"),
                    tag(TagField::Artist, "Radiohead"),
                    tag(TagField::AlbumArtist, "Radiohead"),
                    tag(TagField::TrackNumber, &(number + 1).to_string()),
                    tag(TagField::MusicBrainzRecordingId, &track.recording_id),
                    tag(TagField::MusicBrainzReleaseGroupId, &vinyl.release_group_id),
                    TagEdit::verbatim(
                        TagField::MusicBrainzReleaseId,
                        [release_id]
                            .into_iter()
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned)
                            .collect(),
                    ),
                    TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                    tag(TagField::Media, "CD"),
                    tag(TagField::ReleaseCountry, "US"),
                    tag(TagField::Barcode, "075992717625"),
                    tag(TagField::CatalogNumber, "W2 1768"),
                ],
            )
            .expect("file tagged");
        }
    }
    add_music_root(&library, &music).await;
    let album = |folder: &str| {
        let track = library
            .scan_store
            .track_at("music", &format!("{folder}/01.flac"))
            .unwrap()
            .expect("track indexed");
        library
            .scan_store
            .album_for_track(&track)
            .unwrap()
            .expect("album")
    };
    let (a, b) = (album("album-a"), album("album-b"));
    // What an older matcher left: both confirmed on the vinyl.
    scratch.identify.set_recall(RecallResult {
        releases: vec![vinyl.clone()],
        ..RecallResult::default()
    });
    assert_eq!(library.identification.identify_tick().await, 2);
    scratch.identify.set_recall(RecallResult {
        releases: vec![vinyl.clone(), cd.clone()],
        ..RecallResult::default()
    });
    let release_of = |album: &str| {
        library
            .identify_store
            .album_identity(album)
            .unwrap()
            .and_then(|identity| identity.release_mbid)
    };
    assert_eq!(release_of(&a), Some(vinyl.id.clone()));
    assert_eq!(release_of(&b), Some(vinyl.id.clone()));

    let mut db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    let queued = |db: &rusqlite::Connection| -> Vec<String> {
        let mut stmt = db
            .prepare(
                "SELECT local_album_id FROM library_identify_jobs \
                 WHERE state = 'queued' ORDER BY local_album_id",
            )
            .expect("queue reads");
        stmt.query_map([], |row| row.get(0))
            .expect("queue reads")
            .collect::<Result<_, _>>()
            .expect("queue reads")
    };
    let marked = |db: &rusqlite::Connection| -> bool {
        db.query_row(
            "SELECT EXISTS (SELECT 1 FROM library_operation_jobs \
             WHERE idempotency_key = 'edition-ids:v1:backfill')",
            [],
            |row| row.get(0),
        )
        .expect("marker reads")
    };

    carried_from_v2(&db);
    // A file whose edition tags the scan has not read yet holds the pass.
    let first_track = library
        .scan_store
        .track_at("music", "album-a/01.flac")
        .unwrap()
        .expect("track indexed");
    let unread: (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = db
        .query_row(
            "DELETE FROM local_track_edition_tags WHERE local_track_id = ?1 \
             RETURNING media, barcode, catalog_number, release_country",
            [&first_track],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .expect("edition tags unread");
    droppedneedle_library::repairs::tick(
        &crate::common::library::repair_worker(&library),
        "worker",
    )
    .await;
    assert!(queued(&db).is_empty());
    assert!(!marked(&db), "the pass waits for the edition tags");

    db.execute(
        "INSERT INTO local_track_edition_tags (local_track_id, media, barcode, \
         catalog_number, release_country) VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![first_track, unread.0, unread.1, unread.2, unread.3],
    )
    .expect("edition tags read");
    droppedneedle_library::repairs::tick(
        &crate::common::library::repair_worker(&library),
        "worker",
    )
    .await;
    assert_eq!(queued(&db), vec![a.clone()]);
    assert!(marked(&db));
    assert_eq!(library.identification.identify_tick().await, 1);
    assert_eq!(release_of(&a), Some(cd.id.clone()));
    assert_eq!(release_of(&b), Some(vinyl.id.clone()));
    assert_eq!(
        library.identify_store.match_flag(&a).unwrap(),
        None,
        "the move is a confirmed edition"
    );

    // An administrator undoes it; identified again, it keeps the vinyl.
    let (album_revision, identity_revision) = live_automatic_edition_undo(&db, &a)
        .expect("undo reads")
        .expect("the move can be undone");
    let tx = db.transaction().expect("transaction opens");
    undo_automatic_edition(&tx, &a, album_revision, identity_revision, "admin", 1.0)
        .expect("undone");
    tx.commit().expect("undo lands");
    assert_eq!(release_of(&a), Some(vinyl.id.clone()));
    library
        .identify
        .enqueue_album(
            "again",
            &a,
            IdentifyKind::Automatic,
            "rev-again",
            None,
            0,
            droppedneedle_kernel::db::Lane::Background,
        )
        .expect("queued");
    assert_eq!(library.identification.identify_tick().await, 1);
    assert_eq!(release_of(&a), Some(vinyl.id.clone()));

    // The next start looks no more.
    droppedneedle_library::repairs::tick(
        &crate::common::library::repair_worker(&library),
        "worker",
    )
    .await;
    assert!(queued(&db).is_empty());
}

/// Every album identification finishes with gets its catalog cleanup
/// look: the ones finished before the repairs worker started (a restart)
/// and every one of a window holding more than a page of them. The place
/// the cleanup reached is kept, so a restart looks at none of them again.
#[tokio::test]
async fn every_identified_album_gets_its_cleanup_across_restarts() {
    let (scratch, library, music) = bare_library("lib-identified-cleanup").await;
    plant(&music, "Artist/Album/01.flac", "flac_full_01.flac");
    add_music_root(&library, &music).await;
    let db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    // The one-time cleanup already ran on this database.
    db.execute(
        "INSERT INTO library_operation_jobs (id, kind, state, idempotency_key, created_at, \
         updated_at) VALUES ('backfill', 'repair', 'succeeded', ?1, 0, 0)",
        [droppedneedle_library::repairs::store::HYGIENE_BACKFILL_KEY],
    )
    .expect("one-time cleanup marked");
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as i64;
    // `count` empty album rows, each identified at `from_ms` plus its
    // number.
    let identified = |prefix: &str, count: i64, from_ms: i64| {
        db.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?2) \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
             created_at, updated_at) SELECT printf('%s-%03d', ?1, n.i), a.root_id, \
             printf('%s-%03d', ?1, n.i), a.title, a.title_folded, a.album_artist_name, \
             a.album_artist_name_folded, a.album_artist_id, 'automatic', 0, 0 \
             FROM n, (SELECT * FROM local_albums LIMIT 1) a",
            rusqlite::params![prefix, count],
        )
        .expect("empty albums");
        db.execute(
            "INSERT INTO library_identify_jobs (id, local_album_id, kind, priority, state, \
             input_revision, idempotency_key, created_at, updated_at) \
             SELECT 'job-' || id, id, 'automatic', 0, 'succeeded', 'r', 'key-' || id, ?2, \
             ?2 + CAST(substr(id, length(?1) + 2) AS INTEGER) \
             FROM local_albums WHERE id LIKE ?1 || '-%'",
            rusqlite::params![prefix, from_ms],
        )
        .expect("identified");
    };
    let looked_at = || -> (i64, i64) {
        db.query_row(
            "SELECT COUNT(DISTINCT w.local_album_id), COUNT(*) FROM library_operation_work w \
             JOIN library_operation_jobs j ON j.id = w.job_id \
             WHERE j.idempotency_key LIKE 'catalog-identity-hygiene:v1:identified:%' \
             AND (w.local_album_id LIKE 'before-%' OR w.local_album_id LIKE 'after-%')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("work reads")
    };
    let drain = |worker: droppedneedle_library::repairs::service::RepairWorker| async move {
        for _ in 0..20 {
            if !droppedneedle_library::repairs::tick(&worker, "worker").await {
                return;
            }
        }
        panic!("the repairs worker never ran out of work");
    };

    identified("before", 250, now_ms - 60_000);
    let worker = crate::common::library::repair_worker(&library);
    identified("after", 250, now_ms + 60_000);
    drain(worker).await;
    assert_eq!(looked_at(), (500, 500), "every identified album, once");

    drain(crate::common::library::repair_worker(&library)).await;
    assert_eq!(looked_at(), (500, 500), "a restart queues none again");
}

/// An album row an earlier version left on its own "Unknown Artist" row
/// (not the catalog's sentinel) while every file names the artist keeps
/// it through scans, because its files never change. After an upgrade it
/// takes the artist its tracks are credited to, by itself and once: the
/// change is in the audit, no artist row is merged or retired, and the
/// album is looked up again under the artist's name. A locked grouping is
/// left alone. The album's history lists the change, and a curator can
/// undo it while the album still holds what it gave: the album's earlier
/// artist, sort name and credits come back, the look-up it queued goes,
/// and later cleanups leave it there.
#[tokio::test]
async fn an_album_left_on_the_placeholder_artist_takes_its_tracks_artist() {
    use droppedneedle_library::http::history::album_history_view;
    use droppedneedle_library::jobs::models::OperationError;
    use droppedneedle_library::tags::TagField;
    use droppedneedle_library::tags::save::TagEdit;
    use droppedneedle_library::test_support::save_tags;

    let (scratch, library, music) = bare_library("lib-placeholder-artist").await;
    for (number, title) in [(1, "Close To The Edge"), (2, "And You And I")] {
        let file = plant(
            &music,
            &format!("Yes/1972 - Close To The Edge/{number:02}.flac"),
            "flac_full_01.flac",
        );
        save_tags(
            &file,
            &[
                TagEdit::verbatim(TagField::Title, vec![title.to_owned()]),
                TagEdit::verbatim(TagField::Album, vec!["Close To The Edge".to_owned()]),
                TagEdit::verbatim(TagField::Artist, vec!["Yes".to_owned()]),
                TagEdit::verbatim(TagField::Artists, Vec::new()),
                TagEdit::verbatim(TagField::AlbumArtist, Vec::new()),
                TagEdit::verbatim(TagField::TrackNumber, vec![number.to_string()]),
            ],
        )
        .expect("file tagged");
    }
    add_music_root(&library, &music).await;
    assert_eq!(library.identification.identify_tick().await, 1);
    let db = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    let read = |sql: &str| -> Vec<String> {
        let mut stmt = db.prepare(sql).expect("query prepares");
        stmt.query_map([], |row| row.get(0))
            .expect("query runs")
            .collect::<Result<_, _>>()
            .expect("rows read")
    };
    let [album] = read("SELECT id FROM local_albums WHERE retired_into_album_id IS NULL")
        .try_into()
        .expect("one album");
    let track_credits = "SELECT DISTINCT local_artist_id || ' ' || credited_name \
                         FROM local_track_artists";
    let album_credits = "SELECT local_artist_id || ' ' || credited_name || ' ' || role \
                         FROM local_album_artists ORDER BY position";
    let [yes] = read(track_credits).try_into().expect("one track artist");

    // What the earlier version left behind.
    db.execute_batch(&format!(
        "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
         updated_at) VALUES ('old-unknown', 'Unknown Artist', 'unknown artist', 'group', 0, 0); \
         UPDATE local_albums SET album_artist_id = 'old-unknown', \
         album_artist_name = 'Unknown Artist', album_artist_name_folded = 'unknown artist', \
         album_artist_sort_name = 'Artist, Unknown' WHERE id = '{album}'; \
         UPDATE local_album_artists SET local_artist_id = 'old-unknown', \
         credited_name = 'Unknown Artist', role = 'primary' WHERE local_album_id = '{album}';"
    ))
    .expect("the placeholder is planted");
    rescan(&library).await;
    assert_eq!(
        read("SELECT album_artist_name FROM local_albums"),
        ["Unknown Artist"],
        "a scan of unchanged files leaves the row as it is"
    );

    // A grouping a person locked is left as it is.
    let lock = |locked: bool| {
        db.execute(
            "UPDATE local_albums SET grouping_locked = ?2 WHERE id = ?1",
            rusqlite::params![album, locked],
        )
        .expect("lock set");
    };
    lock(true);
    let locked = crate::common::library::repair_worker(&library);
    droppedneedle_library::repairs::tick(&locked, "worker").await;
    assert_eq!(
        read("SELECT album_artist_name FROM local_albums"),
        ["Unknown Artist"],
        "a locked album keeps its artist"
    );
    lock(false);

    let repairs = crate::common::library::repair_worker(&library);
    droppedneedle_library::repairs::tick(&repairs, "worker").await;
    assert_eq!(
        read("SELECT album_artist_name || ' ' || album_artist_id FROM local_albums"),
        [format!("Yes {}", yes.split(' ').next().expect("artist id"))]
    );
    assert_eq!(read(album_credits), [format!("{yes} main")]);
    assert_eq!(
        read(
            "SELECT reason_code || ' ' || json_extract(before_json, '$.album_artist_id') \
             FROM library_catalog_actions WHERE action_kind = 'album_artist'"
        ),
        ["PLACEHOLDER_ARTIST_FROM_TRACKS old-unknown"]
    );
    assert_eq!(
        read(
            "SELECT id FROM local_artists WHERE id = 'old-unknown' \
             AND retired_into_artist_id IS NULL"
        ),
        ["old-unknown"],
        "the placeholder row is not merged"
    );
    assert!(read("SELECT id FROM local_artist_merge_candidates").is_empty());
    assert_eq!(
        read("SELECT kind FROM library_identify_jobs WHERE state = 'queued'"),
        ["historical"]
    );

    // The next start finds nothing to do.
    let restarted = crate::common::library::repair_worker(&library);
    droppedneedle_library::repairs::tick(&restarted, "worker").await;
    assert_eq!(
        read(
            "SELECT CAST(COUNT(*) AS TEXT) FROM library_catalog_actions \
             WHERE action_kind = 'album_artist'"
        ),
        ["1"]
    );
    assert_eq!(
        read(
            "SELECT CAST(COUNT(*) AS TEXT) FROM library_operation_jobs \
             WHERE idempotency_key = 'catalog-identity-hygiene:v1:backfill'"
        ),
        ["1"]
    );

    // The album's history lists the change, with Undo while it applies.
    let ops = crate::common::library::operations(&library);
    let history = || -> Value {
        let view = album_history_view(&ops, &album, "curator").expect("history reads");
        serde_json::to_value(view).expect("history serializes")["items"].clone()
    };
    let [repair] = read(
        "SELECT id FROM library_catalog_actions \
         WHERE reason_code = 'PLACEHOLDER_ARTIST_FROM_TRACKS'",
    )
    .try_into()
    .expect("one repair");
    let items = history();
    assert_eq!(
        items,
        json!([{"kind": "artist_from_tracks", "at": items[0]["at"], "by": null,
                "track_count": 0, "track_titles": [], "other_album_title": null,
                "undo_id": repair}])
    );
    let undo = |id: &str| match ops.undo_artist_repair(id, "curator") {
        Ok(()) => "restored".to_owned(),
        Err(OperationError::NotFound(reason) | OperationError::Conflict(reason)) => {
            reason.code.to_owned()
        }
        Err(other) => panic!("undo failed: {other}"),
    };
    assert_eq!(undo("no-such-repair"), "ARTIST_REPAIR_NOT_FOUND");

    // A credit changed since the repair: the undo is stale and changes
    // nothing.
    let rename = |name: &str| {
        db.execute(
            "UPDATE local_album_artists SET credited_name = ?2 WHERE local_album_id = ?1",
            rusqlite::params![album, name],
        )
        .expect("credit renamed");
    };
    rename("YES");
    let changed = read(album_credits);
    assert_eq!(
        history()[0]["undo_id"],
        Value::Null,
        "no Undo while it would not apply"
    );
    assert_eq!(undo(&repair), "STALE_REVISION");
    assert_eq!(
        read(album_credits),
        changed,
        "a refused undo changes nothing"
    );
    rename("Yes");
    // So is one after the sort name changed.
    let sort = |value: Option<&str>| {
        db.execute(
            "UPDATE local_albums SET album_artist_sort_name = ?2 WHERE id = ?1",
            rusqlite::params![album, value],
        )
        .expect("sort name set");
    };
    let kept_sort: Option<String> = db
        .query_row(
            "SELECT album_artist_sort_name FROM local_albums WHERE id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("sort name read");
    sort(Some("Band, The"));
    assert_eq!(undo(&repair), "STALE_REVISION");
    sort(kept_sort.as_deref());

    assert_eq!(undo(&repair), "restored");
    assert!(
        read("SELECT kind FROM library_identify_jobs WHERE state = 'queued'").is_empty(),
        "the identification the repair queued is taken back"
    );
    assert_eq!(
        read(
            "SELECT album_artist_id || ' ' || album_artist_name || ' ' || \
             album_artist_name_folded || ' ' || album_artist_sort_name FROM local_albums"
        ),
        ["old-unknown Unknown Artist unknown artist Artist, Unknown"]
    );
    assert_eq!(
        read(album_credits),
        ["old-unknown Unknown Artist primary"],
        "the credits are back as they were"
    );
    assert_eq!(
        history()[0]["undo_id"],
        Value::Null,
        "the entry stays, without Undo"
    );
    assert_eq!(undo(&repair), "STALE_REVISION", "an undo runs once");

    // A cleanup of the album leaves it undone.
    let [cleanup] = read(
        "SELECT id FROM library_operation_jobs \
         WHERE idempotency_key = 'catalog-identity-hygiene:v1:backfill'",
    )
    .try_into()
    .expect("one cleanup job");
    let mut conn = droppedneedle_kernel::db::open_connection(&scratch.to_path_buf().join("app.db"))
        .expect("db opens");
    let tx = conn.transaction().expect("transaction");
    let again = droppedneedle_library::repairs::hygiene::clean_album(&tx, &album, &cleanup, 0.0)
        .expect("cleanup runs");
    tx.commit().expect("commit");
    assert_eq!(again, None);
    assert_eq!(
        read("SELECT album_artist_name FROM local_albums"),
        ["Unknown Artist"],
        "an undone repair stays undone"
    );
}

/// The file's AcoustID values as its own tag frames hold them, read with
/// the test's byte readers: `kind` is "Id" or "Fingerprint".
fn raw_acoustid(path: &Path, kind: &str) -> Vec<String> {
    use crate::library_tags::{id3_txxx_values, mp4_freeform, vorbis_key_values};
    let name = format!("Acoustid {kind}");
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("flac") => vorbis_key_values(path, &format!("ACOUSTID_{}", kind.to_uppercase())),
        Some("mp3") => id3_txxx_values(path, &name),
        Some("m4a") => mp4_freeform(path, &name),
        other => panic!("no reader for {other:?}"),
    }
}

/// The Picard profile fills the AcoustID print from the file's own audio
/// in every writable format: FLAC, MP3 (ID3v2.4 and v2.3) and M4A. The
/// fixtures are shorter than a second, so no id is looked up.
#[tokio::test]
async fn acoustid_prints_are_written_from_the_audio() {
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::tags::generate_fingerprint;

    let managed = ManagedLibrary::start("lib-acoustid-print", |_| {}).await;
    let v23 = clean_v23_mp3(&managed.scratch.to_path_buf().join("v23.mp3"));
    let (album, tracks) = managed
        .add_album_from(
            "prints",
            &[
                "management_full.flac",
                "management_full.mp3",
                v23.as_str(),
                "management_full.m4a",
            ],
            |_| {},
        )
        .await;
    managed.strip_acoustid(&tracks).await;
    let expected: Vec<String> = tracks
        .iter()
        .map(|track| {
            let path = managed.path(track);
            assert!(raw_acoustid(&path, "Fingerprint").is_empty());
            generate_fingerprint(track_file(&path))
                .expect("printed")
                .fingerprint
        })
        .collect();

    let (handle, _) = managed
        .preview(SelectionKind::Albums, &[&album], "prints")
        .await;
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");

    for (track, print) in tracks.iter().zip(&expected) {
        let path = managed.path(track);
        assert_eq!(
            raw_acoustid(&path, "Fingerprint"),
            vec![print.clone()],
            "{}",
            path.display()
        );
        assert!(raw_acoustid(&path, "Id").is_empty(), "{}", path.display());
    }
}

/// An AcoustID result naming these recordings.
fn acoustid_result(
    id: &str,
    score: f64,
    recordings: &[&str],
) -> droppedneedle_providers::acoustid::BatchResult {
    use droppedneedle_providers::acoustid::{BatchRecording, BatchResult};
    BatchResult {
        id: id.to_owned(),
        score: Some(score),
        recordings: Some(
            recordings
                .iter()
                .map(|recording| BatchRecording {
                    id: (*recording).to_owned(),
                    title: None,
                    artists: None,
                    duration: None,
                    releases: None,
                })
                .collect(),
        ),
    }
}

/// The value a planned file's AcoustID field gets, if it changes.
fn planned_acoustid(
    item: &droppedneedle_library::management::models::PlannedItem,
    field: &str,
) -> Option<Value> {
    item.diff
        .field_mutations
        .iter()
        .find(|mutation| mutation.name == field)
        .map(|mutation| mutation.after.clone())
}

const ID_A: &str = "a2558b28-8f9d-44ca-b97b-f800ff935a1b";

const ID_B: &str = "1d2a3b4c-0000-4000-8000-000000000002";

/// With replace, the AcoustID id written is the best-scoring result that
/// names the file's own recording; a result naming another recording
/// writes none; no key and an outage write none and say so, and keep
/// the id the file has. A kept print for another revision of the file
/// is not used.
#[tokio::test]
async fn acoustid_ids_come_from_a_lookup_naming_the_files_recording() {
    use droppedneedle_kernel::runtime_config::sections::FieldMode;
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::test_support::{ScriptedAcoustId, ScriptedEnrichment};

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted(
        "lib-acoustid-id",
        |profile| {
            for field in &mut profile.metadata.fields {
                if field.field == "acoustid_id" {
                    field.mode = FieldMode::Replace;
                }
            }
        },
        scripted.clone(),
    )
    .await;
    let (album, tracks) = managed
        .add_album_from("ids", &["management_full.flac"], |_| {})
        .await;
    managed.strip_acoustid(&tracks).await;
    managed.seed_print(&tracks[0], None);
    let recording = managed.recording(&tracks[0]);
    let script = |answer: Option<ScriptedAcoustId>| {
        *scripted.acoustid.lock().expect("script") = answer;
    };
    let mut previews = 0;
    let mut plan = || {
        previews += 1;
        let key = format!("ids-{previews}");
        let managed = &managed;
        let album = album.clone();
        async move {
            let (handle, items) = managed
                .preview(SelectionKind::Albums, &[&album], &key)
                .await;
            (handle, items.into_iter().next().expect("one file"))
        }
    };
    let warned = |item: &droppedneedle_library::management::models::PlannedItem, start: &str| {
        item.facts
            .warnings
            .iter()
            .any(|warning| warning.starts_with(start))
    };

    script(Some(ScriptedAcoustId::Answers(vec![
        acoustid_result(ID_B, 0.6, &[&recording]),
        acoustid_result(ID_A, 0.9, &[&recording.to_uppercase()]),
    ])));
    let (_, item) = plan().await;
    assert_eq!(planned_acoustid(&item, "acoustid_id"), Some(json!(ID_A)));
    assert_eq!(
        planned_acoustid(&item, "acoustid_fingerprint"),
        Some(json!(SEEDED_PRINT))
    );
    let asked = scripted.acoustid_calls.lock().expect("calls").clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0][0].print, SEEDED_PRINT);
    assert_eq!(asked[0][0].duration_seconds, 218);

    script(Some(ScriptedAcoustId::Answers(vec![acoustid_result(
        ID_A,
        0.9,
        &["another-recording"],
    )])));
    let (_, item) = plan().await;
    assert_eq!(planned_acoustid(&item, "acoustid_id"), None);

    script(None);
    let (_, item) = plan().await;
    assert_eq!(planned_acoustid(&item, "acoustid_id"), None);
    assert!(
        warned(&item, "AcoustID IDs need an AcoustID key"),
        "{:?}",
        item.facts
    );

    script(Some(ScriptedAcoustId::Unavailable));
    let (_, item) = plan().await;
    assert_eq!(planned_acoustid(&item, "acoustid_id"), None);
    assert!(
        warned(&item, "AcoustID could not be reached"),
        "{:?}",
        item.facts
    );

    // Only a refused key (AcoustID's code 4) says so; another error code
    // is named and is never "needs a key".
    script(Some(ScriptedAcoustId::KeyRefused));
    let (_, item) = plan().await;
    assert_eq!(planned_acoustid(&item, "acoustid_id"), None);
    assert!(
        warned(&item, "AcoustID refused the key in Settings > Metadata"),
        "{:?}",
        item.facts
    );
    script(Some(ScriptedAcoustId::Code(3)));
    let (_, item) = plan().await;
    assert_eq!(planned_acoustid(&item, "acoustid_id"), None);
    assert!(
        warned(&item, "AcoustID answered with error 3"),
        "{:?}",
        item.facts
    );
    assert!(!warned(&item, "AcoustID IDs need"), "{:?}", item.facts);

    script(Some(ScriptedAcoustId::Answers(vec![acoustid_result(
        ID_A,
        0.9,
        &[&recording],
    )])));
    let (handle, _) = plan().await;
    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let file = managed.path(&tracks[0]);
    assert_eq!(raw_acoustid(&file, "Id"), vec![ID_A.to_owned()]);
    assert_eq!(
        raw_acoustid(&file, "Fingerprint"),
        vec![SEEDED_PRINT.to_owned()]
    );

    // Replace while AcoustID is down keeps the file's id.
    managed.seed_print(&tracks[0], None);
    script(Some(ScriptedAcoustId::Unavailable));
    let (_, item) = plan().await;
    assert_eq!(planned_acoustid(&item, "acoustid_id"), None);

    // A print kept for another revision of the file is not used: the
    // file's own audio is printed, and at under a second never looked up.
    managed.seed_print(&tracks[0], Some("1:1"));
    script(Some(ScriptedAcoustId::Answers(vec![acoustid_result(
        ID_B,
        0.9,
        &[&recording],
    )])));
    let calls = scripted.acoustid_calls.lock().expect("calls").len();
    let (_, item) = plan().await;
    assert_eq!(planned_acoustid(&item, "acoustid_id"), None);
    assert_eq!(scripted.acoustid_calls.lock().expect("calls").len(), calls);
}

/// An automatic look with no AcoustID answer: while AcoustID is down it
/// writes nothing and the album waits, never parked, and the id lands by
/// itself once AcoustID answers; without a key it does not wait, and the
/// album is written with its print and no id.
#[tokio::test]
async fn automatic_acoustid_without_an_answer() {
    use droppedneedle_library::test_support::{ScriptedAcoustId, ScriptedEnrichment};
    use rusqlite::OptionalExtension as _;

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted("lib-acoustid-auto", |_| {}, scripted.clone()).await;
    *scripted.acoustid.lock().expect("script") = Some(ScriptedAcoustId::Unavailable);
    let (album, tracks) = managed
        .add_album_from("first", &["management_full.flac"], |_| {})
        .await;
    managed.strip_acoustid(&tracks).await;
    managed.seed_print(&tracks[0], None);
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));
    managed.activate().await;
    let file = managed.path(&tracks[0]);
    let before = file_sha256(&file);

    managed.look(&album).await;
    assert_eq!(
        file_sha256(&file),
        before,
        "acoustid down: nothing written while it is down"
    );
    let reason = |managed: &ManagedLibrary| -> (String, i64, i64) {
        managed
            .db()
            .query_row(
                "SELECT last_reason_code, attempts, not_before_at \
                 FROM library_management_automatic_queue WHERE local_album_id = ?1",
                [&album],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("the album waits")
    };
    assert_eq!(reason(&managed).0, "ACOUSTID_UNAVAILABLE", "acoustid down");
    managed
        .db()
        .execute(
            "UPDATE library_management_automatic_queue SET attempts = 7, not_before_at = 0 \
             WHERE local_album_id = ?1",
            [&album],
        )
        .expect("many tries");
    managed.worker_looks().await;
    let (code, attempts, not_before) = reason(&managed);
    assert_eq!(
        (code.as_str(), attempts),
        ("ACOUSTID_UNAVAILABLE", 8),
        "acoustid down"
    );
    assert!(
        not_before < 1_000_000_000_000_000,
        "acoustid down: not parked: {not_before}"
    );

    let recording = managed.recording(&tracks[0]);
    *scripted.acoustid.lock().expect("script") =
        Some(ScriptedAcoustId::Answers(vec![acoustid_result(
            ID_A,
            0.9,
            &[&recording],
        )]));
    droppedneedle_library::management::automatic::wake(
        &managed.db(),
        Some("ACOUSTID_UNAVAILABLE"),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs_f64(),
    )
    .expect("woken");
    managed.worker_looks().await;
    let file = managed.path(&tracks[0]);
    assert_eq!(
        raw_acoustid(&file, "Id"),
        vec![ID_A.to_owned()],
        "acoustid down: lands once it answers"
    );

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted("lib-acoustid-nokey", |_| {}, scripted.clone()).await;
    let (album, tracks) = managed
        .add_album_from("nokey", &["management_full.flac"], |_| {})
        .await;
    managed.strip_acoustid(&tracks).await;
    managed.seed_print(&tracks[0], None);
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));
    managed.activate().await;

    managed.look(&album).await;
    let file = managed.path(&tracks[0]);
    assert_eq!(
        raw_acoustid(&file, "Fingerprint"),
        vec![SEEDED_PRINT.to_owned()],
        "no key"
    );
    assert!(raw_acoustid(&file, "Id").is_empty(), "no key");
    let waiting: Option<String> = managed
        .db()
        .query_row(
            "SELECT last_reason_code FROM library_management_automatic_queue \
             WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .optional()
        .expect("queue read");
    assert_eq!(waiting, None, "no key: the album does not wait");
}

/// The production AcoustID lookup beside the scripted other sources.
struct LiveAcoustId {
    live: droppedneedle_catalog::enrichment::library::LiveEnrichment,
    scripted: Arc<droppedneedle_library::test_support::ScriptedEnrichment>,
}

impl droppedneedle_library::management::enrich::EnrichmentPort for LiveAcoustId {
    fn listenbrainz_genres<'a>(
        &'a self,
        release_group_mbid: &'a str,
        background: bool,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<droppedneedle_library::management::enrich::GenreAnswer, String>,
    > {
        self.scripted
            .listenbrainz_genres(release_group_mbid, background)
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
        release: &'a Release,
        background: bool,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<Option<droppedneedle_library::management::enrich::Cover>, String>,
    > {
        self.scripted.front_cover(release, background)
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
        self.live.acoustid_lookup(prints, background)
    }
}

/// Library settings that do not read are never "no key": an automatic
/// look waits for them and writes nothing, and AcoustID is not called.
#[tokio::test]
async fn automatic_acoustid_waits_while_library_settings_do_not_read() {
    use droppedneedle_catalog::enrichment::library::LiveEnrichment;
    use droppedneedle_catalog::lyrics::OnlineLyrics;
    use droppedneedle_catalog::metadata::upstream::{LiveCatalogSettings, Upstream};
    use droppedneedle_library::test_support::ScriptedEnrichment;
    use droppedneedle_providers::Providers;
    use droppedneedle_providers::test_support::ScriptedWire;

    let rig = crate::common::auth::AuthRig::new("acoustid-unreadable").await;
    let dir = ScratchDir::new("acoustid-unreadable-settings");
    std::fs::write(
        dir.join("config.json"),
        json!({"library_settings": {"library_roots": "not a list"}}).to_string(),
    )
    .expect("config.json");
    let settings = ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[7u8; 32]).expect("crypto"))
        .expect("settings open");
    let wire = Arc::new(ScriptedWire::new());
    let providers = Arc::new(Providers::unpaced(wire.clone()));
    let live = LiveEnrichment::new(
        Upstream::new(
            providers.clone(),
            Arc::new(LiveCatalogSettings::new(&settings)),
            crate::common::listening_store(&rig.platform),
        ),
        droppedneedle_catalog::test_support::artwork(&rig.platform, &providers),
        OnlineLyrics::new(&providers, settings.live()),
        providers.acoustid.clone(),
        settings.live(),
    );
    assert!(
        settings
            .live::<droppedneedle_kernel::runtime_config::secret_sections::TypedLibrary>()
            .get()
            .is_err(),
        "the library settings do not read"
    );
    let scripted = Arc::new(ScriptedEnrichment::default());
    let port = Arc::new(LiveAcoustId {
        live,
        scripted: scripted.clone(),
    });
    let port: Arc<dyn droppedneedle_library::management::enrich::EnrichmentPort> = port;
    let managed = ManagedLibrary::start_with("lib-acoustid-unreadable", |_| {}, Some(port)).await;
    let (album, tracks) = managed
        .add_album_from("unreadable", &["management_full.flac"], |_| {})
        .await;
    managed.strip_acoustid(&tracks).await;
    managed.seed_print(&tracks[0], None);
    *scripted.relations.lock().expect("script") =
        Some(managed.scripted_credits(&tracks, |_| concerto_credits()));
    managed.activate().await;
    let file = managed.path(&tracks[0]);
    let before = file_sha256(&file);

    managed.look(&album).await;

    assert!(file.exists(), "the file was not moved");
    assert_eq!(file_sha256(&file), before, "nothing written");
    let waiting: String = managed
        .db()
        .query_row(
            "SELECT last_reason_code FROM library_management_automatic_queue \
             WHERE local_album_id = ?1",
            [&album],
            |row| row.get(0),
        )
        .expect("the album waits");
    assert_eq!(waiting, "ACOUSTID_UNAVAILABLE");
    assert!(wire.sent().is_empty(), "AcoustID is not called");
}

/// Fill missing leaves a file that holds both AcoustID values alone, and
/// looks up only the file beside it that holds neither.
#[tokio::test]
async fn fill_missing_acoustid_looks_up_only_the_file_without_values() {
    use droppedneedle_library::management::models::SelectionKind;
    use droppedneedle_library::test_support::{ScriptedAcoustId, ScriptedEnrichment};

    let scripted = Arc::new(ScriptedEnrichment::default());
    let managed = ManagedLibrary::scripted("lib-acoustid-fill", |_| {}, scripted.clone()).await;
    let (album, tracks) = managed
        .add_album_from(
            "fill",
            &["management_full.flac", "management_full.flac"],
            |_| {},
        )
        .await;
    managed.strip_acoustid(&tracks[1..]).await;
    let held = managed.path(&tracks[0]);
    assert!(!raw_acoustid(&held, "Id").is_empty());
    assert!(!raw_acoustid(&held, "Fingerprint").is_empty());
    managed.seed_print(&tracks[1], None);
    let recording = managed.recording(&tracks[1]);
    *scripted.acoustid.lock().expect("script") =
        Some(ScriptedAcoustId::Answers(vec![acoustid_result(
            ID_A,
            0.9,
            &[&recording],
        )]));

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "fill")
        .await;
    let item = |track: &str| {
        items
            .iter()
            .find(|item| item.track_id.as_deref() == Some(track))
            .expect("planned")
    };
    for field in ["acoustid_id", "acoustid_fingerprint"] {
        assert_eq!(planned_acoustid(item(&tracks[0]), field), None, "{field}");
    }
    assert_eq!(
        planned_acoustid(item(&tracks[1]), "acoustid_id"),
        Some(json!(ID_A))
    );
    let asked = scripted.acoustid_calls.lock().expect("calls").clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(
        asked[0].len(),
        1,
        "only the file without values is looked up"
    );
}
