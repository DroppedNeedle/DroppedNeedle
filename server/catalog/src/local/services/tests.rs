use crate::local::stores::UpgradePolicy;

use super::tracks_and_stats::below_cutoff;
use super::views::{check_min_tracks, clean_formats, page};
use super::*;

#[test]
fn tiers_follow_the_acquisition_bands() {
    assert_eq!(tier_for("FLAC", None, None), "lossless");
    assert_eq!(tier_for("m4a", Some(256), Some(16)), "lossless");
    assert_eq!(tier_for("m4a", Some(256), None), "mp3_256");
    assert_eq!(tier_for("mp3", Some(320), None), "mp3_320");
    assert_eq!(tier_for("opus", Some(192), None), "mp3_192");
    assert_eq!(tier_for("mp3", None, None), "low");
    let on = UpgradePolicy {
        quality_cutoff: Some("lossless".to_owned()),
        upgrade_allowed: true,
    };
    assert!(below_cutoff("mp3_320", &on));
    assert!(!below_cutoff("lossless", &on));
    let off = UpgradePolicy {
        upgrade_allowed: false,
        ..on.clone()
    };
    assert!(!below_cutoff("low", &off));
    let unknown = UpgradePolicy {
        quality_cutoff: Some("bogus".to_owned()),
        ..on
    };
    assert!(!below_cutoff("low", &unknown));
}

/// List inputs: the limit's cap and the offset's floor, and the format
/// list cleaned, lowercased and deduplicated, winning over the one
/// format.
#[test]
fn list_inputs_clean_and_cap() {
    assert_eq!(page(None, None, 50, 200), Ok((50, 0)));
    assert_eq!(
        page(Some(0), None, 50, 200),
        Err(LibraryFailure::InvalidInput(
            "limit must be 1-200".to_owned()
        ))
    );
    assert_eq!(
        page(Some(201), None, 50, 200),
        Err(LibraryFailure::InvalidInput(
            "limit must be 1-200".to_owned()
        ))
    );
    assert_eq!(
        page(None, Some(-1), 50, 200),
        Err(LibraryFailure::InvalidInput(
            "offset must be 0 or more".to_owned()
        ))
    );

    assert_eq!(clean_formats(None, None), Vec::<String>::new());
    assert_eq!(clean_formats(None, Some("  ")), Vec::<String>::new());
    assert_eq!(clean_formats(None, Some("  FLAC ")), ["flac"]);
    assert_eq!(
        clean_formats(Some("mp3, FLAC,,mp3"), Some("ogg")),
        ["flac", "mp3"],
        "the list wins over the one format, deduplicated"
    );
    assert_eq!(check_min_tracks(Some(1)).ok(), Some(None));
    assert!(check_min_tracks(Some(0)).is_err());
}
