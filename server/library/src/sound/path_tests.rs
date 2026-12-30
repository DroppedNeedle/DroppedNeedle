use std::collections::HashSet;

use super::*;
use crate::sound::{EMBEDDING, TAG_COUNT, sql};

fn unit_vec(coords: &[f32]) -> Vec<u8> {
    let mut v = vec![0.0f32; EMBEDDING];
    for (slot, &val) in v.iter_mut().zip(coords.iter()) {
        *slot = val;
    }
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

#[allow(clippy::too_many_arguments)]
fn row(
    id: &str,
    album: &str,
    artist: &str,
    recording: Option<&str>,
    duration_s: Option<f64>,
    coords: &[f32],
) -> sql::SearchTrack {
    sql::SearchTrack {
        track_id: id.to_owned(),
        vector: unit_vec(coords),
        tags: vec![10u8; TAG_COUNT],
        title: format!("Title {id}"),
        artist_name: artist.to_owned(),
        artist_id: Some(artist.to_owned()),
        artist_canonical_name: None,
        artist_mbid: None,
        recording_mbid: recording.map(str::to_owned),
        album_id: album.to_owned(),
        album_title: format!("Album {album}"),
        album_artist_name: artist.to_owned(),
        album_artist_id: artist.to_owned(),
        album_artist_mbid: None,
        release_group_mbid: None,
        is_various_artists: false,
        album_total_tracks: 10,
        art_missing: false,
        album_year: None,
        duration_seconds: duration_s,
        disc_number: 1,
        track_number: 1,
    }
}

#[test]
fn journey_bridges_genre_gap_and_respects_album_allow() {
    // 1. Wide genre gap: start = (1, 0, 0), end = (0, 1, 0) -> d = 1.0.
    //    Straight SLERP chord (cos t, sin t, 0) has NO tracks within CUT_OFF=0.15!
    //    A curved 3-step bridge passes smoothly through z > 0.
    let mut rows = vec![
        row(
            "start",
            "al_start",
            "ar_start",
            None,
            Some(210.0),
            &[1.0, 0.0, 0.0],
        ),
        row(
            "end",
            "al_end",
            "ar_end",
            None,
            Some(220.0),
            &[0.0, 1.0, 0.0],
        ),
        row(
            "b1",
            "al_b1",
            "ar_b1",
            None,
            Some(200.0),
            &[0.85, 0.05, 0.52],
        ),
        row(
            "b2",
            "al_b2",
            "ar_b2",
            None,
            Some(210.0),
            &[0.45, 0.45, 0.77],
        ),
        row(
            "b3",
            "al_b3",
            "ar_b3",
            None,
            Some(205.0),
            &[0.05, 0.85, 0.52],
        ),
        // Skit at identical position as b2 (should lose to full-length b2).
        row(
            "b2_skit",
            "al_b2s",
            "ar_b2s",
            None,
            Some(30.0),
            &[0.45, 0.45, 0.77],
        ),
        // Same artist as start at identical position as b1 (should lose to fresh artist b1).
        row(
            "b1_same",
            "al_b1s",
            "ar_start",
            None,
            Some(200.0),
            &[0.85, 0.05, 0.52],
        ),
    ];

    // 2. Plant 50 disallowed decoy tracks right on the straight chord (al_other)
    //    plus 3 allowed tracks (al_mine) slightly further off-chord to verify
    //    AlbumAllow pre-filtering prevents Keep::Mine starvation.
    for i in 0..50 {
        let t = (i as f32 + 1.0) / 51.0;
        let angle = t * std::f32::consts::FRAC_PI_2;
        rows.push(row(
            &format!("decoy_{i:02}"),
            "al_other",
            &format!("ar_decoy_{i:02}"),
            None,
            Some(200.0),
            &[angle.cos(), angle.sin(), 0.0],
        ));
    }

    let index = SoundIndex::build_for_test(1, rows);

    // Allow only the curved bridge albums (exclude al_other decoys).
    let allowed: HashSet<String> = [
        "al_start", "al_b1", "al_b2", "al_b3", "al_b2s", "al_b1s", "al_end",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let allow = AlbumAllow::from_album_ids(&index, &allowed);

    let path = journey(&index, "start", "end", &allow, 5, &|_| false).expect("journey succeeds");
    let ids: Vec<&str> = path.steps.iter().map(|s| s.track_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["start", "b1", "b2", "b3", "end"],
        "corridor DP must bridge curved gap, skip decoys outside AlbumAllow, avoid skit & same-artist stall"
    );
    assert_eq!(path.steps[0].hop_distance, None);
    assert_eq!(path.steps[0].smoothness_pct, None);
    let max_hop = path.max_hop_distance.expect("max hop");
    assert!(max_hop < 0.25, "all hops should be smooth, got {max_hop}");
    assert!(path.weakest_hop_index.is_some());
    for step in &path.steps[1..] {
        let d = step.hop_distance.expect("hop distance");
        assert_eq!(step.smoothness_pct, Some(smoothness_pct(d)));
    }

    // Verify similar_in with AlbumAllow is never starved by closer disallowed tracks.
    let near_rows = {
        let mut v = vec![
            row(
                "seed",
                "al_seed",
                "ar_seed",
                None,
                Some(200.0),
                &[1.0, 0.0, 0.0, 0.0],
            ),
            row(
                "mine_1",
                "al_mine",
                "ar_m1",
                None,
                Some(200.0),
                &[0.95, 0.312, 0.0, 0.0],
            ),
            row(
                "mine_2",
                "al_mine",
                "ar_m2",
                None,
                Some(200.0),
                &[0.94, 0.0, 0.341, 0.0],
            ),
            row(
                "mine_3",
                "al_mine",
                "ar_m3",
                None,
                Some(200.0),
                &[0.93, 0.0, 0.0, 0.367],
            ),
        ];
        for i in 0..45 {
            v.push(row(
                &format!("other_{i:02}"),
                "al_other",
                &format!("ar_o_{i:02}"),
                None,
                Some(200.0),
                &[0.999, 0.044 + i as f32 * 0.001, 0.0],
            ));
        }
        v
    };
    let near_idx = SoundIndex::build_for_test(1, near_rows);
    let allow_mine =
        AlbumAllow::from_album_ids(&near_idx, &["al_mine".to_owned()].into_iter().collect());
    let hits = near_idx
        .similar_in("seed", &allow_mine, 3, &|_| false)
        .expect("similar_in");
    assert_eq!(
        hits.iter().map(|h| h.track_id.as_str()).collect::<Vec<_>>(),
        vec!["mine_1", "mine_2", "mine_3"],
        "AlbumAllow pre-filter must never starve Keep::Mine behind closer server tracks"
    );

    // 3. different_pieces recording-MBID rule: two tracks at d = 0.0 (< SAME_SOUND).
    let dup_rows = vec![
        row(
            "s",
            "al1",
            "ar1",
            Some("rec-s"),
            Some(200.0),
            &[1.0, 0.0, 0.0],
        ),
        row(
            "e",
            "al2",
            "ar2",
            Some("rec-e"),
            Some(200.0),
            &[0.92, 0.39, 0.0],
        ),
        row(
            "same_no_rec",
            "al3",
            "ar3",
            None,
            Some(200.0),
            &[1.0, 0.0, 0.0],
        ),
        row(
            "same_with_rec",
            "al4",
            "ar4",
            Some("rec-mid"),
            Some(200.0),
            &[1.0, 0.0, 0.0],
        ),
    ];
    let dup_idx = SoundIndex::build_for_test(1, dup_rows);
    let dup_path =
        journey(&dup_idx, "s", "e", &AlbumAllow::Everything, 3, &|_| false).expect("dup journey");
    assert_eq!(
        dup_path
            .steps
            .iter()
            .map(|s| s.track_id.as_str())
            .collect::<Vec<_>>(),
        vec!["s", "same_with_rec", "e"],
        "different_pieces allows distinct recordings at d < SAME_SOUND while skipping un-identified copies"
    );

    // 4. Degenerate cases & recursive bisection (count > 30).
    let same = journey(
        &index,
        "start",
        "start",
        &AlbumAllow::Everything,
        5,
        &|_| false,
    )
    .expect("same");
    assert_eq!(same.steps.len(), 1);
    let pair = journey(&index, "start", "end", &AlbumAllow::Everything, 2, &|_| {
        false
    })
    .expect("pair");
    assert_eq!(pair.steps.len(), 2);

    let long_path = journey(&index, "start", "end", &AlbumAllow::Everything, 35, &|_| {
        false
    })
    .expect("bisection journey");
    assert_eq!(long_path.steps.first().unwrap().track_id, "start");
    assert_eq!(long_path.steps.last().unwrap().track_id, "end");
    assert!(
        long_path.steps.len() > 30,
        "recursive bisection should support count > 30, got {}",
        long_path.steps.len()
    );
}

#[test]
fn smoothness_pct_matches_closeness_calibration() {
    assert_eq!(smoothness_pct(0.0), 100);
    assert_eq!(smoothness_pct(0.05), 85);
    assert_eq!(smoothness_pct(0.10), 72);
    assert_eq!(smoothness_pct(0.15), 61);
    assert_eq!(smoothness_pct(0.25), 43);
    assert_eq!(smoothness_pct(1.5), 5);
}

#[test]
fn journey_penalizes_collab_endpoint_bounces_and_caps_corridor_flooding() {
    // Start ("Poppy") -> End ("Sleep Token") over a 6-step arc.
    // Collab credits ("BABYMETAL; Poppy", "Bad Omens; Poppy", "Knock Loose feat. Poppy")
    // sit slightly closer to the chord than fresh bridge artists (including
    // "Simon & Garfunkel", which must NOT split on `&`).
    // Also flood band 2 with 30 tracks by one prolific artist so a corridor without
    // a per-artist band cap would starve genuine bridge tracks.
    let mut rows = vec![
        row(
            "start",
            "al_s",
            "Poppy",
            None,
            Some(210.0),
            &[1.0, 0.0, 0.0],
        ),
        row(
            "end",
            "al_e",
            "Sleep Token",
            None,
            Some(220.0),
            &[0.0, 1.0, 0.0],
        ),
    ];

    let collabs = [
        ("c1", "al_c1", "BABYMETAL; Poppy", 18.0f32),
        ("c2", "al_c2", "Bad Omens; Poppy", 36.0),
        ("c3", "al_c3", "Knock Loose feat. Poppy", 54.0),
        ("c4", "al_c4", "Guest ft. Sleep Token", 72.0),
    ];
    for (id, alb, art, deg) in collabs {
        let rad = deg.to_radians();
        rows.push(row(
            id,
            alb,
            art,
            None,
            Some(210.0),
            &[rad.cos(), rad.sin(), 0.0],
        ));
    }

    let bridges = [
        ("b1", "al_b1", "Spiritbox", 18.0f32),
        ("b2", "al_b2", "Deftones", 36.0),
        ("b3", "al_b3", "Simon & Garfunkel", 54.0),
        ("b4", "al_b4", "Loathe", 72.0),
    ];
    for (id, alb, art, deg) in bridges {
        let rad = deg.to_radians();
        rows.push(row(
            id,
            alb,
            art,
            None,
            Some(210.0),
            &[rad.cos() * 0.99, rad.sin() * 0.99, 0.14],
        ));
    }

    for i in 0..30 {
        let deg = 17.5f32 + (i as f32) * 0.03;
        let rad = deg.to_radians();
        rows.push(row(
            &format!("flood_{i:02}"),
            &format!("al_fl_{i:02}"),
            "Flood Artist",
            None,
            Some(200.0),
            &[rad.cos() * 0.998, rad.sin() * 0.998, 0.06],
        ));
    }

    let index = SoundIndex::build_for_test(1, rows);
    let path = journey(&index, "start", "end", &AlbumAllow::Everything, 6, &|_| {
        false
    })
    .expect("collab diversity journey");
    let ids: Vec<&str> = path.steps.iter().map(|s| s.track_id.as_str()).collect();
    assert_eq!(ids.first().copied(), Some("start"));
    assert_eq!(ids.last().copied(), Some("end"));
    for collab in ["c1", "c2", "c3", "c4"] {
        assert!(
            !ids.contains(&collab),
            "collab sharing start/end artist token ({collab}) must not bounce on interior steps: {ids:?}"
        );
    }
    assert!(
        ids.contains(&"b3"),
        "fresh bridge artist including '&' (Simon & Garfunkel) should be selected: {ids:?}"
    );

    // Signed projection for close pairs (d_se < 0.10) spreads off-chord candidates across bands.
    let v_s = [1.0f32, 0.0, 0.0];
    let deg = 16.0f32.to_radians(); // d_se = 1 - cos(16 deg) ~ 0.0387 < 0.10
    let v_e = [deg.cos(), deg.sin(), 0.0];
    let d_se = 1.0 - v_e[0];
    let near_start_ang = 3.0f32.to_radians();
    let v_near_s = [
        near_start_ang.cos() * 0.92,
        near_start_ang.sin() * 0.92,
        0.3919,
    ];
    let dot_s = v_near_s[0] * v_s[0] + v_near_s[1] * v_s[1];
    let dot_e = v_near_s[0] * v_e[0] + v_near_s[1] * v_e[1];
    let t = leg_progress(1.0 - dot_s, 1.0 - dot_e, dot_s, dot_e, d_se);
    assert!(
        t < 0.25,
        "signed projection should place near-start off-chord track in early band, got t={t}"
    );
}

#[test]
fn canonical_artist_idx_and_collab_tokens_preserve_identity_and_diversity() {
    let custom_row = |id: &str,
                      album: &str,
                      artist_id: Option<&str>,
                      artist_name: &str,
                      album_artist_id: &str,
                      album_artist_name: &str,
                      title: &str,
                      coords: &[f32]|
     -> sql::SearchTrack {
        sql::SearchTrack {
            track_id: id.to_owned(),
            vector: unit_vec(coords),
            tags: vec![10u8; TAG_COUNT],
            title: title.to_owned(),
            artist_name: artist_name.to_owned(),
            artist_id: artist_id.map(str::to_owned),
            artist_canonical_name: None,
            artist_mbid: None,
            recording_mbid: None,
            album_id: album.to_owned(),
            album_title: format!("Album {album}"),
            album_artist_name: album_artist_name.to_owned(),
            album_artist_id: album_artist_id.to_owned(),
            album_artist_mbid: None,
            release_group_mbid: None,
            is_various_artists: album_artist_id == "ar_va",
            album_total_tracks: 10,
            art_missing: false,
            album_year: None,
            duration_seconds: Some(210.0),
            disc_number: 1,
            track_number: 1,
        }
    };

    // Collab track sharing `ar_poppy` arrives BEFORE any solo Poppy track (on a VA album)
    // so we prove BOTH canonical `artist_idx` AND that solo "Poppy" never inherits "babymetal".
    let rows = vec![
        custom_row(
            "seed_other",
            "al_seed",
            Some("ar_seed"),
            "Seed Artist",
            "ar_seed",
            "Seed Artist",
            "Seed Song",
            &[1.0, 0.0, 0.0],
        ),
        custom_row(
            "collab_same_id",
            "al_va",
            Some("ar_poppy"),
            "BABYMETAL; Poppy",
            "ar_va",
            "Various Artists",
            "Concrete",
            &[0.97, 0.243, 0.0, 0.0, 0.0, 0.0],
        ),
        // Whitespace-only credit arriving between VA collab and solo album must NOT
        // clobber the placeholder or prevent later upgrade to canonical "Poppy".
        custom_row(
            "collab_ws_between",
            "al_va2",
            Some("ar_poppy"),
            "   ",
            "ar_va",
            "Various Artists",
            "Whitespace Interlude",
            &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0],
        ),
        // VA-collab-only artist with `artist_canonical_name = Some("Soloist")` and NO
        // solo album must still store canonical "Soloist" immediately.
        {
            let mut row = custom_row(
                "va_only_canon",
                "al_va3",
                Some("ar_va_only"),
                "Host; Soloist",
                "ar_va",
                "Various Artists",
                "VA Canon Feature",
                &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.99],
            );
            row.artist_canonical_name = Some("Soloist".to_owned());
            row
        },
        // Artist first seen with blank album_artist_name recovers when a later canonical
        // display name arrives.
        custom_row(
            "blank_first",
            "al_blank",
            Some("ar_blank_recover"),
            "",
            "ar_blank_recover",
            "",
            "Blank Track",
            &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.98],
        ),
        custom_row(
            "blank_recovered",
            "al_blank2",
            Some("ar_blank_recover"),
            "Recovered Name",
            "ar_blank_recover",
            "Recovered Name",
            "Recovered Track",
            &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.97],
        ),
        custom_row(
            "solo_poppy_dup",
            "al_p1",
            Some("ar_poppy"),
            "Poppy",
            "ar_poppy",
            "Poppy",
            "Concrete (Remaster)",
            &[0.96, 0.0, 0.28, 0.0, 0.0, 0.0],
        ),
        custom_row(
            "solo_poppy_2",
            "al_p2",
            Some("ar_poppy"),
            "Poppy",
            "ar_poppy",
            "Poppy",
            "Bloodmoney",
            &[0.95, 0.0, 0.0, 0.312, 0.0, 0.0],
        ),
        custom_row(
            "solo_poppy_3",
            "al_p3",
            Some("ar_poppy"),
            "Poppy",
            "ar_poppy",
            "Poppy",
            "Fill the Crown",
            &[0.94, 0.0, 0.0, 0.0, 0.341, 0.0],
        ),
        custom_row(
            "solo_poppy_4",
            "al_p4",
            Some("ar_poppy"),
            "Poppy",
            "ar_poppy",
            "Poppy",
            "I Disagree",
            &[0.93, 0.0, 0.0, 0.0, 0.0, 0.368],
        ),
        custom_row(
            "solo_babymetal",
            "al_bm",
            Some("ar_bm"),
            "BABYMETAL",
            "ar_bm",
            "BABYMETAL",
            "Gimme Chocolate",
            &[0.80, 0.60, 0.0],
        ),
        custom_row(
            "collab_sep_id",
            "al_bm_c",
            Some("ar_bm"),
            "BABYMETAL; Poppy",
            "ar_bm",
            "BABYMETAL",
            "From Me to U",
            &[0.80, 0.60, 0.0],
        ),
        // Sequential bracketed featuring tags: Gamma must match endpoint "Gamma".
        custom_row(
            "start_alpha",
            "al_a",
            Some("ar_alpha"),
            "Alpha",
            "ar_alpha",
            "Alpha",
            "Alpha Start",
            &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        ),
        custom_row(
            "end_gamma",
            "al_g",
            Some("ar_gamma"),
            "Gamma",
            "ar_gamma",
            "Gamma",
            "Gamma End",
            &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0],
        ),
        custom_row(
            "seq_feat",
            "al_sf",
            Some("ar_alpha2"),
            "Delta (feat. Beta) (feat. Gamma)",
            "ar_alpha2",
            "Delta",
            "Multi Guest",
            &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.707, 0.707, 0.0],
        ),
        custom_row(
            "clean_mid",
            "al_cm",
            Some("ar_clean"),
            "Clean Bridge",
            "ar_clean",
            "Clean Bridge",
            "Clean Mid",
            &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.70, 0.70, 0.14],
        ),
    ];

    let mut index = SoundIndex::build_for_test(1, rows);
    let collab_same = index.track("collab_same_id").unwrap();
    let solo_poppy = index.track("solo_poppy_dup").unwrap();

    // 1. Canonical 1-to-1 primary artist identity across solo and collab tracks sharing local_artist_id,
    //    AND canonical display name upgraded cleanly from "BABYMETAL; Poppy" to "Poppy",
    //    immune to whitespace rows, VA-only `artist_canonical_name`, and initial blank names.
    assert_eq!(
        index.artist(solo_poppy.artist_idx).name,
        "Poppy",
        "solo album must upgrade canonical artist:<id> display name even after a whitespace credit"
    );
    let va_only = index.track("va_only_canon").unwrap();
    assert_eq!(
        index.artist(va_only.artist_idx).name,
        "Soloist",
        "VA-collab-only track with artist_canonical_name must store canonical display name directly"
    );
    let recovered = index.track("blank_recovered").unwrap();
    assert_eq!(
        index.artist(recovered.artist_idx).name,
        "Recovered Name",
        "artist first interned with empty name must recover once a canonical display name arrives"
    );
    assert_eq!(
        index.artist_key_of(collab_same),
        "artist:ar_poppy",
        "track_artist_key must stay strictly canonical artist:<id>"
    );
    assert_eq!(
        collab_same.artist_idx, solo_poppy.artist_idx,
        "solo and collab sharing local_artist_id must share one canonical artist_idx"
    );
    assert!(
        collab_same.same_song(solo_poppy),
        "same_song must still deduplicate solo vs collab sharing local_artist_id and title_key"
    );

    // 2. Sparse collab token overrides: solo "Poppy" shares the "poppy" token with both
    //    "BABYMETAL; Poppy" credits (same OR separate local_artist_id) and NEVER inherits
    //    "babymetal" even when the collab row arrived first.
    let pos_solo_poppy = index.track_index("solo_poppy_dup").unwrap();
    let pos_collab_same = index.track_index("collab_same_id").unwrap();
    let pos_collab_sep = index.track_index("collab_sep_id").unwrap();
    let pos_solo_bm = index.track_index("solo_babymetal").unwrap();
    assert!(
        shares_artist(
            index.track_artist_tokens(pos_solo_poppy),
            index.track_artist_tokens(pos_collab_same),
        ),
        "solo Poppy and same-id collab 'BABYMETAL; Poppy' must share the poppy token"
    );
    assert!(
        shares_artist(
            index.track_artist_tokens(pos_solo_poppy),
            index.track_artist_tokens(pos_collab_sep),
        ),
        "solo Poppy and separate-id collab 'BABYMETAL; Poppy' must share the poppy token"
    );
    assert!(
        !shares_artist(
            index.track_artist_tokens(pos_solo_poppy),
            index.track_artist_tokens(pos_solo_bm),
        ),
        "solo Poppy must not inherit babymetal token from an earlier collab row"
    );

    // 3. PER_ARTIST cap in similar() applies across solo + collab tracks of ar_poppy combined.
    let sim = index
        .similar("seed_other", 10, &|_| false)
        .expect("similar");
    let poppy_hits = sim
        .iter()
        .filter(|h| index.track(&h.track_id).unwrap().artist_idx == solo_poppy.artist_idx)
        .count();
    assert!(
        !sim.iter().any(|h| h.track_id == "solo_poppy_dup"),
        "same_song must exclude solo remaster matching same-id collab title: {sim:?}"
    );
    assert_eq!(
        poppy_hits,
        crate::sound::search::PER_ARTIST,
        "PER_ARTIST must cap combined solo + collab tracks for canonical artist_idx: {sim:?}"
    );

    // 4. Sequential bracketed featuring tags: "Delta (feat. Beta) (feat. Gamma)" shares the
    //    "gamma" token with endpoint "Gamma", so journey prefers clean_mid over seq_feat.
    let allowed: HashSet<String> = ["al_a", "al_g", "al_sf", "al_cm"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let allow = AlbumAllow::from_album_ids(&index, &allowed);
    let seq_path = journey(&index, "start_alpha", "end_gamma", &allow, 3, &|_| false)
        .expect("seq feat journey");
    let seq_ids: Vec<&str> = seq_path.steps.iter().map(|s| s.track_id.as_str()).collect();
    assert_eq!(
        seq_ids,
        vec!["start_alpha", "clean_mid", "end_gamma"],
        "consecutive bracketed featuring tag '(feat. Gamma)' must trigger endpoint-artist penalty: {seq_ids:?}"
    );

    // 5. In-place push_row overwrite clears stale collab overrides cleanly.
    index.append_rows_for_test(vec![custom_row(
        "collab_same_id",
        "al_p1",
        Some("ar_poppy"),
        "Poppy",
        "ar_poppy",
        "Poppy",
        "Concrete",
        &[0.999, 0.044, 0.0],
    )]);
    assert!(
        !shares_artist(
            index.track_artist_tokens(pos_collab_same),
            index.track_artist_tokens(pos_solo_bm),
        ),
        "in-place overwrite to solo credit must drop stale babymetal collab token"
    );
}

fn synth_path_row(id: &str, ar: &str, title: &str, vec: Vec<f32>) -> sql::SearchTrack {
    let bytes: Vec<u8> = vec.iter().flat_map(|v| v.to_le_bytes()).collect();
    sql::SearchTrack {
        track_id: id.to_owned(),
        vector: bytes,
        tags: vec![0u8; TAG_COUNT],
        title: title.to_owned(),
        artist_name: format!("Artist {ar}"),
        artist_id: Some(ar.to_owned()),
        artist_canonical_name: None,
        artist_mbid: None,
        recording_mbid: None,
        album_id: format!("al_{id}"),
        album_title: format!("Album {id}"),
        album_artist_name: format!("Artist {ar}"),
        album_artist_id: ar.to_owned(),
        album_artist_mbid: None,
        release_group_mbid: None,
        is_various_artists: false,
        album_total_tracks: 2,
        art_missing: false,
        album_year: Some(2020),
        duration_seconds: Some(200.0),
        disc_number: 1,
        track_number: 1,
    }
}

#[test]
fn recursive_bisection_preserves_dedup_and_artist_cap_past_30() {
    let mut rows = Vec::new();
    for i in 0..45usize {
        let deg = (i as f32) * 2.0;
        let rad = deg.to_radians();
        let mut vec = vec![0.0f32; EMBEDDING];
        vec[0] = rad.cos();
        vec[1] = rad.sin();
        let ar = if i % 4 == 0 && i > 0 && i < 44 {
            "ar_common".to_owned()
        } else {
            format!("ar_{i}")
        };
        let title = if i == 10 || i == 30 {
            "Shared Title".to_owned()
        } else {
            format!("Song {i}")
        };
        rows.push(synth_path_row(&format!("t_{i}"), &ar, &title, vec));
    }
    let idx = SoundIndex::build_for_test(1, rows);
    let path = idx
        .path_in("t_0", "t_44", &AlbumAllow::Everything, 34, &|_| false)
        .expect("34-step bisected path");
    assert!(path.len() >= 20, "expected long path, got {}", path.len());
    assert_eq!(path.first().map(String::as_str), Some("t_0"));
    assert_eq!(path.last().map(String::as_str), Some("t_44"));

    let unique: HashSet<&str> = path.iter().map(String::as_str).collect();
    assert_eq!(
        unique.len(),
        path.len(),
        "bisection produced duplicate tracks"
    );
    let common_count = path
        .iter()
        .filter(|id| {
            idx.artist(idx.track(id).unwrap().artist_idx).name.as_str() == "Artist ar_common"
        })
        .count();
    assert!(
        common_count <= 2,
        "artist cap must hold across bisection halves, got {common_count}"
    );
}

#[test]
fn sculptable_journey_reroll_and_alchemy_work_end_to_end() {
    let make = |id: &str, ar: &str, v0: f32, v1: f32, v2: f32| {
        let mut vec = vec![0.0f32; EMBEDDING];
        vec[0] = v0;
        vec[1] = v1;
        vec[2] = v2;
        let norm = vec.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
        for x in &mut vec {
            *x /= norm;
        }
        synth_path_row(id, ar, &format!("Song {id}"), vec)
    };
    let idx = SoundIndex::build_for_test(
        1,
        vec![
            make("a", "ar_a", 1.0, 0.0, 0.0),
            make("m1", "ar_m1", 0.8, 0.4, 0.0),
            make("m2", "ar_m2", 0.78, 0.42, 0.05),
            make("via", "ar_via", 0.5, 0.5, 0.7),
            make("m3", "ar_m3", 0.3, 0.85, 0.2),
            make("b", "ar_b", 0.0, 1.0, 0.0),
            make("c_avoid", "ar_c", 0.0, 0.0, 1.0),
            make("ab_good", "ar_ab", 0.72, 0.69, 0.0),
            make("ac_bad", "ar_ac", 0.60, 0.40, 0.69),
        ],
    );

    let mut lufs = HashMap::new();
    lufs.insert("a".to_owned(), -16.0);
    lufs.insert("m1".to_owned(), -13.0);
    lufs.insert("m2".to_owned(), -13.0);
    lufs.insert("via".to_owned(), -11.0);
    lufs.insert("m3".to_owned(), -9.0);
    lufs.insert("b".to_owned(), -7.0);
    let opts = crate::sound::JourneyOptions {
        via_track_id: Some("via".to_owned()),
        banned_track_ids: HashSet::from(["m1".to_owned()]),
        bias: crate::sound::JourneyBias::EnergyRise,
        lufs_by_track: lufs.clone(),
        ..crate::sound::JourneyOptions::default()
    };

    let path = idx
        .journey_with_options("a", "b", &AlbumAllow::Everything, 5, &|_| false, &opts)
        .expect("sculpted journey");
    let ids: Vec<&str> = path.steps.iter().map(|s| s.track_id.as_str()).collect();
    assert_eq!(ids.first().copied(), Some("a"));
    assert_eq!(ids.last().copied(), Some("b"));
    assert!(
        ids.contains(&"via"),
        "via track must appear in sculpted journey: {ids:?}"
    );
    assert!(
        !ids.contains(&"m1"),
        "banned track must be excluded from sculpted journey: {ids:?}"
    );

    let mut banned = HashSet::new();
    banned.insert("m1".to_owned());
    let reroll = crate::sound::reroll_hop(
        &idx,
        "a",
        "via",
        &AlbumAllow::Everything,
        &|_| false,
        &banned,
        &lufs,
    )
    .expect("reroll_hop");
    assert_eq!(reroll.step.track_id, "m2");

    let alch = idx
        .alchemy_in(
            "a",
            Some(("b", 0.8)),
            Some(("c_avoid", 0.8)),
            &AlbumAllow::Everything,
            5,
            0.70,
            &|_| false,
        )
        .expect("alchemy_in");
    let hit_ids: Vec<&str> = alch.hits.iter().map(|h| h.track_id.as_str()).collect();
    let pos_good = hit_ids.iter().position(|&id| id == "ab_good");
    let pos_bad = hit_ids.iter().position(|&id| id == "ac_bad");
    assert!(
        pos_good.is_some() && pos_bad.is_none_or(|b| pos_good.unwrap() < b),
        "alchemy A+B-C must rank ab_good ahead of ac_bad: {hit_ids:?}"
    );

    // Zero-norm cancellation (`A - 1.0 * A`) must return empty hits instead of falling back to +A.
    let cancelled = idx
        .alchemy_in(
            "a",
            None,
            Some(("a", 1.0)),
            &AlbumAllow::Everything,
            5,
            0.70,
            &|_| false,
        )
        .expect("alchemy_in zero-norm");
    assert!(
        cancelled.hits.is_empty(),
        "A - 1.0*A must return empty hits, got: {:?}",
        cancelled.hits
    );

    // Two-pass reroll shortlist + LUFS continuity steers away from a loud outlier.
    let idx_lufs = SoundIndex::build_for_test(
        1,
        vec![
            make("p_start", "ar_ps", 1.0, 0.0, 0.0),
            make("p_end", "ar_pe", 0.0, 1.0, 0.0),
            make("cand_loud", "ar_cl", 0.707, 0.707, 0.01),
            make("cand_even", "ar_ce", 0.707, 0.707, 0.02),
        ],
    );
    let empty_ban = HashSet::new();
    let shortlist = crate::sound::reroll_hop_shortlist(
        &idx_lufs,
        "p_start",
        "p_end",
        &AlbumAllow::Everything,
        &|_| false,
        &empty_ban,
        16,
    );
    assert!(
        shortlist.contains(&"cand_loud".to_owned()) && shortlist.contains(&"cand_even".to_owned()),
        "shortlist must include both tied bridge candidates: {shortlist:?}"
    );
    let mut reroll_lufs = HashMap::new();
    reroll_lufs.insert("p_start".to_owned(), -14.0);
    reroll_lufs.insert("p_end".to_owned(), -14.0);
    reroll_lufs.insert("cand_loud".to_owned(), -2.0);
    reroll_lufs.insert("cand_even".to_owned(), -14.0);
    let hit = crate::sound::reroll_hop_from_shortlist(
        &idx_lufs,
        "p_start",
        "p_end",
        &shortlist,
        &reroll_lufs,
    )
    .expect("reroll_hop_from_shortlist");
    assert_eq!(
        hit.step.track_id, "cand_even",
        "LUFS continuity must pick loudness-matched candidate over -2 LUFS outlier"
    );
}
