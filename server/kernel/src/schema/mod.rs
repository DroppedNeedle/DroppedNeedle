//! The schema this binary carries: every file in `server/migrations`,
//! embedded at compile time and applied at boot by the runner in
//! [`crate::db::migrate`] before anything serves.
//!
//! The list starts with the v3 baseline. A schema change is a new file with
//! the next number, added here in order; a file on `main` is never edited,
//! renumbered or removed.

use crate::db::migrate::{Chain, Migration};

macro_rules! migration {
    ($version:literal, $file:literal) => {
        Migration {
            version: $version,
            name: $file,
            sql: include_str!(concat!("../../../migrations/", $file)),
        }
    };
}

/// Every migration, the baseline first.
pub static MIGRATIONS: &[Migration<'static>] = &[
    migration!(135, "0135_baseline.sql"),
    migration!(136, "0136_acquire_held_reasons.sql"),
    migration!(137, "0137_library_scan_indexes.sql"),
    migration!(138, "0138_lookup_indexes.sql"),
    migration!(139, "0139_library_album_listing_revision.sql"),
    migration!(140, "0140_artist_join_undo.sql"),
    migration!(141, "0141_import_folder.sql"),
    migration!(142, "0142_management_applied_release.sql"),
    migration!(143, "0143_appearance.sql"),
    migration!(144, "0144_v3_cover_paths.sql"),
    migration!(145, "0145_v3_recycle_bin_marks.sql"),
    migration!(146, "0146_v2_recycle_bin_paths.sql"),
    migration!(147, "0147_management_written_stat.sql"),
    migration!(148, "0148_download_quarantine_reason.sql"),
    migration!(149, "0149_playlist_members.sql"),
    migration!(150, "0150_playlist_local_source.sql"),
    migration!(151, "0151_auth_display_name_chosen.sql"),
    migration!(152, "0152_playlist_unlinked_entries.sql"),
    migration!(153, "0153_local_track_isrcs.sql"),
    migration!(154, "0154_library_scan_confirmed_scopes.sql"),
    migration!(155, "0155_library_loudness_measurements.sql"),
    migration!(156, "0156_download_attempts_deezer.sql"),
    migration!(157, "0157_media_playback_events.sql"),
    migration!(158, "0158_play_history_user_cascade.sql"),
    migration!(159, "0159_discover_feedback.sql"),
    migration!(160, "0160_discover_picks.sql"),
    migration!(161, "0161_listening_history.sql"),
    migration!(162, "0162_kept_facts.sql"),
    migration!(163, "0163_taste_groups.sql"),
    migration!(164, "0164_discover_pool.sql"),
    migration!(165, "0165_discover_tunings.sql"),
    migration!(166, "0166_playlist_entry_isrcs.sql"),
    migration!(167, "0167_request_batch_sources.sql"),
    migration!(168, "0168_later_albums.sql"),
    migration!(169, "0169_playlist_source_songs.sql"),
    migration!(170, "0170_playlist_syncs.sql"),
    migration!(171, "0171_app_connect_sessions.sql"),
    migration!(172, "0172_weekly_sets.sql"),
    migration!(173, "0173_drop_durable_loops.sql"),
    migration!(174, "0174_album_primary_format.sql"),
    migration!(175, "0175_loudness_edges.sql"),
    migration!(176, "0176_rotation_lists.sql"),
    migration!(177, "0177_stated_artists.sql"),
    migration!(178, "0178_cached_page_kinds.sql"),
    migration!(179, "0179_section_switches.sql"),
    migration!(180, "0180_tuning_statements.sql"),
    migration!(181, "0181_band_links.sql"),
    migration!(182, "0182_discover_depth.sql"),
    migration!(183, "0183_library_sound_analyses.sql"),
    migration!(184, "0184_daily_mixes.sql"),
    migration!(185, "0185_discover_app_playlists.sql"),
    migration!(186, "0186_efficiency_indexes.sql"),
    migration!(187, "0187_forget_empty_album_custom_editions.sql"),
    migration!(188, "0188_sidebar_expanded.sql"),
    migration!(189, "0189_metadata_snapshots_expiry_index.sql"),
    migration!(190, "0190_lastfm_scrobbling_only.sql"),
    migration!(191, "0191_media_scrobble_status.sql"),
    migration!(192, "0192_api_keys.sql"),
    migration!(193, "0193_library_publish_swaps_and_sidecars.sql"),
    migration!(194, "0194_compat_shares.sql"),
    migration!(195, "0195_needle_drop_list.sql"),
    migration!(196, "0196_year_review_include_listens.sql"),
    migration!(197, "0197_playlist_folders.sql"),
    migration!(198, "0198_smart_playlists.sql"),
    migration!(199, "0199_track_popularity_appearance.sql"),
    migration!(200, "0200_play_history_user_artist.sql"),
    migration!(201, "0201_multi_album_artist_ownership.sql"),
    migration!(202, "0202_download_tasks_cleared_at.sql"),
    migration!(203, "0203_scan_inventory_scope_index.sql"),
    migration!(204, "0204_page_layouts.sql"),
    migration!(205, "0205_format_stats_codec.sql"),
    migration!(206, "0206_track_management_artwork.sql"),
    migration!(207, "0207_custom_cards.sql"),
    migration!(208, "0208_efficiency_indexes_wave.sql"),
    migration!(209, "0209_trigger_guards_and_perf.sql"),
    migration!(210, "0210_local_track_isrcs.sql"),
    migration!(211, "0211_album_original_sort_date.sql"),
    migration!(212, "0212_server_play_counts.sql"),
    migration!(213, "0213_direct_track_order.sql"),
    migration!(214, "0214_compat_share_kind.sql"),
    migration!(215, "0215_catalog_jams.sql"),
    migration!(216, "0216_catalog_jam_guests.sql"),
    migration!(217, "0217_jam_members_steer.sql"),
    migration!(218, "0218_split_joined_genres.sql"),
    migration!(219, "0219_smart_playlist_sync.sql"),
    migration!(220, "0220_smart_playlist_rules.sql"),
    migration!(221, "0221_live_event_providers.sql"),
    migration!(222, "0222_verified_recordings.sql"),
    migration!(223, "0223_shared_recording_ratings.sql"),
    migration!(224, "0224_app_connect_in_app_approval.sql"),
    migration!(225, "0225_identify_backlog_and_root_top_indexes.sql"),
    migration!(226, "0226_identify_claim_order_index.sql"),
    migration!(227, "0227_local_tracks_root_depth_index.sql"),
    migration!(228, "0228_drop_identification_pause_switch.sql"),
    migration!(229, "0229_per_user_libraries.sql"),
    migration!(230, "0230_holdings_write_perf.sql"),
    migration!(231, "0231_library_user_stats.sql"),
    migration!(232, "0232_album_indexed_track_count.sql"),
    migration!(233, "0233_scrobble_servers.sql"),
    migration!(234, "0234_smart_playlist_sorts.sql"),
    migration!(235, "0235_compat_smart_playlists_switch.sql"),
    migration!(236, "0236_css_themes.sql"),
    migration!(237, "0237_css_theme_sharing.sql"),
    migration!(238, "0238_playlist_track_batches.sql"),
    migration!(239, "0239_acquire_held_audio_specs.sql"),
    migration!(240, "0240_notifications.sql"),
    migration!(241, "0241_acquire_held_tags_unsupported.sql"),
    migration!(242, "0242_playlist_missing_album_index.sql"),
    migration!(243, "0243_import_request_batches.sql"),
    migration!(244, "0244_sound_engine_unleashed.sql"),
    migration!(245, "0245_overhaul_indexes.sql"),
    migration!(246, "0246_scheduled_requests.sql"),
    migration!(247, "0247_audio_forensics.sql"),
    migration!(248, "0248_mastering_lab_v2.sql"),
    migration!(249, "0249_per_track_libraries.sql"),
    migration!(250, "0250_unheld_songs.sql"),
    migration!(251, "0251_spotify_album_overrides.sql"),
];

/// The stamp of a database made by the migration chain the baseline
/// replaced, at that chain's last number. The runner's bridge moves such a
/// database onto the baseline.
pub const BRIDGE_FROM: i64 = 134;

/// The chain the runner applies at boot, to the test template and in the
/// offline tool.
pub static CHAIN: Chain<'static> = Chain::new(MIGRATIONS, Some(BRIDGE_FROM));

/// The newest migration's number: the stamp of a migrated database.
#[must_use]
pub fn latest_version() -> i64 {
    CHAIN.latest()
}
