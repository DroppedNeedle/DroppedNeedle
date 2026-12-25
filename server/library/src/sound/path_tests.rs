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
