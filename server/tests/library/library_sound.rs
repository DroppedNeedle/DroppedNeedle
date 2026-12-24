//! Sound analysis against its reference, stage by stage.
//!
//! The reference is AudioMuse-AI's front end, written again from its
//! parameters in Python (librosa 1.0.0, `soxr_hq` from soxr 1.1.0, ONNX
//! Runtime 1.28.0 on our own model export) and run once on 2026-11-27; its
//! outputs are the files in `tests/fixtures/library/sound/`. The test tone is
//! the same formula on both sides ([`tone`]); the two FLAC fixtures are
//! generated tones (no recorded music), encoded with the image's ffmpeg
//! 9.0.2. Each bar is the one the port was first checked against, with what
//! it measured on 20 real files in brackets: log-mel within 1e-3 (9.5e-7); the network on fixed patches at
//! cosine above 0.9999 and within 1e-4 (0.9999999999993, 8.3e-6); the
//! resampler, at each rate's setting, a track vector at cosine above 0.999;
//! end to end above 0.995 (0.99917 at worst).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use droppedneedle_library::tags::TrackFile;
use droppedneedle_sound::front::{FrontError, MelStream, PATCH_LEN, Resample};
use droppedneedle_sound::{Analyser, Models, MusicnnEngine, analyse_file};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/library")
}

fn golden(name: &str) -> Vec<f32> {
    let bytes = std::fs::read(fixtures().join("sound").join(name)).expect("golden file");
    let (chunks, _) = bytes.as_chunks::<4>();
    chunks
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot: f64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| f64::from(*x) * f64::from(*y))
        .sum();
    let norm = |v: &[f32]| v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
    dot / (norm(a) * norm(b))
}

fn largest_difference(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f32::max)
}

/// Seven seconds of partials across the band, 7 to 8 kHz included where
/// the resampler's edge sits, and above it where the rate allows, each
/// slowly swelling. The reference computes the same sums in the same order.
fn tone(rate: u32) -> Vec<f32> {
    const PARTIALS: [f64; 18] = [
        110.0, 220.0, 330.0, 440.5, 554.37, 659.25, 987.77, 1318.5, 2093.0, 3520.0, 5274.0, 7040.0,
        7458.6, 7902.1, 9000.0, 12000.0, 18000.0, 31000.0,
    ];
    let rate_f = f64::from(rate);
    let samples = (rate_f * 7.0).round() as usize;
    (0..samples)
        .map(|at| {
            let t = at as f64 / rate_f;
            let mut sum = 0.0f64;
            for (k, f) in PARTIALS.iter().enumerate() {
                if *f >= rate_f / 2.0 {
                    continue;
                }
                let k = k as f64;
                let swell = 1.0 + 0.5 * (2.0 * std::f64::consts::PI * (0.5 + 0.37 * k) * t).sin();
                sum += (0.3 / (k + 1.0))
                    * swell
                    * (2.0 * std::f64::consts::PI * f * t + 0.1 * k).sin();
            }
            sum as f32
        })
        .collect()
}

fn sound_of(
    models: &Models,
    rate: u32,
    samples: &[f32],
) -> droppedneedle_library::sound::TrackSound {
    let mut analyser = Analyser::new(models, rate).expect("analyser");
    for block in samples.chunks(1152) {
        analyser.feed(block).expect("fed");
    }
    analyser.finish().expect("analysed")
}

/// The log-mel front end, fed a 16 kHz signal, gives the reference's patch.
#[test]
fn the_log_mel_patch_is_the_references() {
    let mut mel = MelStream::new();
    let mut first: Option<Vec<f32>> = None;
    mel.push(&tone(16_000), &mut |patch| {
        first.get_or_insert_with(|| patch.to_vec());
        true
    })
    .expect("framed");
    let ours = first.expect("a patch");
    let reference = golden("mel_patch.f32");
    assert_eq!(ours.len(), PATCH_LEN);
    let difference = largest_difference(&ours, &reference);
    assert!(
        difference < 1e-3,
        "largest log-mel difference {difference:e}"
    );
}

/// The embedding model, fed the reference's patch, gives the reference's
/// 200 values; the tag head on them gives its 50 scores.
#[test]
fn the_network_gives_the_references_outputs() {
    let models = Models::load().expect("models load");
    let patch = golden("mel_patch.f32");
    let values = models.embed(&patch).expect("embedded");
    let reference = golden("mel_patch_embedding.f32");
    let (similar, difference) = (
        cosine(&values, &reference),
        largest_difference(&values, &reference),
    );
    assert!(
        similar > 0.9999 && difference < 1e-4,
        "cosine {similar}, largest difference {difference:e}"
    );

    let tags: Vec<f32> = models
        .tag_logits(&reference)
        .expect("tagged")
        .iter()
        .map(|logit| (1.0 / (1.0 + (-f64::from(*logit)).exp())) as f32)
        .collect();
    let difference = largest_difference(&tags, &golden("mel_patch_tags.f32"));
    assert!(
        difference < 1e-4,
        "largest tag score difference {difference:e}"
    );
}

/// At each fitted rate, the resampler's setting brings the track vector to
/// the one `soxr_hq` gives. The tone is gentler than music: one 44.1 kHz
/// setting at every rate still reaches 0.99996 here (192 kHz), against
/// 0.9999995 with the fitted ones, so besides that 0.999 bar the tone is
/// held to 0.99999, which tells the two apart at 88.2, 96 and 192 kHz.
#[test]
fn each_rate_resamples_to_the_references_vector() {
    let models = Models::load().expect("models load");
    for rate in [44_100, 48_000, 88_200, 96_000, 192_000] {
        let sound = sound_of(&models, rate, &tone(rate));
        assert_eq!(sound.patches, 2, "{rate} Hz");
        let similar = cosine(&sound.vector, &golden(&format!("tone_{rate}.vec.f32")));
        assert!(similar > 0.99999, "{rate} Hz: cosine {similar}");
    }
}

/// From the file: decoded packet by packet, the channels averaged,
/// resampled, framed and run through the model, the vector and the tags
/// are the reference's.
#[test]
fn a_file_gives_the_references_vector_and_tags() {
    let models = Models::load().expect("models load");
    for name in ["sound_44k_stereo", "sound_96k_mono"] {
        let root = fixtures();
        let path = root.join(format!("{name}.flac"));
        let file = TrackFile::new(&root, &path);
        let sound = analyse_file(
            file,
            &models,
            Instant::now() + Duration::from_secs(60),
            &|| false,
        )
        .expect("analysed");
        assert_eq!(sound.patches, 1, "{name}");
        assert!(
            (sound.seconds - 4.2).abs() < 1e-6,
            "{name}: {} s",
            sound.seconds
        );
        let similar = cosine(&sound.vector, &golden(&format!("{name}.vec.f32")));
        assert!(similar > 0.995, "{name}: cosine {similar}");
        let tags: Vec<f32> = sound
            .tags
            .iter()
            .map(|byte| f32::from(*byte) / 255.0)
            .collect();
        let difference = largest_difference(&tags, &golden(&format!("{name}.tags.f32")));
        assert!(
            difference < 0.01,
            "{name}: largest tag difference {difference}"
        );
    }
}

/// An MP4 above 65,535 Hz can state a rate of 0 in its sample entry, whose
/// 16.16 field cannot hold the real one. The fixture is a generated 96 kHz
/// AAC tone with that field zeroed: decoding recovers its real rate so
/// analysis succeeds, while the resampler still refuses a 0 rate directly.
#[test]
fn a_high_rate_mp4_with_zero_header_rate_is_analysed_and_zero_rate_is_refused() {
    let models = Models::load().expect("models load");
    let root = fixtures();
    let path = root.join("sound/aac_96k_zero_rate.m4a");
    let sound = analyse_file(
        TrackFile::new(&root, &path),
        &models,
        Instant::now() + Duration::from_secs(60),
        &|| false,
    )
    .expect("96 kHz zero-rate MP4 analyses at its decoded rate");
    assert_eq!(sound.patches, 1);
    assert!(
        (sound.seconds - 4.0).abs() < 0.2,
        "unexpected duration: {} s",
        sound.seconds
    );
    assert!(matches!(Resample::new(0), Err(FrontError(_))));
}

/// When a sound pass finds no due tracks (`finish_pass`), it releases
/// the engine's resident ONNX models so idle installs do not keep them in RAM.
#[tokio::test]
async fn sweep_unloads_onnx_models_when_caught_up() {
    use droppedneedle_kernel::db::Db;
    use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
    use droppedneedle_library::sound::{PACE, Sweep};

    let dir = crate::common::ScratchDir::new("sound-unload-models");
    let db_path = dir.join("app.db");
    crate::common::migrated_db(&db_path);
    let db = Db::open_for_tests(&db_path).unwrap();
    let platform = crate::common::TestPlatform::on(&db, &dir).build().await;
    platform
        .settings
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: true,
            sound_analysis_paused: false,
        })
        .unwrap();
    let (library, _) = crate::common::library::library_at(&platform);
    let analysis = library.sound.clone();

    let mut sweep = Sweep::default();
    // Models already loaded by an earlier analysis batch.
    let mut engine = MusicnnEngine::from_models(Models::load().expect("models load"));
    assert!(engine.is_loaded());

    let report = analysis
        .pass(
            &mut sweep,
            &mut engine,
            &PACE,
            &|| false,
            &|| false,
            &|_| true,
        )
        .expect("empty pass succeeds");
    assert!(report.finished);
    assert!(
        !engine.is_loaded(),
        "models must be unloaded once caught up"
    );
}

/// The sound search index hydrates display metadata on demand, drops itself
/// once idle past its TTL, and transparently reloads on the next query.
#[test]
fn sound_index_evicts_after_idle_ttl_and_reloads_cleanly() {
    use std::time::{Duration, Instant};

    use droppedneedle_kernel::db::{Db, Lane};
    use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
    use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
    use droppedneedle_library::sound::ANALYSIS_VERSION;
    use droppedneedle_library::sound::search::SoundSearch;
    use droppedneedle_library::sound::{EMBEDDING, TAG_COUNT};

    let dir = crate::common::ScratchDir::new("sound-idle-evict");
    let db_path = dir.join("app.db");
    crate::common::migrated_db(&db_path);
    let db = Db::open_for_tests(&db_path).unwrap();
    let config =
        ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[9u8; 32]).unwrap()).expect("config");
    config
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: true,
            sound_analysis_paused: false,
        })
        .unwrap();
    db.write_blocking(Lane::Background, "seed.sound", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'ar1', 'automatic', 1, 1);
             INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
               VALUES ('tr1', 'al1', 'r1', 'a.flac', 'a.flac', 'h1', 10, 1, 'sr1', 'Song',
                       'song', 'Album', 'album', 'flac', 'scan', 1, 'automatic');",
        )?;
        let mut vec_bytes = Vec::with_capacity(EMBEDDING * 4);
        for i in 0..EMBEDDING {
            vec_bytes.extend_from_slice(&(if i == 0 { 1.0f32 } else { 0.0f32 }).to_le_bytes());
        }
        let tags = vec![10u8; TAG_COUNT];
        tx.execute(
            "INSERT INTO library_sound_analyses
             (local_track_id, analysis_version, stat_revision, model, outcome,
              vector, tags, analysed_seconds, analysed_at)
             VALUES ('tr1', ?1, 'sr1', 'musicnn', 'analysed', ?2, ?3, 10.0, 1)",
            rusqlite::params![ANALYSIS_VERSION, vec_bytes, tags],
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .unwrap();

    let search = SoundSearch::new(db, config.live());
    let first = search.index().unwrap().expect("loaded");
    assert_eq!(first.len(), 1);
    assert_eq!(search.loads(), 1);

    let displays = search
        .track_displays(
            &droppedneedle_auth::Principal::acting_for(
                "u1",
                droppedneedle_auth::Role::User,
                droppedneedle_auth::LibrarySetting::WHOLE,
                None,
            ),
            &["tr1".to_owned()],
        )
        .unwrap();
    assert_eq!(displays["tr1"].title, "Song");
    assert_eq!(displays["tr1"].album_id, "al1");

    let ttl = SoundSearch::idle_evict_ttl();
    let before = Instant::now() + ttl - Duration::from_secs(1);
    assert!(!search.evict_if_idle(before));
    assert!(search.is_loaded());

    let after = Instant::now() + ttl + Duration::from_secs(1);
    assert!(search.evict_if_idle(after));
    assert!(!search.is_loaded());

    let reloaded = search.index().unwrap().expect("reloaded");
    assert_eq!(reloaded.len(), 1);
    assert_eq!(search.loads(), 2);
}

/// Editing an already-analysed track on disk invalidates its row via `stat_revision`;
/// when it is later re-analysed in-place (`ON CONFLICT DO UPDATE`, preserving its old
/// `rowid <= prev_newest`) alongside a newly inserted track (`rowid > prev_newest`),
/// `SoundSearch::index()` must pick up BOTH tracks on the next read.
#[tokio::test]
async fn in_place_reanalysis_is_not_skipped_by_incremental_reload() {
    use std::time::{Duration, Instant};

    use droppedneedle_kernel::db::{Db, Lane};
    use droppedneedle_kernel::runtime_config::secret_sections::{LibraryRoot, TypedLibrary};
    use droppedneedle_kernel::runtime_config::sections::SoundAnalysisSettings;
    use droppedneedle_library::sound::{
        EMBEDDING, Pace, SoundEngine, Sweep, TAG_COUNT, TrackSound, Unanalysed,
    };
    use droppedneedle_library::tags::TrackFile;

    struct StubEngine {
        next_dim: std::cell::Cell<usize>,
    }

    impl SoundEngine for StubEngine {
        fn ensure_loaded(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn unload(&mut self) {}
        fn analyse_file(
            &self,
            _file: TrackFile<'_>,
            _deadline: Instant,
            _stop: &dyn Fn() -> bool,
        ) -> Result<TrackSound, Unanalysed> {
            let dim = self.next_dim.get() % EMBEDDING;
            self.next_dim.set(dim + 1);
            let mut vector = vec![0.0f32; EMBEDDING];
            vector[dim] = 1.0;
            Ok(TrackSound {
                vector,
                tags: vec![10u8; TAG_COUNT],
                patches: 1,
                seconds: 10.0,
            })
        }
    }

    let dir = crate::common::ScratchDir::new("sound-inplace-reload");
    let music_dir = dir.join("music");
    std::fs::create_dir_all(&music_dir).unwrap();
    let f1 = music_dir.join("a.flac");
    let f2 = music_dir.join("b.flac");
    std::fs::write(&f1, b"audio-v1").unwrap();
    let m1 = std::fs::metadata(&f1).unwrap();
    let mtime_ns = |m: &std::fs::Metadata| {
        use std::os::unix::fs::MetadataExt;
        m.mtime() * 1_000_000_000 + m.mtime_nsec()
    };

    let db_path = dir.join("app.db");
    crate::common::migrated_db(&db_path);
    let db = Db::open_for_tests(&db_path).unwrap();
    let platform = crate::common::TestPlatform::on(&db, &dir).build().await;
    platform
        .settings
        .save_secret_blocking(TypedLibrary {
            library_roots: vec![LibraryRoot {
                id: "r1".to_owned(),
                label: "Music".to_owned(),
                path: music_dir.to_string_lossy().into_owned(),
                ..LibraryRoot::default()
            }],
            ..TypedLibrary::default()
        })
        .unwrap();
    platform
        .settings
        .save_blocking(SoundAnalysisSettings {
            sound_analysis_enabled: true,
            sound_analysis_paused: false,
        })
        .unwrap();

    let f1_str = f1.to_string_lossy().into_owned();
    let f1_size = m1.len() as i64;
    let f1_mtime = mtime_ns(&m1);
    db.write_blocking(Lane::Foreground, "seed.tr1", |tx| {
        tx.execute_batch(
            "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, updated_at)
               VALUES ('ar1', 'Artist', 'artist', 'person', 1, 1);
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded,
               album_artist_id, grouping_source, created_at, updated_at)
               VALUES ('al1', 'r1', 'g1', 'Album', 'album', 'ar1', 'automatic', 1, 1);",
        )?;
        tx.execute(
            "INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
             VALUES ('tr1', 'al1', 'r1', ?1, 'a.flac', 'h1', ?2, ?3, 'sr1', 'Song 1',
                     'song 1', 'Album', 'album', 'flac', 'scan', 1, 'automatic')",
            rusqlite::params![f1_str, f1_size, f1_mtime],
        )?;
        tx.execute(
            "INSERT INTO library_loudness_measurements
               (local_track_id, stat_revision, outcome, measured_at)
             VALUES ('tr1', 'sr1', 'unmeasurable', 1)",
            [],
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .unwrap();

    let (library, _) = crate::common::library::library_at(&platform);
    let analysis = library.sound.clone();
    let mut sweep = Sweep::default();
    let mut engine = StubEngine {
        next_dim: std::cell::Cell::new(0),
    };
    let unpaced = Pace {
        min_rest: Duration::ZERO,
        rest_per_spent: 0.0,
    };

    // 1. Initial analysis of tr1 (gets rowid = 1).
    let report = analysis
        .pass(
            &mut sweep,
            &mut engine,
            &unpaced,
            &|| false,
            &|| false,
            &|_| true,
        )
        .expect("initial pass");
    assert_eq!(report.kept, 1, "{report:?}");
    let idx1 = analysis.search().index().unwrap().expect("idx1");
    assert_eq!(idx1.len(), 1);
    assert!(idx1.track("tr1").is_some());

    // 2. Edit tr1 on disk -> scan updates stat_revision to sr2 and bumps catalog_revision.
    //    Also add brand-new tr2 on disk.
    std::fs::write(&f1, b"audio-v2-edited").unwrap();
    std::fs::write(&f2, b"audio-tr2").unwrap();
    let m1_v2 = std::fs::metadata(&f1).unwrap();
    let m2 = std::fs::metadata(&f2).unwrap();
    let f2_str = f2.to_string_lossy().into_owned();
    db.write_blocking(Lane::Foreground, "edit.tr1.add.tr2", |tx| {
        tx.execute(
            "UPDATE local_tracks SET file_size_bytes = ?1, file_mtime_ns = ?2, stat_revision = 'sr2'
             WHERE id = 'tr1'",
            rusqlite::params![m1_v2.len() as i64, mtime_ns(&m1_v2)],
        )?;
        tx.execute(
            "UPDATE library_loudness_measurements SET stat_revision = 'sr2' WHERE local_track_id = 'tr1'",
            [],
        )?;
        tx.execute(
            "INSERT INTO local_tracks
               (id, local_album_id, root_id, file_path, relative_path, path_hash,
                file_size_bytes, file_mtime_ns, stat_revision, title, title_folded,
                album_title, album_title_folded, file_format, ingest_source, imported_at,
                membership_source)
             VALUES ('tr2', 'al1', 'r1', ?1, 'b.flac', 'h2', ?2, ?3, 'sr1', 'Song 2',
                     'song 2', 'Album', 'album', 'flac', 'scan', 2, 'automatic')",
            rusqlite::params![f2_str, m2.len() as i64, mtime_ns(&m2)],
        )?;
        tx.execute(
            "INSERT INTO library_loudness_measurements
               (local_track_id, stat_revision, outcome, measured_at)
             VALUES ('tr2', 'sr1', 'unmeasurable', 2)",
            [],
        )?;
        tx.execute(
            "INSERT INTO library_catalog_revision (singleton, value) VALUES (1, 1)
             ON CONFLICT (singleton) DO UPDATE SET value = value + 1",
            [],
        )?;
        Ok::<_, droppedneedle_kernel::db::DbError>(())
    })
    .unwrap();

    // Load index while tr1 is stale -> excludes tr1 (len == 0), newest_row == 1.
    let idx2 = analysis.search().index().unwrap().expect("idx2");
    assert_eq!(idx2.len(), 0);

    // 3. Re-analyse tr1 in-place (preserves rowid = 1!) AND insert tr2 (rowid = 2) in one pass.
    let report2 = analysis
        .pass(
            &mut sweep,
            &mut engine,
            &unpaced,
            &|| false,
            &|| false,
            &|_| true,
        )
        .expect("reanalysis pass");
    assert_eq!(report2.kept, 2, "{report2:?}");

    // 4. Next index read MUST include BOTH tr1 (re-analysed in-place) AND tr2!
    let idx3 = analysis.search().index().unwrap().expect("idx3");
    assert_eq!(
        idx3.len(),
        2,
        "must include both in-place re-analysed tr1 and new tr2"
    );
    assert!(
        idx3.track("tr1").is_some(),
        "in-place re-analysed tr1 must be present"
    );
    assert!(idx3.track("tr2").is_some(), "new tr2 must be present");
}
