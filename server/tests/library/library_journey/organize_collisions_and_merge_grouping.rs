use std::collections::BTreeMap;

use droppedneedle_kernel::runtime_config::sections::{
    ArtworkOutputFormat, LibraryManagementProfile,
};
use droppedneedle_library::corrections::CopyJoinBlock;
use droppedneedle_library::corrections::models::{ApplyMeta, MembershipKind, MembershipRequest};
use droppedneedle_library::management::enrich::{Cover, LyricsFound};
use droppedneedle_library::management::models::{Eligibility, SelectionKind};
use droppedneedle_library::matching::ReleaseMedium;
use droppedneedle_library::tags::TagField;
use droppedneedle_library::tags::save::{TagEdit, save_tags};
use droppedneedle_library::test_support::ScriptedEnrichment;
use rusqlite::params;

use super::helpers::*;

/// A small solid PNG of `colour`, standing in for a cover.
fn solid_png(colour: [u8; 3]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbImage::from_pixel(8, 8, image::Rgb(colour))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .expect("png");
    bytes
}

fn cover_enrichment(colour: [u8; 3]) -> Arc<ScriptedEnrichment> {
    Arc::new(ScriptedEnrichment {
        cover: Some(Cover {
            bytes: solid_png(colour),
            mime: "image/png".to_owned(),
        }),
        ..Default::default()
    })
}

fn lyrics_enrichment(synced: &str) -> Arc<ScriptedEnrichment> {
    Arc::new(ScriptedEnrichment {
        lyrics: Some(LyricsFound {
            plain: None,
            synced: Some(synced.to_owned()),
        }),
        ..Default::default()
    })
}

fn shared_folder_profile(profile: &mut LibraryManagementProfile) {
    profile.organization.rename_enabled = true;
    profile.organization.move_enabled = true;
    profile.artwork.external_enabled = true;
    profile.artwork.external_format = ArtworkOutputFormat::Png;
    profile.artwork.embedded_enabled = true;
}

/// Plant one FLAC file in `folder/name` with clean tags and confirm a custom
/// single-track release on it so the naming script puts it under
/// `artist/album_title/track_number ...`.
#[allow(clippy::too_many_arguments)]
async fn plant_and_confirm_single_track(
    managed: &ManagedLibrary,
    folder: &str,
    file_name: &str,
    album_tag: &str,
    release_id: &str,
    release_group_id: &str,
    release_title: &str,
    artist_name: &str,
    track_title: &str,
    track_number: u32,
) -> (String, String) {
    let rel = format!("{folder}/{file_name}");
    let path = plant(&managed.music, &rel, "management_full.flac");
    save_tags(
        &path,
        &[
            TagEdit::verbatim(TagField::AlbumArtist, vec![artist_name.to_owned()]),
            TagEdit::verbatim(TagField::Artist, vec![artist_name.to_owned()]),
            TagEdit::verbatim(TagField::Album, vec![album_tag.to_owned()]),
            TagEdit::verbatim(TagField::Title, vec![track_title.to_owned()]),
            TagEdit::verbatim(TagField::TrackNumber, vec![track_number.to_string()]),
            TagEdit::verbatim(TagField::DiscNumber, vec!["1".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzArtistId, Vec::new()),
        ],
    )
    .expect("track retagged");
    rescan(&managed.library).await;
    let track_id = managed
        .library
        .scan_store
        .track_at("music", &rel)
        .unwrap()
        .expect("track indexed");
    let album_id = managed
        .library
        .scan_store
        .album_for_track(&track_id)
        .unwrap()
        .expect("album");

    let facts = managed
        .library
        .identify_store
        .album_facts(&album_id)
        .unwrap()
        .expect("album facts");
    let len_ms = facts.tracks[0]
        .duration_exact
        .or_else(|| facts.tracks[0].duration_secs.map(|s| s as f64))
        .map(|s| (s * 1000.0).round() as u64);

    let release = Release {
        id: release_id.to_owned(),
        release_group_id: release_group_id.to_owned(),
        title: release_title.to_owned(),
        artists: vec![CreditedArtist {
            id: "a74b1b7f-71a5-4011-9441-d0b5e4122711".to_owned(),
            name: artist_name.to_owned(),
            sort_name: Some(artist_name.to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2020-01-01".to_owned()),
        country: Some("US".to_owned()),
        status: Some("Official".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 1,
        }],
        tracks: vec![ReleaseTrack {
            id: format!("{release_id}-t{track_number}"),
            recording_id: format!("{release_id}-rec{track_number}"),
            title: track_title.to_owned(),
            artists: Vec::new(),
            disc: 1,
            position: track_number,
            absolute_position: track_number,
            length_ms: len_ms,
            isrcs: Vec::new(),
            genres: Vec::new(),
        }],
        ..Release::default()
    };
    managed.scratch.identify.set_recall(RecallResult {
        releases: vec![release.clone()],
        ..RecallResult::default()
    });
    assert_eq!(managed.library.identification.identify_tick().await, 1);
    let rev = shown_revision(&managed.library, &album_id);
    if managed.edition_revision(&album_id) == 0 || rev > 0 {
        let _ = crate::common::library::operations(&managed.library)
            .confirm_match(&album_id, rev, "admin");
    }
    (album_id, track_id)
}

/// Two separate `local_albums` targeting the same folder with external cover
/// enabled and no existing cover: the first album generates `cover.png`, the
/// second drops its duplicate `cover.png` with a warning while preserving
/// `embedded_art`, and Apply succeeds for both albums with independent Undo.
#[tokio::test]
async fn cross_album_preview_drops_duplicate_cover_and_applies_both() {
    let managed = ManagedLibrary::scripted(
        "lm-cross-album-cover",
        shared_folder_profile,
        cover_enrichment([30, 120, 220]),
    )
    .await;

    let (album_a, track_a) = plant_and_confirm_single_track(
        &managed,
        "incoming-a",
        "01.flac",
        "Shared Album",
        "11111111-0001-4111-8111-111111111111",
        "rg-shared-a",
        "Shared Album",
        "Shared Artist",
        "Opening Song",
        1,
    )
    .await;
    let (album_b, track_b) = plant_and_confirm_single_track(
        &managed,
        "incoming-b",
        "02.flac",
        "Shared Album",
        "11111111-0002-4111-8111-111111111111",
        "rg-shared-b",
        "Shared Album",
        "Shared Artist",
        "Closing Song",
        2,
    )
    .await;
    assert_ne!(album_a, album_b);

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album_a, &album_b], "both")
        .await;
    assert_eq!(items.len(), 2);

    let first = items
        .iter()
        .find(|item| item.bundle_ordinal == 0)
        .expect("first bundle");
    let second = items
        .iter()
        .find(|item| item.bundle_ordinal == 1)
        .expect("second bundle");

    assert!(first.eligibility.writes(), "{first:?}");
    assert!(
        first
            .diff
            .generated
            .iter()
            .any(|file| file.kind == "artwork"
                && file.destination_relative_path.ends_with("/cover.png")),
        "first album generates cover.png: {:?}",
        first.diff.generated
    );
    assert!(
        first
            .desired
            .artwork
            .iter()
            .any(|art| art.output_kind == "external_art"),
        "first album keeps external_art"
    );

    assert_eq!(second.eligibility, Eligibility::Warning, "{second:?}");
    assert!(
        second.diff.generated.is_empty(),
        "second album dropped duplicate cover.png: {:?}",
        second.diff.generated
    );
    assert!(
        !second
            .desired
            .artwork
            .iter()
            .any(|art| art.output_kind == "external_art"),
        "second album dropped external_art choice: {:?}",
        second.desired.artwork
    );
    assert!(
        second
            .desired
            .artwork
            .iter()
            .any(|art| art.output_kind == "embedded_art"),
        "second album preserved embedded_art: {:?}",
        second.desired.artwork
    );
    assert!(
        second.diff.artwork_changed,
        "embedded artwork still changes"
    );
    assert!(
        second
            .facts
            .warnings
            .iter()
            .any(|warning| warning.contains("cover.png")),
        "second album warns about dropped cover: {:?}",
        second.facts.warnings
    );

    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(
        applied.job.state.as_str(),
        "succeeded",
        "both albums apply cleanly without collision: {:?}",
        applied.job.terminal_code
    );
    let path_a = managed.path(&track_a);
    let path_b = managed.path(&track_b);
    assert_eq!(
        path_a.parent(),
        path_b.parent(),
        "both tracks landed in the same destination folder"
    );
    assert!(path_a.exists() && path_b.exists());
    let cover = path_a.parent().expect("folder").join("cover.png");
    assert!(cover.exists(), "cover.png written once");

    // Undo restores both albums cleanly.
    let _ = managed.undo_run(&handle.job_id, "undo-both").await;
    assert!(!cover.exists(), "undo removes generated cover.png");
}

/// When dropping a duplicate generated output leaves no remaining changes on
/// an item, `desired.plan` is cleared and `estimated_bytes` becomes 0.
#[tokio::test]
async fn cross_album_dropped_only_output_clears_plan_and_zeroes_estimated_bytes() {
    let managed = ManagedLibrary::scripted(
        "lm-drop-only-output",
        |profile| {
            profile.metadata.enabled = false;
            profile.organization.rename_enabled = false;
            profile.organization.move_enabled = false;
            profile.artwork.embedded_enabled = false;
            profile.artwork.external_enabled = false;
            profile.enrichment.lyrics.enabled = true;
            profile.enrichment.lyrics.write_synced = true;
        },
        lyrics_enrichment("[00:01.00] Hello world\n"),
    )
    .await;

    // Plant two files with the same stem (`01.flac` and `01.mp3`) in one
    // folder under different album tags so the scan creates two albums whose
    // only planned change is generating `shared/01.lrc`.
    let rel_a = "shared/01.flac";
    let path_a = plant(&managed.music, rel_a, "management_full.flac");
    save_tags(
        &path_a,
        &[
            TagEdit::verbatim(TagField::AlbumArtist, vec!["Artist".to_owned()]),
            TagEdit::verbatim(TagField::Artist, vec!["Artist".to_owned()]),
            TagEdit::verbatim(TagField::Album, vec!["Alpha".to_owned()]),
            TagEdit::verbatim(TagField::Title, vec!["Song".to_owned()]),
            TagEdit::verbatim(TagField::TrackNumber, vec!["1".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
        ],
    )
    .expect("retag a");
    rescan(&managed.library).await;
    let track_a = managed
        .library
        .scan_store
        .track_at("music", rel_a)
        .unwrap()
        .expect("a");
    let album_a = managed.album_of(&track_a);
    let mut recall_a = ambiguous_recall(&managed.library.identify_store, &album_a);
    for (ed, rel) in recall_a.releases.iter_mut().enumerate() {
        rel.id = format!("22222220-{ed:04x}-4111-8111-111111111111");
        rel.release_group_id = format!("rg-lrc-0-{ed}");
    }
    managed.scratch.identify.set_recall(recall_a);
    assert_eq!(managed.library.identification.identify_tick().await, 1);
    crate::common::library::operations(&managed.library)
        .confirm_match(
            &album_a,
            shown_revision(&managed.library, &album_a),
            "admin",
        )
        .expect("confirmed a");

    let rel_b = "shared/01.mp3";
    let path_b = plant(&managed.music, rel_b, "management_full.mp3");
    save_tags(
        &path_b,
        &[
            TagEdit::verbatim(TagField::AlbumArtist, vec!["Artist".to_owned()]),
            TagEdit::verbatim(TagField::Artist, vec!["Artist".to_owned()]),
            TagEdit::verbatim(TagField::Album, vec!["Beta".to_owned()]),
            TagEdit::verbatim(TagField::Title, vec!["Song".to_owned()]),
            TagEdit::verbatim(TagField::TrackNumber, vec!["1".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
        ],
    )
    .expect("retag b");
    rescan(&managed.library).await;
    let track_b = managed
        .library
        .scan_store
        .track_at("music", rel_b)
        .unwrap()
        .expect("b");
    let album_b = managed.album_of(&track_b);
    assert_ne!(album_a, album_b);
    let mut recall_b = ambiguous_recall(&managed.library.identify_store, &album_b);
    for (ed, rel) in recall_b.releases.iter_mut().enumerate() {
        rel.id = format!("22222221-{ed:04x}-4111-8111-111111111111");
        rel.release_group_id = format!("rg-lrc-1-{ed}");
    }
    managed.scratch.identify.set_recall(recall_b);
    assert_eq!(managed.library.identification.identify_tick().await, 1);
    crate::common::library::operations(&managed.library)
        .confirm_match(
            &album_b,
            shown_revision(&managed.library, &album_b),
            "admin",
        )
        .expect("confirmed b");

    let (handle, items) = managed
        .preview(SelectionKind::Albums, &[&album_a, &album_b], "lrc-both")
        .await;
    assert_eq!(items.len(), 2);

    let first = items.iter().find(|i| i.bundle_ordinal == 0).expect("first");
    let second = items
        .iter()
        .find(|i| i.bundle_ordinal == 1)
        .expect("second");

    assert_eq!(first.diff.generated.len(), 1);
    assert!(first.desired.plan.is_some());
    assert!(first.estimated_bytes > 0);

    assert_eq!(second.eligibility, Eligibility::Warning, "{second:?}");
    assert!(second.diff.generated.is_empty());
    assert!(!second.diff.changes_anything());
    assert!(
        second.desired.plan.is_none(),
        "plan cleared when no changes remain"
    );
    assert_eq!(
        second.estimated_bytes, 0,
        "estimated_bytes must be 0 when plan is cleared"
    );

    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert!(managed.music.join("shared/01.lrc").exists());

    // Intra-album duplicate `.lrc`: two tracks on the SAME album sharing stem
    // `intra/01` (`01.flac` + `01.mp3`) both want `intra/01.lrc`; the second
    // drops its duplicate output with a warning and `estimated_bytes == 0`.
    for (rel, title, num) in [
        ("intra/01.flac", "Track One", "1"),
        ("intra/01.mp3", "Track Two", "2"),
    ] {
        let fixture = if rel.ends_with(".flac") {
            "management_full.flac"
        } else {
            "management_full.mp3"
        };
        let path = plant(&managed.music, rel, fixture);
        save_tags(
            &path,
            &[
                TagEdit::verbatim(TagField::AlbumArtist, vec!["Intra Artist".to_owned()]),
                TagEdit::verbatim(TagField::Artist, vec!["Intra Artist".to_owned()]),
                TagEdit::verbatim(TagField::Album, vec!["Intra Album".to_owned()]),
                TagEdit::verbatim(TagField::Title, vec![title.to_owned()]),
                TagEdit::verbatim(TagField::TrackNumber, vec![num.to_owned()]),
                TagEdit::verbatim(TagField::DiscNumber, vec!["1".to_owned()]),
                TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            ],
        )
        .expect("retag intra");
    }
    rescan(&managed.library).await;
    let intra_t1 = managed
        .library
        .scan_store
        .track_at("music", "intra/01.flac")
        .unwrap()
        .expect("intra t1");
    let intra_t2 = managed
        .library
        .scan_store
        .track_at("music", "intra/01.mp3")
        .unwrap()
        .expect("intra t2");
    let intra_album = managed.album_of(&intra_t1);
    assert_eq!(intra_album, managed.album_of(&intra_t2));
    let mut recall_intra = ambiguous_recall(&managed.library.identify_store, &intra_album);
    for (ed, rel) in recall_intra.releases.iter_mut().enumerate() {
        rel.id = format!("22222229-{ed:04x}-4111-8111-111111111111");
        rel.release_group_id = format!("rg-intra-{ed}");
    }
    managed.scratch.identify.set_recall(recall_intra);
    assert_eq!(managed.library.identification.identify_tick().await, 1);
    crate::common::library::operations(&managed.library)
        .confirm_match(
            &intra_album,
            shown_revision(&managed.library, &intra_album),
            "admin",
        )
        .expect("confirmed intra");

    let (intra_handle, intra_items) = managed
        .preview(SelectionKind::Albums, &[&intra_album], "lrc-intra")
        .await;
    assert_eq!(intra_items.len(), 2);
    assert_eq!(intra_items[0].diff.generated.len(), 1);
    assert!(intra_items[0].desired.plan.is_some());
    assert_eq!(intra_items[1].eligibility, Eligibility::Warning);
    assert!(intra_items[1].diff.generated.is_empty());
    assert!(intra_items[1].desired.plan.is_none());
    assert_eq!(intra_items[1].estimated_bytes, 0);
    let applied_intra = management_apply(&managed.library, &intra_handle).await;
    assert_eq!(applied_intra.job.state.as_str(), "succeeded");
    assert!(managed.music.join("intra/01.lrc").exists());
}

/// Album 1 moving a sidecar `cover.jpg` into `Artist/Album/` claims that
/// folder's cover slot so Album 2 targeting the same folder drops its
/// generated `cover.png` with a warning.
#[tokio::test]
async fn moving_cover_sidecar_claims_folder_and_drops_second_album_generated_cover() {
    let managed = ManagedLibrary::scripted(
        "lm-sidecar-cover-claim",
        |profile| {
            profile.organization.rename_enabled = true;
            profile.organization.move_enabled = true;
            profile.organization.move_sidecars = true;
            profile.organization.sidecar_patterns = vec!["cover.*".to_owned()];
            profile.artwork.external_enabled = true;
            profile.artwork.external_format = ArtworkOutputFormat::Png;
            profile.artwork.embedded_enabled = false;
        },
        cover_enrichment([200, 50, 50]),
    )
    .await;

    let (album_a, track_a) = plant_and_confirm_single_track(
        &managed,
        "incoming-a",
        "01.flac",
        "Sidecar Shared",
        "33333333-0001-4111-8111-111111111111",
        "rg-sc-a",
        "Sidecar Shared",
        "Sidecar Artist",
        "Track One",
        1,
    )
    .await;
    let (album_b, track_b) = plant_and_confirm_single_track(
        &managed,
        "incoming-b",
        "02.flac",
        "Sidecar Shared",
        "33333333-0002-4111-8111-111111111111",
        "rg-sc-b",
        "Sidecar Shared",
        "Sidecar Artist",
        "Track Two",
        2,
    )
    .await;

    // Plant cover.jpg in whichever album sorts first by id (both share artist
    // and title_folded, so `ALBUM_ORDER` orders them by `a.id`).
    let (first_album, second_album, first_folder) = if album_a < album_b {
        (album_a.clone(), album_b.clone(), "incoming-a")
    } else {
        (album_b.clone(), album_a.clone(), "incoming-b")
    };
    let own_cover = solid_png([10, 200, 10]);
    std::fs::write(
        managed.music.join(format!("{first_folder}/cover.jpg")),
        &own_cover,
    )
    .expect("write sidecar cover.jpg");

    let (handle, items) = managed
        .preview(
            SelectionKind::Albums,
            &[&first_album, &second_album],
            "sidecar-cover",
        )
        .await;
    let first = items
        .iter()
        .find(|item| item.album_id == first_album)
        .expect("first");
    let second = items
        .iter()
        .find(|item| item.album_id == second_album)
        .expect("second");

    assert!(
        first
            .diff
            .sidecars
            .iter()
            .any(|s| s.destination_relative_path.ends_with("/cover.jpg")),
        "first album moves cover.jpg sidecar: {:?}",
        first.diff.sidecars
    );
    assert!(
        second.diff.generated.is_empty(),
        "second album dropped generated cover.png: {:?}",
        second.diff.generated
    );
    assert_eq!(second.eligibility, Eligibility::Warning, "{second:?}");
    assert!(
        second
            .facts
            .warnings
            .iter()
            .any(|w| w.contains("cover.png")),
        "second album warns about cover.png: {:?}",
        second.facts.warnings
    );

    let applied = management_apply(&managed.library, &handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    let dest_dir = managed.path(&track_a).parent().expect("dir").to_path_buf();
    assert_eq!(dest_dir, managed.path(&track_b).parent().expect("dir"));
    assert!(dest_dir.join("cover.jpg").exists(), "moved sidecar kept");
    assert!(
        !dest_dir.join("cover.png").exists(),
        "duplicate cover.png not written"
    );
}

/// Two albums targeting the same audio path or same sidecar path block the
/// second album up front (`POSITION_COLLISION` / `SIDECAR_COLLISION`) with
/// `BUNDLE_BLOCKED` cascaded across its other tracks; and a `CHANGED_OUTSIDE`-
/// blocked first album does not commit ghost claims against the second album.
#[tokio::test]
async fn cross_album_audio_sidecar_collisions_and_held_album_no_ghost_claims() {
    let managed = ManagedLibrary::scripted(
        "lm-cross-audio-sidecar-held",
        |profile| {
            profile.organization.rename_enabled = true;
            profile.organization.move_enabled = true;
            profile.organization.move_sidecars = true;
            profile.organization.sidecar_patterns = vec!["*.cue".to_owned()];
            profile.artwork.external_enabled = true;
            profile.artwork.external_format = ArtworkOutputFormat::Png;
            profile.artwork.embedded_enabled = false;
        },
        cover_enrichment([90, 90, 220]),
    )
    .await;

    // --- Subcase A: Audio destination collision + BUNDLE_BLOCKED cascade ---
    let (aud_a, _) = plant_and_confirm_single_track(
        &managed,
        "aud-a",
        "01.flac",
        "Audio Clash",
        "44444444-0001-4111-8111-111111111111",
        "rg-aud-a",
        "Audio Clash",
        "Clash Artist",
        "Same Song",
        1,
    )
    .await;
    // Plant a 2-track second album whose track 1 collides with `aud_a`.
    let rel_b1 = "aud-b/01.flac";
    let rel_b2 = "aud-b/02.flac";
    for (rel, title, num) in [(rel_b1, "Same Song", "1"), (rel_b2, "Other Song", "2")] {
        let path = plant(&managed.music, rel, "management_full.flac");
        save_tags(
            &path,
            &[
                TagEdit::verbatim(TagField::AlbumArtist, vec!["Clash Artist".to_owned()]),
                TagEdit::verbatim(TagField::Artist, vec!["Clash Artist".to_owned()]),
                // Title "Audio Clash B" sorts after "Audio Clash".
                TagEdit::verbatim(TagField::Album, vec!["Audio Clash B".to_owned()]),
                TagEdit::verbatim(TagField::Title, vec![title.to_owned()]),
                TagEdit::verbatim(TagField::TrackNumber, vec![num.to_owned()]),
                TagEdit::verbatim(TagField::DiscNumber, vec!["1".to_owned()]),
                TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            ],
        )
        .expect("retag");
    }
    rescan(&managed.library).await;
    let aud_b_t1 = managed
        .library
        .scan_store
        .track_at("music", rel_b1)
        .unwrap()
        .expect("b1");
    let aud_b_t2 = managed
        .library
        .scan_store
        .track_at("music", rel_b2)
        .unwrap()
        .expect("b2");
    let aud_b = managed.album_of(&aud_b_t1);
    let facts_b = managed
        .library
        .identify_store
        .album_facts(&aud_b)
        .unwrap()
        .expect("facts b");
    let len_b = facts_b.tracks[0]
        .duration_exact
        .or_else(|| facts_b.tracks[0].duration_secs.map(|s| s as f64))
        .map(|s| (s * 1000.0).round() as u64);
    let rel_aud_b = Release {
        id: "44444444-0002-4111-8111-111111111111".to_owned(),
        release_group_id: "rg-aud-b".to_owned(),
        title: "Audio Clash".to_owned(),
        artists: vec![CreditedArtist {
            id: "a74b1b7f-71a5-4011-9441-d0b5e4122711".to_owned(),
            name: "Clash Artist".to_owned(),
            sort_name: Some("Clash Artist".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2020-01-01".to_owned()),
        country: Some("US".to_owned()),
        status: Some("Official".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 2,
        }],
        tracks: vec![
            ReleaseTrack {
                id: "44444444-0002-t1".to_owned(),
                recording_id: "44444444-0002-rec1".to_owned(),
                title: "Same Song".to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: len_b,
                isrcs: Vec::new(),
                genres: Vec::new(),
            },
            ReleaseTrack {
                id: "44444444-0002-t2".to_owned(),
                recording_id: "44444444-0002-rec2".to_owned(),
                title: "Other Song".to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: 2,
                absolute_position: 2,
                length_ms: len_b,
                isrcs: Vec::new(),
                genres: Vec::new(),
            },
        ],
        ..Release::default()
    };
    managed.scratch.identify.set_recall(RecallResult {
        releases: vec![rel_aud_b],
        ..RecallResult::default()
    });
    assert_eq!(managed.library.identification.identify_tick().await, 1);
    let rev_b = shown_revision(&managed.library, &aud_b);
    if rev_b > 0 {
        let _ = crate::common::library::operations(&managed.library)
            .confirm_match(&aud_b, rev_b, "admin");
    }

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&aud_a, &aud_b], "audio-clash")
        .await;
    let a_item = items.iter().find(|i| i.album_id == aud_a).expect("a");
    let b_t1 = items
        .iter()
        .find(|i| i.track_id.as_deref() == Some(aud_b_t1.as_str()))
        .expect("b1");
    let b_t2 = items
        .iter()
        .find(|i| i.track_id.as_deref() == Some(aud_b_t2.as_str()))
        .expect("b2");
    assert!(a_item.eligibility.writes(), "{a_item:?}");
    assert_eq!(b_t1.eligibility, Eligibility::Blocked, "{b_t1:?}");
    assert_eq!(
        b_t1.facts.reason.as_ref().map(|r| r.code.as_str()),
        Some("POSITION_COLLISION")
    );
    assert_eq!(b_t2.eligibility, Eligibility::Blocked, "{b_t2:?}");
    assert_eq!(
        b_t2.facts.reason.as_ref().map(|r| r.code.as_str()),
        Some("BUNDLE_BLOCKED")
    );

    // --- Subcase B: Sidecar collision ---
    let (sc_a, _) = plant_and_confirm_single_track(
        &managed,
        "sc-a",
        "01.flac",
        "Sidecar Clash A",
        "44444444-0003-4111-8111-111111111111",
        "rg-sc-clash-a",
        "Sidecar Clash",
        "Cue Artist",
        "Song One",
        1,
    )
    .await;
    let (sc_b, _) = plant_and_confirm_single_track(
        &managed,
        "sc-b",
        "02.flac",
        "Sidecar Clash B",
        "44444444-0004-4111-8111-111111111111",
        "rg-sc-clash-b",
        "Sidecar Clash",
        "Cue Artist",
        "Song Two",
        2,
    )
    .await;
    std::fs::write(managed.music.join("sc-a/album.cue"), b"cue-a").expect("cue a");
    std::fs::write(managed.music.join("sc-b/album.cue"), b"cue-b").expect("cue b");

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&sc_a, &sc_b], "sidecar-clash")
        .await;
    let sc_a_item = items.iter().find(|i| i.album_id == sc_a).expect("sc a");
    let sc_b_item = items.iter().find(|i| i.album_id == sc_b).expect("sc b");
    assert!(sc_a_item.eligibility.writes(), "{sc_a_item:?}");
    assert_eq!(sc_b_item.eligibility, Eligibility::Blocked, "{sc_b_item:?}");
    assert_eq!(
        sc_b_item.facts.reason.as_ref().map(|r| r.code.as_str()),
        Some("SIDECAR_COLLISION")
    );

    // --- Subcase C: hold_changed-blocked Album 1 commits no ghost claims ---
    let (held_a, held_track_a) = plant_and_confirm_single_track(
        &managed,
        "held-a",
        "01.flac",
        "Held Clash A",
        "44444444-0005-4111-8111-111111111111",
        "rg-held-a",
        "Held Clash",
        "Held Artist",
        "Same Track",
        1,
    )
    .await;
    let (held_b, _) = plant_and_confirm_single_track(
        &managed,
        "held-b",
        "01.flac",
        "Held Clash B",
        "44444444-0006-4111-8111-111111111111",
        "rg-held-b",
        "Held Clash",
        "Held Artist",
        "Same Track",
        1,
    )
    .await;
    // Record a different written_sha256 on held_track_a so `hold_changed`
    // blocks `held_a` with CHANGED_OUTSIDE in a multi-album manual preview.
    managed
        .db()
        .execute(
            "INSERT INTO library_track_management_state (local_track_id, written_sha256) \
             VALUES (?1, '0000000000000000000000000000000000000000000000000000000000000000') \
             ON CONFLICT (local_track_id) DO UPDATE SET written_sha256 = excluded.written_sha256",
            params![held_track_a],
        )
        .expect("seed written_sha256");

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&held_a, &held_b], "held-no-ghost")
        .await;
    let a_item = items.iter().find(|i| i.album_id == held_a).expect("held a");
    let b_item = items.iter().find(|i| i.album_id == held_b).expect("held b");
    assert_eq!(a_item.eligibility, Eligibility::Blocked, "{a_item:?}");
    assert_eq!(
        a_item.facts.reason.as_ref().map(|r| r.code.as_str()),
        Some("CHANGED_OUTSIDE")
    );
    assert!(
        b_item.eligibility.writes(),
        "held Album 1 must not block Album 2: {b_item:?}"
    );
    assert!(
        b_item
            .facts
            .warnings
            .iter()
            .all(|w| !w.contains("cover.png")),
        "held Album 1 must not cause a duplicate-cover warning on Album 2: {:?}",
        b_item.facts.warnings
    );
    assert!(
        b_item
            .diff
            .generated
            .iter()
            .any(|g| g.kind == "artwork" && g.destination_relative_path.ends_with("/cover.png")),
        "Album 2 still generates cover.png: {:?}",
        b_item.diff.generated
    );
}

/// Generating a new external cover skips a folder shared with another live
/// indexed album (with a warning), but a folder containing only a missing
/// (`availability = 'missing'`) sibling album is NOT treated as shared.
#[tokio::test]
async fn shared_folder_cover_guard_respects_indexed_availability() {
    let managed = ManagedLibrary::scripted(
        "lm-shared-folder-cover-guard",
        |profile| {
            profile.organization.rename_enabled = false;
            profile.organization.move_enabled = false;
            profile.artwork.external_enabled = true;
            profile.artwork.external_format = ArtworkOutputFormat::Png;
            profile.artwork.embedded_enabled = false;
        },
        cover_enrichment([50, 180, 90]),
    )
    .await;

    let (live_album, _) = managed.add_album("shared-live", 1).await;
    let (missing_album, _) = managed.add_album("shared-missing", 1).await;

    managed
        .library
        .scan_store
        .db()
        .run_sql(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
             updated_at) VALUES ('other-artist', 'Other', 'other', 'person', 1, 1); \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, grouping_source, \
             created_at, updated_at) VALUES \
             ('other-live', 'music', 'other-live', 'Other Live', 'other live', 'Other', 'other', 'other-artist', 'automatic', 1, 1), \
             ('other-missing', 'music', 'other-missing', 'Other Missing', 'other missing', 'Other', 'other', 'other-artist', 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             album_title, album_title_folded, file_format, availability, ingest_source, \
             imported_at, membership_source) VALUES \
             ('other-live-track', 'other-live', 'music', '/elsewhere/zz1.flac', 'shared-live/zz.flac', 'h1', 1, 1, 's1', 'Other', 'other', 'Other Live', 'other live', 'flac', 'indexed', 'scan', 1, 'automatic'), \
             ('other-missing-track', 'other-missing', 'music', '/elsewhere/zz2.flac', 'shared-missing/zz.flac', 'h2', 1, 1, 's2', 'Other', 'other', 'Other Missing', 'other missing', 'flac', 'missing', 'scan', 1, 'automatic');",
        )
        .expect("seed sibling albums");

    let (_, live_items) = managed
        .preview(SelectionKind::Albums, &[&live_album], "live-shared")
        .await;
    assert_eq!(live_items.len(), 1);
    assert!(
        live_items[0].diff.generated.is_empty(),
        "live shared folder must skip generating cover: {:?}",
        live_items[0].diff.generated
    );
    assert_eq!(live_items[0].eligibility, Eligibility::Warning);
    assert!(
        live_items[0]
            .facts
            .warnings
            .iter()
            .any(|w| w.contains("shared with another album")),
        "expected shared-folder warning: {:?}",
        live_items[0].facts.warnings
    );

    let (missing_handle, missing_items) = managed
        .preview(SelectionKind::Albums, &[&missing_album], "missing-sibling")
        .await;
    assert_eq!(missing_items.len(), 1);
    assert!(
        missing_items[0]
            .diff
            .generated
            .iter()
            .any(|g| g.destination_relative_path == "shared-missing/cover.png"),
        "missing sibling must NOT block generating cover: {:?}",
        missing_items[0].diff.generated
    );
    let applied = management_apply(&managed.library, &missing_handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded");
    assert!(managed.music.join("shared-missing/cover.png").exists());
}

/// An in-place (`SamePath`) album generating a `.lrc` that collides with an
/// existing case-variant `.LRC` file on disk is caught at preview time as
/// `PATH_COLLISION_DIFFERENT`, never `PATH_COLLISION_IDENTICAL`.
#[tokio::test]
async fn same_path_generated_lrc_fold_sibling_collision_caught_at_preview() {
    let managed = ManagedLibrary::scripted(
        "lm-samepath-lrc-fold",
        |profile| {
            profile.metadata.enabled = false;
            profile.organization.rename_enabled = false;
            profile.organization.move_enabled = false;
            profile.artwork.embedded_enabled = false;
            profile.artwork.external_enabled = false;
            profile.enrichment.lyrics.enabled = true;
            profile.enrichment.lyrics.write_synced = true;
        },
        lyrics_enrichment("[00:01.00] Folded line\n"),
    )
    .await;

    let (album, _) = managed.add_album("lrc-fold", 1).await;
    // Plant case-variant sibling on disk (`01.LRC` vs generated `01.lrc`).
    std::fs::write(managed.music.join("lrc-fold/01.LRC"), b"[00:01.00] Old\n")
        .expect("write 01.LRC");

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "samepath-lrc")
        .await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].eligibility, Eligibility::Blocked, "{:?}", items[0]);
    assert_eq!(
        items[0].facts.reason.as_ref().map(|r| r.code.as_str()),
        Some("PATH_COLLISION_DIFFERENT"),
        "must report PATH_COLLISION_DIFFERENT, not PATH_COLLISION_IDENTICAL: {:?}",
        items[0].facts.reason
    );
}

// ---------------------------------------------------------------------------
// Manual album merge keeps grouping_source intact for future copy_join
// ---------------------------------------------------------------------------

const MERGE_GROUP: &str = "55555555-5555-4555-8555-555555555555";
const MERGE_REL: &str = "66666666-6666-4666-8666-666666666666";
const MERGE_ARTIST_ID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";

fn three_track_release(len_ms: u64) -> Release {
    Release {
        id: MERGE_REL.to_owned(),
        release_group_id: MERGE_GROUP.to_owned(),
        title: "Merge Trilogy".to_owned(),
        artists: vec![CreditedArtist {
            id: MERGE_ARTIST_ID.to_owned(),
            name: "The Lanterns".to_owned(),
            sort_name: Some("Lanterns, The".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2021-03-01".to_owned()),
        country: Some("US".to_owned()),
        status: Some("Official".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("CD".to_owned()),
            title: None,
            track_count: 3,
        }],
        tracks: (1..=3)
            .map(|n| ReleaseTrack {
                id: format!("{MERGE_REL}-t{n}"),
                recording_id: format!("77777777-7777-4777-8777-77777777770{n}"),
                title: format!("Part {n}"),
                artists: Vec::new(),
                disc: 1,
                position: n,
                absolute_position: n,
                length_ms: Some(len_ms),
                isrcs: Vec::new(),
                genres: Vec::new(),
            })
            .collect(),
        ..Release::default()
    }
}

fn plant_trilogy_track_with_album(
    music: &Path,
    folder: &str,
    album_tag: &str,
    track_number: u32,
) -> String {
    let rel = format!("{folder}/0{track_number}.flac");
    let path = plant(music, &rel, "management_full.flac");
    save_tags(
        &path,
        &[
            TagEdit::verbatim(TagField::AlbumArtist, vec!["The Lanterns".to_owned()]),
            TagEdit::verbatim(TagField::Artist, vec!["The Lanterns".to_owned()]),
            TagEdit::verbatim(TagField::Album, vec![album_tag.to_owned()]),
            TagEdit::verbatim(TagField::Title, vec![format!("Part {track_number}")]),
            TagEdit::verbatim(TagField::TrackNumber, vec![track_number.to_string()]),
            TagEdit::verbatim(TagField::DiscNumber, vec!["1".to_owned()]),
            TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, Vec::new()),
            TagEdit::verbatim(TagField::MusicBrainzArtistId, Vec::new()),
        ],
    )
    .expect("retag trilogy");
    rel
}

fn plant_trilogy_track(music: &Path, folder: &str, track_number: u32) -> String {
    plant_trilogy_track_with_album(music, folder, "Merge Trilogy", track_number)
}

fn run_membership(
    library: &LibrarySetup,
    request: &MembershipRequest,
) -> droppedneedle_library::corrections::models::Applied {
    let corrections = crate::common::library::services(library).corrections;
    let preview = corrections
        .preview_membership(request, "admin")
        .expect("membership preview");
    corrections
        .apply_membership(
            request,
            &ApplyMeta {
                preview_token: preview.token,
                idempotency_key: None,
                actor: "admin".to_owned(),
            },
        )
        .expect("membership apply")
}

/// Merging Copy B into Copy A (`MembershipKind::Merge`) locks Copy B's tracks,
/// bumps Copy A's `row_revision`, keeps Copy A's `grouping_source = 'automatic'`,
/// survives rescans, still allows `Reset manual grouping...`, and allows a 3rd
/// complementary Copy C on the same accepted release to auto-join into Copy A.
#[tokio::test]
async fn manual_merge_keeps_auto_join_and_reset_working() {
    let managed = ManagedLibrary::start("lm-merge-keeps-auto-join", |_| {}).await;
    let rel_a = plant_trilogy_track(&managed.music, "copy-a", 1);
    let rel_b =
        plant_trilogy_track_with_album(&managed.music, "copy-b", "Merge Trilogy (Bonus)", 2);
    rescan(&managed.library).await;

    let track_a = managed
        .library
        .scan_store
        .track_at("music", &rel_a)
        .unwrap()
        .expect("track a");
    let track_b = managed
        .library
        .scan_store
        .track_at("music", &rel_b)
        .unwrap()
        .expect("track b");
    let album_a = managed.album_of(&track_a);
    let album_b = managed.album_of(&track_b);
    assert_ne!(album_a, album_b);

    let facts = managed
        .library
        .identify_store
        .album_facts(&album_a)
        .unwrap()
        .expect("facts");
    let len_ms = (facts.tracks[0]
        .duration_exact
        .or_else(|| facts.tracks[0].duration_secs.map(|s| s as f64))
        .unwrap_or(1.0)
        * 1000.0)
        .round() as u64;
    let release = three_track_release(len_ms);
    managed
        .library
        .identify_store
        .save_release(&release, droppedneedle_kernel::db::Lane::Background)
        .expect("save release");

    // Seed accepted identities on Copy A (track 1) and Copy B (track 2)
    // without running copy_join yet, so we can manually merge Copy B into A.
    let db = managed.db();
    db.execute_batch(&format!(
        "UPDATE local_albums SET created_at = 100 WHERE id = '{album_a}'; \
         UPDATE local_albums SET created_at = 200 WHERE id = '{album_b}'; \
         INSERT INTO local_album_external_identities (local_album_id, provider, \
           release_group_mbid, release_mbid, decision_source, selected_by_user_id, selected_at) \
         VALUES \
           ('{album_a}', 'musicbrainz', '{MERGE_GROUP}', '{MERGE_REL}', 'manual', 'admin', 1), \
           ('{album_b}', 'musicbrainz', '{MERGE_GROUP}', '{MERGE_REL}', 'manual', 'admin', 1); \
         INSERT INTO local_track_external_identities (local_track_id, provider, \
           recording_mbid, release_mbid, release_track_mbid, medium_position, \
           release_track_position, decision_source, selected_at) \
         VALUES \
           ('{track_a}', 'musicbrainz', '77777777-7777-4777-8777-777777777701', '{MERGE_REL}', '{MERGE_REL}-t1', 1, 1, 'manual', 1), \
           ('{track_b}', 'musicbrainz', '77777777-7777-4777-8777-777777777702', '{MERGE_REL}', '{MERGE_REL}-t2', 1, 2, 'manual', 1);"
    ))
    .expect("seed identities");

    let rev_before: i64 = db
        .query_row(
            "SELECT row_revision FROM local_albums WHERE id = ?1",
            params![album_a],
            |row| row.get(0),
        )
        .expect("rev before");

    // Admin manually merges Copy B into Copy A.
    run_membership(
        &managed.library,
        &MembershipRequest {
            kind: MembershipKind::Merge,
            album_id: None,
            track_ids: vec![track_b.clone()],
            expected_album_revisions: BTreeMap::new(),
            target_album_id: Some(album_a.clone()),
            title: None,
            album_artist_name: None,
            identity_choice: Default::default(),
        },
    );

    let (rev_after, grouping_source, grouping_locked): (i64, String, i64) = db
        .query_row(
            "SELECT row_revision, grouping_source, grouping_locked FROM local_albums WHERE id = ?1",
            params![album_a],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("dest after merge");
    assert!(rev_after > rev_before, "dest row_revision must bump");
    assert_eq!(
        grouping_source, "automatic",
        "Merge must not stamp dest.grouping_source = 'manual'"
    );
    assert_eq!(
        grouping_locked, 0,
        "Merge must not stamp dest.grouping_locked = 1"
    );

    let (b_album, b_source, b_locked): (String, String, i64) = db
        .query_row(
            "SELECT local_album_id, membership_source, membership_locked \
             FROM local_tracks WHERE id = ?1",
            params![track_b],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("moved track row");
    assert_eq!(b_album, album_a);
    assert_eq!(b_source, "manual");
    assert_eq!(b_locked, 1);

    // Rescans keep the merged tracks together.
    rescan(&managed.library).await;
    assert_eq!(managed.album_of(&track_a), album_a);
    assert_eq!(managed.album_of(&track_b), album_a);

    // Now introduce Copy C (track 3) and choose MERGE_REL on it: Copy C must
    // auto-join into Copy A!
    let rel_c = plant_trilogy_track(&managed.music, "copy-c", 3);
    rescan(&managed.library).await;
    let track_c = managed
        .library
        .scan_store
        .track_at("music", &rel_c)
        .unwrap()
        .expect("track c");
    let album_c = managed.album_of(&track_c);
    assert_ne!(album_c, album_a);
    managed.scratch.identify.set_recall(RecallResult {
        releases: vec![release],
        ..RecallResult::default()
    });

    let choice = crate::common::library::operations(&managed.library)
        .choose_edition(&album_c, MERGE_REL, 0, Some("admin"), false)
        .await
        .expect("choose edition on copy C");
    assert_eq!(
        choice.copy_join_blocked, None,
        "Copy C must NOT be blocked by GroupedByHand after manual merge: {choice:?}"
    );
    assert_eq!(
        choice.joined_into_album_id.as_deref(),
        Some(album_a.as_str()),
        "Copy C must auto-join into Copy A: {choice:?}"
    );
    assert_eq!(managed.album_of(&track_c), album_a);

    // Reset manual grouping still works on Copy B's locked track.
    run_membership(
        &managed.library,
        &MembershipRequest {
            kind: MembershipKind::Reset,
            album_id: Some(album_a.clone()),
            track_ids: vec![track_b.clone()],
            expected_album_revisions: BTreeMap::new(),
            target_album_id: None,
            title: None,
            album_artist_name: None,
            identity_choice: Default::default(),
        },
    );
    assert_ne!(
        managed.album_of(&track_b),
        album_a,
        "Reset manual grouping restores Copy B's track to its own automatic album"
    );
    let b_locked_after_reset: i64 = db
        .query_row(
            "SELECT membership_locked FROM local_tracks WHERE id = ?1",
            params![track_b],
            |row| row.get(0),
        )
        .expect("track b after reset");
    assert_eq!(b_locked_after_reset, 0);
}

/// Merging into an album already marked `grouping_source = 'manual'` (from a
/// prior Split) preserves `'manual'`; and `Split` / `Move` still mark albums
/// `grouping_source = 'manual'` and block `copy_join` with `GroupedByHand`.
#[tokio::test]
async fn manual_merge_preserves_manual_split_and_split_move_block_copy_join() {
    let managed = ManagedLibrary::start("lm-merge-preserves-manual", |_| {}).await;
    let rel_s1 = plant_trilogy_track(&managed.music, "split-src", 1);
    let rel_s2 = plant_trilogy_track(&managed.music, "split-src", 2);
    let rel_m = plant_trilogy_track(&managed.music, "merge-src", 3);
    let rel_mv1 = plant_trilogy_track(&managed.music, "move-src", 1);
    let rel_mv2 = plant_trilogy_track(&managed.music, "move-src", 2);
    let rel_mv_dest = plant_trilogy_track(&managed.music, "move-dest", 1);
    let rel_copy_d = plant_trilogy_track(&managed.music, "copy-d", 3);
    rescan(&managed.library).await;

    let store = &managed.library.scan_store;
    let t_s1 = store.track_at("music", &rel_s1).unwrap().expect("s1");
    let t_s2 = store.track_at("music", &rel_s2).unwrap().expect("s2");
    let t_m = store.track_at("music", &rel_m).unwrap().expect("m");
    let t_mv1 = store.track_at("music", &rel_mv1).unwrap().expect("mv1");
    let t_mv2 = store.track_at("music", &rel_mv2).unwrap().expect("mv2");
    let t_mv_dest = store
        .track_at("music", &rel_mv_dest)
        .unwrap()
        .expect("mv_dest");
    let t_copy_d = store
        .track_at("music", &rel_copy_d)
        .unwrap()
        .expect("copy_d");

    let split_src = managed.album_of(&t_s1);
    let move_src = managed.album_of(&t_mv1);
    let move_dest = managed.album_of(&t_mv_dest);
    let copy_d = managed.album_of(&t_copy_d);

    let db = managed.db();
    let grouping = |album: &str| -> (String, i64, i64) {
        db.query_row(
            "SELECT grouping_source, grouping_locked, row_revision FROM local_albums WHERE id = ?1",
            params![album],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("album grouping")
    };

    // 1. Split marks both source and new album manual.
    run_membership(
        &managed.library,
        &MembershipRequest {
            kind: MembershipKind::Split,
            album_id: Some(split_src.clone()),
            track_ids: vec![t_s2.clone()],
            expected_album_revisions: BTreeMap::new(),
            target_album_id: None,
            title: Some("Split Half".to_owned()),
            album_artist_name: None,
            identity_choice: Default::default(),
        },
    );
    let split_new = managed.album_of(&t_s2);
    assert_eq!(grouping(&split_src).0, "manual");
    assert_eq!(grouping(&split_src).1, 1);
    let (src_before, locked_before, rev_before) = grouping(&split_new);
    assert_eq!(src_before, "manual");
    assert_eq!(locked_before, 1);

    // 2. Merging into `split_new` preserves `grouping_source = 'manual'` and
    // bumps `row_revision`.
    run_membership(
        &managed.library,
        &MembershipRequest {
            kind: MembershipKind::Merge,
            album_id: None,
            track_ids: vec![t_m],
            expected_album_revisions: BTreeMap::new(),
            target_album_id: Some(split_new.clone()),
            title: None,
            album_artist_name: None,
            identity_choice: Default::default(),
        },
    );
    let (src_after, locked_after, rev_after) = grouping(&split_new);
    assert_eq!(src_after, "manual", "existing manual grouping preserved");
    assert_eq!(locked_after, 1);
    assert!(rev_after > rev_before, "row_revision bumped");

    // 3. Move still marks both source and destination manual, and blocks
    // copy_join with GroupedByHand.
    run_membership(
        &managed.library,
        &MembershipRequest {
            kind: MembershipKind::Move,
            album_id: None,
            track_ids: vec![t_mv2],
            expected_album_revisions: BTreeMap::new(),
            target_album_id: Some(move_dest.clone()),
            title: None,
            album_artist_name: None,
            identity_choice: Default::default(),
        },
    );
    assert_eq!(grouping(&move_src).0, "manual");
    assert_eq!(grouping(&move_dest).0, "manual");
    assert_eq!(grouping(&move_dest).1, 1);

    let facts = managed
        .library
        .identify_store
        .album_facts(&move_dest)
        .unwrap()
        .expect("facts");
    let len_ms = (facts.tracks[0]
        .duration_exact
        .or_else(|| facts.tracks[0].duration_secs.map(|s| s as f64))
        .unwrap_or(1.0)
        * 1000.0)
        .round() as u64;
    let release = three_track_release(len_ms);
    managed.scratch.identify.set_recall(RecallResult {
        releases: vec![release],
        ..RecallResult::default()
    });
    let ops = crate::common::library::operations(&managed.library);
    ops.choose_edition(&move_dest, MERGE_REL, 0, Some("admin"), false)
        .await
        .expect("choose on move_dest");
    let choice_d = ops
        .choose_edition(&copy_d, MERGE_REL, 0, Some("admin"), false)
        .await
        .expect("choose on copy_d");
    assert_eq!(
        choice_d.copy_join_blocked,
        Some(CopyJoinBlock::GroupedByHand),
        "Move destination must still block copy_join with GroupedByHand: {choice_d:?}"
    );
    assert_eq!(choice_d.joined_into_album_id, None);
}
