//! Regression tests for standard import cover artwork.

use super::*;
use crate::publish::TagUpdates;
use crate::scan::models::EffectivePolicy;
use crate::tags::HeaderInfo;
use crate::tags::save::{PictureSpec, read_document_bytes, save_in_place_with_bytes};
use droppedneedle_kernel::test_support::ScratchDir;
use image::{ImageBuffer, ImageFormat, RgbImage};
use std::io::Cursor;
use std::path::PathBuf;

fn noisy_cover(size: u32) -> Cover {
    // Deterministic incompressible pixels, rather than a downloaded album cover.
    let mut state = 0x1234_5678_u32;
    let image: RgbImage = ImageBuffer::from_fn(size, size, |_, _| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        image::Rgb([(state >> 16) as u8, (state >> 8) as u8, state as u8])
    });
    let mut bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .unwrap();
    Cover {
        bytes,
        mime: "image/png".to_owned(),
    }
}

fn placement(path: PathBuf, format: AudioFormat) -> Placement {
    Placement {
        index: 0,
        source: path,
        track: Default::default(),
        staged_rel: String::new(),
        dest_rel: String::new(),
        format,
        header: HeaderInfo::default(),
        tags: TagUpdates::new(),
        policy: EffectivePolicy::Automatic,
        track_id: String::new(),
        replaces: Ok(Vec::new()),
        copy_folder: None,
        set_aside: false,
        normalize_tags: false,
        planned_before: None,
        embedded_blobs: Vec::new(),
    }
}

fn planned_pictures(placement: &Placement) -> Vec<PictureSpec> {
    placement
        .tags
        .pictures()
        .unwrap()
        .iter()
        .map(|pic| {
            let data = &placement
                .embedded_blobs
                .iter()
                .find(|(sha, _)| *sha == pic.sha256)
                .unwrap()
                .1;
            PictureSpec {
                kind: pic.kind,
                mime: pic.mime.clone(),
                description: pic.description.clone(),
                data: data.clone(),
                info: pic.info,
            }
        })
        .collect()
}

#[test]
fn standard_import_cover_fits_flac_and_keeps_other_pictures_and_tags() {
    let scratch = ScratchDir::new("import-cover").unwrap();
    let source = scratch.join("source.flac");
    std::fs::write(
        &source,
        include_bytes!("../../../tests/fixtures/library/management_full.flac"),
    )
    .unwrap();
    // Give the source a second, distinct picture that the writer can preserve.
    let mut original_pictures = read_document_bytes(&source, &std::fs::read(&source).unwrap())
        .unwrap()
        .pictures;
    let mut back = original_pictures[0].clone();
    back.kind = 4;
    back.description = "Back cover".into();
    original_pictures.push(back);
    save_in_place_with_bytes(&source, &[], Some(&original_pictures), None).unwrap();
    let fixture = std::fs::read(&source).unwrap();
    let before = read_document_bytes(&source, &fixture).unwrap();
    let cover = noisy_cover(2500);
    assert!(cover.bytes.len() > 0xff_ffff && cover.bytes.len() < 20 * 1024 * 1024);
    let mp3 = scratch.join("source.mp3");
    std::fs::write(
        &mp3,
        include_bytes!("../../../tests/fixtures/library/mp3_full_01.mp3"),
    )
    .unwrap();
    let mut placements = [
        placement(source.clone(), AudioFormat::Flac),
        placement(mp3, AudioFormat::Mp3),
    ];
    apply_standard_embedded_cover(&cover, &|path| std::fs::File::open(path), &mut placements);
    let pictures = planned_pictures(&placements[0]);
    // Other formats still receive the lossless original cover.
    assert_eq!(planned_pictures(&placements[1])[0].data, cover.bytes);
    let staged = scratch.join("staged.flac");
    std::fs::copy(&source, &staged).unwrap();
    let saved = save_in_place_with_bytes(&staged, &[], Some(&pictures), None)
        .expect("oversized archive cover must not refuse the staged FLAC write");
    assert!(saved.audio_verified_unchanged);
    assert_eq!(pictures[0].mime, "image/jpeg");
    let reduced = image::load_from_memory(&pictures[0].data).unwrap();
    assert_eq!((reduced.width(), reduced.height()), (1200, 1200));
    assert!(pictures[0].data.len() + 32 + pictures[0].mime.len() <= 0xff_ffff);
    let after = read_document_bytes(&staged, &std::fs::read(&staged).unwrap()).unwrap();
    assert_eq!(after.values, before.values);
    assert_eq!(after.native, before.native);
    assert_eq!(after.pictures[0].data, pictures[0].data);
    let front_at = before.pictures.iter().position(|pic| pic.kind == 3);
    assert_eq!(
        after.pictures[1..],
        before
            .pictures
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != front_at)
            .map(|(_, pic)| pic.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(std::fs::read(source).unwrap(), fixture);
}

#[test]
fn standard_import_keeps_small_original_cover() {
    let scratch = ScratchDir::new("import-cover-small").unwrap();
    let source = scratch.join("source.flac");
    std::fs::write(
        &source,
        include_bytes!("../../../tests/fixtures/library/flac_full_01.flac"),
    )
    .unwrap();
    let cover = noisy_cover(16);
    let mut placements = [placement(source, AudioFormat::Flac)];
    apply_standard_embedded_cover(&cover, &|path| std::fs::File::open(path), &mut placements);
    let pictures = planned_pictures(&placements[0]);
    assert_eq!(pictures[0].mime, "image/png");
    assert_eq!(pictures[0].data, cover.bytes);
}

#[test]
fn flac_picture_limit_includes_mime_and_fixed_fields() {
    assert!(flac_front_cover_fits(16_777_174, "image/png"));
    assert!(!flac_front_cover_fits(16_777_175, "image/png"));
    assert!(flac_front_cover_fits(16_777_173, "image/jpeg"));
    assert!(!flac_front_cover_fits(16_777_174, "image/jpeg"));
}

#[test]
fn standard_import_skips_oversized_cover_that_cannot_be_decoded() {
    let scratch = ScratchDir::new("import-cover-invalid").unwrap();
    let source = scratch.join("source.flac");
    std::fs::write(
        &source,
        include_bytes!("../../../tests/fixtures/library/flac_full_01.flac"),
    )
    .unwrap();
    let mut cover = noisy_cover(16);
    // Keep a readable PNG header, but damage the compressed pixel stream.
    let idat = cover
        .bytes
        .windows(4)
        .position(|bytes| bytes == b"IDAT")
        .unwrap();
    cover.bytes[idat + 4] = 0;
    cover.bytes.resize(0xff_ffff + 1, 0);
    assert!(render_cover(&cover.bytes, 0, ArtworkOutputFormat::Original).is_some());
    assert!(render_cover(&cover.bytes, 1200, ArtworkOutputFormat::Jpeg).is_none());
    let mut placements = [placement(source, AudioFormat::Flac)];
    apply_standard_embedded_cover(&cover, &|path| std::fs::File::open(path), &mut placements);
    assert!(placements[0].tags.pictures().is_none());
    assert!(placements[0].embedded_blobs.is_empty());
}

#[test]
fn standard_import_skips_still_oversized_jpeg_only_for_flac() {
    let scratch = ScratchDir::new("import-cover-oversized-jpeg").unwrap();
    let flac = scratch.join("source.flac");
    std::fs::write(
        &flac,
        include_bytes!("../../../tests/fixtures/library/flac_full_01.flac"),
    )
    .unwrap();
    let mp3 = scratch.join("source.mp3");
    std::fs::write(
        &mp3,
        include_bytes!("../../../tests/fixtures/library/mp3_full_01.mp3"),
    )
    .unwrap();

    // The valid JPEG is already small enough in dimensions, so rendering it as
    // JPEG at 1200px preserves the original bytes, including trailing data.
    let image = RgbImage::from_pixel(16, 16, image::Rgb([30, 120, 210]));
    let mut bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Jpeg)
        .unwrap();
    bytes.resize(0xff_ffff + 1, 0);
    assert_eq!(image::load_from_memory(&bytes).unwrap().width(), 16);
    let cover = Cover {
        bytes,
        mime: "image/jpeg".to_owned(),
    };
    let fallback = render_cover(&cover.bytes, 1200, ArtworkOutputFormat::Jpeg).unwrap();
    assert_eq!(fallback.bytes, cover.bytes);
    assert!(!flac_front_cover_fits(fallback.bytes.len(), &fallback.mime));

    let mut placements = [
        placement(flac, AudioFormat::Flac),
        placement(mp3, AudioFormat::Mp3),
    ];
    apply_standard_embedded_cover(&cover, &|path| std::fs::File::open(path), &mut placements);
    assert!(placements[0].tags.pictures().is_none());
    assert!(placements[0].embedded_blobs.is_empty());
    let pictures = planned_pictures(&placements[1]);
    assert_eq!(pictures[0].kind, 3);
    assert_eq!(pictures[0].mime, "image/jpeg");
    assert_eq!(pictures[0].data, cover.bytes);
}

#[test]
fn standard_import_adds_resized_cover_to_pictureless_flac() {
    let scratch = ScratchDir::new("import-cover-pictureless").unwrap();
    let source = scratch.join("source.flac");
    std::fs::write(
        &source,
        include_bytes!("../../../tests/fixtures/library/management_full.flac"),
    )
    .unwrap();
    save_in_place_with_bytes(&source, &[], Some(&[]), None).unwrap();
    let fixture = std::fs::read(&source).unwrap();
    let before = read_document_bytes(&source, &fixture).unwrap();
    assert!(before.pictures.is_empty());

    let cover = noisy_cover(2500);
    assert!(!flac_front_cover_fits(cover.bytes.len(), &cover.mime));
    let mut placements = [placement(source.clone(), AudioFormat::Flac)];
    apply_standard_embedded_cover(&cover, &|path| std::fs::File::open(path), &mut placements);
    let pictures = planned_pictures(&placements[0]);
    assert_eq!(pictures.len(), 1);
    assert_eq!(pictures[0].kind, 3);
    assert_eq!(pictures[0].mime, "image/jpeg");
    let resized = image::load_from_memory(&pictures[0].data).unwrap();
    assert_eq!((resized.width(), resized.height()), (1200, 1200));
    assert!(flac_front_cover_fits(
        pictures[0].data.len(),
        &pictures[0].mime
    ));

    let staged = scratch.join("staged.flac");
    std::fs::copy(&source, &staged).unwrap();
    let saved = save_in_place_with_bytes(&staged, &[], Some(&pictures), None).unwrap();
    assert!(saved.audio_verified_unchanged);
    let after = read_document_bytes(&staged, &std::fs::read(&staged).unwrap()).unwrap();
    assert_eq!(after.values, before.values);
    assert_eq!(after.native, before.native);
    assert_eq!(after.pictures.len(), 1);
    assert_eq!(after.pictures[0].data, pictures[0].data);
    assert_eq!(std::fs::read(source).unwrap(), fixture);
}
