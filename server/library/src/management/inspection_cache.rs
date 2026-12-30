//! Per-album track inspection cache with content-addressed embedded picture
//! pooling and immediate per-track eviction.

use std::collections::HashMap;

use crate::tags::{self, TrackFile};

/// Per-album cache holding one header-only [`tags::save::InspectedFile`] and
/// its parsed [`crate::publish::TagDocument`] per track so ReplayGain,
/// AcoustID, tag planning, `tags_kept`, and `check_file_writable` never read
/// a track more than once.
#[derive(Default)]
pub(crate) struct TrackInspectionCache {
    entries: HashMap<String, CachedTrack>,
    pictures: crate::publish::staging::PicturePool,
}

struct CachedTrack {
    inspected: Result<tags::save::InspectedFile, String>,
    document: Option<Result<crate::publish::TagDocument, String>>,
}

impl TrackInspectionCache {
    fn ensure(
        &mut self,
        track_id: &str,
        file: TrackFile<'_>,
        check_healing: bool,
    ) -> &mut CachedTrack {
        self.entries
            .entry(track_id.to_owned())
            .or_insert_with(|| CachedTrack {
                inspected: tags::save::inspect_file(file, check_healing)
                    .map_err(|error| error.to_string()),
                document: None,
            })
    }

    pub(super) fn inspected(
        &mut self,
        track_id: &str,
        file: TrackFile<'_>,
        check_healing: bool,
    ) -> Result<&tags::save::InspectedFile, &str> {
        self.ensure(track_id, file, check_healing)
            .inspected
            .as_ref()
            .map_err(String::as_str)
    }

    pub(super) fn document(
        &mut self,
        track_id: &str,
        file: TrackFile<'_>,
        check_healing: bool,
    ) -> Result<&crate::publish::TagDocument, &str> {
        let entry = self
            .entries
            .entry(track_id.to_owned())
            .or_insert_with(|| CachedTrack {
                inspected: tags::save::inspect_file(file, check_healing)
                    .map_err(|error| error.to_string()),
                document: None,
            });
        let inspected = &mut entry.inspected;
        let pool = &mut self.pictures;
        entry
            .document
            .get_or_insert_with(|| match inspected {
                Ok(inspected) => inspected
                    .take_field_document()
                    .map(|fields| {
                        crate::publish::staging::document_from_fields_with_pool(fields, pool)
                    })
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error.clone()),
            })
            .as_ref()
            .map_err(String::as_str)
    }

    /// Drop one track's cached inspection and document once planning finishes
    /// with it so per-track state and unique covers do not accumulate across
    /// large albums.
    pub(crate) fn evict(&mut self, track_id: &str) {
        self.entries.remove(track_id);
        self.pictures.prune_unshared();
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;

    #[test]
    fn inspection_cache_interns_pictures_and_evicts_tracks() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/library/management_full.flac");
        let root = fixture.parent().expect("fixture parent");
        let file = TrackFile::new(root, &fixture);
        let mut cache = TrackInspectionCache::default();

        let (sha, weak) = {
            let doc1 = cache.document("t1", file, false).expect("doc1");
            assert!(!doc1.picture_bytes.is_empty(), "fixture carries cover art");
            let (sha, bytes) = doc1.picture_bytes.iter().next().expect("picture");
            let sha = sha.clone();
            let ptr1 = Arc::clone(bytes);
            let doc2 = cache.document("t2", file, false).expect("doc2");
            let ptr2 = doc2.picture_bytes.get(&sha).expect("same sha in doc2");
            assert!(
                Arc::ptr_eq(&ptr1, ptr2),
                "identical embedded cover bytes must share one Arc<[u8]>"
            );
            (sha, Arc::downgrade(&ptr1))
        };
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.pictures.len(), 1);
        assert!(!sha.is_empty());

        // `tags_kept` and `check_writable` still succeed after pictures move out.
        let inspected = cache.inspected("t1", file, false).expect("inspected t1");
        assert!(
            inspected
                .tags_kept(tags::save::PicturesPlan::Written)
                .is_ok()
        );

        // Evicting one track keeps the shared buffer alive for `t2`.
        cache.evict("t1");
        assert!(!cache.entries.contains_key("t1"));
        assert!(cache.entries.contains_key("t2"));
        assert_eq!(cache.pictures.len(), 1);
        assert!(weak.upgrade().is_some());

        // Evicting the last track referencing the cover releases both the pool
        // entry and the underlying buffer immediately.
        cache.evict("t2");
        assert!(cache.entries.is_empty());
        assert_eq!(cache.pictures.len(), 0);
        assert!(
            weak.upgrade().is_none(),
            "evicting the final referencing track must drop the cover buffer"
        );
    }
}
