use std::collections::BTreeMap;
use std::path::Path;

use crate::publish::journal::MgmtState;

use super::*;

fn track_commit(track_id: &str, rel_path: &str, file_path: String) -> TrackCommit {
    TrackCommit {
        track_id: track_id.to_owned(),
        root_id: "music".to_owned(),
        rel_path: rel_path.to_owned(),
        file_path,
        fingerprint: "new-sha".to_owned(),
        source: Some(("music".to_owned(), rel_path.to_owned())),
        source_sha256: Some("old-sha".to_owned()),
        mgmt_state: MgmtState::Managed,
        adopt: None,
        replaces: None,
        indexed: None,
        placed_stat: None,
        placed_file_stat: None,
        sync_stat: false,
        source_fresh: true,
        refreshed_meta: None,
        sealed: None,
        identity: None,
    }
}

#[test]
fn recovery_tag_read_failure_clears_sync_stat_across_sibling_tracks() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let good = manifest_dir.join("../tests/fixtures/library/management_full.flac");
    let unreadable = manifest_dir.join("Cargo.toml");
    let mut tracks = vec![
        track_commit(
            "track-1",
            "Artist/Album/01.flac",
            good.to_string_lossy().into_owned(),
        ),
        track_commit(
            "track-2",
            "Artist/Album/02.flac",
            unreadable.to_string_lossy().into_owned(),
        ),
    ];

    read_non_adopted_before_commit(&mut tracks, true, &BTreeMap::new());

    assert!(tracks[0].refreshed_meta.is_some());
    assert!(tracks[1].refreshed_meta.is_none());
    for track in &tracks {
        assert!(
            !track.sync_stat,
            "track {} must not sync stat when a sibling tag read failed",
            track.track_id
        );
        assert!(
            track.placed_stat.is_none(),
            "track {} must clear placed_stat when a sibling tag read failed",
            track.track_id
        );
    }
}
