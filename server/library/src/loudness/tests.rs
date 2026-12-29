use super::*;

/// A summary of `blocks` 400 ms blocks at `lufs`, as a row stores it.
fn blocks_at(lufs: f64, blocks: u32) -> Vec<u8> {
    let energy = 10f64.powf((lufs + 0.691) / 10.0);
    let mut bytes = vec![1u8, (lufs + 70.0).floor() as u8];
    bytes.extend_from_slice(&blocks.to_le_bytes());
    bytes.extend_from_slice(&(energy * f64::from(blocks)).to_le_bytes());
    bytes
}

fn row(id: &str, outcome: Option<LoudnessOutcome>, lufs: f64, peak: f64) -> sql::AlbumLevel {
    let measured = outcome == Some(LoudnessOutcome::Measured);
    sql::AlbumLevel {
        id: id.to_owned(),
        tag_track_gain: Some(-7.0),
        tag_track_peak: Some(0.9),
        tag_album_gain: Some(-6.0),
        tag_album_peak: Some(0.95),
        outcome,
        peak: measured.then_some(peak),
        blocks: measured.then(|| blocks_at(lufs, 100)),
        sound_start_ms: None,
        fade_start_ms: None,
        sound_end_ms: None,
        measure_version: outcome.map(|_| MEASURE_VERSION),
        dr_score: None,
        lra_lu: None,
        true_peak_dbtp: None,
        plr_db: None,
        flac_md5_status: None,
        transcode_verdict: None,
        spectral_cutoff_hz: None,
        bit_depth_padded: None,
        effective_bit_depth: None,
        waveform: None,
        spectral_profile: None,
    }
}

/// The album part is worked out from the tracks' buckets only once
/// every track has a row for its current bytes; until then it is the
/// album tags. An unmeasurable track is left out of the album figure.
#[test]
fn the_album_figure_waits_for_every_track_and_leaves_out_the_unmeasurable() {
    let measured = Some(LoudnessOutcome::Measured);
    let waiting = [row("a", measured, -20.0, 0.5), row("b", None, 0.0, 0.0)];
    assert_eq!(
        levels_of("a", &waiting),
        Some(TrackLevels {
            track_gain_db: Some(2.0),
            track_peak: Some(0.5),
            album_gain_db: Some(-6.0),
            album_peak: Some(0.95),
            edges: None,
            loudness_source: Some(LoudnessSource::Measured),
            ..TrackLevels::default()
        })
    );
    assert_eq!(
        levels_of("b", &waiting),
        Some(TrackLevels {
            track_gain_db: Some(-7.0),
            track_peak: Some(0.9),
            album_gain_db: Some(-6.0),
            album_peak: Some(0.95),
            edges: None,
            loudness_source: Some(LoudnessSource::Tags),
            ..TrackLevels::default()
        })
    );

    let one_unmeasurable = [
        row("a", measured, -20.0, 0.5),
        row("b", Some(LoudnessOutcome::Unmeasurable), 0.0, 0.0),
    ];
    let levels = levels_of("a", &one_unmeasurable).expect("indexed");
    assert_eq!(
        (levels.album_gain_db, levels.album_peak),
        (Some(2.0), Some(0.5))
    );

    let both = [
        row("a", measured, -20.0, 0.5),
        row("b", measured, -14.0, 0.8),
    ];
    let levels = levels_of("a", &both).expect("indexed");
    let mean = (10f64.powf((-20.0 + 0.691) / 10.0) + 10f64.powf((-14.0 + 0.691) / 10.0)) / 2.0;
    let album = -18.0 - (-0.691 + 10.0 * mean.log10());
    assert_eq!(levels.album_gain_db, Some((album * 100.0).round() / 100.0));
    assert_eq!(levels.album_peak, Some(0.8));
    assert_eq!(levels_of("c", &both), None);
}

/// Version 2 loudness rows keep serving Smart Fade sound edges after
/// `MEASURE_VERSION` advances to 3, while forensics stay `None` until v3.
#[test]
fn edges_of_preserves_v2_rows_at_measure_version_3() {
    let mut v2 = row("v2", Some(LoudnessOutcome::Measured), -14.0, 0.9);
    v2.measure_version = Some(SOUND_EDGES_MIN_VERSION);
    v2.sound_start_ms = Some(500);
    v2.fade_start_ms = Some(195_000);
    v2.sound_end_ms = Some(200_000);

    let levels = levels_of("v2", &[v2]).expect("indexed");
    assert_eq!(
        levels.edges,
        Some(SoundEdges {
            sound_start_ms: 500,
            fade_start_ms: 195_000,
            sound_end_ms: 200_000,
        })
    );
    assert_eq!(levels.dr_score, None);
    assert_eq!(levels.loudness_source, Some(LoudnessSource::Measured));
}

/// Album DR is the exact mean of unrounded v3 track DR scores, and exposes min/max + PLR.
#[test]
fn album_dr_score_is_mean_of_v3_track_dr_scores() {
    let mut a = row("a", Some(LoudnessOutcome::Measured), -14.0, 0.9);
    a.dr_score = Some(10.4);
    a.lra_lu = Some(7.25);
    a.true_peak_dbtp = Some(-0.42);
    a.flac_md5_status = Some(FlacMd5Status::Pass);
    a.transcode_verdict = Some(TranscodeVerdict::Clean);
    a.spectral_cutoff_hz = Some(21_500);
    a.bit_depth_padded = Some(false);
    a.effective_bit_depth = Some(24);
    a.waveform = Some(vec![10, 20, 30]);

    let mut b = row("b", Some(LoudnessOutcome::Measured), -14.0, 0.9);
    b.dr_score = Some(12.6);

    let levels = levels_of("a", &[a, b]).expect("indexed");
    assert_eq!(levels.dr_score, Some(10.4));
    assert_eq!(levels.album_dr_score, Some(11.5));
    assert_eq!(levels.album_dr_min, Some(10.4));
    assert_eq!(levels.album_dr_max, Some(12.6));
    assert_eq!(levels.lra_lu, Some(7.25));
    assert_eq!(levels.true_peak_dbtp, Some(-0.42));
    // PLR computed on the fly from true_peak_dbtp (-0.42) - integrated_lufs (-14.0) = 13.58
    assert_eq!(levels.plr_db, Some(13.58));
    assert_eq!(levels.flac_md5_status, Some(FlacMd5Status::Pass));
    assert_eq!(levels.transcode_verdict, Some(TranscodeVerdict::Clean));
    assert_eq!(levels.spectral_cutoff_hz, Some(21_500));
    assert_eq!(levels.bit_depth_padded, Some(false));
    assert_eq!(levels.effective_bit_depth, Some(24));
    assert_eq!(levels.waveform_peaks, Some(vec![10, 20, 30]));
    assert_eq!(levels.waveform_rms, None);
}

/// `DUE_UNMEASURED` excludes v2 rows so sound analysis is never starved,
/// `DUE_UPGRADE` drives v2->v3 backfill via `idx_loudness_version_outcome`,
/// and a failed v3 measurement records `outcome = 'unmeasurable'` honestly
/// instead of hiding broken files at `measure_version = 3` with NULL fields.
#[test]
fn due_upgrade_seeks_v2_rows_and_keep_records_unmeasurable_on_v3_failure() {
    let dir = droppedneedle_kernel::test_support::ScratchDir::new("loudness-v3-sql")
        .expect("scratch dir");
    let path = dir.path().join("app.db");
    droppedneedle_kernel::test_support::template::copy_to(&path).expect("template db");
    let db = Db::open_for_tests(&path).expect("test db");
    db.write_blocking(Lane::Background, "test.seed_v2", |tx| {
        tx.execute_batch(
            "INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, album_artist_id, grouping_source, created_at, updated_at) \
             VALUES ('al1', 'r1', 'k1', 'Al', 'al', '00000000-0000-4000-8000-000000000002', 'automatic', 1, 1); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, album_title, album_title_folded, file_format, ingest_source, imported_at, membership_source) \
             VALUES ('t1', 'al1', 'r1', '/m/01.flac', '01.flac', 'h1', 1000, 100, 'rev1', 'T1', 't1', 'Al', 'al', 'flac', 'scan', 1, 'automatic'); \
             INSERT INTO library_loudness_measurements (local_track_id, stat_revision, outcome, peak, blocks, measured_at, sound_start_ms, fade_start_ms, sound_end_ms, measure_version) \
             VALUES ('t1', 'rev1', 'measured', 0.9, X'01', 1000, 100, 190000, 200000, 2);",
        )?;
        Ok::<_, DbError>(())
    })
    .expect("seed");

    let roots_json = r#"["r1"]"#;
    let (due_v3, due_unmeasured) = db
        .read_blocking("test.due_check", |conn| {
            let due_v3 = conn
                .prepare_cached(sql::DUE_UPGRADE.text())?
                .query_map(rusqlite::params![roots_json, 20i64, MEASURE_VERSION], |r| {
                    sql::DueTrack::read(r)
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let due_unmeasured = conn
                .prepare_cached(sql::DUE_UNMEASURED.text())?
                .query_map(rusqlite::params![roots_json, 20i64], sql::DueTrack::read)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, DbError>((due_v3, due_unmeasured))
        })
        .expect("query due");

    assert_eq!(due_v3.len(), 1, "v2 row is due for v3 backfill");
    assert!(
        due_unmeasured.is_empty(),
        "v2 row must NOT trigger files_due() and starve sound analysis"
    );

    let failed_v3 = Found {
        track_id: "t1".to_owned(),
        stat_revision: "rev1".to_owned(),
        outcome: LoudnessOutcome::Unmeasurable,
        peak: None,
        blocks: None,
        edges: None,
        forensics: None,
        plr_db: None,
        unmeasurable_reason: Some(UnmeasurableReason::Truncated),
        at_ms: 2000,
    };
    db.write_blocking(Lane::Background, "test.keep_fail", |tx| {
        let mut stmt = tx.prepare_cached(sql::KEEP.text())?;
        failed_v3.execute(&mut stmt)?;
        Ok::<_, DbError>(())
    })
    .expect("keep_fail succeeds without CHECK violation");

    let (outcome, ver, reason, peak): (String, i64, Option<String>, Option<f64>) = db
        .read_blocking("test.read_kept", |conn| {
            conn.query_row(
                "SELECT outcome, measure_version, unmeasurable_reason, peak FROM library_loudness_measurements WHERE local_track_id = 't1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(DbError::from)
        })
        .expect("read back");
    assert_eq!(outcome, "unmeasurable");
    assert_eq!(ver, MEASURE_VERSION);
    assert_eq!(reason.as_deref(), Some("truncated"));
    assert_eq!(peak, None);
}
