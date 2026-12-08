//! The providers' rate table, held to the kernel's MusicBrainz constants.
//! `server/providers/src/rates.rs` is the single source of truth for provider
//! rates and verification dates (`providers_core` checks dates and limiters;
//! the gates crate's `providers_gate` holds the text-only provider rules).

/// The kernel cannot read the providers' rate table, so its MusicBrainz
/// rates are held equal to the rows here.
#[test]
fn kernel_musicbrainz_rates_match_the_table() {
    use droppedneedle_kernel::runtime_config::sections::{
        BRAINZMASH_RATE_LIMIT, OFFICIAL_MB_RATE_LIMIT,
    };
    use droppedneedle_providers::rates::{Rate, row};

    let fixed = |source: &str| row(source).map(|row| row.per_second);
    assert_eq!(
        fixed("brainzmash"),
        Some(Rate::Fixed(BRAINZMASH_RATE_LIMIT))
    );
    assert_eq!(
        fixed("musicbrainz"),
        Some(Rate::Fixed(OFFICIAL_MB_RATE_LIMIT))
    );
}
