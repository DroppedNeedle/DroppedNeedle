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
use droppedneedle_library::tags::save::TagEdit;
use droppedneedle_library::test_support::ScriptedEnrichment;
use droppedneedle_library::test_support::save_tags;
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
            TagEdit::verbatim(TagField::DiscTotal, vec!["1".to_owned()]),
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
        "Shared ALBUM",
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
    let first_dest = first.dest_rel.as_deref().expect("first destination");
    let second_dest = second.dest_rel.as_deref().expect("second destination");
    assert_eq!(
        std::path::Path::new(first_dest).parent(),
        std::path::Path::new(second_dest).parent(),
        "second album adopted the first album's new folder spelling"
    );
    assert!(path_a.exists() && path_b.exists());
    let cover = path_a.parent().expect("folder").join("cover.png");
    assert!(cover.exists(), "cover.png written once");

    // Undo restores both albums cleanly.
    let _ = managed.undo_run(&handle.job_id, "undo-both").await;
    assert!(!cover.exists(), "undo removes generated cover.png");

    // A's source sits under an existing lowercase `artist/` folder and renames
    // it to `Artist/`; B moves into the same on-disk folder. A's rename spelling
    // stays scoped to A whether A is planned first or last.
    let managed = ManagedLibrary::scripted(
        "lm-cross-album-renames",
        shared_folder_profile,
        cover_enrichment([30, 120, 220]),
    )
    .await;
    let (case_a, case_track_a) = plant_and_confirm_single_track(
        &managed,
        "artist/Album A (2020)",
        "01 - Song A.flac",
        "Album A",
        "11111111-0003-4111-8111-111111111111",
        "rg-case-a",
        "Album A",
        "Artist",
        "Song A",
        1,
    )
    .await;
    let (case_b, case_track_b) = plant_and_confirm_single_track(
        &managed,
        "incoming-case-b",
        "02 - Song B.flac",
        "Album B",
        "11111111-0004-4111-8111-111111111111",
        "rg-case-b",
        "Album B",
        "artist",
        "Song B",
        2,
    )
    .await;

    let (_, case_items) = managed
        .preview(
            SelectionKind::Albums,
            &[&case_a, &case_b],
            "case-rename-a-b",
        )
        .await;
    let case_a_item = case_items
        .iter()
        .find(|item| item.album_id == case_a)
        .expect("case album A");
    let case_b_item = case_items
        .iter()
        .find(|item| item.album_id == case_b)
        .expect("case album B");
    assert!(
        case_a_item.bundle_ordinal < case_b_item.bundle_ordinal,
        "A must plan before B: {:?} >= {:?}",
        case_a_item.bundle_ordinal,
        case_b_item.bundle_ordinal
    );
    assert_eq!(
        case_a_item.dest_rel.as_deref(),
        Some("Artist/Album A (2020)/01 - Song A.flac"),
        "A renames its emptied artist folder: {case_a_item:?}"
    );
    assert_eq!(
        case_b_item.dest_rel.as_deref(),
        Some("artist/Album B (2020)/02 - Song B.flac"),
        "A's rename spelling must not leak into B: {case_b_item:?}"
    );

    // In a fresh library make B sort before A so B really plans first: B adopts
    // the existing lowercase `artist/` and A still renames its emptied folder.
    let reverse_managed = ManagedLibrary::scripted(
        "lm-cross-album-renames-reverse",
        shared_folder_profile,
        cover_enrichment([30, 120, 220]),
    )
    .await;
    let (reverse_a, _) = plant_and_confirm_single_track(
        &reverse_managed,
        "artist/Album Z (2020)",
        "01 - Song Z.flac",
        "Album Z",
        "11111111-0005-4111-8111-111111111111",
        "rg-case-reverse-a",
        "Album Z",
        "Artist",
        "Song Z",
        1,
    )
    .await;
    let (reverse_b, _) = plant_and_confirm_single_track(
        &reverse_managed,
        "incoming-case-b-reverse",
        "02 - Song A.flac",
        "Album A",
        "11111111-0006-4111-8111-111111111111",
        "rg-case-reverse-b",
        "Album A",
        "artist",
        "Song A",
        2,
    )
    .await;
    let (_, reverse_items) = reverse_managed
        .preview(
            SelectionKind::Albums,
            &[&reverse_b, &reverse_a],
            "case-rename-b-a",
        )
        .await;
    let reverse_a_item = reverse_items
        .iter()
        .find(|item| item.album_id == reverse_a)
        .expect("reverse album A");
    let reverse_b_item = reverse_items
        .iter()
        .find(|item| item.album_id == reverse_b)
        .expect("reverse album B");
    assert!(
        reverse_b_item.bundle_ordinal < reverse_a_item.bundle_ordinal,
        "B must plan before A: {:?} >= {:?}",
        reverse_b_item.bundle_ordinal,
        reverse_a_item.bundle_ordinal
    );
    assert_eq!(
        reverse_b_item.dest_rel.as_deref(),
        Some("artist/Album A (2020)/02 - Song A.flac"),
        "B adopts the existing lowercase artist folder: {reverse_b_item:?}"
    );
    assert_eq!(
        reverse_a_item.dest_rel.as_deref(),
        Some("Artist/Album Z (2020)/01 - Song Z.flac"),
        "A still renames its own emptied folder: {reverse_a_item:?}"
    );

    // Holding A blocked must not let its planned rename leak into B, and B
    // still moves into the real lowercase folder while A stays put.
    managed
        .db()
        .execute(
            "INSERT INTO library_track_management_state (local_track_id, written_sha256) \
             VALUES (?1, '0000000000000000000000000000000000000000000000000000000000000000') \
             ON CONFLICT (local_track_id) DO UPDATE SET written_sha256 = excluded.written_sha256",
            params![case_track_a],
        )
        .expect("seed written_sha256");
    let (held_handle, held_items) = managed
        .preview(
            SelectionKind::Albums,
            &[&case_a, &case_b],
            "case-rename-a-held",
        )
        .await;
    let held_a = held_items
        .iter()
        .find(|item| item.album_id == case_a)
        .expect("held album A");
    let held_b = held_items
        .iter()
        .find(|item| item.album_id == case_b)
        .expect("held album B");
    assert_eq!(held_a.eligibility, Eligibility::Blocked, "{held_a:?}");
    assert_eq!(
        held_a.facts.reason.as_ref().map(|r| r.code.as_str()),
        Some("CHANGED_OUTSIDE")
    );
    assert!(
        held_b.eligibility.writes(),
        "blocked A must not block B: {held_b:?}"
    );
    assert_eq!(
        held_b.dest_rel.as_deref(),
        Some("artist/Album B (2020)/02 - Song B.flac"),
        "blocked A's rename spelling must not leak into B: {held_b:?}"
    );
    let held_applied = management_apply(&managed.library, &held_handle).await;
    assert_eq!(
        held_applied.job.state.as_str(),
        "succeeded",
        "B writes while blocked A stays put: {:?}",
        held_applied.job.terminal_code
    );
    let case_b_path = managed.path(&case_track_b);
    assert_eq!(
        case_b_path,
        managed.music.join("artist/Album B (2020)/02 - Song B.flac")
    );
    assert!(case_b_path.exists());
    assert_eq!(
        managed.path(&case_track_a),
        managed.music.join("artist/Album A (2020)/01 - Song A.flac"),
        "blocked A must not move or rename its folder"
    );
    assert!(
        !managed.music.join("Artist").exists(),
        "blocked A must not create a renamed Artist folder"
    );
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
                TagEdit::verbatim(TagField::DiscTotal, vec!["1".to_owned()]),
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
                TagEdit::verbatim(TagField::DiscTotal, vec!["1".to_owned()]),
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

/// An in-place (`SamePath`) album whose track already has a case-variant
/// `.LRC` on disk keeps it: no `.lrc` beside it is generated (no second
/// file, nothing replaced), and the warning names the file as it is.
#[tokio::test]
async fn same_path_lrc_fold_sibling_is_kept_not_generated_beside() {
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
    // A case variant of the `01.lrc` the plan would write.
    std::fs::write(managed.music.join("lrc-fold/01.LRC"), b"[00:01.00] Old\n")
        .expect("write 01.LRC");

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&album], "samepath-lrc")
        .await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].eligibility, Eligibility::Warning, "{:?}", items[0]);
    assert!(items[0].facts.reason.is_none(), "{:?}", items[0]);
    assert_eq!(
        items[0].facts.warnings,
        ["lrc-fold/01.LRC already exists, so its lyrics are kept."]
    );
    assert!(
        items[0].diff.generated.is_empty(),
        "no .lrc is generated beside the kept one: {:?}",
        items[0].diff.generated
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
            TagEdit::verbatim(TagField::DiscTotal, vec!["1".to_owned()]),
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

/// Shared-folder sidecar guards (untracked `.mp3` on disk + staying same-stem audio),
/// in-place track-stem `.lrc` rename (suppressing duplicate LRCLIB `.lrc`),
/// multi-disc `Artist/Album/cover.jpg` positive placement, and negative safety
/// guards ensuring `Artist/Album (Disc 1)` + `Artist/Album (Disc 2)` never climbs
/// into `Artist/cover.jpg` and a symlink inside the album root fails closed.
#[tokio::test]
async fn shared_folder_sidecars_and_multidisc_album_root_cover() {
    use droppedneedle_kernel::runtime_config::sections::NamingScript;

    let managed = ManagedLibrary::scripted(
        "lm-sidecars-multidisc",
        |profile| {
            profile.organization.rename_enabled = true;
            profile.organization.move_enabled = true;
            profile.organization.move_sidecars = true;
            profile.enrichment.lyrics.enabled = true;
            profile.enrichment.lyrics.write_synced = true;
            profile.enrichment.lyrics.write_plain = false;
            profile.artwork.external_enabled = false;
            profile.artwork.embedded_enabled = false;
        },
        lyrics_enrichment("[00:01.00]From LRCLIB"),
    )
    .await;

    // 1. Shared folder with an untracked audio file on disk (`stray.mp3`).
    //    Album cover.jpg MUST stay with warning; track-stem `01.lrc` moves with track 1!
    let (shared_album, _) = plant_and_confirm_single_track(
        &managed,
        "shared-disk",
        "01.flac",
        "Shared Disk Album",
        "77777777-0001-4111-8111-111111111111",
        "rg-shared-disk",
        "Shared Disk Album",
        "Shared Artist",
        "Clean Track",
        1,
    )
    .await;
    std::fs::write(
        managed.music.join("shared-disk/stray.mp3"),
        b"untracked-mp3",
    )
    .unwrap();
    std::fs::write(
        managed.music.join("shared-disk/cover.jpg"),
        solid_png([10, 20, 30]),
    )
    .unwrap();
    std::fs::write(
        managed.music.join("shared-disk/01.lrc"),
        "[00:00.50]Local lyrics\n",
    )
    .unwrap();

    let (_, items) = managed
        .preview(SelectionKind::Albums, &[&shared_album], "shared-disk-prev")
        .await;
    assert_eq!(items.len(), 1);
    let shared_item = &items[0];
    assert!(
        shared_item
            .facts
            .warnings
            .iter()
            .any(|w| w.contains("Shared folder: album sidecars left in place.")),
        "expected shared-folder warning, got {:?}",
        shared_item.facts.warnings
    );
    assert!(
        shared_item
            .diff
            .sidecars
            .iter()
            .all(|s| !s.source_relative_path.ends_with("cover.jpg")),
        "cover.jpg must stay in shared folder: {:?}",
        shared_item.diff.sidecars
    );
    assert!(
        shared_item
            .diff
            .sidecars
            .iter()
            .any(|s| s.source_relative_path == "shared-disk/01.lrc"
                && s.destination_relative_path
                    .ends_with("01 - Clean Track.lrc")),
        "track-stem 01.lrc should move and rename with track 1: {:?}",
        shared_item.diff.sidecars
    );
    assert!(
        shared_item
            .diff
            .generated
            .iter()
            .all(|g| g.kind != "lyrics"),
        "travelling 01.lrc must suppress duplicate LRCLIB .lrc: {:?}",
        shared_item.diff.generated
    );

    // 1b. If a staying audio file shares the SAME stem (`01.mp3`), `01.lrc` stays too!
    std::fs::write(managed.music.join("shared-disk/01.mp3"), b"same-stem-mp3").unwrap();
    let (_, items_same_stem) = managed
        .preview(SelectionKind::Albums, &[&shared_album], "shared-same-stem")
        .await;
    assert!(
        items_same_stem[0]
            .diff
            .sidecars
            .iter()
            .all(|s| s.source_relative_path != "shared-disk/01.lrc"),
        "01.lrc must stay when staying 01.mp3 shares its stem: {:?}",
        items_same_stem[0].diff.sidecars
    );

    // 2. In-place track-stem rename (`source_dir == dest_dir`):
    //    `Shared Artist/InPlace Album (2020)/01 Old.flac` -> `Shared Artist/InPlace Album (2020)/01 - Renamed Song.flac`
    //    renames `01 Old.lrc` -> `01 - Renamed Song.lrc` and suppresses LRCLIB `.lrc`!
    let (inplace_album, _) = plant_and_confirm_single_track(
        &managed,
        "Shared Artist/InPlace Album (2020)",
        "01 Old.flac",
        "InPlace Album",
        "77777777-0002-4111-8111-111111111111",
        "rg-inplace",
        "InPlace Album",
        "Shared Artist",
        "Renamed Song",
        1,
    )
    .await;
    std::fs::write(
        managed
            .music
            .join("Shared Artist/InPlace Album (2020)/01 Old.lrc"),
        "[00:02.00]Kept In Place\n",
    )
    .unwrap();
    let (_, inplace_items) = managed
        .preview(SelectionKind::Albums, &[&inplace_album], "inplace-lrc")
        .await;
    assert!(
        inplace_items[0].diff.sidecars.iter().any(|s| {
            s.source_relative_path == "Shared Artist/InPlace Album (2020)/01 Old.lrc"
                && s.destination_relative_path
                    == "Shared Artist/InPlace Album (2020)/01 - Renamed Song.lrc"
        }),
        "same-dir rename must rename track-stem .lrc: {:?}",
        inplace_items[0].diff.sidecars
    );
    assert!(
        inplace_items[0]
            .diff
            .generated
            .iter()
            .all(|g| g.kind != "lyrics"),
        "same-dir renamed .lrc must suppress duplicate LRCLIB .lrc: {:?}",
        inplace_items[0].diff.generated
    );

    // 3. Multi-disc positive: flat source `md-flat/1-01.flac` + `md-flat/2-01.flac` + `md-flat/cover.jpg`
    //    organized into `MD Artist/MD Album/Disc 1/` and `MD Artist/MD Album/Disc 2/` places cover at `MD Artist/MD Album/cover.jpg`.
    let plant_disc = |folder: &str, name: &str, album_tag: &str, disc: u32, track_no: u32| {
        let p = plant(
            &managed.music,
            &format!("{folder}/{name}"),
            "management_full.flac",
        );
        save_tags(
            &p,
            &[
                TagEdit::verbatim(TagField::AlbumArtist, vec!["MD Artist".to_owned()]),
                TagEdit::verbatim(TagField::Artist, vec!["MD Artist".to_owned()]),
                TagEdit::verbatim(TagField::Album, vec![album_tag.to_owned()]),
                TagEdit::verbatim(
                    TagField::Title,
                    vec![format!("Disc {disc} Track {track_no}")],
                ),
                TagEdit::verbatim(TagField::TrackNumber, vec![track_no.to_string()]),
                TagEdit::verbatim(TagField::DiscNumber, vec![disc.to_string()]),
                TagEdit::verbatim(TagField::MusicBrainzReleaseId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseGroupId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzReleaseTrackId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzAlbumArtistId, Vec::new()),
                TagEdit::verbatim(TagField::MusicBrainzArtistId, Vec::new()),
            ],
        )
        .expect("retag md");
    };
    plant_disc("md-flat", "1-01.flac", "MD Album", 1, 1);
    plant_disc("md-flat", "2-01.flac", "MD Album", 2, 1);
    std::fs::write(
        managed.music.join("md-flat/cover.jpg"),
        solid_png([90, 90, 90]),
    )
    .unwrap();
    rescan(&managed.library).await;
    let md_album: String = managed
        .db()
        .query_row(
            "SELECT local_album_id FROM local_tracks WHERE relative_path = 'md-flat/1-01.flac'",
            [],
            |row| row.get(0),
        )
        .expect("md album");
    let md_facts = managed
        .library
        .identify_store
        .album_facts(&md_album)
        .unwrap()
        .expect("md facts");
    let md_len = md_facts.tracks[0]
        .duration_exact
        .or_else(|| md_facts.tracks[0].duration_secs.map(|s| s as f64))
        .map(|s| (s * 1000.0).round() as u64);
    let md_release = Release {
        id: "77777777-0003-4111-8111-111111111111".to_owned(),
        release_group_id: "rg-md-flat".to_owned(),
        title: "MD Album".to_owned(),
        artists: vec![CreditedArtist {
            id: "a74b1b7f-71a5-4011-9441-d0b5e4122712".to_owned(),
            name: "MD Artist".to_owned(),
            sort_name: Some("MD Artist".to_owned()),
            join: String::new(),
            disambiguation: None,
        }],
        date: Some("2021-01-01".to_owned()),
        country: Some("US".to_owned()),
        status: Some("Official".to_owned()),
        media: vec![
            ReleaseMedium {
                position: 1,
                format: Some("CD".to_owned()),
                title: None,
                track_count: 1,
            },
            ReleaseMedium {
                position: 2,
                format: Some("CD".to_owned()),
                title: None,
                track_count: 1,
            },
        ],
        tracks: vec![
            ReleaseTrack {
                id: "77777777-0003-4111-8111-111111111111-d1t1".to_owned(),
                recording_id: "77777777-0003-4111-8111-111111111111-rec1".to_owned(),
                title: "Disc 1 Track 1".to_owned(),
                artists: Vec::new(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                length_ms: md_len,
                isrcs: Vec::new(),
                genres: Vec::new(),
            },
            ReleaseTrack {
                id: "77777777-0003-4111-8111-111111111111-d2t1".to_owned(),
                recording_id: "77777777-0003-4111-8111-111111111111-rec2".to_owned(),
                title: "Disc 2 Track 1".to_owned(),
                artists: Vec::new(),
                disc: 2,
                position: 1,
                absolute_position: 2,
                length_ms: md_len,
                isrcs: Vec::new(),
                genres: Vec::new(),
            },
        ],
        ..Release::default()
    };
    managed.scratch.identify.set_recall(RecallResult {
        releases: vec![md_release],
        ..RecallResult::default()
    });
    assert_eq!(managed.library.identification.identify_tick().await, 1);
    let md_rev = shown_revision(&managed.library, &md_album);
    let _ = crate::common::library::operations(&managed.library)
        .confirm_match(&md_album, md_rev, "admin");

    let (_, md_items) = managed
        .preview(SelectionKind::Albums, &[&md_album], "md-positive")
        .await;
    let cover_moves: Vec<_> = md_items
        .iter()
        .flat_map(|i| i.diff.sidecars.iter())
        .filter(|s| s.source_relative_path == "md-flat/cover.jpg")
        .collect();
    assert_eq!(
        cover_moves.len(),
        1,
        "expected 1 cover move: {cover_moves:?}"
    );
    assert_eq!(
        cover_moves[0].destination_relative_path, "MD Artist/MD Album (2021)/cover.jpg",
        "multi-disc cover must land at album root above Disc 1/Disc 2"
    );

    // 3b. Symlink inside candidate album root causes Guard 4 to fail closed
    //     so cover does NOT climb into the album root.
    #[cfg(unix)]
    {
        let md_root = managed.music.join("MD Artist/MD Album (2021)");
        std::fs::create_dir_all(&md_root).unwrap();
        std::os::unix::fs::symlink("/tmp", md_root.join("stray-link")).unwrap();
        let (_, sym_items) = managed
            .preview(SelectionKind::Albums, &[&md_album], "md-symlink-guard")
            .await;
        let sym_covers: Vec<_> = sym_items
            .iter()
            .flat_map(|i| i.diff.sidecars.iter())
            .filter(|s| s.source_relative_path == "md-flat/cover.jpg")
            .collect();
        assert!(
            sym_covers
                .iter()
                .all(|s| s.destination_relative_path != "MD Artist/MD Album (2021)/cover.jpg"),
            "symlink inside album root must fail closed: {sym_covers:?}"
        );
        std::fs::remove_file(md_root.join("stray-link")).unwrap();
    }

    // 4. Multi-disc negative safety test: naming script `Artist/Album (Disc N)/...`
    //    has common parent `Artist` whose children are NOT `Disc N` subfolders -> MUST NOT climb into `Artist/cover.jpg`!
    let mut settings = managed
        .library
        .settings
        .store()
        .get::<droppedneedle_kernel::runtime_config::sections::LibraryManagement>()
        .unwrap();
    let script_id = "paren-disc-script".to_owned();
    settings.naming_scripts.push(NamingScript {
        id: script_id.clone(),
        name: "Paren Disc".to_owned(),
        source: "{albumartist}/{album} (Disc {discnumber})/{tracknumber:02} - {title}".to_owned(),
        revision: "1".to_owned(),
        preset_origin: None,
        preset_version: None,
    });
    for p in &mut settings.profiles {
        p.organization.multi_disc_naming_script_id = Some(script_id.clone());
    }
    managed
        .library
        .settings
        .store()
        .save_blocking(settings)
        .unwrap();

    let (_, neg_items) = managed
        .preview(SelectionKind::Albums, &[&md_album], "md-negative")
        .await;
    let neg_covers: Vec<_> = neg_items
        .iter()
        .flat_map(|i| i.diff.sidecars.iter())
        .filter(|s| s.source_relative_path == "md-flat/cover.jpg")
        .collect();
    assert!(
        neg_covers
            .iter()
            .all(|s| s.destination_relative_path != "MD Artist/cover.jpg"),
        "cover must NEVER climb into artist directory: {neg_covers:?}"
    );
}

/// Companion `.m3u8` BOM+CRLF playlist rewriting + Undo + Baseline Restore exact bytes,
/// Undo `commit_as = 'undone'` & prior management state restore/clear,
/// `ItemDiff.removed_generated` on generated-only cover removal,
/// and corrupt baseline snapshot blob isolated as `CopyMissing`.
#[tokio::test]
async fn m3u8_rewrite_undo_state_and_baseline_restore_parity() {
    use droppedneedle_library::management::models::Selection;
    use droppedneedle_library::management::restore::RestoreRequest;

    let managed = ManagedLibrary::scripted(
        "lm-m3u8-undo-restore",
        |profile| {
            profile.organization.rename_enabled = true;
            profile.organization.move_enabled = true;
            profile.organization.move_sidecars = true;
            profile.artwork.external_enabled = true;
            profile.artwork.external_format = ArtworkOutputFormat::Png;
            profile.artwork.embedded_enabled = false;
        },
        cover_enrichment([220, 40, 120]),
    )
    .await;

    let (album_id, track_ids) = managed.add_album("raw-playlist", 2).await;
    let track1 = &track_ids[0];
    let track2 = &track_ids[1];
    let orig_m3u8 = "\u{FEFF}#EXTM3U\r\n#EXTINF:123,Track 1\r\n01.flac\r\n02.flac\r\nhttps://example.com/live.m3u8\r\n../../escape.flac\r\n";
    let orig_m3u8_bytes = orig_m3u8.as_bytes().to_vec();
    std::fs::write(
        managed.music.join("raw-playlist/album.m3u8"),
        &orig_m3u8_bytes,
    )
    .unwrap();
    std::fs::write(
        managed.music.join("raw-playlist/01.lrc"),
        "[00:01.00]Line 1\n",
    )
    .unwrap();

    // 1. Apply the organization run.
    let (handle, preview_items) = managed
        .preview(SelectionKind::Albums, &[&album_id], "m3u8-apply-1")
        .await;
    assert!(
        preview_items.iter().all(|i| i.eligibility.writes()),
        "{preview_items:?}"
    );
    let apply_detail = management_apply(&managed.library, &handle).await;
    assert_eq!(apply_detail.job.state.as_str(), "succeeded");

    let new_p1 = managed.path(track1);
    let new_dir = new_p1.parent().unwrap().to_path_buf();
    let rewritten_m3u8 = std::fs::read(new_dir.join("album.m3u8")).expect("rewritten album.m3u8");
    let rewritten_str = std::str::from_utf8(&rewritten_m3u8).expect("utf8");
    assert!(rewritten_str.starts_with('\u{FEFF}'), "UTF-8 BOM preserved");
    assert!(rewritten_str.contains("\r\n"), "CRLF preserved");
    assert!(rewritten_str.contains("#EXTM3U\r\n"), "#EXTM3U preserved");
    assert!(
        rewritten_str.contains("https://example.com/live.m3u8\r\n"),
        "URL untouched"
    );
    assert!(
        rewritten_str.contains("../../escape.flac\r\n"),
        "root-escape path untouched"
    );
    let p1_name = new_p1.file_name().unwrap().to_str().unwrap();
    assert!(
        rewritten_str.contains(&format!("{p1_name}\r\n")),
        "relative track 1 rewritten to {p1_name}: {rewritten_str}"
    );
    assert!(
        new_dir.join("cover.png").exists(),
        "generated cover.png landed"
    );

    // 2. Undo preview & apply (removed_generated + undo state + .m3u8 restore):
    let management = managed.management();
    let undo_handle = management
        .undo_preview(
            &handle.job_id,
            apply_detail.job.row_revision,
            "undo-m3u8-1",
            "admin",
        )
        .expect("undo preview");
    assert!(management_step(&managed.library).await);
    let undo_items = management
        .items(&undo_handle.job_id, -1, 50, &Default::default())
        .expect("undo items")
        .items;
    assert!(
        undo_items
            .iter()
            .any(|i| i.diff.removed_generated.iter().any(|g| g.kind == "artwork")),
        "undo preview must populate removed_generated for cover.png: {:?}",
        undo_items.iter().map(|i| &i.diff).collect::<Vec<_>>()
    );
    let undo_detail = management_apply(&managed.library, &undo_handle).await;
    assert_eq!(undo_detail.job.state.as_str(), "succeeded");

    // Verify exact original `.m3u8` bytes restored & generated cover.png removed!
    assert_eq!(
        std::fs::read(managed.music.join("raw-playlist/album.m3u8")).unwrap(),
        orig_m3u8_bytes,
        "Undo must restore exact original .m3u8 bytes (BOM + CRLF + original paths)"
    );
    assert!(managed.music.join("raw-playlist/01.lrc").exists());
    assert!(
        !new_dir.join("cover.png").exists(),
        "Undo removed generated cover.png"
    );

    // Verify undo state: `commit_as = 'undone'`, `last_outcome = 'undone'`, `applied_profile_id IS NULL`,
    // `last_operation_job_id IS NOT NULL`, and `library_track_management_identity` dropped.
    let (outcome, profile_id, op_job_id): (Option<String>, Option<String>, Option<String>) =
        managed
            .db()
            .query_row(
                "SELECT last_outcome, applied_profile_id, last_operation_job_id \
             FROM library_track_management_state WHERE local_track_id = ?1",
                [track1],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("track management state after undo");
    assert_eq!(outcome.as_deref(), Some("undone"));
    assert_eq!(
        profile_id, None,
        "first-apply undo clears applied_profile_id"
    );
    assert_eq!(
        op_job_id.as_deref(),
        Some(undo_handle.job_id.as_str()),
        "last_operation_job_id stays non-NULL"
    );
    let id_count: i64 = managed
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_track_management_identity WHERE local_track_id = ?1",
            [track1],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(id_count, 0, "first-apply undo drops identity row");
    let undone_journals: i64 = managed
        .db()
        .query_row(
            "SELECT COUNT(*) FROM library_publish_journal WHERE commit_as = 'undone'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        undone_journals >= 2,
        "undo committed with commit_as = 'undone'"
    );

    // 3. Re-apply and run Baseline Restore:
    rescan(&managed.library).await;
    let (handle2, _) = managed
        .preview(SelectionKind::Albums, &[&album_id], "m3u8-apply-2")
        .await;
    let apply2 = management_apply(&managed.library, &handle2).await;
    assert_eq!(apply2.job.state.as_str(), "succeeded");
    assert!(new_dir.join("album.m3u8").exists());
    assert!(new_dir.join("cover.png").exists());

    let restore_handle = management
        .create_restore_preview(
            RestoreRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album_id.clone()],
                    catalog_filter: None,
                },
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed.library.core.policy_revision().unwrap(),
                idempotency_key: "restore-m3u8-1".to_owned(),
            },
            "admin",
        )
        .expect("restore preview");
    assert!(management_step(&managed.library).await);
    let restore_items = management
        .items(&restore_handle.job_id, -1, 50, &Default::default())
        .expect("restore items")
        .items;
    assert!(
        restore_items
            .iter()
            .any(|i| i.diff.removed_generated.iter().any(|g| g.kind == "artwork")),
        "baseline restore preview must populate removed_generated"
    );
    assert!(
        restore_items.iter().any(|i| i
            .diff
            .sidecars
            .iter()
            .any(|s| s.destination_relative_path == "raw-playlist/album.m3u8")),
        "baseline restore preview must list album.m3u8 sidecar restore"
    );
    let restore_detail = management_apply(&managed.library, &restore_handle).await;
    assert_eq!(restore_detail.job.state.as_str(), "succeeded");
    assert_eq!(
        std::fs::read(managed.music.join("raw-playlist/album.m3u8")).unwrap(),
        orig_m3u8_bytes,
        "Baseline restore must restore exact original .m3u8 bytes"
    );
    assert!(
        !new_dir.join("cover.png").exists(),
        "Baseline restore removed cover.png"
    );

    // 4. Corrupt one track's baseline payload (valid blob SHA containing
    //    unparseable BeforeState bytes) -> isolated as UNDO_COPY_MISSING without
    //    failing or blocking the sibling track in the restore preview!
    rescan(&managed.library).await;
    let bad_bytes = b"not-valid-before-state-json";
    let bad_sha = droppedneedle_library::publish::snapshots::sha256_hex(bad_bytes);
    managed
        .db()
        .execute(
            "INSERT OR IGNORE INTO library_publish_blobs (sha256, bytes) \
             VALUES (?1, ?2)",
            params![&bad_sha, &bad_bytes[..]],
        )
        .expect("insert corrupt baseline blob");
    managed
        .db()
        .execute(
            "UPDATE library_publish_baselines SET blob_sha256 = ?1 WHERE track_id = ?2",
            params![&bad_sha, track1],
        )
        .expect("point baseline to corrupt blob");
    let corrupt_restore = management
        .create_restore_preview(
            RestoreRequest {
                selection: Selection {
                    kind: SelectionKind::Albums,
                    ids: vec![album_id.clone()],
                    catalog_filter: None,
                },
                expected_settings_revision: managed.settings_revision(),
                expected_policy_revision: managed.library.core.policy_revision().unwrap(),
                idempotency_key: "restore-corrupt-1".to_owned(),
            },
            "admin",
        )
        .expect("corrupt baseline restore preview");
    assert!(management_step(&managed.library).await);
    let corrupt_items = management
        .items(&corrupt_restore.job_id, -1, 50, &Default::default())
        .expect("corrupt restore items")
        .items;
    let t1_item = corrupt_items
        .iter()
        .find(|i| i.track_id.as_deref() == Some(track1.as_str()))
        .expect("track 1 item");
    let t2_item = corrupt_items
        .iter()
        .find(|i| i.track_id.as_deref() == Some(track2.as_str()))
        .expect("track 2 item");
    assert_eq!(t1_item.eligibility, Eligibility::Blocked);
    assert_eq!(
        t1_item.reason().map(|r| r.code.as_str()),
        Some("UNDO_COPY_MISSING"),
        "corrupt baseline isolated as UNDO_COPY_MISSING: {:?}",
        t1_item.facts
    );
    assert!(
        t2_item.eligibility.writes(),
        "sibling track stays eligible when one snapshot is corrupt: {:?}",
        t2_item.facts
    );
}

/// ReplayGain `Replace` warning + applied work result warnings, AND
/// HTTP view serialization proving real `stale_input_count` /
/// `stale_sample_relative_paths`, `collisions`, `journal_states`, and
/// `activation_preview`.
#[tokio::test]
async fn replaygain_replace_warning_and_api_view_fields() {
    use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;
    use droppedneedle_library::http::management::{
        ManagementHistoryItemView, ManagementJobView, ManagementPlanItemView,
        ManagementResultItemView,
    };
    use droppedneedle_library::management::models::HistoryFilter;

    let managed = ManagedLibrary::start("lm-rg-api-views", |profile| {
        profile.organization.rename_enabled = true;
        profile.organization.move_enabled = true;
        profile.artwork.external_enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.enrichment.replaygain.enabled = true;
        profile.enrichment.replaygain.mode = ReplayGainMode::Replace;
        profile.enrichment.replaygain.album_aware = true;
    })
    .await;

    // 1. `activation_preview == true` in ManagementHistoryItemView:
    let (dry_run_handle, _) = managed.dry_run("act-dryrun", |_| {}).await;
    let management = managed.management();
    let (history, _) = management
        .history(HistoryFilter::default())
        .expect("history");
    let act_row = history
        .into_iter()
        .find(|row| row.job.id == dry_run_handle.job_id)
        .expect("activation dry run in history");
    let act_view = ManagementHistoryItemView::from(act_row);
    assert!(
        act_view.activation_preview,
        "activation_preview must be true"
    );

    // 2. ReplayGain Replace warning on a track that already holds ReplayGain tags
    //    when its audio cannot be measured (silent/unmeasurable or undecodable):
    //    Use a valid FLAC whose tags already contain REPLAYGAIN_TRACK_GAIN, and also verify
    //    applied result carries warnings + real `journal_states`.
    let (album_a, tracks_a) = managed.add_album("rg-album", 1).await;
    let track_path = managed.path(&tracks_a[0]);
    save_tags(
        &track_path,
        &[
            TagEdit::verbatim(TagField::ReplayGainTrackGain, vec!["-5.00 dB".to_owned()]),
            TagEdit::verbatim(TagField::ReplayGainTrackPeak, vec!["0.500000".to_owned()]),
            TagEdit::verbatim(TagField::ReplayGainAlbumGain, vec!["-5.00 dB".to_owned()]),
            TagEdit::verbatim(TagField::ReplayGainAlbumPeak, vec!["0.500000".to_owned()]),
        ],
    )
    .expect("seed existing RG tags");
    rescan(&managed.library).await;

    let (rg_handle, rg_items) = managed
        .preview(SelectionKind::Albums, &[&album_a], "rg-replace-prev")
        .await;
    assert_eq!(rg_items.len(), 1);
    // The test fixture `management_full.flac` is digital silence, so in Replace mode
    // even though RG tags are ALREADY present on the file, Replace mode MUST emit a warning!
    assert!(
        rg_items[0]
            .facts
            .warnings
            .iter()
            .any(|w| w.contains("ReplayGain was not written")),
        "Replace mode must warn even when existing RG tags are present: {:?}",
        rg_items[0].facts.warnings
    );

    let rg_applied = management_apply(&managed.library, &rg_handle).await;
    assert_eq!(rg_applied.job.state.as_str(), "succeeded");
    let results = management
        .results(&rg_handle.job_id, -1, 50, None, false)
        .expect("results");
    assert_eq!(results.items.len(), 1);
    let result_view = ManagementResultItemView::from(results.items[0].clone());
    assert!(
        result_view
            .result
            .get("warning_count")
            .and_then(|v| v.as_u64())
            .is_some_and(|n| n >= 1),
        "applied work result must carry warning_count: {}",
        result_view.result
    );
    assert!(
        result_view.journal_states.iter().any(|s| s == "cleaned"),
        "ManagementResultItemView.journal_states must report real journal states: {:?}",
        result_view.journal_states
    );

    // 2b. A preview uses the loudness loop's stored measurement of the file's
    //     current bytes instead of measuring it again, so the silent file
    //     plans the stored -23 LUFS: +5.00 dB.
    let block = 10f64.powf((-23.0 + 0.691) / 10.0);
    let mut blocks = vec![1u8, 47];
    blocks.extend_from_slice(&100u32.to_le_bytes());
    blocks.extend_from_slice(&(100.0 * block).to_le_bytes());
    managed
        .db()
        .execute(
            "INSERT INTO library_loudness_measurements \
             (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version) \
             SELECT id, stat_revision, 'measured', 0.25, ?2, 1000, 2 FROM local_tracks WHERE id = ?1",
            params![tracks_a[0], blocks],
        )
        .expect("store a measurement");
    let (_, stored_items) = managed
        .preview_with(SelectionKind::Albums, &[&album_a], "rg-stored-prev", true)
        .await;
    let planned = |field: &str| {
        stored_items[0]
            .diff
            .field_mutations
            .iter()
            .find(|mutation| mutation.name == field)
            .map(|mutation| mutation.after.to_string())
    };
    assert!(
        planned("replaygain_track_gain").is_some_and(|gain| gain.contains("5.00 dB"))
            && planned("replaygain_album_gain").is_some_and(|gain| gain.contains("5.00 dB")),
        "the stored measurement is planned: {:?} {:?}",
        stored_items[0].diff.field_mutations,
        stored_items[0].facts.warnings
    );
    //     A file changed on disk since the scan is measured again, not given
    //     the stored measurement of its old bytes: the silent audio plans none.
    let file = std::fs::File::options()
        .write(true)
        .open(managed.path(&tracks_a[0]))
        .expect("open the track");
    let modified = file
        .metadata()
        .and_then(|meta| meta.modified())
        .expect("modified time");
    file.set_modified(modified + std::time::Duration::from_secs(5))
        .expect("change the modified time");
    let (_, changed_items) = managed
        .preview_with(SelectionKind::Albums, &[&album_a], "rg-changed-prev", true)
        .await;
    assert!(
        changed_items[0]
            .diff
            .field_mutations
            .iter()
            .all(|mutation| !mutation.name.starts_with("replaygain_")),
        "a changed file does not use the stored measurement: {:?}",
        changed_items[0].diff.field_mutations
    );
    file.set_modified(modified)
        .expect("put the modified time back");
    drop(file);

    // 3. `collisions` on ManagementPlanItemView (two albums targeting the same path):
    while managed.library.identification.identify_tick().await > 0 {}
    let (col_a, _) = plant_and_confirm_single_track(
        &managed,
        "col-a",
        "01.flac",
        "Clash Album A",
        "88888888-0001-4111-8111-111111111111",
        "rg-col-a",
        "Clash Album",
        "Clash Artist",
        "Same Song",
        1,
    )
    .await;
    let (col_b, _) = plant_and_confirm_single_track(
        &managed,
        "col-b",
        "01.flac",
        "Clash Album B",
        "88888888-0002-4111-8111-111111111111",
        "rg-col-b",
        "Clash Album",
        "Clash Artist",
        "Same Song",
        1,
    )
    .await;
    let (col_handle, col_items) = managed
        .preview(SelectionKind::Albums, &[&col_a, &col_b], "col-prev")
        .await;
    let blocked = col_items
        .iter()
        .find(|i| i.album_id == col_b)
        .expect("col_b blocked");
    let plan_view = ManagementPlanItemView::from(blocked.clone());
    assert_eq!(
        plan_view.collisions.len(),
        1,
        "collisions populated (col_items={col_items:?})"
    );
    assert_eq!(
        plan_view.collisions[0]["classification"],
        serde_json::json!("same_release_position_different_content")
    );

    // 4. `stale_input_count` & `stale_sample_relative_paths` on ManagementJobView:
    managed
        .db()
        .execute(
            "UPDATE library_management_plan_items SET eligibility = 'stale' \
             WHERE job_id = ?1 AND local_album_id = ?2",
            params![col_handle.job_id, col_a],
        )
        .expect("mark plan item stale");
    let detail = management.detail(&col_handle.job_id).expect("detail");
    let job_view = ManagementJobView::from(detail);
    assert_eq!(job_view.stale_input_count, 1);
    assert_eq!(job_view.stale_sample_relative_paths, vec!["col-a/01.flac"]);
}

#[tokio::test]
async fn grouping_lock_compilation_prepass_and_detach_sticky_rescan() {
    use droppedneedle_library::corrections::models::CorrectionError;

    let managed = ManagedLibrary::start("lm-group-lock-comp", |_| {}).await;
    let plant = |folder: &str, name: &str, title: &str, artist: &str, album: &str| {
        let dir = managed.music.join(folder);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join(name);
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/library/flac_no_tags.flac"),
            &path,
        )
        .expect("copy fixture");
        save_tags(
            &path,
            &[
                TagEdit::new(TagField::Title, vec![title.to_owned()]),
                TagEdit::new(TagField::Artist, vec![artist.to_owned()]),
                TagEdit::new(TagField::Album, vec![album.to_owned()]),
                TagEdit::new(TagField::AlbumArtist, Vec::new()),
                TagEdit::new(TagField::Compilation, Vec::new()),
                TagEdit::new(TagField::DiscNumber, Vec::new()),
                TagEdit::new(TagField::DiscTotal, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseGroupId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzRecordingId, Vec::new()),
                TagEdit::new(TagField::MusicBrainzReleaseTrackId, Vec::new()),
            ],
        )
        .expect("tag fixture");
        format!("{folder}/{name}")
    };

    // 1. Directory compilation pre-pass groups 3 distinct base artists (no
    // ALBUMARTIST, no compilation flag) into one Various Artists album.
    let c1 = plant(
        "comp-one",
        "01.flac",
        "One",
        "Alice feat. Guest",
        "Late Night Mix",
    );
    let c2 = plant("comp-one", "02.flac", "Two", "Bob", "Late Night Mix");
    let c3 = plant("comp-one", "03.flac", "Three", "Charlie", "Late Night Mix");

    // 2. Folder disc number fallback works even when all text tags are set.
    let d2 = plant(
        "disc-album/Disc 2",
        "01.flac",
        "Disc Two Opener",
        "Solo Artist",
        "Double Set",
    );

    // 3. Incremental compilation: first scan sees 2 tracks, one in a disc
    // folder, and a third with an album artist in that disc folder.
    let i1 = plant("inc-comp", "01.flac", "Inc 1", "Delta", "Incremental Mix");
    let i2 = plant(
        "inc-comp/CD 1",
        "02.flac",
        "Inc 2",
        "Echo",
        "Incremental Mix",
    );
    let i4 = plant(
        "inc-comp/CD 1",
        "04.flac",
        "Inc 4",
        "Golf",
        "Incremental Mix",
    );
    save_tags(
        &managed.music.join(&i4),
        &[TagEdit::new(TagField::AlbumArtist, vec!["Golf".to_owned()])],
    )
    .expect("tag album artist");

    // 4. Separate album for grouping-lock & detach-sticky checks.
    let lock_rel = plant(
        "lock-album",
        "01.flac",
        "Stay Put",
        "Keeper",
        "Locked Record",
    );

    rescan(&managed.library).await;

    let store = &managed.library.scan_store;
    let db = managed.db();
    let tc1 = store.track_at("music", &c1).unwrap().expect("c1");
    let tc2 = store.track_at("music", &c2).unwrap().expect("c2");
    let tc3 = store.track_at("music", &c3).unwrap().expect("c3");
    let comp_album = managed.album_of(&tc1);
    assert_eq!(managed.album_of(&tc2), comp_album);
    assert_eq!(managed.album_of(&tc3), comp_album);
    let comp_aa: String = db
        .query_row(
            "SELECT album_artist_name FROM local_albums WHERE id = ?1",
            params![comp_album],
            |row| row.get(0),
        )
        .expect("comp album artist");
    assert_eq!(comp_aa, "Various Artists");

    // Folder disc number extracted as 2 despite present tags and no DISCNUMBER.
    let td2 = store.track_at("music", &d2).unwrap().expect("d2");
    let disc_num: i64 = db
        .query_row(
            "SELECT disc_number FROM local_tracks WHERE id = ?1",
            params![td2],
            |row| row.get(0),
        )
        .expect("disc_number");
    assert_eq!(disc_num, 2);

    // Add 3rd track to inc-comp on Scan 2: DB-aware pre-pass combines DB tracks
    // with incoming track and infers Various Artists. It reaches i2 in the
    // disc folder, and leaves out i4, whose row is locked, though the window
    // reads i4 again with its album artist.
    let _ = (i1, i2);
    let ti4 = store.track_at("music", &i4).unwrap().expect("i4");
    db.execute(
        "UPDATE local_tracks SET membership_source = 'manual', membership_locked = 1 \
         WHERE id = ?1",
        params![ti4],
    )
    .expect("lock i4");
    save_tags(
        &managed.music.join(&i4),
        &[TagEdit::new(
            TagField::Title,
            vec!["Inc 4 again".to_owned()],
        )],
    )
    .expect("retag i4");
    let i3 = plant("inc-comp", "03.flac", "Inc 3", "Foxtrot", "Incremental Mix");
    rescan(&managed.library).await;
    let ti3 = store.track_at("music", &i3).unwrap().expect("i3");
    let inc_aa: String = db
        .query_row(
            "SELECT album_artist_name FROM local_albums WHERE id = ?1",
            params![managed.album_of(&ti3)],
            |row| row.get(0),
        )
        .expect("inc album artist");
    assert_eq!(inc_aa, "Various Artists");

    // 4a. Grouping lock: stale revision -> Conflict (STALE_REVISION), valid -> locked.
    let t_lock = store
        .track_at("music", &lock_rel)
        .unwrap()
        .expect("lock track");
    let lock_album = managed.album_of(&t_lock);
    let initial_rev: i64 = db
        .query_row(
            "SELECT row_revision FROM local_albums WHERE id = ?1",
            params![lock_album],
            |row| row.get(0),
        )
        .expect("initial rev");
    let corrections = crate::common::library::services(&managed.library).corrections;
    let stale_err = corrections
        .set_album_grouping_lock(&lock_album, true, initial_rev + 99, "admin")
        .expect_err("stale revision must conflict");
    assert!(
        matches!(stale_err, CorrectionError::Conflict(reason) if reason.code == "STALE_REVISION"),
        "got {stale_err:?}"
    );
    let locked_resp = corrections
        .set_album_grouping_lock(&lock_album, true, initial_rev, "admin")
        .expect("set grouping lock");
    assert!(locked_resp.grouping_locked);
    assert_eq!(locked_resp.album_revision, initial_rev + 1);
    let action_reason: String = db
        .query_row(
            "SELECT reason_code FROM library_catalog_actions \
             WHERE local_album_id = ?1 ORDER BY created_at DESC LIMIT 1",
            params![lock_album],
            |row| row.get(0),
        )
        .expect("catalog action recorded");
    assert_eq!(action_reason, "GROUPING_LOCK_SET");

    // 4b. Mark album DETACHED_BY_PERSON, retag the file's album title on disk,
    // and rescan: track must stay on the grouping_locked album AND detach must
    // stay sticky without clearing the reason_code.
    db.execute(
        "INSERT INTO library_album_match_state \
         (local_album_id, state, reason_code, release_mbid, candidates_json, updated_at) \
         VALUES (?1, 'unmatched', 'DETACHED_BY_PERSON', NULL, '[]', 1) \
         ON CONFLICT(local_album_id) DO UPDATE SET state = 'unmatched', \
         reason_code = 'DETACHED_BY_PERSON', release_mbid = NULL",
        params![lock_album],
    )
    .expect("seed detached state");
    save_tags(
        &managed.music.join(&lock_rel),
        &[TagEdit::new(
            TagField::Album,
            vec!["Completely Different Album".to_owned()],
        )],
    )
    .expect("retag locked track");
    rescan(&managed.library).await;

    assert_eq!(
        managed.album_of(&t_lock),
        lock_album,
        "rescan must never regroup a track on a grouping_locked = 1 album"
    );
    let detached_reason: String = db
        .query_row(
            "SELECT reason_code FROM library_album_match_state WHERE local_album_id = ?1",
            params![lock_album],
            |row| row.get(0),
        )
        .expect("match state still present");
    assert_eq!(
        detached_reason, "DETACHED_BY_PERSON",
        "rescan must keep DETACHED_BY_PERSON sticky"
    );
    while managed.library.identification.identify_tick().await > 0 {}
    let still_detached: String = db
        .query_row(
            "SELECT reason_code FROM library_album_match_state WHERE local_album_id = ?1",
            params![lock_album],
            |row| row.get(0),
        )
        .expect("match state after identify_tick");
    assert_eq!(
        still_detached, "DETACHED_BY_PERSON",
        "automatic identify must not overwrite DETACHED_BY_PERSON"
    );
}

/// ReplayGain overrides skip decoding/deferral under `FillMissing` when all
/// needed fields are supplied, while `album_aware: true` still includes every
/// track in the album `BlockSummary` whenever any track needs album ReplayGain.
#[tokio::test]
async fn replaygain_overrides_skip_decode_and_respect_album_aware() {
    use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;
    use droppedneedle_library::tags::loudness::{BlockSummary, gain_text};

    let managed = ManagedLibrary::start("lm-rg-override-decode", |profile| {
        profile.organization.rename_enabled = false;
        profile.organization.move_enabled = false;
        profile.artwork.external_enabled = false;
        profile.artwork.embedded_enabled = false;
        profile.enrichment.lyrics.enabled = false;
        profile.genres.enabled = false;
        profile.enrichment.replaygain.enabled = true;
        profile.enrichment.replaygain.mode = ReplayGainMode::FillMissing;
        profile.enrichment.replaygain.album_aware = true;
        profile.enrichment.replaygain.required = false;
    })
    .await;

    let (album, tracks) = managed.add_album("rg-ov-2track", 2).await;
    let insert_override = |id: &str, track_id: &str, field: &str, value: &str| {
        let value_json = serde_json::to_string(&vec![value]).unwrap();
        managed
            .db()
            .execute(
                "INSERT INTO library_management_overrides (id, subject_kind, local_album_id, \
                 local_track_id, field_name, value_json, mode, subject_revision, created_at, updated_at) \
                 VALUES (?1, 'track', NULL, ?2, ?3, ?4, 'replace', 1, 1, 1)",
                params![id, track_id, field, value_json],
            )
            .expect("insert override");
    };
    let encode_blocks = |lufs: f64| -> Vec<u8> {
        let index = (lufs - (-70.0)).floor() as u8;
        let energy = 10f64.powf((lufs + 0.691) / 10.0);
        let mut bytes = vec![1u8, index];
        bytes.extend_from_slice(&100u32.to_le_bytes());
        bytes.extend_from_slice(&(100.0 * energy).to_le_bytes());
        bytes
    };
    let seed_loudness = |track_id: &str, peak: f64, blocks: &[u8]| {
        managed
            .db()
            .execute(
                "INSERT INTO library_loudness_measurements \
                 (local_track_id, stat_revision, outcome, peak, blocks, measured_at, measure_version) \
                 SELECT id, stat_revision, 'measured', ?2, ?3, 1000, 2 FROM local_tracks WHERE id = ?1",
                params![track_id, peak, blocks],
            )
            .expect("seed loudness measurement");
    };
    let planned_field = |item: &droppedneedle_library::management::models::PlannedItem,
                         field: &str|
     -> Option<String> {
        item.diff
            .field_mutations
            .iter()
            .find(|mutation| mutation.name == field)
            .map(|mutation| mutation.after.to_string())
    };

    // 1. Cache-only preview (`fetch_online = false`) with Track 1 fully overridden
    //    and Track 2 unoverridden: Track 1 must NOT defer "replaygain", while
    //    Track 2 DOES defer "replaygain" and stays blocked under required=true.
    insert_override("ov-1-tg", &tracks[0], "replaygain_track_gain", "-6.50 dB");
    insert_override("ov-1-tp", &tracks[0], "replaygain_track_peak", "0.910000");
    insert_override("ov-1-ag", &tracks[0], "replaygain_album_gain", "-6.00 dB");
    insert_override("ov-1-ap", &tracks[0], "replaygain_album_peak", "0.950000");

    let (_, cache_partial) = managed
        .preview_as(
            SelectionKind::Albums,
            &[&album],
            "rg-ov-cache-partial",
            |req| req.fetch_online = false,
        )
        .await;
    assert_eq!(cache_partial.len(), 2);
    let t1_cache = cache_partial
        .iter()
        .find(|i| i.track_id.as_deref() == Some(tracks[0].as_str()))
        .expect("track 1");
    let t2_cache = cache_partial
        .iter()
        .find(|i| i.track_id.as_deref() == Some(tracks[1].as_str()))
        .expect("track 2");
    assert!(
        !t1_cache
            .diff
            .deferred_sources
            .iter()
            .any(|s| s == "replaygain"),
        "fully overridden track 1 must not defer replaygain in cache-only preview: {:?}",
        t1_cache.diff.deferred_sources
    );
    assert!(
        t2_cache
            .diff
            .deferred_sources
            .iter()
            .any(|s| s == "replaygain"),
        "unoverridden track 2 must defer replaygain in cache-only preview: {:?}",
        t2_cache.diff.deferred_sources
    );

    // Enable `required = true` for the remainder: unmeasured Track 2 blocks, while
    // seeded measurements and full overrides unblock cleanly.
    managed.edit_settings(|settings| {
        for profile in &mut settings.profiles {
            profile.enrichment.replaygain.required = true;
        }
    });
    let (_, required_partial) = managed
        .preview_as(
            SelectionKind::Albums,
            &[&album],
            "rg-ov-required-partial",
            |req| req.fetch_online = false,
        )
        .await;
    let t2_required = required_partial
        .iter()
        .find(|i| i.track_id.as_deref() == Some(tracks[1].as_str()))
        .expect("track 2");
    assert_eq!(
        t2_required.eligibility,
        Eligibility::Blocked,
        "unoverridden track 2 must block under required=true when unmeasured"
    );

    // 2. Seed distinct stored loudness measurements for Track 1 (-14 LUFS, peak 0.80)
    //    and Track 2 (-23 LUFS, peak 0.25) while Track 1 remains overridden and
    //    Track 2 remains unoverridden: `album_aware: true` MUST include Track 1 in
    //    the album `BlockSummary` so Track 2 gets the merged album gain and peak
    //    0.800000 (NOT its standalone +5.00 dB / 0.250000), while Track 1 keeps its
    //    own overridden ReplayGain values.
    let blocks_t1 = encode_blocks(-14.0);
    let blocks_t2 = encode_blocks(-23.0);
    let mut expected_merged = BlockSummary::decode(&blocks_t1).expect("decode t1 summary");
    expected_merged.merge(&BlockSummary::decode(&blocks_t2).expect("decode t2 summary"));
    let expected_album_gain = gain_text(expected_merged.loudness().expect("merged loudness"));
    let expected_t2_gain = gain_text(
        BlockSummary::decode(&blocks_t2)
            .expect("decode t2 summary")
            .loudness()
            .expect("t2 loudness"),
    );
    assert_ne!(
        expected_album_gain, expected_t2_gain,
        "sanity check: merged album gain differs from Track 2 standalone gain"
    );

    seed_loudness(&tracks[0], 0.80, &blocks_t1);
    seed_loudness(&tracks[1], 0.25, &blocks_t2);

    let (_, merged_items) = managed
        .preview_as(
            SelectionKind::Albums,
            &[&album],
            "rg-ov-album-aware-merge",
            |req| req.fetch_online = false,
        )
        .await;
    assert_eq!(merged_items.len(), 2);
    let t1_merged = merged_items
        .iter()
        .find(|i| i.track_id.as_deref() == Some(tracks[0].as_str()))
        .expect("track 1");
    let t2_merged = merged_items
        .iter()
        .find(|i| i.track_id.as_deref() == Some(tracks[1].as_str()))
        .expect("track 2");
    assert_eq!(t1_merged.eligibility, Eligibility::Eligible);
    assert_eq!(t2_merged.eligibility, Eligibility::Eligible);
    assert!(
        planned_field(t2_merged, "replaygain_track_gain")
            .is_some_and(|v| v.contains(&expected_t2_gain)),
        "track 2 track gain should reflect its own -23 LUFS ({expected_t2_gain}): {:?}",
        t2_merged.diff.field_mutations
    );
    assert!(
        planned_field(t2_merged, "replaygain_album_peak").is_some_and(|v| v.contains("0.800000")),
        "track 2 album peak must include overridden track 1's 0.80 peak: {:?}",
        t2_merged.diff.field_mutations
    );
    assert!(
        planned_field(t2_merged, "replaygain_album_gain")
            .is_some_and(|v| v.contains(&expected_album_gain) && !v.contains(&expected_t2_gain)),
        "track 2 album gain must reflect merged BlockSummary ({expected_album_gain}), not standalone {expected_t2_gain}: {:?}",
        t2_merged.diff.field_mutations
    );
    assert!(
        planned_field(t1_merged, "replaygain_track_gain").is_some_and(|v| v.contains("-6.50 dB"))
            && planned_field(t1_merged, "replaygain_album_gain")
                .is_some_and(|v| v.contains("-6.00 dB"))
            && planned_field(t1_merged, "replaygain_album_peak")
                .is_some_and(|v| v.contains("0.950000")),
        "track 1 must keep its own overridden tags: {:?}",
        t1_merged.diff.field_mutations
    );

    // 3. Clear stored loudness and override all 4 ReplayGain fields on Track 2 as well:
    //    in cache-only preview (`fetch_online = false`), NEITHER track defers
    //    "replaygain", BOTH are Eligible under required=true with zero ReplayGain
    //    warnings, and applying succeeds cleanly.
    managed
        .db()
        .execute("DELETE FROM library_loudness_measurements", [])
        .expect("clear loudness rows");
    insert_override("ov-2-tg", &tracks[1], "replaygain_track_gain", "-5.50 dB");
    insert_override("ov-2-tp", &tracks[1], "replaygain_track_peak", "0.880000");
    insert_override("ov-2-ag", &tracks[1], "replaygain_album_gain", "-6.00 dB");
    insert_override("ov-2-ap", &tracks[1], "replaygain_album_peak", "0.950000");

    let (full_handle, full_items) = managed
        .preview_as(
            SelectionKind::Albums,
            &[&album],
            "rg-ov-both-cache",
            |req| req.fetch_online = false,
        )
        .await;
    assert_eq!(full_items.len(), 2);
    for item in &full_items {
        assert_eq!(
            item.eligibility,
            Eligibility::Eligible,
            "fully overridden album must unblock required ReplayGain: {:?}",
            item.facts
        );
        assert!(
            !item.diff.deferred_sources.iter().any(|s| s == "replaygain"),
            "fully overridden album must skip ReplayGain decode/deferral in cache-only preview: {:?}",
            item.diff.deferred_sources
        );
        assert!(
            !item.facts.warnings.iter().any(|w| w.contains("ReplayGain")),
            "fully overridden album must emit no ReplayGain warning: {:?}",
            item.facts.warnings
        );
    }
    let applied = management_apply(&managed.library, &full_handle).await;
    assert_eq!(applied.job.state.as_str(), "succeeded", "{:?}", applied.job);
}
