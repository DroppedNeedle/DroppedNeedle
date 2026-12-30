use std::collections::BTreeMap;

use super::*;
use crate::management::enrich::{
    AlbumExtras, Credits, LiveSources, LyricsAnswer, Source, genres_unanswered,
    replaygain_unmeasured,
};
use crate::management::planner::Overrides;
use crate::management::reasons::ItemReason;
use crate::management::script::Value;
use crate::matching::model::{
    RecordingRelations, Release, ReleaseRelations, ReleaseTrack, RoleCredit, WorkCredit,
};
use crate::publish::{TagDocument, TagTarget, TagUpdates};
use crate::tags::{TagField, save};
use droppedneedle_kernel::runtime_config::sections::{PathCompatibilitySettings, RelationshipType};

/// Naming facts for a file with nothing known about it but its
/// primary album artist.
fn naming_facts(primary_album_artist: &str) -> NamingFacts<'static> {
    NamingFacts {
        extension: "x",
        codec: "x",
        bit_rate: None,
        sample_rate: None,
        bit_depth: None,
        medium_format: String::new(),
        medium_number: 1,
        album_disambiguation: String::new(),
        album_artist_disambiguation: String::new(),
        artist_disambiguation: String::new(),
        primary_album_artist: primary_album_artist.to_owned(),
        release_types: Vec::new(),
        is_multi_disc: false,
    }
}

/// The classical probe: Gould and Karajan's Beethoven concerto, then
/// Sibelius and a spoken track that performs no work.
fn classical() -> (Release, ReleaseRelations) {
    recorded("release_relations_classical.json", &[])
}

/// Relationships to retype, each `(artist, recorded type, new type)`.
type Retype = [(&'static str, &'static str, &'static str)];

/// A recorded relations answer as planning sees it, with the
/// relationships in `retype` retyped in the JSON first: the types the
/// recordings lack, made from recorded shapes.
fn recorded(fixture: &str, retype: &Retype) -> (Release, ReleaseRelations) {
    fn retype_in(value: &mut serde_json::Value, retype: &Retype) {
        match value {
            serde_json::Value::Object(map) => {
                let artist = map
                    .get("artist")
                    .and_then(|artist| artist.get("name"))
                    .and_then(serde_json::Value::as_str);
                let kind = map.get("type").and_then(serde_json::Value::as_str);
                if let Some((_, _, to)) = retype
                    .iter()
                    .find(|(name, from, _)| Some(*name) == artist && Some(*from) == kind)
                {
                    map.insert("type".to_owned(), serde_json::Value::from(*to));
                }
                map.values_mut().for_each(|child| retype_in(child, retype));
            }
            serde_json::Value::Array(items) => {
                items.iter_mut().for_each(|item| retype_in(item, retype));
            }
            _ => {}
        }
    }
    let path = format!(
        "{}/../tests/fixtures/musicbrainz/{fixture}",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).expect("probe reads")).expect("parses");
    retype_in(&mut value, retype);
    let wire: droppedneedle_providers::musicbrainz::MbRelease =
        serde_json::from_value(value).expect("probe decodes");
    let relations = crate::identify::sources::relations_from_wire(&wire, 1);
    let tracks = wire.media[0]
        .tracks
        .iter()
        .map(|track| ReleaseTrack {
            id: track.id.clone(),
            recording_id: track.recording.as_ref().expect("recording").id.clone(),
            title: track.title.clone().unwrap_or_default(),
            disc: 1,
            position: track.position.unwrap_or(0),
            ..ReleaseTrack::default()
        })
        .collect();
    let release = Release {
        id: wire.id.clone(),
        release_group_id: "22222222-2222-4222-8222-222222222222".to_owned(),
        title: wire.title.clone().unwrap_or_default(),
        tracks,
        ..Release::default()
    };
    (release, relations)
}

/// The Picard profile with every credit field on replace, clear as
/// given, and `relationships` adjusted by `adjust`.
fn credit_profile(
    clear: bool,
    adjust: impl Fn(&mut droppedneedle_kernel::runtime_config::sections::RelationshipCreditSettings),
) -> PinnedProfile {
    let mut settings = settings::initial_settings();
    for profile in &mut settings.profiles {
        for field in &mut profile.metadata.fields {
            if super::super::enrich::CREDIT_FIELDS
                .iter()
                .any(|(name, _)| *name == field.field)
            {
                field.mode = FieldMode::Replace;
                field.clear_when_canonical_missing = clear;
            }
        }
        adjust(&mut profile.metadata.relationships);
        profile.genres.enabled = false;
    }
    pin(&settings, settings::TAG_FILES_ONLY_PROFILE_ID, None).expect("pinned")
}

/// A file holding a credit of every kind already.
fn tagged() -> TagDocument {
    let managed: BTreeMap<String, Vec<String>> = [
        "composer",
        "lyricist",
        "conductor",
        "performer",
        "arranger",
        "remixer",
        "producer",
        "engineer",
        "mixer",
        "dj_mixer",
        "writer",
        "director",
        "work",
        "musicbrainz_work_id",
    ]
    .iter()
    .map(|name| ((*name).to_owned(), vec![format!("Old {name}")]))
    .collect();
    serde_json::from_value(serde_json::json!({"managed": managed, "custom": {}})).expect("document")
}

fn plan_credits(
    pinned: &PinnedProfile,
    release: &Release,
    index: usize,
    extras: &AlbumExtras,
) -> Result<TagPlan, ItemReason> {
    let doc = tagged();
    plan_tags(
        pinned,
        &CompiledScripts::new(pinned),
        &FileInput {
            release,
            track: &release.tracks[index],
            doc: &doc,
            format: "flac",
            id3v23: false,
            writable: true,
            overrides: &Overrides::default(),
            extras,
            track_id: "track",
            lyrics: &LyricsAnswer::Off,
        },
    )
}

fn credit(role: &str, relation_type: &str, name: &str, attributes: &[&str]) -> RoleCredit {
    RoleCredit {
        role: role.to_owned(),
        relation_type: relation_type.to_owned(),
        name: name.to_owned(),
        artist_id: format!("id-{name}"),
        attributes: attributes.iter().map(|value| (*value).to_owned()).collect(),
        ..RoleCredit::default()
    }
}

/// Credits from the recording's and its work's MusicBrainz
/// relationships, each role as Picard writes it. Only what was
/// fetched for this very recording is used; anything else leaves the
/// file's credits alone, even with clear ticked, and an automatic run
/// will not write the file at all.
#[test]
fn credits_come_from_the_fetched_relationships() {
    let (mut release, relations) = classical();
    release.graft_relations(&relations);
    let ready = AlbumExtras {
        credits: Credits::Ready,
        ..AlbumExtras::default()
    };
    let pinned = credit_profile(true, |_| {});
    let value = |plan: &TagPlan, name: &str| plan.desired.get(name).cloned().unwrap_or_default();
    let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    let old = |name: &str| vec![format!("Old {name}")];

    // Each role's values; roles nobody holds are cleared.
    let plan = plan_credits(&pinned, &release, 0, &ready).expect("planned");
    assert_eq!(value(&plan, "composer"), owned(&["Ludwig van Beethoven"]));
    assert_eq!(value(&plan, "conductor"), owned(&["Herbert von Karajan"]));
    assert_eq!(
        value(&plan, "performer"),
        owned(&["Glenn Gould (piano)", "Berliner Philharmoniker (orchestra)"])
    );
    assert_eq!(
        value(&plan, "work"),
        owned(&["Concerto for Piano and Orchestra no. 3 in C minor, op. 37: I. Allegro con brio"])
    );
    assert_eq!(
        value(&plan, "musicbrainz_work_id"),
        owned(&["d6843235-961a-37ab-85a4-a0e7e027f752"])
    );
    for name in ["lyricist", "arranger", "remixer", "producer"] {
        assert_eq!(value(&plan, name), Vec::<String>::new(), "{name}");
    }
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);

    // Fetched with nothing there: clear removes them.
    let plan = plan_credits(&pinned, &release, 6, &ready).expect("planned");
    assert_eq!(value(&plan, "composer"), Vec::<String>::new());
    assert_eq!(value(&plan, "work"), Vec::<String>::new());

    // A role switched off, or the switch itself, is left alone; the
    // work fields ignore those settings.
    let no_conductor = credit_profile(true, |relationships| {
        relationships
            .types
            .retain(|kind| *kind != RelationshipType::Conductor);
    });
    let plan = plan_credits(&no_conductor, &release, 0, &ready).expect("planned");
    assert_eq!(value(&plan, "conductor"), old("conductor"));
    assert_eq!(value(&plan, "composer"), owned(&["Ludwig van Beethoven"]));
    let switched_off = credit_profile(true, |relationships| relationships.enabled = false);
    let plan = plan_credits(&switched_off, &release, 0, &ready).expect("planned");
    assert_eq!(value(&plan, "composer"), old("composer"));
    assert_eq!(
        value(&plan, "musicbrainz_work_id"),
        owned(&["d6843235-961a-37ab-85a4-a0e7e027f752"])
    );

    // Not fetched: left alone with one warning, or an automatic run
    // refuses the file.
    let (bare, _) = classical();
    let unavailable = AlbumExtras {
        credits: Credits::Unavailable,
        ..AlbumExtras::default()
    };
    let plan = plan_credits(&pinned, &bare, 0, &unavailable).expect("planned");
    assert_eq!(value(&plan, "composer"), old("composer"));
    assert_eq!(plan.warnings.len(), 1, "{:?}", plan.warnings);
    // A plan that did not ask MusicBrainz leaves the credits alone the
    // same way, without saying it could not read them.
    let unasked = AlbumExtras {
        credits: Credits::Unavailable,
        unasked: LiveSources::of([Source::Musicbrainz]),
        ..AlbumExtras::default()
    };
    let plan = plan_credits(&pinned, &bare, 0, &unasked).expect("planned");
    assert_eq!(value(&plan, "composer"), old("composer"));
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    let automatic = AlbumExtras {
        credits: Credits::Unavailable,
        automatic: true,
        ..AlbumExtras::default()
    };
    let reason = plan_credits(&pinned, &bare, 0, &automatic)
        .err()
        .expect("an automatic run refuses the file");
    assert_eq!(reason.code, "METADATA_UNAVAILABLE");

    // A track the answer left out, or one fetched for another
    // recording, keeps its credits.
    let mut partial = relations.clone();
    partial.tracks.remove(&release.tracks[1].id);
    if let Some(entry) = partial.tracks.get_mut(&release.tracks[2].id) {
        entry.recording_id = "another-recording".to_owned();
    }
    let (mut grafted, _) = classical();
    grafted.graft_relations(&partial);
    // Asking again would give the same answer, so an automatic run
    // writes the rest with a warning instead of waiting for ever.
    let fetched_automatic = AlbumExtras {
        credits: Credits::Ready,
        automatic: true,
        ..AlbumExtras::default()
    };
    for index in [1, 2] {
        let plan = plan_credits(&pinned, &grafted, index, &ready).expect("planned");
        assert_eq!(value(&plan, "composer"), old("composer"), "track {index}");
        let plan = plan_credits(&pinned, &grafted, index, &fetched_automatic)
            .expect("an automatic run is not blocked");
        assert_eq!(value(&plan, "composer"), old("composer"), "track {index}");
        assert_eq!(
            plan.warnings,
            vec![
                "MusicBrainz now lists this track differently; its credits and work are \
                 left as they are until it is identified again."
                    .to_owned()
            ],
            "track {index}"
        );
    }
    release.recording_relations = grafted.recording_relations.clone();
    if let Some(stored) = release.recording_relations.as_mut() {
        stored.tracks.insert(
            release.tracks[2].id.clone(),
            RecordingRelations {
                recording_id: "another-recording".to_owned(),
                ..RecordingRelations::default()
            },
        );
    }
    let plan = plan_credits(&pinned, &release, 2, &ready).expect("planned");
    assert_eq!(value(&plan, "composer"), old("composer"));
}

/// Picard 2.13.3's other relationship types (`_ARTIST_REL_TYPES`), on
/// the recorded answers and on recorded relationships retyped to the
/// types they lack. With "Other roles" off, every track plans what the
/// main roles alone gave. With it on, engineer, mixer, DJ-mixer,
/// writer and director are written, and a folded type only under a
/// main role that is ticked too. Credits stored before these roles
/// were fetched leave the five as the file has them.
#[test]
fn other_roles_follow_picard() {
    use droppedneedle_kernel::runtime_config::sections::RelationshipCreditSettings;
    /// The types parsed before "Other roles".
    const MAIN_TYPES: [&str; 9] = [
        "arranger",
        "composer",
        "conductor",
        "instrument",
        "performer",
        "vocal",
        "lyricist",
        "producer",
        "remixer",
    ];
    fn without(kind: RelationshipType) -> impl Fn(&mut RelationshipCreditSettings) {
        move |relationships| relationships.types.retain(|held| *held != kind)
    }
    let main_only = |relations: &ReleaseRelations| {
        let mut kept = relations.clone();
        for track in kept.tracks.values_mut() {
            track
                .credits
                .retain(|credit| MAIN_TYPES.contains(&credit.relation_type.as_str()));
        }
        kept
    };
    let ready = AlbumExtras {
        credits: Credits::Ready,
        ..AlbumExtras::default()
    };
    let desired = |pinned: &PinnedProfile, release: &Release, index: usize| {
        plan_credits(pinned, release, index, &ready)
            .expect("planned")
            .desired
    };
    let get = |desired: &BTreeMap<String, Vec<String>>, name: &str| {
        desired.get(name).cloned().unwrap_or_default()
    };
    let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    let none = Vec::<String>::new();
    let old = |name: &str| vec![format!("Old {name}")];
    let grafted = |(mut release, relations): (Release, ReleaseRelations)| {
        release.graft_relations(&relations);
        (release, relations)
    };

    let classical = "release_relations_classical.json";
    let pop = "release_relations_pop.json";
    let (karajan, gould, berlin, beethoven) = (
        "Herbert von Karajan",
        "Glenn Gould",
        "Berliner Philharmoniker",
        "Ludwig van Beethoven",
    );
    let engineer_mix_librettist = [
        (karajan, "conductor", "engineer"),
        (gould, "instrument", "mix-DJ"),
        (berlin, "performing orchestra", "mix"),
        (beethoven, "composer", "librettist"),
    ];
    let dj_director_folded = [
        (karajan, "conductor", "mix-DJ"),
        (berlin, "performing orchestra", "audio director"),
        (gould, "instrument", "orchestrator"),
        (beethoven, "composer", "chorus master"),
    ];
    let unmapped = [
        (karajan, "conductor", "mastering"),
        (berlin, "performing orchestra", "recording"),
    ];
    let variants: [(&str, &Retype); 5] = [
        (classical, &[]),
        (pop, &[]),
        (classical, &engineer_mix_librettist),
        (classical, &dj_director_folded),
        (classical, &unmapped),
    ];

    // Other off: exactly what the main roles alone plan, every track.
    let off = credit_profile(true, without(RelationshipType::Other));
    for (fixture, retype) in variants {
        let (release, relations) = grafted(recorded(fixture, retype));
        let mut today = release.clone();
        today.graft_relations(&main_only(&relations));
        for index in 0..release.tracks.len() {
            assert_eq!(
                desired(&off, &release, index),
                desired(&off, &today, index),
                "{fixture} {retype:?} track {index}"
            );
        }
    }

    let on = credit_profile(true, |_| {});
    let (release, _) = grafted(recorded(classical, &[]));
    assert_eq!(
        get(&desired(&on, &release, 0), "performer"),
        owned(&["Glenn Gould (piano)", "Berliner Philharmoniker (orchestra)"])
    );
    let no_performer = credit_profile(true, without(RelationshipType::Performer));
    assert_eq!(
        get(&desired(&no_performer, &release, 0), "performer"),
        old("performer")
    );
    let (release, _) = grafted(recorded(pop, &[]));
    let bad_romance = release
        .tracks
        .iter()
        .position(|track| track.id == "9ab08ef5-1ed9-3175-bcf4-aa232008a5f2")
        .expect("Bad Romance");
    assert_eq!(
        get(&desired(&on, &release, bad_romance), "writer"),
        owned(&["Stefani Germanotta", "Nadir Khayat"])
    );

    let (release, _) = grafted(recorded(classical, &engineer_mix_librettist));
    let planned = desired(&on, &release, 0);
    assert_eq!(get(&planned, "engineer"), owned(&[karajan]));
    assert_eq!(get(&planned, "mixer"), owned(&[berlin]));
    assert_eq!(get(&planned, "dj_mixer"), none, "a DJ-mix with attributes");
    assert_eq!(get(&planned, "lyricist"), owned(&[beethoven]));
    let no_lyricist = credit_profile(true, without(RelationshipType::Lyricist));
    assert_eq!(
        get(&desired(&no_lyricist, &release, 0), "lyricist"),
        old("lyricist")
    );

    let (release, _) = grafted(recorded(classical, &dj_director_folded));
    let planned = desired(&on, &release, 0);
    assert_eq!(get(&planned, "dj_mixer"), owned(&[karajan]));
    assert_eq!(get(&planned, "director"), owned(&[berlin]));
    assert_eq!(get(&planned, "arranger"), owned(&[gould]));
    assert_eq!(
        get(&planned, "performer"),
        owned(&["Ludwig van Beethoven (chorus master)"])
    );
    let no_arranger = credit_profile(true, without(RelationshipType::Arranger));
    assert_eq!(
        get(&desired(&no_arranger, &release, 0), "arranger"),
        old("arranger")
    );

    let (release, _) = grafted(recorded(classical, &unmapped));
    let planned = desired(&on, &release, 0);
    for name in [
        "engineer",
        "mixer",
        "dj_mixer",
        "writer",
        "director",
        "conductor",
    ] {
        assert_eq!(get(&planned, name), none, "{name}");
    }
    assert_eq!(get(&planned, "performer"), owned(&["Glenn Gould (piano)"]));

    // Credits stored before these roles were fetched (a failed
    // refetch): the five keep the file's values, clear or not.
    let (mut release, relations) = recorded(classical, &engineer_mix_librettist);
    let mut stored = main_only(&relations);
    stored.version = 1;
    release.graft_relations(&stored);
    let planned = desired(&on, &release, 0);
    for name in ["engineer", "mixer", "dj_mixer", "writer", "director"] {
        assert_eq!(get(&planned, name), old(name), "{name}");
    }
    assert_eq!(get(&planned, "performer"), none);
}

/// Multi-valued credits on a pure ID3v2.3 file plan unjoined values and
/// upgrade the file to ID3v2.4 on Pass 0; once on ID3v2.4, Pass 1 emits
/// zero mutations while single-valued names with slashes ("AC/DC") stay whole.
#[test]
fn id3v23_joined_credits_are_stable_under_merge() {
    let (mut release, _) = classical();
    let track = release.tracks[0].clone();
    release.recording_relations = Some(ReleaseRelations {
        fetched_at_ms: 1,
        version: 1,
        tracks: [(
            track.id.clone(),
            RecordingRelations {
                recording_id: track.recording_id.clone(),
                credits: vec![
                    credit("composer", "composer", "Lady Gaga", &[]),
                    credit("composer", "composer", "RedOne", &[]),
                    credit("producer", "producer", "AC/DC", &[]),
                ],
                ..RecordingRelations::default()
            },
        )]
        .into_iter()
        .collect(),
    });
    let mut settings = settings::initial_settings();
    for profile in &mut settings.profiles {
        profile.genres.enabled = false;
        for field in &mut profile.metadata.fields {
            if matches!(field.field.as_str(), "composer" | "producer") {
                field.mode = FieldMode::Merge;
            }
        }
    }
    let pinned = pin(&settings, settings::TAG_FILES_ONLY_PROFILE_ID, None).expect("pinned");
    let ready = AlbumExtras {
        credits: Credits::Ready,
        ..AlbumExtras::default()
    };
    let mut doc: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {"producer": ["AC/DC"]},
        "custom": {}
    }))
    .expect("document");
    for pass in 0..2 {
        let plan = plan_tags(
            &pinned,
            &CompiledScripts::new(&pinned),
            &FileInput {
                release: &release,
                track: &release.tracks[0],
                doc: &doc,
                format: "mp3",
                id3v23: pass == 0,
                writable: true,
                overrides: &Overrides::default(),
                extras: &ready,
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("planned");
        assert_eq!(
            plan.desired["composer"],
            vec!["Lady Gaga", "RedOne"],
            "pass {pass}"
        );
        assert_eq!(plan.desired["producer"], vec!["AC/DC"], "pass {pass}");
        let credits_changed = plan.updates.targets().any(|target| {
            matches!(
                target,
                TagTarget::Field(TagField::Composer | TagField::Producer)
            )
        });
        assert_eq!(
            credits_changed,
            pass == 0,
            "pass {pass}: {:?}",
            plan.updates
        );
        // Pass 0 upgraded the file to ID3v2.4, so its separate values land verbatim.
        doc.managed = TagUpdates::from_fields(plan.desired.clone()).expect("fields");
    }
}

/// A pure ID3v2.3 file with `TORY = "1992"` and a 3-album-artist release
/// plans both the 3 separate `album_artists` and the full `original_date`
/// (`1992-11-25`) in Pass 1 because the multi-valued write upgrades it to
/// ID3v2.4; Pass 2 (now ID3v2.4) emits zero mutations.
#[test]
fn id3v23_multi_artist_plan_upgrades_in_one_pass_with_full_dates() {
    use crate::matching::model::CreditedArtist;

    let (mut release, _) = classical();
    release.original_date = Some("1992-11-25".to_owned());
    release.date = Some("1992-11".to_owned());
    release.artists = vec![
        CreditedArtist {
            id: "10000000-0000-4000-8000-000000000001".to_owned(),
            name: "Alan Menken".to_owned(),
            sort_name: Some("Menken, Alan".to_owned()),
            join: ", ".to_owned(),
            disambiguation: None,
        },
        CreditedArtist {
            id: "10000000-0000-4000-8000-000000000002".to_owned(),
            name: "Howard Ashman".to_owned(),
            sort_name: Some("Ashman, Howard".to_owned()),
            join: " & ".to_owned(),
            disambiguation: None,
        },
        CreditedArtist {
            id: "10000000-0000-4000-8000-000000000003".to_owned(),
            name: "Tim Rice".to_owned(),
            sort_name: Some("Rice, Tim".to_owned()),
            join: String::new(),
            disambiguation: None,
        },
    ];
    let mut settings = settings::initial_settings();
    for profile in &mut settings.profiles {
        profile.genres.enabled = false;
    }
    let pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
    let scripts = CompiledScripts::new(&pinned);
    let mut doc: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {
            "original_date": ["1992"],
            "date": ["1992"]
        },
        "custom": {}
    }))
    .expect("document");

    let pass1 = plan_tags(
        &pinned,
        &scripts,
        &FileInput {
            release: &release,
            track: &release.tracks[0],
            doc: &doc,
            format: "mp3",
            id3v23: true,
            writable: true,
            overrides: &Overrides::default(),
            extras: &AlbumExtras::default(),
            track_id: "track",
            lyrics: &LyricsAnswer::Off,
        },
    )
    .expect("pass 1 planned");
    assert_eq!(
        pass1.updates.field(TagField::AlbumArtists),
        Some(&vec![
            "Alan Menken".to_owned(),
            "Howard Ashman".to_owned(),
            "Tim Rice".to_owned(),
        ])
    );
    assert_eq!(
        pass1.updates.field(TagField::OriginalDate),
        Some(&vec!["1992-11-25".to_owned()]),
        "upgrading to v2.4 writes full TDOR in pass 1"
    );
    assert_eq!(
        pass1.updates.field(TagField::Date),
        Some(&vec!["1992-11".to_owned()]),
        "upgrading to v2.4 writes full TDRC in pass 1"
    );

    // Pass 2 runs on the now-ID3v2.4 file and finds nothing left to change.
    doc.managed = TagUpdates::from_fields(pass1.desired).expect("fields");
    let pass2 = plan_tags(
        &pinned,
        &scripts,
        &FileInput {
            release: &release,
            track: &release.tracks[0],
            doc: &doc,
            format: "mp3",
            id3v23: false,
            writable: true,
            overrides: &Overrides::default(),
            extras: &AlbumExtras::default(),
            track_id: "track",
            lyrics: &LyricsAnswer::Off,
        },
    )
    .expect("pass 2 planned");
    assert!(
        pass2.mutations.is_empty(),
        "pass 2 must have zero churn: {:?}",
        pass2.mutations
    );
    assert!(pass2.updates.is_empty());
}

/// A pure ID3v2.3 file already holding slash-joined `ALBUMARTISTS` and
/// `Composer` heals to separate lists under both `Replace` and `Merge`
/// without duplicating the joined string, while `"AC/DC"` stays whole.
#[test]
fn id3v23_already_slashed_album_heals_under_merge_and_replace() {
    use crate::matching::model::CreditedArtist;

    let (mut release, _) = classical();
    let track = release.tracks[0].clone();
    release.artists = vec![
        CreditedArtist {
            id: "10000000-0000-4000-8000-000000000001".to_owned(),
            name: "Alan Menken".to_owned(),
            sort_name: None,
            join: ", ".to_owned(),
            disambiguation: None,
        },
        CreditedArtist {
            id: "10000000-0000-4000-8000-000000000002".to_owned(),
            name: "Howard Ashman".to_owned(),
            sort_name: None,
            join: " & ".to_owned(),
            disambiguation: None,
        },
        CreditedArtist {
            id: "10000000-0000-4000-8000-000000000003".to_owned(),
            name: "Tim Rice".to_owned(),
            sort_name: None,
            join: String::new(),
            disambiguation: None,
        },
    ];
    release.recording_relations = Some(ReleaseRelations {
        fetched_at_ms: 1,
        version: 1,
        tracks: [(
            track.id.clone(),
            RecordingRelations {
                recording_id: track.recording_id.clone(),
                credits: vec![
                    credit("composer", "composer", "Lady Gaga", &[]),
                    credit("composer", "composer", "RedOne", &[]),
                    credit("producer", "producer", "AC/DC", &[]),
                ],
                ..RecordingRelations::default()
            },
        )]
        .into_iter()
        .collect(),
    });
    let ready = AlbumExtras {
        credits: Credits::Ready,
        ..AlbumExtras::default()
    };
    let doc: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {
            "album_artists": ["Alan Menken/Howard Ashman/Tim Rice"],
            "composer": ["Lady Gaga/RedOne"],
            "producer": ["AC/DC"]
        },
        "custom": {}
    }))
    .expect("document");

    for mode in [FieldMode::Replace, FieldMode::Merge] {
        let mut settings = settings::initial_settings();
        for profile in &mut settings.profiles {
            profile.genres.enabled = false;
            for field in &mut profile.metadata.fields {
                if matches!(
                    field.field.as_str(),
                    "album_artists" | "composer" | "producer"
                ) {
                    field.mode = mode;
                }
            }
        }
        let pinned = pin(&settings, settings::TAG_FILES_ONLY_PROFILE_ID, None).expect("pinned");
        let plan = plan_tags(
            &pinned,
            &CompiledScripts::new(&pinned),
            &FileInput {
                release: &release,
                track: &release.tracks[0],
                doc: &doc,
                format: "mp3",
                id3v23: true,
                writable: true,
                overrides: &Overrides::default(),
                extras: &ready,
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("planned");
        assert_eq!(
            plan.updates.field(TagField::AlbumArtists),
            Some(&vec![
                "Alan Menken".to_owned(),
                "Howard Ashman".to_owned(),
                "Tim Rice".to_owned(),
            ]),
            "{mode:?}"
        );
        assert_eq!(
            plan.updates.field(TagField::Composer),
            Some(&vec!["Lady Gaga".to_owned(), "RedOne".to_owned()]),
            "{mode:?}"
        );
        assert_eq!(plan.desired["producer"], vec!["AC/DC"], "{mode:?}");
        assert!(
            plan.updates.field(TagField::Producer).is_none(),
            "{mode:?}: AC/DC stays untouched"
        );
    }
}

/// A tagging script or override producing an unaccepted multi-valued field
/// on pure ID3v2.3 must not trigger `upgrades_to_v24`, so narrowed `TORY`
/// stays in `already_held_v23` with no preview/apply loop.
#[test]
fn id3v23_rejected_multi_value_script_does_not_loop_dates() {
    let (mut release, _) = classical();
    release.original_date = Some("2015-01-12".to_owned());
    release.date = Some("2016-03".to_owned());
    let mut settings = settings::initial_settings();
    for profile in &mut settings.profiles {
        profile.genres.enabled = false;
    }
    let mut pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
    let base_doc: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {
            "original_date": ["2015"],
            "date": ["2016"]
        },
        "custom": {}
    }))
    .expect("document");

    // Case 1: tagging script appends a second value onto `compilation`
    // (single-valued Flag) while `TORY = 2015` and `TYER = 2016` already match.
    pinned.tagging_scripts = vec![TaggingScript {
        id: "script-1".to_owned(),
        name: "Bad Flag".to_owned(),
        source: "set compilation = \"1\"\nappend compilation = \"0\"".to_owned(),
        revision: "1".to_owned(),
        ..TaggingScript::default()
    }];
    let plan_script = plan_tags(
        &pinned,
        &CompiledScripts::new(&pinned),
        &FileInput {
            release: &release,
            track: &release.tracks[0],
            doc: &base_doc,
            format: "mp3",
            id3v23: true,
            writable: true,
            overrides: &Overrides::default(),
            extras: &AlbumExtras::default(),
            track_id: "track",
            lyrics: &LyricsAnswer::Off,
        },
    )
    .expect("script plan");
    assert!(
        plan_script.updates.field(TagField::Compilation).is_none(),
        "rejected multi-value flag must not enter updates"
    );
    assert!(
        plan_script.updates.field(TagField::OriginalDate).is_none(),
        "TORY must stay held when no accepted multi-value edit upgrades to v2.4: {:?}",
        plan_script.updates
    );
    assert!(
        plan_script.updates.field(TagField::Date).is_none(),
        "TYER must stay held when no accepted multi-value edit upgrades to v2.4: {:?}",
        plan_script.updates
    );

    // Case 2: tagging script appends a second value onto `original_date`.
    pinned.tagging_scripts = vec![TaggingScript {
        id: "script-2".to_owned(),
        name: "Bad OriginalDate".to_owned(),
        source: "append original_date = \"2016-01-01\"".to_owned(),
        revision: "2".to_owned(),
        ..TaggingScript::default()
    }];
    let plan_date = plan_tags(
        &pinned,
        &CompiledScripts::new(&pinned),
        &FileInput {
            release: &release,
            track: &release.tracks[0],
            doc: &base_doc,
            format: "mp3",
            id3v23: true,
            writable: true,
            overrides: &Overrides::default(),
            extras: &AlbumExtras::default(),
            track_id: "track",
            lyrics: &LyricsAnswer::Off,
        },
    )
    .expect("date script plan");
    assert!(plan_date.updates.field(TagField::OriginalDate).is_none());
    assert!(plan_date.updates.field(TagField::Date).is_none());

    // Case 3: override supplies `artists = ["A", ""]` (rejected by `save::accepts`).
    pinned.tagging_scripts.clear();
    let overrides = Overrides {
        revision: 1,
        fields: vec![(
            TagField::Artists,
            "replace".to_owned(),
            vec!["A".to_owned(), String::new()],
        )],
    };
    let plan_empty = plan_tags(
        &pinned,
        &CompiledScripts::new(&pinned),
        &FileInput {
            release: &release,
            track: &release.tracks[0],
            doc: &base_doc,
            format: "mp3",
            id3v23: true,
            writable: true,
            overrides: &overrides,
            extras: &AlbumExtras::default(),
            track_id: "track",
            lyrics: &LyricsAnswer::Off,
        },
    )
    .expect("empty-artist plan");
    assert!(plan_empty.updates.field(TagField::Artists).is_none());
    assert!(plan_empty.updates.field(TagField::OriginalDate).is_none());
    assert!(plan_empty.updates.field(TagField::Date).is_none());
}

/// ID3v2.3 keeps only the year of the original date (`TORY`), and
/// only the year of a date with a month but no day (`TYER`). Once the
/// file holds that form, a second plan finds nothing to change, and
/// the file is named from the full dates, as a FLAC sibling is.
#[test]
fn id3v23_original_date_is_planned_as_its_year() {
    let (mut release, _) = classical();
    release.original_date = Some("2015-01-12".to_owned());
    release.date = Some("2016-03".to_owned());
    let settings = settings::initial_settings();
    let pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
    let empty: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {},
        "custom": {}
    }))
    .expect("document");
    let plan = |doc: &TagDocument, format: &str, id3v23: bool| {
        plan_tags(
            &pinned,
            &CompiledScripts::new(&pinned),
            &FileInput {
                release: &release,
                track: &release.tracks[0],
                doc,
                format,
                id3v23,
                writable: true,
                overrides: &Overrides::default(),
                extras: &AlbumExtras::default(),
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("planned")
    };
    let mut doc = empty.clone();
    for pass in 0..2 {
        let planned = plan(&doc, "mp3", true);
        for field in [TagField::OriginalDate, TagField::Date] {
            assert_eq!(
                planned.updates.field(field).is_some(),
                pass == 0,
                "pass {pass}: {:?}",
                planned.updates
            );
        }
        let held = planned.desired.iter().map(|(name, values)| {
            let field = TagField::from_name(name).expect("field");
            (name.clone(), save::as_v23_holds(field, values))
        });
        doc.managed = TagUpdates::from_fields(held).expect("fields");
    }
    assert_eq!(
        doc.managed.field(TagField::OriginalDate),
        Some(&vec!["2015".to_owned()])
    );
    assert_eq!(
        doc.managed.field(TagField::Date),
        Some(&vec!["2016".to_owned()])
    );
    let name = |fields: &BTreeMap<String, Vec<String>>| {
        script::render_path(
            "{original_date}/{date}",
            &naming_variables(fields, &naming_facts("")),
            &PathCompatibilitySettings::default(),
            "/m",
        )
        .expect("renders")
    };
    let flac = plan(&empty, "flac", false);
    assert_eq!(
        name(&plan(&empty, "mp3", true).desired),
        name(&flac.desired)
    );
    assert_eq!(name(&flac.desired), "2015-01-12/2016-03");
}

/// Picard's performer wording and the work rules, case by case.
#[test]
fn performers_and_works_read_as_picard_writes_them() {
    let (mut release, _) = classical();
    let track = release.tracks[0].clone();
    let entry = RecordingRelations {
        recording_id: track.recording_id.clone(),
        credits: vec![
            credit("performer", "instrument", "A", &["drums (drum set)"]),
            credit("performer", "instrument", "B", &["additional", "guitar"]),
            credit(
                "performer",
                "instrument",
                "C",
                &["guest", "solo", "violin", "viola"],
            ),
            credit("performer", "vocal", "D", &[]),
            credit("performer", "vocal", "E", &["guest"]),
            credit("performer", "performer", "F", &[]),
            credit("performer", "instrument", "A", &["piano"]),
            credit("performer", "instrument", "A", &["drums (drum set)"]),
            credit("composer", "composer", "G", &[]),
            credit("composer", "composer", "G", &["additional"]),
        ],
        works: vec![
            WorkCredit {
                id: "work-1".to_owned(),
                title: Some("Part One".to_owned()),
            },
            WorkCredit {
                id: "work-2".to_owned(),
                title: Some("Part Two".to_owned()),
            },
        ],
    };
    release.recording_relations = Some(ReleaseRelations {
        fetched_at_ms: 1,
        version: 1,
        tracks: [(track.id.clone(), entry)].into_iter().collect(),
    });
    let ready = AlbumExtras {
        credits: Credits::Ready,
        ..AlbumExtras::default()
    };
    let plan = plan_credits(&credit_profile(true, |_| {}), &release, 0, &ready).expect("planned");
    assert_eq!(
        plan.desired["performer"],
        vec![
            "A (drums (drum set))",
            "B (additional guitar)",
            "C (guest solo violin and viola)",
            "D (vocals)",
            "E (guest vocals)",
            "F",
            "A (piano)",
        ]
    );
    assert_eq!(plan.desired["composer"], vec!["G"]);
    // A medley's title would be wrong: the file keeps its own.
    assert_eq!(plan.desired["work"], vec!["Old work"]);
    assert_eq!(
        plan.desired["musicbrainz_work_id"],
        vec!["work-1", "work-2"]
    );
}

/// An artist credited under another name is written under their
/// MusicBrainz name; the credited name stands in only when the
/// artist has none.
#[test]
fn a_credit_uses_the_artists_own_name() {
    let mut probe: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/musicbrainz/release_relations_classical.json"
    ))
    .expect("probe parses");
    let relations = probe["media"][0]["tracks"][0]["recording"]["relations"]
        .as_array_mut()
        .expect("relations");
    let piano = relations
        .iter_mut()
        .find(|relation| relation["type"] == "instrument")
        .expect("the piano credit");
    piano["target-credit"] = "G. Gould".into();
    let conductor = relations
        .iter_mut()
        .find(|relation| relation["type"] == "conductor")
        .expect("the conductor credit");
    conductor["target-credit"] = "H. v. Karajan".into();
    conductor["artist"]["name"] = "".into();
    let wire: droppedneedle_providers::musicbrainz::MbRelease =
        serde_json::from_value(probe).expect("probe decodes");
    let relations = crate::identify::sources::relations_from_wire(&wire, 1);
    let first = &relations.tracks[&wire.media[0].tracks[0].id];
    let name = |kind: &str| {
        first
            .credits
            .iter()
            .find(|credit| credit.relation_type == kind)
            .map(|credit| credit.name.clone())
    };
    assert_eq!(name("instrument").as_deref(), Some("Glenn Gould"));
    assert_eq!(name("conductor").as_deref(), Some("H. v. Karajan"));
}

/// MusicBrainz or translated artist names are written only from a
/// fetched names part. Not fetched leaves the six artist fields as
/// the file has them, even on replace with clear, and an automatic
/// run waits; an artist MusicBrainz no longer lists on the release
/// keeps them too, with a warning, and never blocks. A profile at the
/// defaults writes the credited names and needs no names part.
#[test]
fn artist_names_need_their_lookup() {
    use droppedneedle_kernel::runtime_config::sections::ArtistStandardization;
    let mut probe: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/musicbrainz/release_names_sakamoto.json"
    ))
    .expect("probe parses");
    probe["release-group"] = serde_json::json!({"id": "22222222-2222-4222-8222-222222222222"});
    let wire: droppedneedle_providers::musicbrainz::MbRelease =
        serde_json::from_value(probe).expect("probe decodes");
    let names = crate::identify::sources::names_from_wire(&wire, 1);
    let bare = crate::identify::sources::release_from_wire(wire, Vec::new()).expect("release");
    let mut named = bare.clone();
    named.graft_names(&names);

    let profile = |standardization: ArtistStandardization| {
        let mut settings = settings::initial_settings();
        for profile in &mut settings.profiles {
            for field in &mut profile.metadata.fields {
                if super::super::enrich::ARTIST_FIELDS.contains(&field.field.as_str()) {
                    field.mode = FieldMode::Replace;
                    field.clear_when_canonical_missing = true;
                }
            }
            profile.metadata.artist_credits.standardization = standardization;
            profile.genres.enabled = false;
        }
        pin(&settings, settings::TAG_FILES_ONLY_PROFILE_ID, None).expect("pinned")
    };
    let canonical = profile(ArtistStandardization::Canonical);
    let doc: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {
            "artist": ["Old"], "artists": ["Old"], "artist_sort": ["Old"],
            "album_artist": ["Old"], "album_artists": ["Old"],
            "album_artist_sort": ["Old"], "title": ["Old"],
        },
        "custom": {},
    }))
    .expect("document");
    let plan = |pinned: &PinnedProfile,
                release: &Release,
                names: Credits,
                automatic: bool,
                unasked: bool| {
        let extras = AlbumExtras {
            names,
            automatic,
            unasked: if unasked {
                LiveSources::of([Source::Musicbrainz])
            } else {
                LiveSources::default()
            },
            ..AlbumExtras::default()
        };
        plan_tags(
            pinned,
            &CompiledScripts::new(pinned),
            &FileInput {
                release,
                track: &release.tracks[0],
                doc: &doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides: &Overrides::default(),
                extras: &extras,
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
    };
    let value = |plan: &TagPlan, name: &str| plan.desired.get(name).cloned().unwrap_or_default();
    let owned = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    let artist_fields = |plan: &TagPlan| {
        super::super::enrich::ARTIST_FIELDS
            .iter()
            .map(|name| value(plan, name))
            .collect::<Vec<_>>()
    };
    let kept = vec![owned(&["Old"]); 6];

    // Not fetched: the artist fields stay; the title is still written.
    let missing = plan(&canonical, &bare, Credits::Unavailable, false, false).expect("planned");
    assert_eq!(artist_fields(&missing), kept);
    assert_eq!(value(&missing, "title"), owned(&["andata"]));
    assert_eq!(
        missing.warnings,
        vec![
            "MusicBrainz artist names could not be read, so the file keeps its artist tags."
                .to_owned()
        ]
    );
    // A plan that did not ask MusicBrainz keeps the same tags and says nothing.
    let unasked = plan(&canonical, &bare, Credits::Unavailable, false, true).expect("planned");
    assert_eq!(artist_fields(&unasked), kept);
    assert!(unasked.warnings.is_empty(), "{:?}", unasked.warnings);
    let reason = plan(&canonical, &bare, Credits::Unavailable, true, false)
        .err()
        .expect("an automatic run waits");
    assert_eq!(reason.code, "METADATA_UNAVAILABLE");

    // Fetched: the MusicBrainz names are written.
    let written = plan(&canonical, &named, Credits::Ready, true, false).expect("planned");
    assert_eq!(value(&written, "artist"), owned(&["坂本龍一"]));
    assert_eq!(
        value(&written, "artist_sort"),
        owned(&["Sakamoto, Ryūichi"])
    );
    assert_eq!(
        value(&written, "album_artist"),
        owned(&["坂本龍一 + 高谷史郎"])
    );
    assert_eq!(
        value(&written, "album_artists"),
        owned(&["坂本龍一", "高谷史郎"])
    );
    assert!(written.warnings.is_empty(), "{:?}", written.warnings);

    // MusicBrainz no longer lists Takatani: the album artist fields
    // stay, the track's are written, and an automatic run goes on.
    let mut moved = named.clone();
    if let Some(names) = moved.artist_names.as_mut() {
        names.artists.remove("7493b80f-de18-4f9c-a7bd-08d1ea5adcff");
    }
    let changed = plan(&canonical, &moved, Credits::Ready, true, false).expect("not blocked");
    assert_eq!(value(&changed, "artist"), owned(&["坂本龍一"]));
    assert_eq!(value(&changed, "album_artist"), owned(&["Old"]));
    assert_eq!(
        changed.warnings,
        vec![
            "MusicBrainz now credits this release differently; its artist tags are left as \
             they are until it is identified again."
                .to_owned()
        ]
    );

    // The defaults: credited names, no names part needed.
    let credited = profile(ArtistStandardization::Credited);
    let default = plan(&credited, &bare, Credits::NotAsked, true, false).expect("planned");
    assert_eq!(value(&default, "artist"), owned(&["Ryuichi Sakamoto"]));
    assert_eq!(
        value(&default, "album_artist_sort"),
        owned(&["Sakamoto, Ryūichi + Takatani, Shiro"])
    );
    assert_eq!(
        default.desired,
        plan(&credited, &named, Credits::NotAsked, true, false)
            .expect("planned")
            .desired
    );
}

#[test]
fn field_modes_follow_v2() {
    let canonical = vec!["New".to_owned()];
    let old = vec!["Old".to_owned()];
    assert_eq!(
        mode_value(FieldMode::Replace, false, &old, Some(&canonical)),
        Some(canonical.clone())
    );
    assert_eq!(
        mode_value(FieldMode::FillMissing, false, &old, Some(&canonical)),
        None
    );
    assert_eq!(
        mode_value(FieldMode::Merge, false, &old, Some(&canonical)),
        Some(vec!["Old".to_owned(), "New".to_owned()])
    );
    assert_eq!(
        mode_value(FieldMode::Replace, true, &old, None),
        Some(Vec::new())
    );
    assert_eq!(
        mode_value(FieldMode::Preserve, true, &old, Some(&canonical)),
        None
    );
    assert_eq!(initial("The Cure"), "C");
    assert_eq!(initial("2Pac"), "#");
}

/// `{primary_album_artist}` is the release's first credited artist,
/// for an ID3v2.3 file as for a FLAC, and with no such artist it reads
/// as the album artist. A profile that writes no artist names names it
/// as credited, needing no lookup.
#[test]
fn primary_album_artist_names_an_mp3_as_its_flac_sibling() {
    use crate::matching::model::CreditedArtist;

    let (mut release, _) = classical();
    let artist = |id: &str, name: &str, join: &str| CreditedArtist {
        id: id.to_owned(),
        name: name.to_owned(),
        sort_name: None,
        join: join.to_owned(),
        disambiguation: None,
    };
    release.artists = vec![
        artist(
            "d6d4e2fb-1c03-4ec7-a5c6-8dbc4f9a6b4e",
            "A Day to Remember",
            " & ",
        ),
        artist("5b11f4ce-a62d-471e-81fc-a69a8278c7da", "Someone", ""),
    ];
    let settings = settings::initial_settings();
    let pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
    let empty: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {},
        "custom": {}
    }))
    .expect("document");
    let render = |source: &str, format: &str, id3v23: bool, primary: &str| {
        let planned = plan_tags(
            &pinned,
            &CompiledScripts::new(&pinned),
            &FileInput {
                release: &release,
                track: &release.tracks[0],
                doc: &empty,
                format,
                id3v23,
                writable: true,
                overrides: &Overrides::default(),
                extras: &AlbumExtras::default(),
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("planned");
        script::render_path(
            source,
            &naming_variables(&planned.desired, &naming_facts(primary)),
            &PathCompatibilitySettings::default(),
            "/m",
        )
        .expect("renders")
    };
    let primary = primary_album_artist(&release, &main_artist_naming(&pinned.profile, &release))
        .expect("names as credited need no lookup");
    assert_eq!(primary, "A Day to Remember");
    let script = "{primary_album_artist}/{album}";
    let flac = render(script, "flac", false, &primary);
    assert_eq!(render(script, "mp3", true, &primary), flac);
    assert!(flac.starts_with("A Day to Remember/"), "{flac}");
    assert_eq!(
        render(script, "flac", false, ""),
        render("{albumartist}/{album}", "flac", false, "")
    );

    let mut translating = pinned.profile.clone();
    translating.metadata.artist_credits.translate_names = true;
    for field in &mut translating.metadata.fields {
        if super::super::enrich::ARTIST_FIELDS.contains(&field.field.as_str()) {
            field.mode = FieldMode::Preserve;
        }
    }
    release.artist_names = None;
    assert_eq!(
        primary_album_artist(&release, &main_artist_naming(&translating, &release)),
        Some("A Day to Remember".to_owned()),
        "artist names are never fetched for it"
    );
}

/// A release stored before its credits kept the artist's
/// disambiguation names it from the artist names lookup, which a
/// profile whose naming script reads it asks for.
#[test]
fn a_stored_release_takes_the_disambiguation_from_its_artist_names() {
    use crate::matching::model::{ArtistName, ArtistNames, CreditedArtist};
    use droppedneedle_kernel::runtime_config::sections::NamingScript;

    let script = "{albumartist} ({albumartist_disambiguation})/{title}.{ext}";
    let pinned = |source: &str| PinnedProfile {
        profile: LibraryManagementProfile::default(),
        naming_script: NamingScript {
            source: source.to_owned(),
            ..NamingScript::default()
        },
        multi_disc_naming_script: None,
        tagging_scripts: Vec::new(),
        overrides: None,
        root_profiles: BTreeMap::new(),
    };
    assert!(super::super::enrich::script_names_wanted(&pinned(script)));
    assert!(!super::super::enrich::script_names_wanted(&pinned(
        "{albumartist}/{title}.{ext}"
    )));

    let id = "4d7928cd-7ed2-4282-8c29-c0c9f966f1bd";
    let track = ReleaseTrack {
        title: "Under My Wheels".to_owned(),
        disc: 1,
        position: 1,
        ..ReleaseTrack::default()
    };
    let release = Release {
        artists: vec![CreditedArtist {
            id: id.to_owned(),
            name: "Alice Cooper".to_owned(),
            ..CreditedArtist::default()
        }],
        tracks: vec![track.clone()],
        artist_names: Some(ArtistNames {
            fetched_at_ms: 1,
            artists: [(
                id.to_owned(),
                ArtistName {
                    name: "Alice Cooper".to_owned(),
                    disambiguation: Some("1964-1975 American rock band".to_owned()),
                    ..ArtistName::default()
                },
            )]
            .into(),
        }),
        ..Release::default()
    };
    let variables = crate::import::naming::variables(
        &release,
        &track,
        "flac",
        &crate::tags::read::HeaderInfo::default(),
    );
    assert_eq!(
        crate::import::naming::render(script, &variables, "/music").expect("renders"),
        "Alice Cooper (1964-1975 American rock band)/Under My Wheels.flac"
    );
}

/// Preserved existing genres stay untouched even on a constrained format
/// with `write_primary_only_for_constrained_formats` enabled.
#[test]
fn fill_missing_leaves_constrained_format_genres_untouched() {
    use crate::matching::Genre;
    use droppedneedle_kernel::runtime_config::sections::{GenreMode, GenreSource};

    let mut stored = settings::initial_settings();
    for profile in &mut stored.profiles {
        profile.metadata.enabled = false;
        profile.genres.enabled = true;
        profile.genres.mode = GenreMode::FillMissing;
        profile.genres.sources = vec![GenreSource::Musicbrainz];
        profile.genres.write_primary_only_for_constrained_formats = true;
    }
    let pinned = pin(&stored, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
    let doc: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {
            "genre": ["Progressive Rock", "Art Rock"],
        },
        "custom": {},
    }))
    .expect("document");
    let track = ReleaseTrack {
        title: "Track".to_owned(),
        disc: 1,
        position: 1,
        ..ReleaseTrack::default()
    };
    let release = Release {
        genres: vec![Genre {
            name: "rock".to_owned(),
            count: Some(5),
        }],
        tracks: vec![track.clone()],
        ..Release::default()
    };
    let extras = AlbumExtras::default();
    let plan = plan_tags(
        &pinned,
        &CompiledScripts::new(&pinned),
        &FileInput {
            release: &release,
            track: &track,
            doc: &doc,
            format: "m4a",
            id3v23: false,
            writable: true,
            overrides: &Overrides::default(),
            extras: &extras,
            track_id: "track",
            lyrics: &LyricsAnswer::Off,
        },
    )
    .expect("planned");

    assert_eq!(
        plan.desired.get("genre"),
        Some(&vec!["Progressive Rock".to_owned(), "Art Rock".to_owned()])
    );
    assert!(
        !plan.mutations.iter().any(|m| m.name == "genre"),
        "no genre mutation planned: {:?}",
        plan.mutations
    );
    assert!(plan.updates.is_empty());

    // A kept genre survives tagging scripts (set, append, delete) while a
    // saved tag-editor override still wins; without the keep, scripts act.
    let run_script = |keep: bool, source: &str, overrides: &Overrides| {
        let mut p = pinned.clone();
        p.profile.metadata.enabled = true;
        p.profile.genres.enabled = keep;
        p.profile.genres.mode = GenreMode::Replace;
        p.profile.metadata.preserve_fields = if keep {
            vec!["genre".to_owned()]
        } else {
            Vec::new()
        };
        p.tagging_scripts = vec![TaggingScript {
            id: "script-genre".to_owned(),
            name: "Genre Script".to_owned(),
            source: source.to_owned(),
            revision: "1".to_owned(),
            ..TaggingScript::default()
        }];
        plan_tags(
            &p,
            &CompiledScripts::new(&p),
            &FileInput {
                release: &release,
                track: &track,
                doc: &doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides,
                extras: &extras,
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("planned")
    };
    let original = vec!["Progressive Rock".to_owned(), "Art Rock".to_owned()];
    for (source, unkept) in [
        ("set genre = \"Pop\"", Some(vec!["Pop".to_owned()])),
        (
            "append genre = \"Jazz\"",
            Some(vec![
                "Progressive Rock".to_owned(),
                "Art Rock".to_owned(),
                "Jazz".to_owned(),
            ]),
        ),
        ("delete genre", None),
    ] {
        let kept = run_script(true, source, &Overrides::default());
        assert_eq!(
            kept.desired.get("genre"),
            Some(&original),
            "kept genre must survive `{source}`"
        );
        assert!(
            !kept.mutations.iter().any(|m| m.name == "genre"),
            "kept genre emits no mutation for `{source}`"
        );
        let changed = run_script(false, source, &Overrides::default());
        assert_eq!(
            changed.desired.get("genre"),
            unkept.as_ref(),
            "unkept genre must follow `{source}`"
        );
    }
    let edited = Overrides {
        fields: vec![(
            TagField::Genre,
            "replace".to_owned(),
            vec!["Ambient".to_owned()],
        )],
        revision: 1,
    };
    let overridden = run_script(true, "set genre = \"Pop\"", &edited);
    assert_eq!(
        overridden.desired.get("genre"),
        Some(&vec!["Ambient".to_owned()]),
        "saved tag-editor override must still win over keep and script"
    );

    // Custom editions always project as FillMissing: files with genres keep
    // them verbatim across Replace/Merge, aliases, casing, denylist and
    // constrained formats with nothing deferred; a genre-less file gets
    // ListenBrainz's genres when it answers.
    use crate::management::genre::{Candidate, RemoteGenres, SourceGenres};
    use droppedneedle_kernel::runtime_config::sections::{GenreAlias, GenreManagementSettings};

    let custom_release = Release {
        id: "custom:manifest-1".to_owned(),
        tracks: vec![track.clone()],
        ..Release::default()
    };
    let mut custom_pinned = pinned;
    custom_pinned.profile.genres = GenreManagementSettings {
        sources: vec![GenreSource::ExistingLocal, GenreSource::Listenbrainz],
        write_primary_only_for_constrained_formats: true,
        aliases: vec![GenreAlias {
            source: "Rock".into(),
            target: "classic rock".into(),
            targets: Vec::new(),
        }],
        preferred_casing: vec!["POP".into()],
        denylist: vec!["Jazz".into()],
        ..GenreManagementSettings::default()
    };
    let scripts = CompiledScripts::new(&custom_pinned);
    let lb_hit = SourceGenres::Answered(vec![Candidate {
        name: "shoegaze".into(),
        count: Some(5),
        curated: true,
    }]);
    let cases: [(&str, &str, &[&str]); 5] = [
        ("two genres", "flac", &["Rock", "Pop"]),
        ("single semicolon", "flac", &["Rock; Pop"]),
        ("denied genre", "flac", &["Jazz"]),
        ("m4a primary-only", "m4a", &["Ambient", "Drone"]),
        ("no genre", "flac", &[]),
    ];
    let own = |xs: &[&str]| xs.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    for mode in [GenreMode::Replace, GenreMode::Merge] {
        custom_pinned.profile.genres.mode = mode;
        for answered in [true, false] {
            let lb = if answered {
                lb_hit.clone()
            } else {
                SourceGenres::Unanswered
            };
            let extras = AlbumExtras {
                genres: RemoteGenres { listenbrainz: lb },
                ..AlbumExtras::default()
            };
            for (label, format, existing) in cases {
                let mut doc = TagDocument::empty();
                if !existing.is_empty() {
                    doc.managed
                        .insert(TagTarget::Field(TagField::Genre), own(existing));
                }
                let plan = plan_tags(
                    &custom_pinned,
                    &scripts,
                    &FileInput {
                        release: &custom_release,
                        track: &track,
                        doc: &doc,
                        format,
                        id3v23: false,
                        writable: true,
                        overrides: &Overrides::default(),
                        extras: &extras,
                        track_id: "track",
                        lyrics: &LyricsAnswer::Off,
                    },
                )
                .expect("planned");
                let want = match (existing.is_empty(), answered) {
                    (false, _) => own(existing),
                    (true, true) => own(&["shoegaze"]),
                    (true, false) => Vec::new(),
                };
                let want_deferred = if existing.is_empty() && !answered {
                    own(&["listenbrainz"])
                } else {
                    Vec::new()
                };
                assert_eq!(
                    (
                        plan.desired.get("genre").cloned().unwrap_or_default(),
                        plan.mutations.iter().any(|m| m.name == "genre"),
                        plan.deferred,
                    ),
                    (want, existing.is_empty() && answered, want_deferred),
                    "{mode:?} / lb={answered} / {label}"
                );
            }
        }
    }

    // With Write tags off a saved value still wins over a section that is
    // on, also when the file already holds the section's value.
    use crate::management::enrich::{FileExtras, LyricsFound, ReplayGainValues};
    use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;

    let mut off_pinned = custom_pinned;
    off_pinned.profile.metadata.enabled = false;
    off_pinned.profile.genres = GenreManagementSettings {
        enabled: true,
        mode: GenreMode::Replace,
        sources: vec![GenreSource::Musicbrainz],
        ..GenreManagementSettings::default()
    };
    off_pinned.profile.enrichment.lyrics.enabled = true;
    off_pinned.profile.enrichment.lyrics.write_plain = true;
    off_pinned.profile.enrichment.lyrics.preserve_existing = false;
    off_pinned.profile.enrichment.replaygain.enabled = true;
    off_pinned.profile.enrichment.replaygain.mode = ReplayGainMode::Replace;
    off_pinned.profile.enrichment.replaygain.album_aware = false;
    let off_scripts = CompiledScripts::new(&off_pinned);
    let mut rg_extras = AlbumExtras::default();
    rg_extras.files.insert(
        "track".to_owned(),
        FileExtras {
            replaygain: Some(ReplayGainValues {
                track_gain: "-5.00 dB".to_owned(),
                track_peak: "0.900000".to_owned(),
                album_gain: Some("-4.00 dB".to_owned()),
                album_peak: Some("0.950000".to_owned()),
            }),
            ..FileExtras::default()
        },
    );
    let found_lyrics = LyricsAnswer::Found(LyricsFound {
        plain: Some("Section words".to_owned()),
        synced: None,
    });
    let section_doc = |genre: &str, lyr: &str, rg: &str| {
        let mut d = TagDocument::empty();
        d.managed
            .insert(TagTarget::Field(TagField::Title), own(&["File Title"]));
        d.managed
            .insert(TagTarget::Field(TagField::Genre), own(&[genre]));
        d.managed
            .insert(TagTarget::Field(TagField::Lyrics), own(&[lyr]));
        d.managed
            .insert(TagTarget::Field(TagField::ReplayGainTrackGain), own(&[rg]));
        d.managed.insert(
            TagTarget::Field(TagField::ReplayGainAlbumGain),
            own(&["-1.00 dB"]),
        );
        d
    };
    let plan_off = |doc: &TagDocument, overrides: &Overrides| {
        plan_tags(
            &off_pinned,
            &off_scripts,
            &FileInput {
                release: &release,
                track: &track,
                doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides,
                extras: &rg_extras,
                track_id: "track",
                lyrics: &found_lyrics,
            },
        )
        .expect("planned")
    };

    let baseline = plan_off(
        &section_doc("Old", "Old words", "-1.00 dB"),
        &Overrides::default(),
    );
    for (field, want) in [
        ("genre", "rock"),
        ("lyrics", "Section words"),
        ("replaygain_track_gain", "-5.00 dB"),
        ("title", "File Title"),
    ] {
        assert_eq!(
            baseline.desired.get(field),
            Some(&vec![want.to_owned()]),
            "baseline {field}"
        );
    }

    for doc in [
        section_doc("Old", "Old words", "-1.00 dB"),
        section_doc("rock", "Section words", "-5.00 dB"),
    ] {
        for (field, mode, saved, want) in [
            (TagField::Genre, "replace", "Ambient", Some("Ambient")),
            (TagField::Genre, "clear", "", None),
            (TagField::Lyrics, "replace", "My words", Some("My words")),
            (
                TagField::ReplayGainTrackGain,
                "replace",
                "-7.50 dB",
                Some("-7.50 dB"),
            ),
            // No section that is on answers for these two.
            (
                TagField::ReplayGainAlbumGain,
                "replace",
                "-9.00 dB",
                Some("-1.00 dB"),
            ),
            (
                TagField::Title,
                "replace",
                "Saved Title",
                Some("File Title"),
            ),
        ] {
            let overrides = Overrides {
                fields: vec![(field, mode.to_owned(), own(&[saved]))],
                revision: 1,
            };
            assert_eq!(
                plan_off(&doc, &overrides).desired.get(field.name()),
                want.map(|value| own(&[value])).as_ref(),
                "{mode} {}",
                field.name()
            );
        }
    }

    let lyrics_doc: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": { "lyrics": ["Kept words"] },
        "custom": {},
    }))
    .expect("document");
    let mut lyrics_settings =
        droppedneedle_kernel::runtime_config::sections::LyricsManagementSettings {
            enabled: true,
            write_plain: true,
            write_synced: false,
            preserve_existing: true,
            required: false,
        };
    assert!(plain_lyrics_met(&lyrics_settings, &lyrics_doc));
    lyrics_settings.preserve_existing = false;
    assert!(!plain_lyrics_met(&lyrics_settings, &lyrics_doc));
    lyrics_settings.preserve_existing = true;
    let empty_lyrics: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": { "lyrics": ["   "] },
        "custom": {},
    }))
    .expect("document");
    assert!(!plain_lyrics_met(&lyrics_settings, &empty_lyrics));
}

/// A genre source the plan did not ask is deferred without a warning;
/// one it asked and did not hear from warns as well.
#[test]
fn an_unasked_genre_source_defers_without_a_warning() {
    use crate::management::genre::{RemoteGenres, SourceGenres};
    use droppedneedle_kernel::runtime_config::sections::{GenreMode, GenreSource};

    let mut stored = settings::initial_settings();
    for profile in &mut stored.profiles {
        profile.metadata.enabled = false;
        profile.genres.enabled = true;
        profile.genres.mode = GenreMode::Replace;
        profile.genres.sources = vec![GenreSource::Listenbrainz];
    }
    let pinned = pin(&stored, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
    let scripts = CompiledScripts::new(&pinned);
    let track = ReleaseTrack {
        title: "Track".to_owned(),
        disc: 1,
        position: 1,
        ..ReleaseTrack::default()
    };
    let release = Release {
        tracks: vec![track.clone()],
        ..Release::default()
    };
    let doc = TagDocument::empty();
    let plan_with = |unasked: LiveSources, rg_deferred: bool| {
        let extras = AlbumExtras {
            genres: RemoteGenres {
                listenbrainz: SourceGenres::Unanswered,
            },
            unasked,
            replaygain_deferred: if rg_deferred {
                ["track".to_owned()].into_iter().collect()
            } else {
                Default::default()
            },
            ..AlbumExtras::default()
        };
        plan_tags(
            &pinned,
            &scripts,
            &FileInput {
                release: &release,
                track: &track,
                doc: &doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides: &Overrides::default(),
                extras: &extras,
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("planned")
    };
    let not_asked = plan_with(LiveSources::ALL, true);
    let asked_but_silent = plan_with(LiveSources::default(), false);
    let not_deferred = plan_with(LiveSources::ALL, false);
    assert_eq!(not_asked.deferred, vec!["listenbrainz".to_owned()]);
    assert!(not_asked.warnings.is_empty(), "{:?}", not_asked.warnings);
    assert_eq!(asked_but_silent.deferred, vec!["listenbrainz".to_owned()]);
    assert!(
        asked_but_silent
            .warnings
            .contains(&genres_unanswered("ListenBrainz", false)),
        "{:?}",
        asked_but_silent.warnings
    );
    // The profile also writes ReplayGain: unmeasured and left for apply, it is not a warning either.
    assert!(
        asked_but_silent
            .warnings
            .contains(&replaygain_unmeasured(None))
    );
    // Not asked but also not left for apply (no value, no note): nothing will
    // measure it, so the file still says so.
    assert!(
        not_deferred.warnings.contains(&replaygain_unmeasured(None)),
        "{:?}",
        not_deferred.warnings
    );
}

/// Merge on a constrained format with `write_primary_only_for_constrained_formats`
/// keeps existing genres untouched instead of truncating them, while an
/// untagged file is capped to a single provider genre.
#[test]
fn merge_on_constrained_format_preserves_existing_and_caps_missing_to_one() {
    use crate::matching::Genre;
    use droppedneedle_kernel::runtime_config::sections::{GenreMode, GenreSource};

    let mut stored = settings::initial_settings();
    for profile in &mut stored.profiles {
        profile.metadata.enabled = false;
        profile.genres.enabled = true;
        profile.genres.mode = GenreMode::Merge;
        profile.genres.sources = vec![GenreSource::Musicbrainz];
        profile.genres.maximum_count = 5;
        profile.genres.write_primary_only_for_constrained_formats = true;
    }
    let pinned = pin(&stored, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
    let scripts = CompiledScripts::new(&pinned);
    let track = ReleaseTrack {
        title: "Track".to_owned(),
        disc: 1,
        position: 1,
        ..ReleaseTrack::default()
    };
    let release = Release {
        genres: vec![
            Genre {
                name: "jazz".to_owned(),
                count: Some(5),
            },
            Genre {
                name: "rock".to_owned(),
                count: Some(3),
            },
        ],
        tracks: vec![track.clone()],
        ..Release::default()
    };
    let extras = AlbumExtras::default();
    let plan_for = |doc: &TagDocument| {
        plan_tags(
            &pinned,
            &scripts,
            &FileInput {
                release: &release,
                track: &track,
                doc,
                format: "m4a",
                id3v23: false,
                writable: true,
                overrides: &Overrides::default(),
                extras: &extras,
                track_id: "track",
                lyrics: &LyricsAnswer::Off,
            },
        )
        .expect("planned")
    };

    let with_existing: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {
            "genre": ["Progressive Rock", "Art Rock"],
        },
        "custom": {},
    }))
    .expect("document");
    let kept = plan_for(&with_existing);
    assert_eq!(
        kept.desired.get("genre"),
        Some(&vec!["Progressive Rock".to_owned(), "Art Rock".to_owned()])
    );
    assert!(
        !kept.mutations.iter().any(|m| m.name == "genre"),
        "no genre mutation planned: {:?}",
        kept.mutations
    );
    assert!(kept.updates.is_empty());

    let empty_doc: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {},
        "custom": {},
    }))
    .expect("document");
    let filled = plan_for(&empty_doc);
    assert_eq!(filled.desired.get("genre"), Some(&vec!["jazz".to_owned()]));
}

#[test]
fn naming_variables_reads_album_artists_with_fallback() {
    let mut fields = BTreeMap::new();
    fields.insert(
        "album_artist".to_owned(),
        vec!["Artist A & Artist B".to_owned()],
    );
    fields.insert(
        "album_artists".to_owned(),
        vec!["Artist A".to_owned(), "Artist B".to_owned()],
    );
    let facts = NamingFacts {
        extension: "flac",
        codec: "flac",
        bit_rate: None,
        sample_rate: Some(44100),
        bit_depth: Some(16),
        medium_format: String::new(),
        medium_number: 1,
        album_disambiguation: String::new(),
        album_artist_disambiguation: String::new(),
        artist_disambiguation: String::new(),
        primary_album_artist: String::new(),
        release_types: Vec::new(),
        is_multi_disc: false,
    };
    let vars = naming_variables(&fields, &facts);
    assert_eq!(
        vars.get("album_artists"),
        Some(&Value::List(vec![
            "Artist A".to_owned(),
            "Artist B".to_owned()
        ]))
    );

    fields.remove("album_artists");
    let fallback_vars = naming_variables(&fields, &facts);
    assert_eq!(
        fallback_vars.get("album_artists"),
        Some(&Value::List(vec!["Artist A & Artist B".to_owned()]))
    );
}

#[test]
fn scrub_keeps_dj_ratings_itunes_and_scrubs_junk_comm() {
    let kept = [
        "id3:TBPM",
        "vorbis:BPM",
        "mp4:tmpo",
        "mp4:----:BPM",
        "id3:TMOO",
        "id3:TXXX:MOOD",
        "vorbis:MOOD",
        "mp4:----:MOOD",
        "id3:TKEY",
        "id3:TXXX:INITIALKEY",
        "vorbis:INITIALKEY",
        "vorbis:KEY",
        "mp4:----:INITIALKEY",
        "id3:POPM",
        "id3:TXXX:RATING",
        "id3:TXXX:FMPS_RATING",
        "vorbis:RATING",
        "vorbis:FMPS_RATING",
        "vorbis:RATING:user@example.com",
        "mp4:rate",
        "mp4:----:RATING",
        "mp4:----:FMPS_RATING",
        "mp4:----:iTunNORM",
        "mp4:----:iTunSMPB",
        "mp4:----:iTunPGAP",
        "id3:TXXX:iTunNORM",
        "id3:TXXX:iTunSMPB",
        "id3:TXXX:iTunPGAP",
        "vorbis:iTunNORM",
        "vorbis:iTunSMPB",
        "vorbis:iTunPGAP",
        "id3:COMM:iTunNORM",
        "id3:COMM:iTunSMPB",
        "id3:COMM:iTunPGAP",
    ];
    for key in kept {
        assert!(!scrub_removes(&[], key), "scrub must keep {key}");
    }
    assert!(
        scrub_removes(&[], "id3:COMM:JunkSpam"),
        "junk described COMM must be scrubbed"
    );
    assert!(
        scrub_removes(&[], "id3:COMM"),
        "undecodable COMM must be scrubbed"
    );
}

#[test]
fn use_edition_cover_applies_when_embedded_only() {
    let mut profile = settings::tag_files_only_profile();
    profile.artwork.embedded_enabled = true;
    profile.artwork.external_enabled = false;
    profile.artwork.use_edition_cover = true;
    assert!(super::super::planner::uses_edition_cover(&profile));

    profile.artwork.embedded_enabled = false;
    profile.artwork.external_enabled = false;
    assert!(!super::super::planner::uses_edition_cover(&profile));
}

#[test]
fn local_tags_plan_preserves_local_tags_and_never_touches_mbids() {
    let settings = settings::initial_settings();
    let pinned = pin(&settings, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
    let scripts = CompiledScripts::new(&pinned);
    let track = crate::matching::ReleaseTrack {
        id: "track-1".to_owned(),
        title: "Catalog Title".to_owned(),
        disc: 1,
        position: 1,
        absolute_position: 1,
        ..crate::matching::ReleaseTrack::default()
    };
    let release = Release {
        id: "local:album-1".to_owned(),
        release_group_id: String::new(),
        title: "Catalog Album".to_owned(),
        tracks: vec![track.clone()],
        ..Release::default()
    };
    let doc: TagDocument = serde_json::from_value(serde_json::json!({
        "managed": {
            "title": ["File Title"],
            "artist": ["File Artist"],
            "musicbrainz_release_id": ["existing-mbid"],
        },
        "custom": {},
    }))
    .expect("document");
    let overrides = Overrides {
        fields: vec![
            (
                TagField::Title,
                "replace".to_owned(),
                vec!["Edited Title".to_owned()],
            ),
            (
                TagField::MusicBrainzReleaseId,
                "replace".to_owned(),
                vec!["attempted-mbid".to_owned()],
            ),
        ],
        revision: 1,
    };
    let plan = plan_tags(
        &pinned,
        &scripts,
        &FileInput {
            release: &release,
            track: &track,
            doc: &doc,
            format: "flac",
            id3v23: false,
            writable: true,
            overrides: &overrides,
            extras: &AlbumExtras::default(),
            track_id: "track-1",
            lyrics: &LyricsAnswer::Off,
        },
    )
    .expect("planned");
    assert_eq!(
        plan.desired.get("title"),
        Some(&vec!["Edited Title".to_owned()])
    );
    assert_eq!(
        plan.desired.get("artist"),
        Some(&vec!["File Artist".to_owned()])
    );
    assert_eq!(
        plan.desired.get("musicbrainz_release_id"),
        Some(&vec!["existing-mbid".to_owned()]),
        "MBID must never be overwritten or cleared on local-tags release"
    );
    assert!(
        !plan
            .updates
            .targets()
            .any(|t| matches!(t, TagTarget::Field(TagField::MusicBrainzReleaseId))),
        "no MBID update emitted"
    );
}

#[test]
fn release_type_variables_classify_all_mb_types_id3v23_fallback_and_overrides() {
    let mut facts = naming_facts("Radiohead");

    // All 5 MB primary types (case-insensitive, including "EP").
    for (raw, expected) in [
        ("album", "Album"),
        ("SINGLE", "Single"),
        ("ep", "EP"),
        ("Broadcast", "Broadcast"),
        ("OTHER", "Other"),
    ] {
        let fields = BTreeMap::from([("release_type".to_owned(), vec![raw.to_owned()])]);
        let vars = naming_variables(&fields, &facts);
        assert_eq!(
            vars.get("primary_release_type"),
            Some(&Value::Text(expected.to_owned())),
            "primary {raw}"
        );
        assert_eq!(
            vars.get("secondary_release_types"),
            Some(&Value::List(Vec::new())),
            "secondary list {raw}"
        );
        assert_eq!(
            vars.get("secondary_release_type"),
            Some(&Value::Text(String::new())),
            "secondary first {raw}"
        );
        assert_eq!(
            vars.get("display_release_type"),
            Some(&Value::Text(expected.to_owned())),
            "display {raw}"
        );
    }

    // All 12 MB secondary types (including DJ-mix and Mixtape/Street).
    for (raw, expected) in [
        ("compilation", "Compilation"),
        ("soundtrack", "Soundtrack"),
        ("spokenword", "Spokenword"),
        ("interview", "Interview"),
        ("audiobook", "Audiobook"),
        ("audio drama", "Audio drama"),
        ("live", "Live"),
        ("remix", "Remix"),
        ("dj-mix", "DJ-mix"),
        ("mixtape/street", "Mixtape/Street"),
        ("demo", "Demo"),
        ("field recording", "Field recording"),
    ] {
        let fields = BTreeMap::from([(
            "release_type".to_owned(),
            vec!["album".to_owned(), raw.to_owned()],
        )]);
        let vars = naming_variables(&fields, &facts);
        assert_eq!(
            vars.get("primary_release_type"),
            Some(&Value::Text("Album".to_owned())),
            "primary for {raw}"
        );
        assert_eq!(
            vars.get("secondary_release_types"),
            Some(&Value::List(vec![expected.to_owned()])),
            "secondary list for {raw}"
        );
        assert_eq!(
            vars.get("secondary_release_type"),
            Some(&Value::Text(expected.to_owned())),
            "secondary first for {raw}"
        );
        assert_eq!(
            vars.get("display_release_type"),
            Some(&Value::Text(expected.to_owned())),
            "display for {raw}"
        );
    }

    // ID3v2.3 `/`-joined tags split without corrupting "Mixtape/Street".
    let id3_fields = BTreeMap::from([(
        "release_type".to_owned(),
        vec!["album/live".to_owned(), "mixtape/street".to_owned()],
    )]);
    let vars = naming_variables(&id3_fields, &facts);
    assert_eq!(
        vars.get("primary_release_type"),
        Some(&Value::Text("Album".to_owned()))
    );
    assert_eq!(
        vars.get("secondary_release_types"),
        Some(&Value::List(vec![
            "Live".to_owned(),
            "Mixtape/Street".to_owned()
        ]))
    );
    assert_eq!(
        vars.get("display_release_type"),
        Some(&Value::Text("Live".to_owned()))
    );

    let slashed_mixtape = BTreeMap::from([(
        "release_type".to_owned(),
        vec!["album/mixtape/street".to_owned()],
    )]);
    let vars = naming_variables(&slashed_mixtape, &facts);
    assert_eq!(
        vars.get("secondary_release_types"),
        Some(&Value::List(vec!["Mixtape/Street".to_owned()]))
    );

    // Secondary-only list has empty primary and secondary as display.
    let sec_only = BTreeMap::from([("release_type".to_owned(), vec!["Compilation".to_owned()])]);
    let vars = naming_variables(&sec_only, &facts);
    assert_eq!(
        vars.get("primary_release_type"),
        Some(&Value::Text(String::new()))
    );
    assert_eq!(
        vars.get("secondary_release_types"),
        Some(&Value::List(vec!["Compilation".to_owned()]))
    );
    assert_eq!(
        vars.get("secondary_release_type"),
        Some(&Value::Text("Compilation".to_owned()))
    );
    assert_eq!(
        vars.get("display_release_type"),
        Some(&Value::Text("Compilation".to_owned()))
    );

    // Unrecognized tokens are smart title-cased and deduplicated preserving order.
    let custom = BTreeMap::from([(
        "release_type".to_owned(),
        vec!["album; don't stop; LIVE; Don't Stop; live".to_owned()],
    )]);
    let vars = naming_variables(&custom, &facts);
    assert_eq!(
        vars.get("secondary_release_types"),
        Some(&Value::List(vec![
            "Don't Stop".to_owned(),
            "Live".to_owned()
        ]))
    );

    // Fallback to `facts.release_types` when `fields["release_type"]` is absent or blank
    // ("Names and folders", disabled/preserved field, or unwritable format).
    facts.release_types = vec!["Album".to_owned(), "Live".to_owned()];
    facts.is_multi_disc = true;
    let blank_tag = BTreeMap::from([("release_type".to_owned(), vec!["   ".to_owned()])]);
    for fields in [BTreeMap::new(), blank_tag] {
        let vars = naming_variables(&fields, &facts);
        assert_eq!(
            vars.get("primary_release_type"),
            Some(&Value::Text("Album".to_owned()))
        );
        assert_eq!(
            vars.get("secondary_release_types"),
            Some(&Value::List(vec!["Live".to_owned()]))
        );
        assert_eq!(vars.get("is_multi_disc"), Some(&Value::Bool(true)));
    }

    // Tagging-script override in `fields["release_type"]` takes precedence over `facts`.
    let overridden = BTreeMap::from([(
        "release_type".to_owned(),
        vec!["album".to_owned(), "demo".to_owned()],
    )]);
    facts.is_multi_disc = false;
    let vars = naming_variables(&overridden, &facts);
    assert_eq!(
        vars.get("secondary_release_type"),
        Some(&Value::Text("Demo".to_owned()))
    );
    assert_eq!(vars.get("is_multi_disc"), Some(&Value::Bool(false)));

    // Tagging variables never expose the 5 naming-only variables.
    let tag_vars = tagging_variables(&overridden, &Variables::new());
    for name in [
        "primary_release_type",
        "secondary_release_types",
        "secondary_release_type",
        "display_release_type",
        "is_multi_disc",
    ] {
        assert!(
            !tag_vars.contains_key(name),
            "tagging_variables must not expose {name}"
        );
    }
}

#[test]
fn path_rule_multi_disc_template_selects_and_reads_variables() {
    use crate::matching::model::{CreditedArtist, ReleaseMedium};
    use droppedneedle_kernel::runtime_config::sections::PathRule;

    let mut settings = settings::initial_settings();
    let profile = settings
        .profiles
        .iter_mut()
        .find(|p| p.id == settings::NAMES_AND_FOLDERS_PROFILE_ID)
        .expect("names and folders preset");
    profile.organization.path_rules = vec![
        PathRule {
            id: "rule-live".to_owned(),
            label: "Live albums".to_owned(),
            condition: "contains(secondary_release_types, \"Live\")".to_owned(),
            template: "Live/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
            multi_disc_template: Some(
                "Live/{primary_album_artist}/{album}/{default(medium_format, \"Disc\")} {disc:02d}/{track:02d} - {title}.{ext}"
                    .to_owned(),
            ),
        },
        PathRule {
            id: "rule-demo".to_owned(),
            label: "Demos".to_owned(),
            condition: "contains(secondary_release_types, \"Demo\")".to_owned(),
            template: "Demos/{albumartist}/{album}/{track:02d} - {title}.{ext}".to_owned(),
            multi_disc_template: None,
        },
    ];
    let pinned = pin(&settings, settings::NAMES_AND_FOLDERS_PROFILE_ID, None).expect("pinned");
    assert!(
        super::super::enrich::naming_scripts_read(&pinned, &["primary_album_artist"]),
        "naming_scripts_read must inspect rule.multi_disc_template"
    );
    let scripts = CompiledScripts::new(&pinned);

    let track = ReleaseTrack {
        title: "Folsom Prison Blues".to_owned(),
        disc: 2,
        position: 1,
        absolute_position: 17,
        ..ReleaseTrack::default()
    };
    let mut live_release = Release {
        title: "At Folsom Prison".to_owned(),
        artists: vec![CreditedArtist {
            id: "artist-1".to_owned(),
            name: "Johnny Cash".to_owned(),
            ..CreditedArtist::default()
        }],
        primary_type: Some("Album".to_owned()),
        secondary_types: vec!["Live".to_owned()],
        media: vec![
            ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                track_count: 16,
                ..ReleaseMedium::default()
            },
            ReleaseMedium {
                position: 2,
                format: Some("CD".to_owned()),
                track_count: 16,
                ..ReleaseMedium::default()
            },
        ],
        tracks: vec![track.clone()],
        ..Release::default()
    };
    // Fields omit `release_type` (simulating "Names and folders" with untagged files).
    let fields = BTreeMap::from([
        ("album_artist".to_owned(), vec!["Johnny Cash".to_owned()]),
        ("album".to_owned(), vec!["At Folsom Prison".to_owned()]),
        ("title".to_owned(), vec!["Folsom Prison Blues".to_owned()]),
        ("track_number".to_owned(), vec!["1".to_owned()]),
        ("disc_number".to_owned(), vec!["2".to_owned()]),
    ]);

    let render = |release: &Release, disc: u32| {
        super::super::planner::render_profile_path(&super::super::planner::RenderedPathInput {
            pinned: &pinned,
            scripts: &scripts,
            release,
            release_track: &track,
            disc,
            root_path: std::path::Path::new("/music"),
            fallback_rel: "old/file.flac",
            extension: "flac",
            codec: "flac",
            bit_rate: Some(1000),
            sample_rate: Some(44_100),
            bit_depth: Some(16),
            fields: &fields,
            use_rendered_parent: true,
        })
        .expect("path renders")
    };

    assert_eq!(
        render(&live_release, 2),
        "Live/Johnny Cash/At Folsom Prison/CD 02/01 - Folsom Prison Blues.flac"
    );

    // Single-disc Live uses `rule.template`, not `multi_disc_template`.
    live_release.media.truncate(1);
    assert_eq!(
        render(&live_release, 1),
        "Live/Johnny Cash/At Folsom Prison/01 - Folsom Prison Blues.flac"
    );

    // Multi-disc Demo has `multi_disc_template: None` -> falls back to `rule.template`.
    live_release.secondary_types = vec!["Demo".to_owned()];
    live_release.media.push(ReleaseMedium {
        position: 2,
        format: Some("CD".to_owned()),
        track_count: 10,
        ..ReleaseMedium::default()
    });
    assert_eq!(
        render(&live_release, 2),
        "Demos/Johnny Cash/At Folsom Prison/01 - Folsom Prison Blues.flac"
    );
}

#[test]
fn root_path_compatibility_reads_folder_profile_and_fails_closed_on_missing() {
    use droppedneedle_kernel::runtime_config::sections::ExtensionCase;

    let empty = LibraryManagement::default();
    assert_eq!(
        root_path_compatibility(&empty, "music").expect("unset profile uses defaults"),
        PathCompatibilitySettings::default()
    );

    let mut stored = settings::initial_settings();
    let default_id = stored.default_profile_id.clone();
    let default_compat = PathCompatibilitySettings {
        separator_replacement: "~".to_owned(),
        extension_case: ExtensionCase::Lower,
        ..PathCompatibilitySettings::default()
    };
    stored
        .profiles
        .iter_mut()
        .find(|p| p.id == default_id)
        .expect("default profile")
        .organization
        .compatibility = default_compat.clone();

    let mut assigned = settings::picard_style_organizer_profile();
    assigned.id = "custom-compat".to_owned();
    assigned.metadata.tagging_script_ids = vec!["deleted-tagging-script".to_owned()];
    let assigned_compat = PathCompatibilitySettings {
        separator_replacement: "-".to_owned(),
        extension_case: ExtensionCase::Upper,
        ..PathCompatibilitySettings::default()
    };
    assigned.organization.compatibility = assigned_compat.clone();
    stored.profiles.push(assigned);
    stored
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music-custom".to_owned(),
            profile_id: Some("custom-compat".to_owned()),
            enabled: true,
            ..LibraryManagementRootAssignment::default()
        });
    stored
        .root_assignments
        .push(LibraryManagementRootAssignment {
            root_id: "music-missing".to_owned(),
            profile_id: Some("missing-profile".to_owned()),
            enabled: true,
            ..LibraryManagementRootAssignment::default()
        });

    assert_eq!(
        root_path_compatibility(&stored, "music-unassigned").expect("default profile"),
        default_compat
    );
    assert_eq!(
        root_path_compatibility(&stored, "music-custom")
            .expect("dangling tagging script must not block compatibility lookup"),
        assigned_compat
    );
    assert!(matches!(
        root_path_compatibility(&stored, "music-missing"),
        Err(ManagementError::Invalid(_))
    ));
}

#[test]
fn replaygain_overrides_unblock_required_and_skip_decode() {
    use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;

    let mut stored = settings::initial_settings();
    if let Some(profile) = stored
        .profiles
        .iter_mut()
        .find(|p| p.id == settings::EVERYTHING_PROFILE_ID)
    {
        profile.metadata.enabled = true;
        profile.enrichment.replaygain.enabled = true;
        profile.enrichment.replaygain.mode = ReplayGainMode::FillMissing;
        profile.enrichment.replaygain.album_aware = false;
        profile.enrichment.replaygain.required = true;
        profile.enrichment.lyrics.enabled = false;
        profile.genres.enabled = false;
    }
    let pinned = pin(&stored, settings::EVERYTHING_PROFILE_ID, None).expect("pinned");
    let scripts = CompiledScripts::new(&pinned);
    let track = ReleaseTrack {
        title: "Track".to_owned(),
        disc: 1,
        position: 1,
        ..ReleaseTrack::default()
    };
    let release = Release {
        tracks: vec![track.clone()],
        ..Release::default()
    };
    let empty_doc = TagDocument::empty();

    // 1. Track override (last entry) beats album override and unblocks required ReplayGain
    //    with zero unmeasured warnings even when measurement is absent.
    let overrides = Overrides {
        fields: vec![
            (
                TagField::ReplayGainTrackGain,
                "clear".to_owned(),
                Vec::new(),
            ),
            (
                TagField::ReplayGainTrackGain,
                "replace".to_owned(),
                vec!["-6.50 dB".to_owned()],
            ),
            (
                TagField::ReplayGainTrackPeak,
                "replace".to_owned(),
                vec!["0.910000".to_owned()],
            ),
        ],
        revision: 1,
    };
    let planned = plan_tags(
        &pinned,
        &scripts,
        &FileInput {
            release: &release,
            track: &track,
            doc: &empty_doc,
            format: "flac",
            id3v23: false,
            writable: true,
            overrides: &overrides,
            extras: &AlbumExtras::default(),
            track_id: "track-1",
            lyrics: &LyricsAnswer::Off,
        },
    )
    .expect("explicit ReplayGain overrides must satisfy required ReplayGain");
    assert!(
        !planned.warnings.iter().any(|w| w.contains("ReplayGain")),
        "expected no ReplayGain warning when overridden: {:?}",
        planned.warnings
    );
    assert_eq!(
        planned.desired.get("replaygain_track_gain"),
        Some(&vec!["-6.50 dB".to_owned()])
    );
    assert_eq!(
        planned.desired.get("replaygain_track_peak"),
        Some(&vec!["0.910000".to_owned()])
    );

    // 2. Explicit clear override on a required ReplayGain field MUST block even when the
    //    file on disk already held ReplayGain tags.
    let mut with_rg_doc = TagDocument::empty();
    with_rg_doc.managed.insert(
        TagTarget::Field(TagField::ReplayGainTrackGain),
        vec!["-5.00 dB".to_owned()],
    );
    with_rg_doc.managed.insert(
        TagTarget::Field(TagField::ReplayGainTrackPeak),
        vec!["0.800000".to_owned()],
    );
    for clear_override in [
        Overrides {
            fields: vec![(
                TagField::ReplayGainTrackGain,
                "clear".to_owned(),
                Vec::new(),
            )],
            revision: 2,
        },
        Overrides {
            fields: vec![(
                TagField::ReplayGainTrackGain,
                "replace".to_owned(),
                vec![String::new()],
            )],
            revision: 3,
        },
    ] {
        let blocked = plan_tags(
            &pinned,
            &scripts,
            &FileInput {
                release: &release,
                track: &track,
                doc: &with_rg_doc,
                format: "flac",
                id3v23: false,
                writable: true,
                overrides: &clear_override,
                extras: &AlbumExtras::default(),
                track_id: "track-1",
                lyrics: &LyricsAnswer::Off,
            },
        );
        assert!(
            blocked.is_err(),
            "clearing a required ReplayGain field via override must block"
        );
    }

    // 3. When required is false, clearing ReplayGain via override clears cleanly without
    //    emitting a misleading unmeasured warning.
    let mut optional_pinned = pinned.clone();
    optional_pinned.profile.enrichment.replaygain.required = false;
    let clear_optional = Overrides {
        fields: vec![(
            TagField::ReplayGainTrackGain,
            "clear".to_owned(),
            Vec::new(),
        )],
        revision: 4,
    };
    let planned_optional = plan_tags(
        &optional_pinned,
        &scripts,
        &FileInput {
            release: &release,
            track: &track,
            doc: &with_rg_doc,
            format: "flac",
            id3v23: false,
            writable: true,
            overrides: &clear_optional,
            extras: &AlbumExtras::default(),
            track_id: "track-1",
            lyrics: &LyricsAnswer::Off,
        },
    )
    .expect("clearing optional ReplayGain succeeds");
    assert!(
        !planned_optional
            .warnings
            .iter()
            .any(|w| w.contains("ReplayGain")),
        "clearing optional ReplayGain must not warn as unmeasured: {:?}",
        planned_optional.warnings
    );
    assert!(
        !planned_optional
            .desired
            .contains_key("replaygain_track_gain"),
        "cleared ReplayGain field must be absent from desired"
    );
}
