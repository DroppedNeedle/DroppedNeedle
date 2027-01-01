//! Cover artwork planning for imports that are not auto-managed.

use super::Placement;
use crate::management::enrich::{Cover, RenderedCover, render_cover};
use crate::publish::{PictureRef, snapshots::sha256_hex, staging::document_from_fields};
use crate::tags::{AudioFormat, save};
use droppedneedle_kernel::runtime_config::sections::{
    ArtworkManagementSettings, ArtworkOutputFormat,
};
use std::path::Path;

/// Apply `import_embed_artwork` to standard (non-auto-managed) placements
/// without altering text tags when `import_write_tags` is false.
pub(super) fn apply_standard_embedded_cover(
    cover: &Cover,
    open_source: &dyn Fn(&Path) -> std::io::Result<std::fs::File>,
    placements: &mut [Placement],
) {
    let Some(rendered) = render_cover(&cover.bytes, 0, ArtworkOutputFormat::Original) else {
        return;
    };
    let front_ref = |cover: &RenderedCover| {
        PictureRef::new(3, cover.mime.clone(), "", sha256_hex(&cover.bytes), None)
    };
    let front = front_ref(&rendered);
    if !front.recordable() {
        return;
    }
    // FLAC limits each picture block to a 24-bit length, including its
    // metadata fields. Keep the original when it fits, and prepare a
    // single smaller copy for FLAC placements only when it does not.
    let original_fits_flac = flac_front_cover_fits(rendered.bytes.len(), &rendered.mime);
    let needs_flac_fallback =
        !original_fits_flac && placements.iter().any(|p| p.format == AudioFormat::Flac);
    let flac_cover = if needs_flac_fallback {
        let defaults = ArtworkManagementSettings::default();
        render_cover(
            &cover.bytes,
            defaults.embedded_maximum_size,
            defaults.embedded_format,
        )
        .filter(|cover| flac_front_cover_fits(cover.bytes.len(), &cover.mime))
        .map(|cover| {
            let front = front_ref(&cover);
            (cover, front)
        })
    } else {
        None
    };
    if needs_flac_fallback && flac_cover.is_none() {
        tracing::warn!("archive cover exceeds FLAC picture limit and could not be resized");
    }
    for placement in placements {
        if !save::writable(placement.format) {
            continue;
        }
        let (rendered, front) = if placement.format == AudioFormat::Flac && !original_fits_flac {
            let Some((cover, front)) = flac_cover.as_ref() else {
                continue;
            };
            (cover, front)
        } else {
            (&rendered, &front)
        };
        let existing_doc = open_source(&placement.source)
            .ok()
            .and_then(|file| save::inspect_opened(&placement.source, file, false).ok())
            .and_then(|inspected| inspected.field_document().ok())
            .map(document_from_fields);
        let Some(doc) = existing_doc else {
            continue;
        };
        let Some(existing) = doc.pictures else {
            continue;
        };
        if !existing.iter().all(PictureRef::recordable) {
            continue;
        }
        if existing
            .iter()
            .find(|pic| pic.kind == 3)
            .is_some_and(|pic| pic.sha256 == front.sha256)
        {
            continue;
        }
        let mut pictures = vec![front.clone()];
        let front_at = existing.iter().position(|pic| pic.kind == 3);
        let mut blobs = vec![(front.sha256.clone(), rendered.bytes.clone())];
        let mut missing_bytes = false;
        for (idx, pic) in existing.into_iter().enumerate() {
            if Some(idx) == front_at {
                continue;
            }
            if let Some(bytes) = doc.picture_bytes.get(&pic.sha256) {
                blobs.push((pic.sha256.clone(), bytes.as_ref().to_vec()));
                pictures.push(pic);
            } else {
                missing_bytes = true;
                break;
            }
        }
        if missing_bytes {
            continue;
        }
        placement.tags.set_pictures(pictures);
        placement.embedded_blobs = blobs;
    }
}

// Eight 32-bit fields, MIME bytes and the data; the front description is empty.
fn flac_front_cover_fits(data_len: usize, mime: &str) -> bool {
    data_len.saturating_add(32).saturating_add(mime.len()) <= 0xff_ffff
}

#[cfg(test)]
#[path = "artwork_tests.rs"]
mod tests;
