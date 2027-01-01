//! End-to-end integration tests for Workstream B: opt-in landing forensics
//! (FLAC MD5 verification, fake-FLAC spectral cutoff consensus), dynamic-range
//! (DR) upgrade guard, held-queue forensic evidence & 1-click overrides, and
//! policy-gated anti-loop blocklisting.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::common::Probe as _;
use droppedneedle_acquire::db::AcquireDb;
use droppedneedle_acquire::downloads::SourceTag;
use droppedneedle_acquire::downloads::queue_rows::Viewer as HeldViewer;
use droppedneedle_acquire::downloads::sources::SourceHandle;
use droppedneedle_acquire::downloads::state::{AttemptState, TaskStatus};
use droppedneedle_acquire::downloads::store::{NewTask, RejectedCopiesFilter};
use droppedneedle_acquire::held::http::{HeldEntryResponse, HeldFileAction};
use droppedneedle_acquire::held::service::imports_in_bulk;
use droppedneedle_acquire::landing::library::LibraryLanding;
use droppedneedle_acquire::landing::ports::{
    ForensicConfinement, ImportFailure, ImportReceipt, ImportRequest, JournalReadError,
    LandingLibrary, OwnedTracks,
};
use droppedneedle_acquire::landing::specs::Disposition;
use droppedneedle_acquire::landing::{DownloadsFolder, Landed, LandingResult, Reported};
use droppedneedle_acquire::reason::Reason;
use droppedneedle_kernel::db::{DbError, Lane};
use droppedneedle_kernel::runtime_config::sections::{
    DownloadPolicy, ForensicGateMode, LibraryManagement,
};
use droppedneedle_kernel::runtime_config::{ConfigStore, Crypto};
use droppedneedle_library::identify::sources::{
    AcoustIdUnavailable, HeardAudio, ReleaseHit, SourceError,
};
use droppedneedle_library::loudness::{LoudnessError, MeasuredTrackSummary};
use droppedneedle_library::matching::{CreditedArtist, Release, ReleaseMedium, ReleaseTrack};
use droppedneedle_library::scan::EffectivePolicy;
use droppedneedle_library::tags::forensics::{LandingAnalysis, LandingAnalysisOptions};
use droppedneedle_library::tags::loudness::Unanalysed;
use droppedneedle_library::tags::save::TagEdit;
use droppedneedle_library::tags::{Fingerprint, TagField};
use droppedneedle_library::test_support::save_tags;
use droppedneedle_library::wiring::LibrarySetup;
use droppedneedle_providers::RequestPriority;
use futures_util::future::BoxFuture;

use crate::common::TestPlatform;
use crate::common::bundles::acquire_serving;
use crate::common::library::{FixedReleases, every_priority, library_at};

const RG_ID: &str = "7f0b7a1e-0000-4000-8000-000000000101";
const REL_ID: &str = "7f0b7a1e-0000-4000-8000-000000000102";

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/library")
        .join(name)
}

/// CRC-8 (polynomial 0x07) used by RFC 9639 FLAC frame headers.
fn flac_crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// CRC-16 (polynomial 0x8005) used by RFC 9639 FLAC frame footers.
fn flac_crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in bytes {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// Encode a FLAC frame number using RFC 9639's UTF-8-like variable-length coding.
fn push_flac_utf8(out: &mut Vec<u8>, value: u32) {
    if value < 0x80 {
        out.push(value as u8);
    } else if value < 0x800 {
        out.push(0xC0 | ((value >> 6) as u8));
        out.push(0x80 | ((value & 0x3F) as u8));
    } else {
        out.push(0xE0 | ((value >> 12) as u8));
        out.push(0x80 | (((value >> 6) & 0x3F) as u8));
        out.push(0x80 | ((value & 0x3F) as u8));
    }
}

/// Build an RFC 9639-compliant 44.1 kHz stereo 16-bit FLAC file using verbatim
/// subframes so both `lofty` (`save_tags`) and `symphonia` handle it natively.
fn build_flac_44100_stereo_i16(interleaved: &[i16]) -> Vec<u8> {
    assert_eq!(interleaved.len() % 2, 0);
    let total_frames = (interleaved.len() / 2) as u64;
    const BLOCK_SIZE: usize = 4096;

    let mut out = Vec::with_capacity(42 + interleaved.len() * 2 + 1024);
    out.extend_from_slice(b"fLaC");
    // Last metadata block (0x80) | STREAMINFO (0), length 34 bytes.
    out.extend_from_slice(&[0x80, 0x00, 0x00, 34]);
    out.extend_from_slice(&(BLOCK_SIZE as u16).to_be_bytes());
    out.extend_from_slice(&(BLOCK_SIZE as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    // Pack: 20-bit sr (44100) | 3-bit (ch-1=1) | 5-bit (bps-1=15) | 36-bit total_frames
    let packed: u64 =
        (44_100u64 << 44) | (1u64 << 41) | (15u64 << 36) | (total_frames & 0xF_FFFF_FFFF);
    out.extend_from_slice(&packed.to_be_bytes());
    // Unset MD5 (16 zero bytes) - MD5 fail tests use `management_full.flac`.
    out.extend_from_slice(&[0u8; 16]);

    let mut frame_idx = 0u32;
    let mut offset = 0usize;
    let total = interleaved.len() / 2;
    while offset < total {
        let count = (total - offset).min(BLOCK_SIZE);
        let frame_start = out.len();
        out.push(0xFF);
        out.push(0xF8);
        // Block size code (0xC = 4096, 0x7 = 16-bit (n-1)) | sr code (0x9 = 44.1 kHz).
        let bs_code: u8 = if count == BLOCK_SIZE { 0xC0 } else { 0x70 };
        out.push(bs_code | 0x09);
        // Channel assignment (0x10 = stereo independent) | bps (0x08 = 16-bit) | 0.
        out.push(0x10 | 0x08);
        push_flac_utf8(&mut out, frame_idx);
        if count != BLOCK_SIZE {
            out.extend_from_slice(&((count - 1) as u16).to_be_bytes());
        }
        let crc8 = flac_crc8(&out[frame_start..]);
        out.push(crc8);

        for ch in 0..2 {
            // Subframe header: 0 pad | 000001 VERBATIM | 0 no wasted bits.
            out.push(0x02);
            for i in 0..count {
                let sample = interleaved[(offset + i) * 2 + ch];
                out.extend_from_slice(&sample.to_be_bytes());
            }
        }
        let crc16 = flac_crc16(&out[frame_start..]);
        out.extend_from_slice(&crc16.to_be_bytes());

        offset += count;
        frame_idx += 1;
    }
    out
}

/// Write a real dynamic (~DR14) 10-second 44.1 kHz stereo FLAC: sharp peaks
/// surrounded by quiet body so Pleasurize/TT DR14 measures well above DR10.
/// `peak_amp` lets distinct pressings carry unique bytes/hashes.
fn write_dynamic_flac_with_amp(path: &Path, peak_amp: f32) {
    let sr = 44_100usize;
    let secs = 10usize;
    let total_frames = sr * secs;
    let mut pcm = Vec::with_capacity(total_frames * 2);
    for frame in 0..total_frames {
        let phase = (frame % 441) as f32 / 441.0;
        let in_burst = (frame % (sr / 2)) < 441;
        let amp = if in_burst { peak_amp } else { 0.05 };
        let val = ((phase * std::f32::consts::TAU).sin() * amp * 32_767.0) as i16;
        pcm.push(val);
        pcm.push(val);
    }
    std::fs::write(path, build_flac_44100_stereo_i16(&pcm)).expect("write dynamic flac");
}

fn write_dynamic_flac(path: &Path) {
    write_dynamic_flac_with_amp(path, 0.90);
}

/// Write a brickwalled (~DR0-DR1) 10-second 44.1 kHz stereo FLAC: constant
/// full-scale square wave with minimal crest factor.
fn write_brickwalled_flac(path: &Path) {
    let sr = 44_100usize;
    let secs = 10usize;
    let total_frames = sr * secs;
    let mut pcm = Vec::with_capacity(total_frames * 2);
    for frame in 0..total_frames {
        let val = if (frame / 50) % 2 == 0 {
            30_000i16
        } else {
            -30_000i16
        };
        pcm.push(val);
        pcm.push(val);
    }
    std::fs::write(path, build_flac_44100_stereo_i16(&pcm)).expect("write brickwalled flac");
}

/// Write a real 12-second 44.1 kHz stereo FLAC whose spectrum is broadband
/// noise brickwall-lowpassed at 16.0 kHz (127-tap Blackman-windowed sinc FIR),
/// matching a 128 kbps MP3-to-FLAC transcode detected by `SpectralSink`.
fn write_fake_lossless_16k_flac(path: &Path) {
    let sr = 44_100usize;
    let secs = 12usize;
    let total_frames = sr * secs;
    // 127-tap Blackman-windowed sinc lowpass at fc = 15,750 Hz (~75 dB stopband).
    const TAPS: usize = 127;
    const HALF: usize = TAPS / 2;
    let fc = 15_750.0 / sr as f64;
    let mut kernel = [0.0f64; TAPS];
    let mut sum = 0.0f64;
    for (i, coeff) in kernel.iter_mut().enumerate() {
        let n = i as f64 - HALF as f64;
        let sinc = if n == 0.0 {
            2.0 * fc
        } else {
            (std::f64::consts::TAU * fc * n).sin() / (std::f64::consts::PI * n)
        };
        let x = std::f64::consts::TAU * i as f64 / (TAPS - 1) as f64;
        let w = 0.42 - 0.5 * x.cos() + 0.08 * (2.0 * x).cos();
        *coeff = sinc * w;
        sum += *coeff;
    }
    for coeff in &mut kernel {
        *coeff /= sum;
    }

    // Deterministic xorshift64* white noise.
    let mut rng = 0x9E37_79B9_7F4A_7C15u64;
    let mut noise = Vec::with_capacity(total_frames + TAPS);
    for _ in 0..(total_frames + TAPS) {
        rng ^= rng >> 12;
        rng ^= rng << 25;
        rng ^= rng >> 27;
        let u = ((rng.wrapping_mul(0x2545_F491_4F6C_DD1D)) >> 40) as f64 / ((1u32 << 24) as f64);
        noise.push((u * 2.0 - 1.0) * 0.45);
    }

    let mut pcm = Vec::with_capacity(total_frames * 2);
    for i in 0..total_frames {
        let mut acc = 0.0f64;
        for (k, &h) in kernel.iter().enumerate() {
            acc += noise[i + k] * h;
        }
        let q = (acc.clamp(-0.98, 0.98) * 32_767.0) as i16;
        pcm.push(q);
        pcm.push(q);
    }
    std::fs::write(path, build_flac_44100_stereo_i16(&pcm)).expect("write fake lossless flac");
}

#[allow(clippy::too_many_arguments)]
fn tag_track(
    path: &Path,
    artist: &str,
    album: &str,
    title: &str,
    track_number: u32,
    track_total: u32,
    rec_mbid: &str,
    rt_mbid: &str,
) {
    let set = |field: TagField, val: String| TagEdit::new(field, vec![val]);
    let edits = vec![
        set(TagField::Artist, artist.to_owned()),
        set(TagField::AlbumArtist, artist.to_owned()),
        set(TagField::Album, album.to_owned()),
        set(TagField::Title, title.to_owned()),
        set(TagField::TrackNumber, track_number.to_string()),
        set(TagField::TrackTotal, track_total.to_string()),
        set(TagField::DiscNumber, "1".to_owned()),
        set(TagField::DiscTotal, "1".to_owned()),
        set(TagField::MusicBrainzReleaseGroupId, RG_ID.to_owned()),
        set(TagField::MusicBrainzReleaseId, REL_ID.to_owned()),
        set(TagField::MusicBrainzRecordingId, rec_mbid.to_owned()),
        set(TagField::MusicBrainzReleaseTrackId, rt_mbid.to_owned()),
    ];
    save_tags(path, &edits).expect("save tags");
}

fn build_release(track_count: usize, duration_ms: u64) -> Release {
    let artist = CreditedArtist {
        id: "7f0b7a1e-0000-4000-8000-000000000099".to_owned(),
        name: "Test Artist".to_owned(),
        sort_name: Some("Test Artist".to_owned()),
        join: String::new(),
        disambiguation: None,
    };
    let tracks = (1..=track_count)
        .map(|i| ReleaseTrack {
            id: format!("7f0b7a1e-0000-4000-8000-0000000010{i:02}"),
            recording_id: format!("7f0b7a1e-0000-4000-8000-0000000020{i:02}"),
            title: format!("Track {i}"),
            position: i as u32,
            absolute_position: i as u32,
            disc: 1,
            length_ms: Some(duration_ms),
            artists: vec![artist.clone()],
            genres: Vec::new(),
            isrcs: Vec::new(),
        })
        .collect();
    Release {
        id: REL_ID.to_owned(),
        release_group_id: RG_ID.to_owned(),
        title: "Forensics Album".to_owned(),
        artists: vec![artist],
        status: Some("Official".to_owned()),
        media: vec![ReleaseMedium {
            position: 1,
            format: Some("Digital Media".to_owned()),
            title: None,
            track_count: track_count as u32,
        }],
        tracks,
        ..Release::default()
    }
}

struct ForensicsRig {
    db: AcquireDb,
    dir: PathBuf,
    platform: droppedneedle_kernel::platform::Platform,
    library: LibrarySetup,
    acquire: droppedneedle_acquire::AcquireSetup,
    plugin: crate::common::acquire::FixedPlugin,
    downloads: PathBuf,
}

impl ForensicsRig {
    async fn new(release: Release) -> Self {
        Self::new_with_wrapper(release, |inner| inner).await
    }

    async fn new_with_wrapper(
        release: Release,
        wrap: impl FnOnce(Arc<LibraryLanding>) -> Arc<dyn LandingLibrary>,
    ) -> Self {
        let db = AcquireDb::scratch().expect("scratch db");
        let dir = db.path().parent().expect("scratch dir").to_path_buf();
        db.add_user("u-ada", "Ada", "admin").await.expect("user");
        let config = Arc::new(
            ConfigStore::scratch(&dir, Crypto::from_key_bytes(&[17u8; 32]).expect("key"))
                .expect("config"),
        );
        let platform = TestPlatform::on(db.db(), &dir)
            .settings(config)
            .build()
            .await;
        let (library, _) = library_at(&platform);
        let music = dir.join("music");
        let downloads = dir.join("downloads");
        let recycle_bin = dir.join("recycle");
        std::fs::create_dir_all(&music).expect("music");
        std::fs::create_dir_all(&downloads).expect("downloads");
        std::fs::create_dir_all(&recycle_bin).expect("recycle");
        library
            .scans
            .add_root(
                Some("music".to_owned()),
                music.to_string_lossy().into_owned(),
                EffectivePolicy::Automatic,
            )
            .expect("add root");
        platform
            .settings
            .save_blocking(LibraryManagement {
                recycle_bin_path: recycle_bin.to_string_lossy().into_owned(),
                ..LibraryManagement::default()
            })
            .expect("save recycle bin");
        let landing = wrap(Arc::new(LibraryLanding::new(
            &library,
            every_priority(Arc::new(FixedReleases(vec![release]))),
        )));
        let (acquire, plugin) = acquire_serving(&platform, &library, landing);
        Self {
            db,
            dir,
            platform,
            library,
            acquire,
            plugin,
            downloads,
        }
    }

    fn save_download_policy(&self, mut policy: DownloadPolicy) {
        policy.search_review = "off".to_owned();
        self.platform
            .settings
            .save_blocking(policy)
            .expect("save download policy");
    }

    async fn create_task(
        &self,
        task_id: &str,
        origin: &str,
        attempt_id: Option<(&str, &str)>,
    ) -> droppedneedle_acquire::downloads::store::TaskRow {
        let id = task_id.to_owned();
        let origin_s = origin.to_owned();
        let attempt = attempt_id.map(|(a, h)| (a.to_owned(), h.to_owned()));
        self.acquire
            .journal
            .run("test.create_task", move |store| {
                store.insert_task(
                    &NewTask {
                        id: id.clone(),
                        user_id: "u-ada".to_owned(),
                        artist_name: "Test Artist".to_owned(),
                        album_title: "Forensics Album".to_owned(),
                        release_group_mbid: RG_ID.to_owned(),
                        origin: origin_s,
                        retry_count: 0,
                    },
                    1_700_000_000.0,
                )?;
                if let Some((att_id, handle_json)) = attempt {
                    store.insert_attempt(
                        &att_id,
                        &id,
                        "soulseek",
                        0,
                        &format!("job-{att_id}"),
                        &handle_json,
                        AttemptState::InUse,
                        1_700_000_000.0,
                    )?;
                }
                Ok(store.get_task(&id)?.expect("task exists"))
            })
            .await
            .expect("task created")
    }

    fn landed(&self, files: Vec<PathBuf>) -> Landed {
        Landed {
            mounts: vec![DownloadsFolder::new(self.downloads.clone())],
            files: files.into_iter().map(Reported::path).collect(),
        }
    }

    fn owned_tracks(&self) -> Vec<(String, String)> {
        self.db
            .db()
            .read_blocking("test.owned_tracks", |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, file_path FROM local_tracks \
                     WHERE availability = 'indexed' ORDER BY track_number",
                )?;
                let rows = stmt
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, DbError>(rows)
            })
            .expect("owned tracks")
    }

    fn stamp_v3_dr(&self, track_id: &str, outcome: &str, dr_score: Option<f64>) {
        let id = track_id.to_owned();
        let out = outcome.to_owned();
        self.db
            .db()
            .write_blocking(Lane::Background, "test.stamp_v3_dr", move |tx| {
                let stat_rev: String = tx.query_row(
                    "SELECT stat_revision FROM local_tracks WHERE id = ?1",
                    [&id],
                    |row| row.get(0),
                )?;
                let (peak, blocks): (Option<f64>, Option<Vec<u8>>) = if out == "measured" {
                    (Some(0.85), Some(vec![0u8; 8]))
                } else {
                    (None, None)
                };
                tx.execute(
                    "INSERT OR REPLACE INTO library_loudness_measurements \
                     (local_track_id, stat_revision, outcome, peak, blocks, measure_version, \
                      measured_at, dr_score, unmeasurable_reason) \
                     VALUES (?1, ?2, ?3, ?4, ?5, 3, 1700000000000, ?6, ?7)",
                    rusqlite::params![
                        id,
                        stat_rev,
                        out,
                        peak,
                        blocks,
                        dr_score,
                        (out == "unmeasurable").then_some("undecodable"),
                    ],
                )?;
                Ok::<_, DbError>(())
            })
            .expect("stamp v3 dr");
    }

    fn held_file_count(&self) -> i64 {
        self.db
            .db()
            .read_blocking("test.held_count", |conn| {
                Ok::<_, DbError>(conn.query_row(
                    "SELECT COUNT(*) FROM acquire_held_files",
                    [],
                    |row| row.get(0),
                )?)
            })
            .expect("count held files")
    }
}

fn plant_flac_copy(dir: &Path, name: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("dir");
    let path = dir.join(name);
    std::fs::copy(fixture("management_full.flac"), &path).expect("copy flac");
    path
}

fn corrupt_flac_streaminfo_md5(path: &Path) {
    let mut raw = std::fs::read(path).expect("read flac");
    assert_eq!(&raw[..4], b"fLaC");
    raw[26] ^= 0xFF;
    std::fs::write(path, raw).expect("write corrupt flac");
}

fn sample_soulseek_handle(username: &str, dir: &str) -> String {
    serde_json::to_string(&SourceHandle {
        username: username.to_owned(),
        filenames: vec![
            format!("{dir}\\01 - Track 1.flac"),
            format!("{dir}\\02 - Track 2.flac"),
        ],
        release_identity: format!("slsk:{username}:{dir}"),
        ..SourceHandle::new(SourceTag::Soulseek)
    })
    .expect("serialize handle")
}

/// 1. With all 3 forensic controls Off (the default), landing behavior is
///    completely unchanged even for a corrupt-MD5 FLAC.
#[tokio::test]
async fn all_toggles_off_preserves_existing_landing_behavior() {
    let release = build_release(1, 500);
    let rig = ForensicsRig::new(release.clone()).await;

    let dl = rig.downloads.join("batch-off");
    let f1 = plant_flac_copy(&dl, "01 - Track 1.flac");
    tag_track(
        &f1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    corrupt_flac_streaminfo_md5(&f1);

    let task = rig.create_task("t-off-1", "user", None).await;
    let report = rig
        .acquire
        .landing
        .land(&task, None, rig.landed(vec![f1]), false)
        .await;
    assert!(
        matches!(report.result, LandingResult::Imported { complete: true }),
        "default Off policy must import normally, got {report:?}"
    );
    assert_eq!(rig.held_file_count(), 0);
}

/// 2. Corrupt FLAC MD5 in Hold mode holds the whole album atomically with
///    typed `forensic_md5_mismatch` evidence, offers per-file Import (never
///    bulk), imports cleanly via 1-click override (`PersonChoseFile`), and
///    permanently rejects without holding files in Reject mode.
#[tokio::test]
async fn flac_md5_hold_and_reject_modes_and_override() {
    let release = build_release(2, 500);
    let rig = ForensicsRig::new(release.clone()).await;

    rig.save_download_policy(DownloadPolicy {
        flac_md5_check: ForensicGateMode::Hold,
        ..DownloadPolicy::default()
    });
    let dl_hold = rig.downloads.join("md5-hold");
    let f1 = plant_flac_copy(&dl_hold, "01 - Track 1.flac");
    let f2 = plant_flac_copy(&dl_hold, "02 - Track 2.flac");
    tag_track(
        &f1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        2,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    tag_track(
        &f2,
        "Test Artist",
        "Forensics Album",
        "Track 2",
        2,
        2,
        &release.tracks[1].recording_id,
        &release.tracks[1].id,
    );
    // Flip MD5 only on track 1 so track 2 stays intact.
    corrupt_flac_streaminfo_md5(&f1);

    let task_hold = rig.create_task("t-md5-hold", "user", None).await;
    let report = rig
        .acquire
        .landing
        .land(
            &task_hold,
            None,
            rig.landed(vec![f1.clone(), f2.clone()]),
            false,
        )
        .await;
    assert!(
        matches!(
            report.result,
            LandingResult::Held {
                code: Reason::Corrupt,
                ..
            }
        ),
        "expected Corrupt hold, got {report:?}"
    );
    assert_eq!(report.files_imported, 0, "whole-album atomic hold");
    assert_eq!(report.files_held, 2);

    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let entries = rig
        .acquire
        .held
        .list(&viewer, None, Some("t-md5-hold".to_owned()), false)
        .await
        .expect("list held");
    assert_eq!(entries.len(), 1);
    let entry = entries[0].clone();
    assert_eq!(entry.files.len(), 2);
    assert_eq!(entry.files[0].forensics.md5_mismatch, Some(true));
    assert_eq!(entry.files[1].forensics.md5_mismatch, Some(false));
    assert!(
        entry.files.iter().all(|f| !imports_in_bulk(&entry, f)),
        "Corrupt files must never import in bulk"
    );
    let resp = HeldEntryResponse::from(entry.clone());
    assert_eq!(resp.files[0].forensic_md5_mismatch, Some(true));
    assert_eq!(resp.files[1].forensic_md5_mismatch, Some(false));
    assert!(resp.files[0].actions.contains(&HeldFileAction::Import));

    // Per-file 1-click override (`PersonChoseFile`) bypasses MD5 check.
    let acted = rig
        .acquire
        .held
        .import(&viewer, entry.id, None, "u-ada")
        .await
        .expect("override import succeeds");
    assert_eq!(acted.imported, 2);

    // Reject mode on fresh rig: permanent rejection with quarantine: None (policy-gated), zero held files.
    let rig2 = ForensicsRig::new(release.clone()).await;
    rig2.save_download_policy(DownloadPolicy {
        flac_md5_check: ForensicGateMode::Reject,
        ..DownloadPolicy::default()
    });
    let dl2 = rig2.downloads.join("md5-rej");
    std::fs::create_dir_all(&dl2).expect("dl2");
    let p1 = dl2.join("01 - Track 1.flac");
    let p2 = dl2.join("02 - Track 2.flac");
    std::fs::copy(&f1, &p1).expect("copy");
    std::fs::copy(&f2, &p2).expect("copy");
    let task_rej = rig2.create_task("t-md5-rej", "user", None).await;
    let report_rej = rig2
        .acquire
        .landing
        .land(&task_rej, None, rig2.landed(vec![p1, p2]), false)
        .await;
    match report_rej.result {
        LandingResult::Rejected(rej) => {
            assert_eq!(rej.code, Reason::Corrupt);
            assert_eq!(rej.disposition, Disposition::Permanent);
            assert_eq!(rej.quarantine, None);
        }
        other => panic!("expected permanent Corrupt rejection, got {other:?}"),
    }
    assert_eq!(rig2.held_file_count(), 0);
}

/// 3. Fake-FLAC spectral cutoff consensus: Hold mode stores `forensic_cutoff_hz`
///    & `forensic_confidence` and allows per-file override; Reject mode rejects
///    permanently and enters the policy-gated `read_automatic_blocklist` (and
///    unblocks immediately when the policy toggle is turned Off).
#[tokio::test]
async fn fake_flac_spectral_hold_reject_and_policy_blocklist() {
    let release = build_release(2, 12_000);
    let rig = ForensicsRig::new(release.clone()).await;

    let dl = rig.downloads.join("fake-lossless");
    std::fs::create_dir_all(&dl).expect("dl");
    let f1 = dl.join("01 - Track 1.flac");
    let f2 = dl.join("02 - Track 2.flac");
    write_fake_lossless_16k_flac(&f1);
    write_fake_lossless_16k_flac(&f2);
    tag_track(
        &f1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        2,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    tag_track(
        &f2,
        "Test Artist",
        "Forensics Album",
        "Track 2",
        2,
        2,
        &release.tracks[1].recording_id,
        &release.tracks[1].id,
    );

    // Hold mode.
    rig.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Hold,
        ..DownloadPolicy::default()
    });
    let task_hold = rig.create_task("t-fake-hold", "user", None).await;
    let report = rig
        .acquire
        .landing
        .land(
            &task_hold,
            None,
            rig.landed(vec![f1.clone(), f2.clone()]),
            false,
        )
        .await;
    assert!(
        matches!(
            report.result,
            LandingResult::Held {
                code: Reason::SuspectTranscode,
                ..
            }
        ),
        "expected SuspectTranscode hold, got {report:?}"
    );
    assert_eq!(report.files_imported, 0);
    assert_eq!(report.files_held, 2);

    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let entries = rig
        .acquire
        .held
        .list(&viewer, None, Some("t-fake-hold".to_owned()), false)
        .await
        .expect("list held");
    let entry = entries[0].clone();
    assert!(entry.files.iter().all(|f| {
        f.forensics
            .cutoff_hz
            .is_some_and(|hz| (14_500..=18_000).contains(&hz))
    }));
    assert!(
        entry
            .files
            .iter()
            .all(|f| f.forensics.confidence.is_some_and(|c| c > 0.5))
    );
    assert!(entry.files.iter().all(|f| !imports_in_bulk(&entry, f)));
    let resp = HeldEntryResponse::from(entry.clone());
    assert!(resp.files[0].actions.contains(&HeldFileAction::Import));

    // Reject mode + policy-gated automatic blocklist.
    let rig_rej = ForensicsRig::new(release.clone()).await;
    rig_rej.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Reject,
        ..DownloadPolicy::default()
    });
    let dl_rej = rig_rej.downloads.join("fake-rej");
    std::fs::create_dir_all(&dl_rej).expect("dl_rej");
    let r1 = dl_rej.join("01 - Track 1.flac");
    let r2 = dl_rej.join("02 - Track 2.flac");
    std::fs::copy(&f1, &r1).expect("copy");
    std::fs::copy(&f2, &r2).expect("copy");
    let handle_json = sample_soulseek_handle("peer-fake", "FakeAlbum");
    let task_rej = rig_rej
        .create_task("t-fake-rej", "user", Some(("att-fake-1", &handle_json)))
        .await;
    let report_rej = rig_rej
        .acquire
        .landing
        .land(
            &task_rej,
            Some("att-fake-1"),
            rig_rej.landed(vec![r1, r2]),
            false,
        )
        .await;
    match report_rej.result {
        LandingResult::Rejected(rej) => {
            assert_eq!(rej.code, Reason::SuspectTranscode);
            assert_eq!(rej.disposition, Disposition::Permanent);
            assert_eq!(rej.quarantine, None);
        }
        other => panic!("expected permanent SuspectTranscode rejection, got {other:?}"),
    }
    assert_eq!(rig_rej.held_file_count(), 0);

    // Blocklisted while toggle is active, unblocked immediately when turned Off.
    let bl_on = rig_rej
        .acquire
        .journal
        .read_automatic_blocklist(&task_rej, &SourceTag::Soulseek, 1_700_000_100.0)
        .await
        .expect("blocklist");
    assert!(
        bl_on.blocks_file("peer-fake", "FakeAlbum\\01 - Track 1.flac"),
        "rejected fake-FLAC copy must enter automatic blocklist while policy is active"
    );

    rig_rej.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Off,
        ..DownloadPolicy::default()
    });
    let bl_off = rig_rej
        .acquire
        .journal
        .read_automatic_blocklist(&task_rej, &SourceTag::Soulseek, 1_700_000_100.0)
        .await
        .expect("blocklist off");
    assert!(
        !bl_off.blocks_file("peer-fake", "FakeAlbum\\01 - Track 1.flac"),
        "turning lossless_transcode_check Off must immediately unblock previously rejected copies"
    );

    // Per-file override on the held entry imports cleanly.
    let acted = rig
        .acquire
        .held
        .import(&viewer, entry.id, None, "u-ada")
        .await
        .expect("override import");
    assert_eq!(acted.imported, 2);
}

/// 4. DR upgrade guard: cached DR, on-the-fly disk measurement, 30% backstop
///    album atomicity, fail-closed on missing/offline owned file, and allow
///    upgrade over an unmeasurable owned file.
#[tokio::test]
async fn dr_upgrade_guard_cached_on_the_fly_atomic_offline_and_corrupt() {
    let release = build_release(3, 10_000);
    let rig = ForensicsRig::new(release.clone()).await;

    // Seed the library with 3 real 10s dynamic FLACs via a normal landing (policy Off).
    let seed_dl = rig.downloads.join("seed-owned");
    std::fs::create_dir_all(&seed_dl).expect("seed_dl");
    let mut seed_files = Vec::new();
    for (i, track) in release.tracks.iter().enumerate() {
        let p = seed_dl.join(format!("{:02} - Track {}.flac", i + 1, i + 1));
        write_dynamic_flac(&p);
        tag_track(
            &p,
            "Test Artist",
            "Forensics Album",
            &track.title,
            track.position,
            3,
            &track.recording_id,
            &track.id,
        );
        seed_files.push(p);
    }
    let seed_task = rig.create_task("t-seed", "user", None).await;
    let seed_report = rig
        .acquire
        .landing
        .land(&seed_task, None, rig.landed(seed_files), false)
        .await;
    assert!(matches!(
        seed_report.result,
        LandingResult::Imported { complete: true }
    ));

    let owned = rig.owned_tracks();
    assert_eq!(owned.len(), 3);
    // Mark owned tracks as lossy `mp3` 320 kbps in DB so incoming lossless FLACs
    // qualify as strict quality upgrades while real dynamic FLAC PCM stays on disk
    // for on-the-fly `Loudness::measure_and_keep_track`.
    rig.db
        .db()
        .write_blocking(Lane::Background, "test.set_owned_mp3", |tx| {
            tx.execute(
                "UPDATE local_tracks SET file_format = 'mp3', bit_rate = 320, bit_depth = NULL",
                [],
            )?;
            Ok::<_, DbError>(())
        })
        .expect("set owned mp3 tier");

    // Prepare incoming 3-track lossless album: Track 1 brickwalled (DR0-1),
    // Tracks 2 & 3 dynamic (DR14) -> 1 of 3 tracks drops by >= 3 DR (33.3% >= 30% backstop!).
    let dl = rig.downloads.join("dr-upgrade");
    std::fs::create_dir_all(&dl).expect("dl");
    let in1 = dl.join("01 - Track 1.flac");
    let in2 = dl.join("02 - Track 2.flac");
    let in3 = dl.join("03 - Track 3.flac");
    write_brickwalled_flac(&in1);
    write_dynamic_flac_with_amp(&in2, 0.87);
    write_dynamic_flac_with_amp(&in3, 0.87);
    for (p, track) in [
        (&in1, &release.tracks[0]),
        (&in2, &release.tracks[1]),
        (&in3, &release.tracks[2]),
    ] {
        tag_track(
            p,
            "Test Artist",
            "Forensics Album",
            &track.title,
            track.position,
            3,
            &track.recording_id,
            &track.id,
        );
    }

    // Case A+B+C: Uncached owned tracks measured ON THE FLY + 30% backstop -> whole 3-track Hold!
    rig.save_download_policy(DownloadPolicy {
        protect_dynamic_range: ForensicGateMode::Hold,
        dynamic_range_drop_threshold: 3,
        ..DownloadPolicy::default()
    });
    let task_hold = rig.create_task("t-dr-hold", "upgrade", None).await;
    let report = rig
        .acquire
        .landing
        .land(
            &task_hold,
            None,
            rig.landed(vec![in1.clone(), in2.clone(), in3.clone()]),
            false,
        )
        .await;
    assert!(
        matches!(
            report.result,
            LandingResult::Held {
                code: Reason::LowerDynamicRange,
                ..
            }
        ),
        "expected LowerDynamicRange hold via on-the-fly measurement + 30% backstop, got {report:?}"
    );
    assert_eq!(report.files_imported, 0, "whole-album atomic hold");
    assert_eq!(report.files_held, 3);

    // Verify on-the-fly measurement persisted v3 rows into library_loudness_measurements!
    let persisted: i64 = rig
        .db
        .db()
        .read_blocking("test.count_v3", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT COUNT(*) FROM library_loudness_measurements \
                 WHERE measure_version >= 3 AND dr_score IS NOT NULL",
                [],
                |row| row.get(0),
            )?)
        })
        .expect("count v3");
    assert_eq!(persisted, 3, "on-the-fly DR guard must persist v3 rows");

    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let entries = rig
        .acquire
        .held
        .list(&viewer, None, Some("t-dr-hold".to_owned()), false)
        .await
        .expect("list held");
    let entry = entries[0].clone();
    assert!(entry.files[0].forensics.dr_score.is_some_and(|dr| dr < 3.0));
    assert!(
        entry.files[0]
            .forensics
            .existing_dr_score
            .is_some_and(|dr| dr > 10.0)
    );
    let resp = HeldEntryResponse::from(entry.clone());
    assert!(resp.files[0].actions.contains(&HeldFileAction::UseThisFile));
    assert!(entry.files.iter().all(|f| !imports_in_bulk(&entry, f)));

    // Reject mode (using cached v3 DR): permanent rejection, quarantine: None, zero new held files.
    let held_before = rig.held_file_count();
    rig.save_download_policy(DownloadPolicy {
        protect_dynamic_range: ForensicGateMode::Reject,
        dynamic_range_drop_threshold: 3,
        ..DownloadPolicy::default()
    });
    let task_rej = rig.create_task("t-dr-rej", "upgrade", None).await;
    let report_rej = rig
        .acquire
        .landing
        .land(
            &task_rej,
            None,
            rig.landed(vec![in1.clone(), in2.clone(), in3.clone()]),
            false,
        )
        .await;
    match report_rej.result {
        LandingResult::Rejected(rej) => {
            assert_eq!(rej.code, Reason::LowerDynamicRange);
            assert_eq!(rej.disposition, Disposition::Permanent);
            assert_eq!(rej.quarantine, None);
            assert!(
                rej.detail.contains("1 of 3 tracks drop >= 3 DR"),
                "30% backstop summary should name dropped track ratio, got: {}",
                rej.detail
            );
        }
        other => panic!("expected permanent LowerDynamicRange rejection, got {other:?}"),
    }
    assert_eq!(rig.held_file_count(), held_before);

    // Case D: Offline owned mount (clear cache + remove owned file from disk) -> fail closed!
    rig.db
        .db()
        .write_blocking(Lane::Background, "test.clear_loudness", |tx| {
            tx.execute("DELETE FROM library_loudness_measurements", [])?;
            Ok::<_, DbError>(())
        })
        .expect("clear cache");
    let owned_file_1 = PathBuf::from(&owned[0].1);
    let moved_aside = rig.dir.join("offline-track-1.flac");
    std::fs::rename(&owned_file_1, &moved_aside).expect("simulate offline file");
    let task_offline = rig.create_task("t-dr-offline", "upgrade", None).await;
    let report_offline = rig
        .acquire
        .landing
        .land(
            &task_offline,
            None,
            rig.landed(vec![in1.clone(), in2.clone(), in3.clone()]),
            false,
        )
        .await;
    match report_offline.result {
        LandingResult::Rejected(rej) => {
            assert_eq!(rej.code, Reason::LibraryUnavailable);
            assert_eq!(rej.disposition, Disposition::Temporary);
            assert_eq!(rej.quarantine, None);
        }
        other => panic!("expected fail-closed LibraryUnavailable, got {other:?}"),
    }

    // Case E: Corrupt/unmeasurable owned tracks -> allow upgrade cleanly!
    std::fs::rename(&moved_aside, &owned_file_1).expect("restore owned 1");
    for (id, _) in &owned {
        rig.stamp_v3_dr(id, "unmeasurable", None);
    }
    let task_corrupt_owned = rig.create_task("t-dr-unmeasurable", "upgrade", None).await;
    let report_ok = rig
        .acquire
        .landing
        .land(
            &task_corrupt_owned,
            None,
            rig.landed(vec![in1, in2, in3]),
            false,
        )
        .await;
    assert!(
        matches!(report_ok.result, LandingResult::Imported { complete: true }),
        "unmeasurable owned files must never block an upgrade, got {report_ok:?}"
    );
}

/// 5. 1-click override fix: clicking "Use this file" on an equal-tier lossless
///    file held under `Reason::LowerDynamicRange` replaces the owned copy in ONE
///    click without bouncing to `Reason::NoBetterThanYours`.
#[tokio::test]
async fn person_chose_file_one_click_override_on_lower_dr_replaces_equal_tier() {
    let release = build_release(1, 10_000);
    let rig = ForensicsRig::new(release.clone()).await;

    // Seed owned library with a lossless dynamic FLAC (tier = "lossless").
    let seed_dl = rig.downloads.join("seed-eq");
    std::fs::create_dir_all(&seed_dl).expect("seed_dl");
    let seed_path = seed_dl.join("01 - Track 1.flac");
    write_dynamic_flac(&seed_path);
    tag_track(
        &seed_path,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    let seed_task = rig.create_task("t-seed-eq", "user", None).await;
    let seed_report = rig
        .acquire
        .landing
        .land(&seed_task, None, rig.landed(vec![seed_path]), false)
        .await;
    assert!(matches!(
        seed_report.result,
        LandingResult::Imported { complete: true }
    ));
    let owned = rig.owned_tracks();
    rig.stamp_v3_dr(&owned[0].0, "measured", Some(12.0));

    // Plant an equal-tier lossless brickwalled FLAC in the held folder under
    // `Reason::LowerDynamicRange`.
    let held_dir = rig.acquire.held.folders().held.clone();
    std::fs::create_dir_all(&held_dir).expect("held dir");
    let held_path = held_dir.join("brickwalled.flac");
    write_brickwalled_flac(&held_path);
    tag_track(
        &held_path,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );

    let rt_id = release.tracks[0].id.clone();
    let rec_id = release.tracks[0].recording_id.clone();
    let entry_id = rig
        .db
        .write_background("test.insert_dr_hold", move |tx| {
            use droppedneedle_acquire::held::store::{
                EntryOrigin, ForensicEvidence, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
                Pairing,
            };
            let rows = HeldRows::new(tx);
            let entry = NewEntry {
                user_id: Some("u-ada".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Album(RG_ID.to_owned()),
                release_group_mbid: Some(RG_ID.to_owned()),
                recording_mbid: None,
                drop_item_id: None,
                artist_name: Some("Test Artist".to_owned()),
                album_title: Some("Forensics Album".to_owned()),
            };
            let mut file = NewFile::new(
                HeldRoot::Held,
                "brickwalled.flac",
                Reason::LowerDynamicRange,
                "soulseek",
            );
            file.pairing = Pairing {
                release_mbid: Some(REL_ID.to_owned()),
                release_track_mbid: Some(rt_id),
                recording_mbid: Some(rec_id),
                disc_number: Some(1),
                track_number: Some(1),
                track_title: Some("Track 1".to_owned()),
                expected_duration_seconds: Some(10.0),
            };
            file.forensics = ForensicEvidence {
                dr_score: Some(1.0),
                existing_dr_score: Some(12.0),
                ..ForensicEvidence::default()
            };
            let (entry_id, _) = rows.hold(&entry, &[file], 1_700_000_000_000)?;
            Ok::<_, DbError>(entry_id)
        })
        .await
        .expect("insert held");

    rig.save_download_policy(DownloadPolicy {
        protect_dynamic_range: ForensicGateMode::Hold,
        dynamic_range_drop_threshold: 3,
        ..DownloadPolicy::default()
    });

    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let acted = rig
        .acquire
        .held
        .import(&viewer, entry_id, None, "u-ada")
        .await
        .expect("1-click UseThisFile override must replace equal-tier copy without bouncing");
    assert_eq!(acted.imported, 1);
    assert!(
        acted.held.is_empty(),
        "must not bounce to NoBetterThanYours"
    );
}

/// 6. Discarding a held `LowerDynamicRange` / `SuspectTranscode` download
///    blocks automatic re-download while policy is active, keeps it visible in
///    manual Pick a source (`RejectedCopiesFilter::all()`), and unblocks
///    immediately when the policy toggle is turned Off.
#[tokio::test]
async fn discarding_held_forensic_copy_blocks_auto_until_policy_off() {
    let release = build_release(2, 12_000);
    let rig = ForensicsRig::new(release.clone()).await;

    rig.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Hold,
        ..DownloadPolicy::default()
    });

    let dl = rig.downloads.join("discard-loop");
    std::fs::create_dir_all(&dl).expect("dl");
    let f1 = dl.join("01 - Track 1.flac");
    let f2 = dl.join("02 - Track 2.flac");
    write_fake_lossless_16k_flac(&f1);
    write_fake_lossless_16k_flac(&f2);
    tag_track(
        &f1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        2,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    tag_track(
        &f2,
        "Test Artist",
        "Forensics Album",
        "Track 2",
        2,
        2,
        &release.tracks[1].recording_id,
        &release.tracks[1].id,
    );

    let handle_json = sample_soulseek_handle("peer-loop", "LoopAlbum");
    let task = rig
        .create_task("t-loop-1", "user", Some(("att-loop-1", &handle_json)))
        .await;
    let report = rig
        .acquire
        .landing
        .land(&task, Some("att-loop-1"), rig.landed(vec![f1, f2]), false)
        .await;
    assert!(matches!(
        report.result,
        LandingResult::Held {
            code: Reason::SuspectTranscode,
            ..
        }
    ));

    // Before Discard: held files are still 'held', not 'discarded', so not yet blocklisted.
    let bl_before = rig
        .acquire
        .journal
        .read_automatic_blocklist(&task, &SourceTag::Soulseek, 1_700_000_100.0)
        .await
        .expect("bl before");
    assert!(!bl_before.blocks_file("peer-loop", "LoopAlbum\\01 - Track 1.flac"));

    // User clicks Discard.
    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let entries = rig
        .acquire
        .held
        .list(&viewer, None, Some("t-loop-1".to_owned()), false)
        .await
        .expect("list");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].files.len(), 2);

    // Partial discard (1 of 2 tracks discarded while 1 stays 'held') must NOT
    // prematurely blocklist the task.
    let first_id = entries[0].files[0].id;
    let partial = rig
        .acquire
        .held
        .discard(&viewer, entries[0].id, Some(vec![first_id]))
        .await
        .expect("partial discard");
    assert_eq!(partial.discarded, 1);
    let bl_partial = rig
        .acquire
        .journal
        .read_automatic_blocklist(&task, &SourceTag::Soulseek, 1_700_000_100.0)
        .await
        .expect("bl partial");
    assert!(
        !bl_partial.blocks_file("peer-loop", "LoopAlbum\\01 - Track 1.flac"),
        "partial discard while another track remains held must not blocklist the task"
    );

    // Discard the remaining held track.
    let discarded = rig
        .acquire
        .held
        .discard(&viewer, entries[0].id, None)
        .await
        .expect("discard");
    assert_eq!(discarded.discarded, 1);

    // Now automatic blocklist skips this exact copy while policy is active.
    let bl_after = rig
        .acquire
        .journal
        .read_automatic_blocklist(&task, &SourceTag::Soulseek, 1_700_000_100.0)
        .await
        .expect("bl after");
    assert!(
        bl_after.blocks_file("peer-loop", "LoopAlbum\\01 - Track 1.flac"),
        "discarded forensic hold must enter automatic blocklist while policy is active"
    );

    // Manual Pick a source sees the turned-down reason via RejectedCopiesFilter::all().
    let all_turned_down = rig
        .acquire
        .journal
        .read("test.all_turned_down", |store| {
            store.album_rejected_copies_filtered(RG_ID, RejectedCopiesFilter::all())
        })
        .await
        .expect("turned down");
    assert!(all_turned_down.pairs().next().is_some());

    // Turning the policy Off immediately unblocks automatic re-download.
    rig.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Off,
        ..DownloadPolicy::default()
    });
    let bl_off = rig
        .acquire
        .journal
        .read_automatic_blocklist(&task, &SourceTag::Soulseek, 1_700_000_100.0)
        .await
        .expect("bl off");
    assert!(
        !bl_off.blocks_file("peer-loop", "LoopAlbum\\01 - Track 1.flac"),
        "turning policy Off must immediately unblock discarded forensic holds"
    );
}

/// Forwarding test wrapper over [`LibraryLanding`] for overriding owned-track
/// timeout or spying on AcoustID single-pass fingerprint reuse.
struct SpyLanding {
    inner: Arc<LibraryLanding>,
    owned_timeout_override: Option<Duration>,
    acoustid_on: bool,
    matched_recordings: Vec<String>,
    analyse_calls: Arc<AtomicUsize>,
    analyse_fingerprinted: Arc<AtomicUsize>,
    lookup_prints_calls: Arc<AtomicUsize>,
    by_path_prints_calls: Arc<AtomicUsize>,
}

impl LandingLibrary for SpyLanding {
    fn search<'a>(
        &'a self,
        title: &'a str,
        artist: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Vec<ReleaseHit>, SourceError>> {
        self.inner.search(title, artist, priority)
    }

    fn release<'a>(
        &'a self,
        mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<Release>, SourceError>> {
        self.inner.release(mbid, priority)
    }

    fn canonical_recording<'a>(
        &'a self,
        mbid: &'a str,
        priority: RequestPriority,
    ) -> BoxFuture<'a, Result<Option<String>, SourceError>> {
        self.inner.canonical_recording(mbid, priority)
    }

    fn chosen_edition<'a>(
        &'a self,
        release_group_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, DbError>> {
        self.inner.chosen_edition(release_group_mbid)
    }

    fn owned<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
    ) -> BoxFuture<'a, OwnedTracks> {
        self.inner.owned(release_group_mbid, album)
    }

    fn held_tier<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
    ) -> BoxFuture<'a, Option<String>> {
        self.inner.held_tier(release_group_mbid, album)
    }

    fn owned_copies<'a>(
        &'a self,
        release_group_mbid: &'a str,
        album: Option<&'a str>,
        release_mbid: &'a str,
        release_track_mbid: &'a str,
        recording_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Vec<droppedneedle_acquire::landing::ports::OwnedCopy>, DbError>> {
        self.inner.owned_copies(
            release_group_mbid,
            album,
            release_mbid,
            release_track_mbid,
            recording_mbid,
        )
    }

    fn version_row<'a>(
        &'a self,
        track_id: &'a str,
        planned: &'a droppedneedle_acquire::downloads::plan::PlannedAlbum,
        release: &'a Release,
    ) -> BoxFuture<'a, Result<Option<droppedneedle_acquire::landing::ports::VersionRow>, DbError>>
    {
        self.inner.version_row(track_id, planned, release)
    }

    fn fingerprints(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, Result<HashMap<String, Vec<String>>, AcoustIdUnavailable>> {
        self.by_path_prints_calls.fetch_add(1, Ordering::Relaxed);
        self.inner.fingerprints(files, priority)
    }

    fn fingerprints_detailed(
        &self,
        files: Vec<(String, PathBuf)>,
        priority: RequestPriority,
    ) -> BoxFuture<'_, Result<HashMap<String, HeardAudio>, AcoustIdUnavailable>> {
        self.by_path_prints_calls.fetch_add(1, Ordering::Relaxed);
        self.inner.fingerprints_detailed(files, priority)
    }

    fn acoustid_configured(&self) -> bool {
        self.acoustid_on
    }

    fn lookup_fingerprints_detailed(
        &self,
        prints: Vec<(String, Fingerprint)>,
        _priority: RequestPriority,
    ) -> BoxFuture<'_, Result<HashMap<String, HeardAudio>, AcoustIdUnavailable>> {
        self.lookup_prints_calls.fetch_add(1, Ordering::Relaxed);
        let recs = self.matched_recordings.clone();
        Box::pin(async move {
            let mut out = HashMap::new();
            for (idx, (key, fp)) in prints.into_iter().enumerate() {
                assert!(
                    !fp.fingerprint.is_empty(),
                    "precomputed Chromaprint must be non-empty"
                );
                let rec = recs.get(idx).cloned().unwrap_or_default();
                out.insert(
                    key,
                    HeardAudio {
                        recording_ids: if rec.is_empty() { vec![] } else { vec![rec] },
                        top_evidence: None,
                    },
                );
            }
            Ok(out)
        })
    }

    fn measure_owned_track<'a>(
        &'a self,
        track_id: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<Option<MeasuredTrackSummary>, LoudnessError>> {
        let effective = self.owned_timeout_override.unwrap_or(timeout);
        self.inner.measure_owned_track(track_id, effective)
    }

    fn analyse_landing_file(
        &self,
        path: PathBuf,
        confinement: Option<ForensicConfinement>,
        options: LandingAnalysisOptions,
        timeout: Duration,
    ) -> BoxFuture<'_, Result<LandingAnalysis, Unanalysed>> {
        self.analyse_calls.fetch_add(1, Ordering::Relaxed);
        if options.fingerprint {
            self.analyse_fingerprinted.fetch_add(1, Ordering::Relaxed);
        }
        self.inner
            .analyse_landing_file(path, confinement, options, timeout)
    }

    fn library_dirs(&self) -> Vec<PathBuf> {
        self.inner.library_dirs()
    }

    fn import_folder(&self) -> Option<PathBuf> {
        self.inner.import_folder()
    }

    fn import(
        &self,
        request: ImportRequest,
    ) -> BoxFuture<'_, Result<ImportReceipt, ImportFailure>> {
        self.inner.import(request)
    }

    fn publish_settled<'a>(&'a self, task_id: &'a str) -> BoxFuture<'a, Result<bool, String>> {
        self.inner.publish_settled(task_id)
    }

    fn placed_sources<'a>(
        &'a self,
        staging: &'a str,
    ) -> BoxFuture<'a, Result<Option<std::collections::HashSet<String>>, JournalReadError>> {
        self.inner.placed_sources(staging)
    }
}

/// 7. `DownloadWorker::conclude`: forensic `Reject` fails over cleanly without
///    writing to `download_quarantine` (so turning the toggle `Off` unblocks
///    immediately), while forensic `Hold` stops for human review without
///    failing over to the next candidate.
#[tokio::test]
async fn worker_conclude_fails_over_on_forensic_reject_unblocks_when_off_and_stops_on_hold() {
    let release = build_release(2, 12_000);

    // Part A: Reject mode -> fails over to candidate 2, zero quarantine rows,
    // and toggling policy Off immediately unblocks candidate 1.
    let rig = ForensicsRig::new(release.clone()).await;
    let dl = rig.downloads.join("worker-rej");
    std::fs::create_dir_all(&dl).expect("dl");
    let f1 = dl.join("01 - Track 1.flac");
    let f2 = dl.join("02 - Track 2.flac");
    write_fake_lossless_16k_flac(&f1);
    write_fake_lossless_16k_flac(&f2);
    tag_track(
        &f1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        2,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    tag_track(
        &f2,
        "Test Artist",
        "Forensics Album",
        "Track 2",
        2,
        2,
        &release.tracks[1].recording_id,
        &release.tracks[1].id,
    );

    rig.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Reject,
        max_failover_attempts: 3,
        ..DownloadPolicy::default()
    });
    rig.plugin.offer(&["fake-release-1", "fake-release-2"]);
    rig.plugin.serve(&rig.downloads, &[f1.clone(), f2.clone()]);
    let task = rig.create_task("t-worker-rej", "user", None).await;

    rig.acquire.worker.run_once(1).await;
    rig.acquire.worker.wait_for_landings().await;

    let attempts = rig
        .acquire
        .journal
        .read("test.worker_rej_attempts", |store| {
            store.list_attempts("t-worker-rej")
        })
        .await
        .expect("attempts");
    assert_eq!(attempts.len(), 1);
    let (decision_reason, handle_json): (String, String) = rig
        .db
        .db()
        .read_blocking("test.worker_rej_decision", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT d.reason_code, a.handle_json \
                 FROM download_import_decisions d \
                 JOIN download_attempts a ON a.id = d.attempt_id \
                 WHERE d.task_id = 't-worker-rej' LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .expect("decision");
    assert_eq!(decision_reason, Reason::SuspectTranscode.code());
    let after = rig
        .acquire
        .journal
        .read_task("t-worker-rej")
        .await
        .expect("read task")
        .expect("task");
    assert_eq!(
        after.status,
        TaskStatus::Queued,
        "forensic Reject must fail over and re-queue for the next candidate"
    );
    assert_eq!(rig.held_file_count(), 0);
    let quarantine_rows: i64 = rig
        .db
        .db()
        .read_blocking("test.quarantine_count", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT COUNT(*) FROM download_quarantine",
                [],
                |row| row.get(0),
            )?)
        })
        .expect("quarantine count");
    assert_eq!(
        quarantine_rows, 0,
        "forensic Reject must not populate download_quarantine so toggling Off unblocks immediately"
    );

    let rejected_handle: SourceHandle =
        serde_json::from_str(&handle_json).expect("decode attempt handle");
    assert!(
        !rejected_handle.release_identity.is_empty(),
        "attempt handle must carry plugin release_identity"
    );

    // Policy on -> rejected copy is in automatic blocklist; policy Off -> unblocked.
    let bl_on = rig
        .acquire
        .journal
        .read_automatic_blocklist(&task, &rejected_handle.source, 1_700_000_100.0)
        .await
        .expect("bl on");
    assert!(
        bl_on.blocks(&rejected_handle.release_identity),
        "rejected fake-FLAC candidate must be skipped by failover while policy is on"
    );
    rig.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Off,
        ..DownloadPolicy::default()
    });
    let bl_off = rig
        .acquire
        .journal
        .read_automatic_blocklist(&task, &rejected_handle.source, 1_700_000_100.0)
        .await
        .expect("bl off");
    assert!(
        !bl_off.blocks(&rejected_handle.release_identity),
        "turning lossless_transcode_check Off must unblock immediately"
    );

    // Part B: Hold mode -> stops for human review without failing over.
    let rig2 = ForensicsRig::new(release.clone()).await;
    let dl2 = rig2.downloads.join("worker-hold");
    std::fs::create_dir_all(&dl2).expect("dl2");
    let h1 = dl2.join("01 - Track 1.flac");
    let h2 = dl2.join("02 - Track 2.flac");
    std::fs::copy(&f1, &h1).expect("copy");
    std::fs::copy(&f2, &h2).expect("copy");
    rig2.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Hold,
        max_failover_attempts: 3,
        ..DownloadPolicy::default()
    });
    rig2.plugin.offer(&["fake-release-1", "fake-release-2"]);
    rig2.plugin.serve(&rig2.downloads, &[h1, h2]);
    let _task2 = rig2.create_task("t-worker-hold", "user", None).await;

    rig2.acquire.worker.run_once(1).await;
    rig2.acquire.worker.wait_for_landings().await;

    let attempts2 = rig2
        .acquire
        .journal
        .read("test.worker_hold_attempts", |store| {
            store.list_attempts("t-worker-hold")
        })
        .await
        .expect("attempts2");
    assert_eq!(
        attempts2.len(),
        1,
        "Hold mode must stop cleanly after attempt 1"
    );
    let after2 = rig2
        .acquire
        .journal
        .read_task("t-worker-hold")
        .await
        .expect("read task2")
        .expect("task2");
    assert_eq!(
        after2.status,
        TaskStatus::Failed,
        "Hold mode must settle held-for-review instead of re-queueing for failover"
    );
    assert_eq!(rig2.held_file_count(), 2);
}

/// 8. Partial-album download (`>= 1` track already owned) with forensic `Hold`
///    on the remaining track emits `LandingResult::Held { SuspectTranscode }`
///    and stops for human review instead of treating `owned_tracks` as a
///    partial import that triggers failover.
#[tokio::test]
async fn partial_album_with_forensic_hold_emits_hold_instead_of_failover() {
    let release = build_release(2, 12_000);
    let rig = ForensicsRig::new(release.clone()).await;

    // Seed Track 1 into the library first (policy Off).
    let seed_dl = rig.downloads.join("seed-t1");
    std::fs::create_dir_all(&seed_dl).expect("seed_dl");
    let s1 = seed_dl.join("01 - Track 1.flac");
    write_dynamic_flac(&s1);
    tag_track(
        &s1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        2,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    let seed_task = rig.create_task("t-seed-t1", "user", None).await;
    let seed_report = rig
        .acquire
        .landing
        .land(&seed_task, None, rig.landed(vec![s1]), false)
        .await;
    assert_eq!(seed_report.files_imported, 1);

    // Now download both tracks with lossless_transcode_check = Hold:
    // Track 1 is AlreadyOwned; Track 2 is a 16 kHz fake-FLAC -> SuspectTranscode.
    let dl = rig.downloads.join("partial-forensic");
    std::fs::create_dir_all(&dl).expect("dl");
    let d1 = dl.join("01 - Track 1.flac");
    let d2 = dl.join("02 - Track 2.flac");
    write_dynamic_flac(&d1);
    write_fake_lossless_16k_flac(&d2);
    tag_track(
        &d1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        2,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    tag_track(
        &d2,
        "Test Artist",
        "Forensics Album",
        "Track 2",
        2,
        2,
        &release.tracks[1].recording_id,
        &release.tracks[1].id,
    );

    rig.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Hold,
        max_failover_attempts: 3,
        ..DownloadPolicy::default()
    });
    let task = rig.create_task("t-partial-hold", "user", None).await;
    let report = rig
        .acquire
        .landing
        .land(&task, None, rig.landed(vec![d1.clone(), d2.clone()]), false)
        .await;
    assert!(
        matches!(
            report.result,
            LandingResult::Held {
                code: Reason::SuspectTranscode,
                ..
            }
        ),
        "partial album with forensic hold must emit Held(SuspectTranscode), got {report:?}"
    );
    assert_eq!(report.files_imported, 0);
    assert_eq!(report.files_held, 1);

    // Run through the worker with 2 candidates to prove it stops instead of failing over.
    rig.plugin.offer(&["partial-cand-1", "partial-cand-2"]);
    rig.plugin.serve(&rig.downloads, &[d1, d2]);
    let _worker_task = rig.create_task("t-partial-worker", "user", None).await;
    rig.acquire.worker.run_once(1).await;
    rig.acquire.worker.wait_for_landings().await;
    let worker_after = rig
        .acquire
        .journal
        .read_task("t-partial-worker")
        .await
        .expect("read")
        .expect("task");
    assert_eq!(
        worker_after.status,
        TaskStatus::Failed,
        "partial-album forensic hold must settle held-for-review, not fail over"
    );
}

/// 9. Owned-track DR measurement timeout fails closed (`LibraryUnavailable`)
///    without stamping `unmeasurable` (`out_of_time`) into
///    `library_loudness_measurements`.
#[tokio::test]
async fn owned_track_dr_timeout_fails_closed_without_writing_unmeasurable() {
    let release = build_release(1, 10_000);
    let rig = ForensicsRig::new_with_wrapper(release.clone(), |inner| {
        Arc::new(SpyLanding {
            inner,
            owned_timeout_override: Some(Duration::from_nanos(1)),
            acoustid_on: false,
            matched_recordings: Vec::new(),
            analyse_calls: Arc::new(AtomicUsize::new(0)),
            analyse_fingerprinted: Arc::new(AtomicUsize::new(0)),
            lookup_prints_calls: Arc::new(AtomicUsize::new(0)),
            by_path_prints_calls: Arc::new(AtomicUsize::new(0)),
        })
    })
    .await;

    // Seed owned dynamic FLAC, mark tier as mp3 so incoming FLAC upgrades it,
    // and ensure library_loudness_measurements is empty.
    let seed_dl = rig.downloads.join("seed-timeout");
    std::fs::create_dir_all(&seed_dl).expect("seed_dl");
    let s1 = seed_dl.join("01 - Track 1.flac");
    write_dynamic_flac(&s1);
    tag_track(
        &s1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    let seed_task = rig.create_task("t-seed-timeout", "user", None).await;
    let seed_report = rig
        .acquire
        .landing
        .land(&seed_task, None, rig.landed(vec![s1]), false)
        .await;
    assert_eq!(seed_report.files_imported, 1);
    let owned = rig.owned_tracks();
    assert_eq!(owned.len(), 1);
    rig.db
        .db()
        .write_blocking(Lane::Background, "test.timeout_prep", |tx| {
            tx.execute(
                "UPDATE local_tracks SET file_format = 'mp3', bit_rate = 320, bit_depth = NULL",
                [],
            )?;
            tx.execute("DELETE FROM library_loudness_measurements", [])?;
            Ok::<_, DbError>(())
        })
        .expect("prep");

    // Direct call to Loudness::measure_and_keep_track with a 1ns timeout must
    // return Err(LoudnessError::Unavailable) and write zero DB rows.
    let direct = rig
        .library
        .loudness
        .measure_and_keep_track(&owned[0].0, Duration::from_nanos(1));
    assert!(
        matches!(direct, Err(LoudnessError::Unavailable(_))),
        "tight landing timeout must return Unavailable, got {direct:?}"
    );
    let rows_after_direct: i64 = rig
        .db
        .db()
        .read_blocking("test.rows_after_direct", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT COUNT(*) FROM library_loudness_measurements",
                [],
                |row| row.get(0),
            )?)
        })
        .expect("count");
    assert_eq!(
        rows_after_direct, 0,
        "OutOfTime in measure_and_keep_track must never stamp unmeasurable"
    );

    // Landing a brickwalled upgrade under protect_dynamic_range = Hold must
    // fail closed (LibraryUnavailable, Temporary) without replacing the track
    // or writing any unmeasurable row.
    let dl = rig.downloads.join("timeout-in");
    std::fs::create_dir_all(&dl).expect("dl");
    let in1 = dl.join("01 - Track 1.flac");
    write_brickwalled_flac(&in1);
    tag_track(
        &in1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    rig.save_download_policy(DownloadPolicy {
        protect_dynamic_range: ForensicGateMode::Hold,
        dynamic_range_drop_threshold: 3,
        ..DownloadPolicy::default()
    });
    let task = rig.create_task("t-dr-timeout", "upgrade", None).await;
    let report = rig
        .acquire
        .landing
        .land(&task, None, rig.landed(vec![in1]), false)
        .await;
    match report.result {
        LandingResult::Rejected(rej) => {
            assert_eq!(rej.code, Reason::LibraryUnavailable);
            assert_eq!(rej.disposition, Disposition::Temporary);
            assert_eq!(rej.quarantine, None);
            assert_eq!(
                rej.detail,
                "existing library copy could not be read for dynamic range verification"
            );
        }
        other => panic!("expected fail-closed LibraryUnavailable on DR timeout, got {other:?}"),
    }
    let rows_after_land: i64 = rig
        .db
        .db()
        .read_blocking("test.rows_after_land", |conn| {
            Ok::<_, DbError>(conn.query_row(
                "SELECT COUNT(*) FROM library_loudness_measurements",
                [],
                |row| row.get(0),
            )?)
        })
        .expect("count");
    assert_eq!(
        rows_after_land, 0,
        "DR timeout during landing must not write unmeasurable to library_loudness_measurements"
    );
}

/// 10. `Gate::PersonChoseAlbum` (curator Match on a held download) caps
///     `protect_dynamic_range = Reject` to `Hold`, reads safely under
///     `held_dir` confinement, and re-holding under a non-forensic reason
///     clears stale `forensic_*` columns.
#[tokio::test]
async fn person_chose_album_caps_dr_reject_to_hold_under_held_dir_confinement() {
    let release = build_release(1, 10_000);
    let rig = ForensicsRig::new(release.clone()).await;

    // Seed owned dynamic FLAC, mark tier as mp3 so incoming lossless upgrades it.
    let seed_dl = rig.downloads.join("seed-match");
    std::fs::create_dir_all(&seed_dl).expect("seed_dl");
    let s1 = seed_dl.join("01 - Track 1.flac");
    write_dynamic_flac(&s1);
    tag_track(
        &s1,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    let seed_task = rig.create_task("t-seed-match", "user", None).await;
    let seed_report = rig
        .acquire
        .landing
        .land(&seed_task, None, rig.landed(vec![s1]), false)
        .await;
    assert_eq!(seed_report.files_imported, 1);
    let owned = rig.owned_tracks();
    rig.stamp_v3_dr(&owned[0].0, "measured", Some(13.0));
    rig.db
        .db()
        .write_blocking(Lane::Background, "test.match_mp3", |tx| {
            tx.execute(
                "UPDATE local_tracks SET file_format = 'mp3', bit_rate = 320, bit_depth = NULL",
                [],
            )?;
            Ok::<_, DbError>(())
        })
        .expect("set mp3");

    // Plant an unmatched brickwalled FLAC inside held_dir, linked to an
    // upgrade download task so curator Match (`Gate::PersonChoseAlbum`) attempts
    // to replace the owned mp3-tier copy and hits the DR upgrade guard.
    let _upg_task = rig.create_task("t-match-upg", "upgrade", None).await;
    let held_dir = rig.acquire.held.folders().held.clone();
    std::fs::create_dir_all(&held_dir).expect("held_dir");
    let held_path = held_dir.join("match-brick.flac");
    write_brickwalled_flac(&held_path);
    tag_track(
        &held_path,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );

    let entry_id = rig
        .db
        .write_background("test.insert_unmatched", move |tx| {
            use droppedneedle_acquire::held::store::{
                EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
            };
            let rows = HeldRows::new(tx);
            let entry = NewEntry {
                user_id: Some("u-ada".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Album(RG_ID.to_owned()),
                release_group_mbid: Some(RG_ID.to_owned()),
                recording_mbid: None,
                drop_item_id: None,
                artist_name: Some("Test Artist".to_owned()),
                album_title: Some("Forensics Album".to_owned()),
            };
            let mut file = NewFile::new(
                HeldRoot::Held,
                "match-brick.flac",
                Reason::NoAlbumMatch,
                "soulseek",
            );
            file.source_task_id = Some("t-match-upg".to_owned());
            let (entry_id, _) = rows.hold(&entry, &[file], 1_700_000_000_000)?;
            Ok::<_, DbError>(entry_id)
        })
        .await
        .expect("insert held");

    // Configure DR protection in Reject mode: curator Match must cap it to Hold!
    rig.save_download_policy(DownloadPolicy {
        protect_dynamic_range: ForensicGateMode::Reject,
        dynamic_range_drop_threshold: 3,
        ..DownloadPolicy::default()
    });
    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let acted = rig
        .acquire
        .held
        .match_album(&viewer, entry_id, RG_ID, None, "u-ada")
        .await
        .expect("match_album");
    assert_eq!(acted.imported, 0);
    assert_eq!(acted.held, vec![Reason::LowerDynamicRange]);

    let listed = rig
        .acquire
        .held
        .list(&viewer, None, None, false)
        .await
        .expect("list");
    let matched_file = &listed[0].files[0];
    assert_eq!(matched_file.reason, Reason::LowerDynamicRange);
    assert!(matched_file.forensics.dr_score.is_some_and(|dr| dr < 3.0));
    assert_eq!(matched_file.forensics.existing_dr_score, Some(13.0));

    // Re-holding under a non-forensic reason with empty forensics must clear
    // stale `forensic_*` columns.
    let file_id = matched_file.id;
    rig.db
        .write_background("test.rehold_clear_forensics", move |tx| {
            use droppedneedle_acquire::held::store::HeldRows;
            use droppedneedle_acquire::held::types::ForensicEvidence;
            let rows = HeldRows::new(tx);
            rows.rehold_with_evidence(
                file_id,
                Reason::TargetOccupied,
                Some("destination taken"),
                None,
                Some(&ForensicEvidence::default()),
            )?;
            Ok::<_, DbError>(())
        })
        .await
        .expect("rehold");
    let after = rig
        .acquire
        .held
        .list(&viewer, None, None, false)
        .await
        .expect("list after");
    assert_eq!(after[0].files[0].reason, Reason::TargetOccupied);
    assert!(
        after[0].files[0].forensics.is_empty(),
        "stale forensic_* columns must clear when re-held under a non-forensic reason"
    );
}

/// 11. Single-pass AcoustID reuse: when AcoustID is configured, landing
///     forensics tees Chromaprint in the same decode pass and calls
///     `lookup_fingerprints_detailed` without re-decoding (`fingerprints_detailed`
///     not called); when unconfigured, zero Chromaprint work occurs.
#[tokio::test]
async fn single_pass_forensics_reuses_chromaprint_only_when_acoustid_configured() {
    let release = build_release(2, 10_000);

    // Case A: AcoustID unconfigured -> zero Chromaprint requested or looked up.
    let a_calls = Arc::new(AtomicUsize::new(0));
    let a_fp = Arc::new(AtomicUsize::new(0));
    let a_lookup = Arc::new(AtomicUsize::new(0));
    let a_bypath = Arc::new(AtomicUsize::new(0));
    let rig_off = {
        let (c, f, l, b) = (
            a_calls.clone(),
            a_fp.clone(),
            a_lookup.clone(),
            a_bypath.clone(),
        );
        ForensicsRig::new_with_wrapper(release.clone(), move |inner| {
            Arc::new(SpyLanding {
                inner,
                owned_timeout_override: None,
                acoustid_on: false,
                matched_recordings: Vec::new(),
                analyse_calls: c,
                analyse_fingerprinted: f,
                lookup_prints_calls: l,
                by_path_prints_calls: b,
            })
        })
        .await
    };
    rig_off.save_download_policy(DownloadPolicy {
        flac_md5_check: ForensicGateMode::Hold,
        ..DownloadPolicy::default()
    });
    let dl_off = rig_off.downloads.join("acoustid-off");
    std::fs::create_dir_all(&dl_off).expect("dl_off");
    let mut off_files = Vec::new();
    for (i, track) in release.tracks.iter().enumerate() {
        let p = dl_off.join(format!("{:02} - Track {}.flac", i + 1, i + 1));
        write_dynamic_flac(&p);
        tag_track(
            &p,
            "Test Artist",
            "Forensics Album",
            &track.title,
            track.position,
            2,
            &track.recording_id,
            &track.id,
        );
        off_files.push(p);
    }
    let task_off = rig_off.create_task("t-aid-off", "user", None).await;
    let rep_off = rig_off
        .acquire
        .landing
        .land(&task_off, None, rig_off.landed(off_files), false)
        .await;
    assert_eq!(rep_off.files_imported, 2);
    assert_eq!(a_calls.load(Ordering::Relaxed), 2);
    assert_eq!(a_fp.load(Ordering::Relaxed), 0);
    assert_eq!(a_lookup.load(Ordering::Relaxed), 0);
    assert_eq!(a_bypath.load(Ordering::Relaxed), 1);

    // Case B: AcoustID configured -> single-pass Chromaprint teed during
    // forensics and submitted via lookup_fingerprints_detailed (zero re-decode!).
    let b_calls = Arc::new(AtomicUsize::new(0));
    let b_fp = Arc::new(AtomicUsize::new(0));
    let b_lookup = Arc::new(AtomicUsize::new(0));
    let b_bypath = Arc::new(AtomicUsize::new(0));
    let recs: Vec<String> = release
        .tracks
        .iter()
        .map(|t| t.recording_id.clone())
        .collect();
    let rig_on = {
        let (c, f, l, b) = (
            b_calls.clone(),
            b_fp.clone(),
            b_lookup.clone(),
            b_bypath.clone(),
        );
        ForensicsRig::new_with_wrapper(release.clone(), move |inner| {
            Arc::new(SpyLanding {
                inner,
                owned_timeout_override: None,
                acoustid_on: true,
                matched_recordings: recs,
                analyse_calls: c,
                analyse_fingerprinted: f,
                lookup_prints_calls: l,
                by_path_prints_calls: b,
            })
        })
        .await
    };
    rig_on.save_download_policy(DownloadPolicy {
        flac_md5_check: ForensicGateMode::Hold,
        ..DownloadPolicy::default()
    });
    let dl_on = rig_on.downloads.join("acoustid-on");
    std::fs::create_dir_all(&dl_on).expect("dl_on");
    let mut on_files = Vec::new();
    for (i, track) in release.tracks.iter().enumerate() {
        let p = dl_on.join(format!("{:02} - Track {}.flac", i + 1, i + 1));
        write_dynamic_flac(&p);
        tag_track(
            &p,
            "Test Artist",
            "Forensics Album",
            &track.title,
            track.position,
            2,
            &track.recording_id,
            &track.id,
        );
        on_files.push(p);
    }
    let task_on = rig_on.create_task("t-aid-on", "user", None).await;
    let rep_on = rig_on
        .acquire
        .landing
        .land(&task_on, None, rig_on.landed(on_files), false)
        .await;
    assert_eq!(rep_on.files_imported, 2);
    assert_eq!(b_calls.load(Ordering::Relaxed), 2);
    assert_eq!(
        b_fp.load(Ordering::Relaxed),
        2,
        "single-pass forensics must request Chromaprint when AcoustID is configured"
    );
    assert_eq!(
        b_lookup.load(Ordering::Relaxed),
        1,
        "precomputed Chromaprint must be submitted via lookup_fingerprints_detailed"
    );
    assert_eq!(
        b_bypath.load(Ordering::Relaxed),
        0,
        "precomputed files must never be re-decoded via fingerprints_detailed"
    );
}

/// 12. Mastering Lab v2 acquire hardening:
/// - `picked_by_person == true` caps `Reject` mode to `Hold` (never silently discards).
/// - `Gate::PersonChoseAlbum` (Curator Match) enforces MD5 & transcode in `Hold` mode.
/// - Truncated incoming FLAC fails closed even when `flac_md5_check == Off` and leaves
///   `forensic_md5_mismatch == None`.
/// - Corrupt-MD5 owned FLAC allows equal-tier lossless replacement by a clean FLAC.
/// - `HeldEntryResponse` exposes `bulk_importable` and album `forensic_summary` with
///   real 68-band `spectral_profile`, and `clear_rejected_decisions_for_album` clears
///   blocklist rows on manual retry.
#[tokio::test]
async fn mastering_v2_picked_by_person_curator_match_truncation_and_corrupt_replacement() {
    let release = build_release(1, 12_000);
    let rig = ForensicsRig::new(release.clone()).await;
    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };

    // Case A: `picked_by_person = true` caps `Reject` to `Hold` and populates
    // `HeldEntryResponse::bulk_importable == false` + `forensic_summary` with `spectral_profile`.
    rig.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Reject,
        ..DownloadPolicy::default()
    });
    let dl_picked = rig.downloads.join("picked-fake");
    std::fs::create_dir_all(&dl_picked).expect("dl_picked");
    let fake_path = dl_picked.join("01 - Track 1.flac");
    write_fake_lossless_16k_flac(&fake_path);
    tag_track(
        &fake_path,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    let pinned_handle = serde_json::to_string(&SourceHandle {
        username: "peer-picked".to_owned(),
        filenames: vec!["Picked\\01 - Track 1.flac".to_owned()],
        release_identity: "slsk:peer-picked:Picked".to_owned(),
        pinned: true,
        ..SourceHandle::new(SourceTag::Soulseek)
    })
    .expect("serialize pinned handle");
    let mut task_picked = rig
        .create_task(
            "t-picked-fake",
            "user",
            Some(("att-picked", &pinned_handle)),
        )
        .await;
    task_picked.picked_by_person = true;
    let rep_picked = rig
        .acquire
        .landing
        .land(
            &task_picked,
            Some("att-picked"),
            rig.landed(vec![fake_path]),
            false,
        )
        .await;
    assert!(
        matches!(
            rep_picked.result,
            LandingResult::Held {
                code: Reason::SuspectTranscode,
                ..
            }
        ),
        "picked_by_person must cap Reject to Hold, got {rep_picked:?}"
    );
    let entries = rig
        .acquire
        .held
        .list(&viewer, None, Some("t-picked-fake".to_owned()), false)
        .await
        .expect("list picked held");
    let resp = HeldEntryResponse::from(entries[0].clone());
    assert!(!resp.bulk_importable);
    let summary = resp
        .forensic_summary
        .as_ref()
        .expect("forensic_summary populated for suspect transcode hold");
    assert_eq!(summary.flagged_count, 1);
    assert!(summary.median_cutoff_hz.is_some());
    assert!(
        summary
            .spectral_profile
            .as_ref()
            .is_some_and(|p| p.len() == 68),
        "forensic_summary should carry 68-band measured spectral_profile: {summary:?}"
    );
    rig.acquire
        .held
        .discard(&viewer, entries[0].id, None)
        .await
        .expect("discard Case A held entry");

    // Case B: Curator Match (`PersonChoseAlbum`) enforces MD5 in `Hold` mode (never bypasses).
    rig.save_download_policy(DownloadPolicy {
        flac_md5_check: ForensicGateMode::Reject,
        ..DownloadPolicy::default()
    });
    let held_root = rig.acquire.held.folders().held.clone();
    std::fs::create_dir_all(&held_root).expect("held_root");
    let match_corrupt = plant_flac_copy(&held_root, "match-corrupt-md5.flac");
    tag_track(
        &match_corrupt,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    corrupt_flac_streaminfo_md5(&match_corrupt);
    let match_entry_id = rig
        .db
        .write_background("test.insert_match_corrupt", move |tx| {
            use droppedneedle_acquire::held::store::{
                EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
            };
            let rows = HeldRows::new(tx);
            let entry = NewEntry {
                user_id: Some("u-ada".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Album(RG_ID.to_owned()),
                release_group_mbid: Some(RG_ID.to_owned()),
                recording_mbid: None,
                drop_item_id: None,
                artist_name: Some("Test Artist".to_owned()),
                album_title: Some("Forensics Album".to_owned()),
            };
            let mut file = NewFile::new(
                HeldRoot::Held,
                "match-corrupt-md5.flac",
                Reason::NoAlbumMatch,
                "soulseek",
            );
            file.source_task_id = Some("t-match-md5".to_owned());
            let (id, _) = rows.hold(&entry, &[file], 1_700_000_000_000)?;
            Ok::<_, DbError>(id)
        })
        .await
        .expect("insert unmatched corrupt");
    let matched = rig
        .acquire
        .held
        .match_album(&viewer, match_entry_id, RG_ID, None, "u-ada")
        .await
        .expect("match_album corrupt");
    assert_eq!(matched.imported, 0);
    assert_eq!(matched.held, vec![Reason::Corrupt]);
    rig.acquire
        .held
        .discard(&viewer, match_entry_id, None)
        .await
        .expect("discard Case B held entry");

    // Case C: Truncated incoming FLAC fails closed when `flac_md5_check == Off`
    // and `lossless_transcode_check == Hold`, leaving `md5_mismatch == None`.
    rig.save_download_policy(DownloadPolicy {
        flac_md5_check: ForensicGateMode::Off,
        lossless_transcode_check: ForensicGateMode::Hold,
        ..DownloadPolicy::default()
    });
    let dl_trunc = rig.downloads.join("trunc-md5-off");
    std::fs::create_dir_all(&dl_trunc).expect("dl_trunc");
    let trunc_path = dl_trunc.join("01 - Track 1.flac");
    write_dynamic_flac(&trunc_path);
    tag_track(
        &trunc_path,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    let mut raw = std::fs::read(&trunc_path).expect("read trunc flac");
    let cut = raw.len().saturating_sub(2_048);
    raw.truncate(cut);
    std::fs::write(&trunc_path, raw).expect("write truncated flac");
    let task_trunc = rig.create_task("t-trunc-off", "user", None).await;
    let rep_trunc = rig
        .acquire
        .landing
        .land(&task_trunc, None, rig.landed(vec![trunc_path]), false)
        .await;
    assert!(
        matches!(
            rep_trunc.result,
            LandingResult::Held {
                code: Reason::Corrupt,
                ..
            }
        ),
        "truncated FLAC must fail closed even with md5 Off, got {rep_trunc:?}"
    );
    let trunc_entries = rig
        .acquire
        .held
        .list(&viewer, None, Some("t-trunc-off".to_owned()), false)
        .await
        .expect("list trunc held");
    assert_eq!(
        trunc_entries[0].files[0].forensics.md5_mismatch, None,
        "truncated file must not falsely claim md5_mismatch = Some(true)"
    );

    // Case D: Equal-tier lossless replacement succeeds when owned FLAC has
    // `flac_md5_status = 'fail'`.
    rig.save_download_policy(DownloadPolicy::default());
    let dl_seed = rig.downloads.join("seed-corrupt-owned");
    std::fs::create_dir_all(&dl_seed).expect("dl_seed");
    let seed_p = dl_seed.join("01 - Track 1.flac");
    write_dynamic_flac_with_amp(&seed_p, 0.85);
    tag_track(
        &seed_p,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    let seed_task = rig.create_task("t-seed-corrupt", "user", None).await;
    let seed_rep = rig
        .acquire
        .landing
        .land(&seed_task, None, rig.landed(vec![seed_p]), false)
        .await;
    assert_eq!(seed_rep.files_imported, 1);
    let owned_id = rig.owned_tracks()[0].0.clone();
    rig.db
        .db()
        .write_blocking(Lane::Background, "test.mark_owned_md5_fail", move |tx| {
            let rev: String = tx.query_row(
                "SELECT stat_revision FROM local_tracks WHERE id = ?1",
                [&owned_id],
                |row| row.get(0),
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO library_loudness_measurements \
                 (local_track_id, stat_revision, outcome, peak, blocks, measure_version, \
                  measured_at, flac_md5_status) \
                 VALUES (?1, ?2, 'measured', 0.8, X'01', 3, 1700000000000, 'fail')",
                rusqlite::params![owned_id, rev],
            )?;
            Ok::<_, DbError>(())
        })
        .expect("mark owned corrupt md5");

    let dl_clean = rig.downloads.join("clean-replacement");
    std::fs::create_dir_all(&dl_clean).expect("dl_clean");
    let clean_p = dl_clean.join("01 - Track 1.flac");
    write_dynamic_flac_with_amp(&clean_p, 0.92);
    tag_track(
        &clean_p,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    let rep_task = rig.create_task("t-replace-corrupt", "upgrade", None).await;
    let rep_clean = rig
        .acquire
        .landing
        .land(&rep_task, None, rig.landed(vec![clean_p]), false)
        .await;
    assert!(
        matches!(rep_clean.result, LandingResult::Imported { complete: true }),
        "clean equal-tier FLAC must replace corrupt-MD5 owned FLAC, got {rep_clean:?}"
    );
    assert_eq!(rep_clean.files_imported, 1);

    // Case E: Held spectrogram refuses symlinks (404 NotFound) even when the
    // LRU cache already contains an entry for the target file's `(len, mtime)`.
    #[cfg(unix)]
    {
        use droppedneedle_acquire::held::service::HeldError;
        use std::os::unix::fs::symlink;

        let held_dir = rig.acquire.held.folders().held.clone();
        std::fs::create_dir_all(&held_dir).expect("held_dir");
        let real_held = plant_flac_copy(&held_dir, "spec-symlink-test.flac");
        let file_id: i64 = rig
            .db
            .write_background("test.insert_spec_file", move |tx| {
                use droppedneedle_acquire::held::store::{
                    EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
                };
                let rows = HeldRows::new(tx);
                let entry = NewEntry {
                    user_id: Some("u-ada".to_owned()),
                    origin: EntryOrigin::Download,
                    key: GroupKey::for_download("album", None, None, "t-spec-symlink"),
                    release_group_mbid: None,
                    recording_mbid: None,
                    drop_item_id: None,
                    artist_name: Some("Test Artist".to_owned()),
                    album_title: Some("Spec Album".to_owned()),
                };
                let file = NewFile::new(
                    HeldRoot::Held,
                    "spec-symlink-test.flac",
                    Reason::NoAlbumMatch,
                    "soulseek",
                );
                let (_, ids) = rows.hold(&entry, &[file], 1_700_000_000_000)?;
                Ok::<_, DbError>(ids[0].expect("inserted held file id"))
            })
            .await
            .expect("insert spec held file");

        // Warm the LRU cache with the real confined file.
        let warmed = rig
            .acquire
            .held
            .spectrogram(&viewer, file_id, 120, 64)
            .await
            .expect("real held file spectrogram succeeds");
        assert!(warmed.width > 0);

        // Move the real file outside `held_dir` (preserving its exact len & mtime!)
        // and replace the held path with a symlink to it.
        let external = rig.dir.join("external-target.flac");
        std::fs::rename(&real_held, &external).expect("move held file outside root");
        symlink(&external, &real_held).expect("create symlink in held root");

        let res = rig
            .acquire
            .held
            .spectrogram(&viewer, file_id, 120, 64)
            .await;
        assert!(
            matches!(res, Err(HeldError::NotFound(_))),
            "symlinked held file must fail closed with NotFound even on matching cached (len, mtime), got {res:?}"
        );
    }
}

/// Seed owned library tracks from fixture files tagged for `release`.
async fn seed_owned_tracks(
    rig: &ForensicsRig,
    task_id: &str,
    release: &Release,
    files: &[(usize, &str)],
) -> Vec<String> {
    let dir = rig.downloads.join(task_id);
    std::fs::create_dir_all(&dir).expect("seed dir");
    let mut paths = Vec::new();
    for (index, fixture_name) in files {
        let track = &release.tracks[*index];
        let extension = Path::new(fixture_name)
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("flac");
        let path = dir.join(format!(
            "{:02} - {}.{extension}",
            track.position, track.title
        ));
        std::fs::copy(fixture(fixture_name), &path).expect("copy seed");
        tag_track(
            &path,
            "Test Artist",
            "Forensics Album",
            &track.title,
            track.position,
            release.tracks.len() as u32,
            &track.recording_id,
            &track.id,
        );
        paths.push(path);
    }
    let task = rig.create_task(task_id, "user", None).await;
    let report = rig
        .acquire
        .landing
        .land(&task, None, rig.landed(paths), false)
        .await;
    assert_eq!(
        report.files_imported,
        files.len(),
        "seed landing: {report:?}"
    );
    rig.owned_tracks().into_iter().map(|(id, _)| id).collect()
}

/// Store a health-replace plan targeting `owned` track indexes of `release`
/// on the album `album_id`.
async fn set_health_replace_plan(
    rig: &ForensicsRig,
    task_id: &str,
    album_id: &str,
    release: &Release,
    targets: &[(String, u32, u32, usize)],
) {
    let wanted: Vec<serde_json::Value> = targets
        .iter()
        .map(|(_, disc, track, _)| serde_json::json!({"disc": disc, "track": track}))
        .collect();
    let health_targets: Vec<serde_json::Value> = targets
        .iter()
        .map(|(track_id, disc, track, index)| {
            let on = &release.tracks[*index];
            serde_json::json!({
                "local_track_id": track_id,
                "disc": disc,
                "track": track,
                "release_track_mbid": on.id,
                "recording_mbid": on.recording_id,
            })
        })
        .collect();
    let plan: droppedneedle_acquire::downloads::TaskPlan =
        serde_json::from_value(serde_json::json!({
            "release_mbid": release.id,
            "album_wanted": wanted,
            "planned_album": {
                "album_id": album_id,
                "release_mbid": release.id,
                "replace": [],
            },
            "health_replace": { "targets": health_targets },
        }))
        .expect("health replace plan decodes");
    let id = task_id.to_owned();
    rig.acquire
        .journal
        .run("test.health_replace_plan", move |store| {
            store.set_task_plan(&id, &plan, 1_700_000_000.0)
        })
        .await
        .expect("health plan set");
}

fn album_of_track(rig: &ForensicsRig, track_id: &str) -> String {
    rig.db.db().one(
        "SELECT local_album_id FROM local_tracks WHERE id = ?1",
        rusqlite::params![track_id],
    )
}

fn tagged_copy(
    rig: &ForensicsRig,
    dir: &str,
    name: &str,
    release: &Release,
    index: usize,
) -> PathBuf {
    let dir = rig.downloads.join(dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let track = &release.tracks[index];
    let path = dir.join(name);
    std::fs::copy(fixture("flac_full_01.flac"), &path).expect("copy fixture");
    tag_track(
        &path,
        "Test Artist",
        "Forensics Album",
        &track.title,
        track.position,
        release.tracks.len() as u32,
        &track.recording_id,
        &track.id,
    );
    path
}

/// Audio Health replacements always run FLAC MD5, fake-lossless spectral and
/// decode integrity verification even when global landing forensics are Off:
/// a bad MD5 FLAC is held Corrupt, a 1-of-2 suspect transcode is held
/// SuspectTranscode (per-track strict, never Reject), and a truncated MP3 is
/// decode-verified and held Corrupt. A manual pick under Reject caps to Hold.
#[tokio::test]
async fn health_replace_strict_forensics_holds_bad_md5_per_track_transcode_and_truncated_mp3_when_global_off()
 {
    // 1. Bad FLAC MD5 with all global toggles Off.
    let release = build_release(1, 12_000);
    let rig = ForensicsRig::new(release.clone()).await;
    rig.save_download_policy(DownloadPolicy::default());
    let owned = seed_owned_tracks(&rig, "seed-md5", &release, &[(0, "flac_full_01.flac")]).await;
    let album = album_of_track(&rig, &owned[0]);
    rig.create_task("t-health-md5", "edition", None).await;
    set_health_replace_plan(
        &rig,
        "t-health-md5",
        &album,
        &release,
        &[(owned[0].clone(), 1, 1, 0)],
    )
    .await;
    let bad = tagged_copy(&rig, "health-md5", "01 - Track 1.flac", &release, 0);
    write_dynamic_flac(&bad);
    tag_track(
        &bad,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    corrupt_flac_streaminfo_md5(&bad);
    let task = rig
        .acquire
        .journal
        .read_task("t-health-md5")
        .await
        .expect("task read")
        .expect("task exists");
    let report = rig
        .acquire
        .landing
        .land(&task, None, rig.landed(vec![bad]), false)
        .await;
    assert!(
        matches!(
            report.result,
            LandingResult::Held {
                code: Reason::Corrupt,
                ..
            }
        ),
        "strict health-replace must hold bad MD5 with global Off, got {report:?}"
    );
    assert_eq!(report.files_imported, 0);

    // 2. One suspect of two lossless tracks is held under strict per-track
    //    transcode verification even though album consensus is not suspect.
    let release2 = build_release(2, 12_000);
    let rig2 = ForensicsRig::new(release2.clone()).await;
    rig2.save_download_policy(DownloadPolicy::default());
    let owned2 = seed_owned_tracks(
        &rig2,
        "seed-transcode",
        &release2,
        &[(0, "flac_full_01.flac"), (1, "flac_full_02.flac")],
    )
    .await;
    let album2 = album_of_track(&rig2, &owned2[0]);
    rig2.create_task("t-health-transcode", "edition", None)
        .await;
    set_health_replace_plan(
        &rig2,
        "t-health-transcode",
        &album2,
        &release2,
        &[(owned2[0].clone(), 1, 1, 0), (owned2[1].clone(), 1, 2, 1)],
    )
    .await;
    let clean = tagged_copy(&rig2, "health-transcode", "01 - Track 1.flac", &release2, 0);
    write_dynamic_flac(&clean);
    tag_track(
        &clean,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        2,
        &release2.tracks[0].recording_id,
        &release2.tracks[0].id,
    );
    let fake = tagged_copy(&rig2, "health-transcode", "02 - Track 2.flac", &release2, 1);
    write_fake_lossless_16k_flac(&fake);
    tag_track(
        &fake,
        "Test Artist",
        "Forensics Album",
        "Track 2",
        2,
        2,
        &release2.tracks[1].recording_id,
        &release2.tracks[1].id,
    );
    let task2 = rig2
        .acquire
        .journal
        .read_task("t-health-transcode")
        .await
        .expect("task read")
        .expect("task exists");
    let report2 = rig2
        .acquire
        .landing
        .land(&task2, None, rig2.landed(vec![clean, fake]), false)
        .await;
    assert!(
        matches!(
            report2.result,
            LandingResult::Held {
                code: Reason::SuspectTranscode,
                ..
            }
        ),
        "strict per-track transcode must hold 1-of-2 suspect, got {report2:?}"
    );
    assert_eq!(report2.files_imported, 0);

    // 3. Truncated MP3 with measure_dr Off is still decode-verified.
    let release3 = build_release(1, 12_000);
    let rig3 = ForensicsRig::new(release3.clone()).await;
    rig3.save_download_policy(DownloadPolicy::default());
    let owned3 = seed_owned_tracks(&rig3, "seed-mp3", &release3, &[(0, "mp3_full_01.mp3")]).await;
    let album3 = album_of_track(&rig3, &owned3[0]);
    rig3.create_task("t-health-mp3", "edition", None).await;
    set_health_replace_plan(
        &rig3,
        "t-health-mp3",
        &album3,
        &release3,
        &[(owned3[0].clone(), 1, 1, 0)],
    )
    .await;
    let mp3_dir = rig3.downloads.join("health-mp3");
    std::fs::create_dir_all(&mp3_dir).expect("mp3 dir");
    let truncated = mp3_dir.join("01 - Track 1.mp3");
    std::fs::copy(fixture("mp3_full_01.mp3"), &truncated).expect("copy mp3");
    tag_track(
        &truncated,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release3.tracks[0].recording_id,
        &release3.tracks[0].id,
    );
    let mut raw = std::fs::read(&truncated).expect("read mp3");
    let info = raw
        .windows(4)
        .position(|window| window == b"Info")
        .expect("mp3 Info frame");
    // Keep the ID3 tag, Info frame and a few audio frames, but truncate the
    // tail and corrupt the first audio frame's main data so decode fails.
    let audio_start = info + 391;
    raw.truncate((audio_start + 1_500).min(raw.len()));
    let corrupt_end = (audio_start + 80).min(raw.len());
    for byte in &mut raw[audio_start + 40..corrupt_end] {
        *byte = 0xFF;
    }
    std::fs::write(&truncated, raw).expect("write truncated mp3");
    let task3 = rig3
        .acquire
        .journal
        .read_task("t-health-mp3")
        .await
        .expect("task read")
        .expect("task exists");
    let report3 = rig3
        .acquire
        .landing
        .land(&task3, None, rig3.landed(vec![truncated]), false)
        .await;
    assert!(
        matches!(
            report3.result,
            LandingResult::Held {
                code: Reason::Corrupt,
                ..
            }
        ),
        "strict health-replace must decode-verify truncated MP3 with DR Off, got {report3:?}"
    );
    assert_eq!(report3.files_imported, 0);

    // 4. A person-picked automatic attempt caps Reject to Hold.
    let rig4 = ForensicsRig::new(release.clone()).await;
    rig4.save_download_policy(DownloadPolicy {
        flac_md5_check: ForensicGateMode::Reject,
        ..DownloadPolicy::default()
    });
    let owned4 =
        seed_owned_tracks(&rig4, "seed-picked", &release, &[(0, "flac_full_01.flac")]).await;
    let album4 = album_of_track(&rig4, &owned4[0]);
    let pinned_handle = serde_json::to_string(&SourceHandle {
        username: "peer-picked".to_owned(),
        filenames: vec!["Picked\\01 - Track 1.flac".to_owned()],
        release_identity: "slsk:peer-picked:Picked".to_owned(),
        pinned: true,
        ..SourceHandle::new(SourceTag::Soulseek)
    })
    .expect("serialize pinned handle");
    let mut task4 = rig4
        .create_task(
            "t-health-picked",
            "edition",
            Some(("att-picked", &pinned_handle)),
        )
        .await;
    task4.picked_by_person = true;
    set_health_replace_plan(
        &rig4,
        "t-health-picked",
        &album4,
        &release,
        &[(owned4[0].clone(), 1, 1, 0)],
    )
    .await;
    let picked_bad = tagged_copy(&rig4, "health-picked", "01 - Track 1.flac", &release, 0);
    write_dynamic_flac(&picked_bad);
    tag_track(
        &picked_bad,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    corrupt_flac_streaminfo_md5(&picked_bad);
    let report4 = rig4
        .acquire
        .landing
        .land(
            &task4,
            Some("att-picked"),
            rig4.landed(vec![picked_bad]),
            false,
        )
        .await;
    assert!(
        matches!(
            report4.result,
            LandingResult::Held {
                code: Reason::Corrupt,
                ..
            }
        ),
        "manual pick under strict health-replace must cap Reject to Hold, got {report4:?}"
    );
}

/// Strict health-replace forensics with global gates set to Reject: an
/// automatic corrupt FLAC MD5 stays a destructive Reject for auto-failover,
/// an automatic 1-of-2 suspect transcode stays Hold, and a curator
/// `Gate::PersonChoseAlbum` match caps Reject to Hold.
#[tokio::test]
async fn health_replace_strict_forensics_reject_paths() {
    // 1. Automatic non-picked corrupt FLAC MD5 stays Reject.
    let release = build_release(1, 12_000);
    let rig = ForensicsRig::new(release.clone()).await;
    rig.save_download_policy(DownloadPolicy::default());
    let owned =
        seed_owned_tracks(&rig, "seed-rej-md5", &release, &[(0, "flac_full_01.flac")]).await;
    let album = album_of_track(&rig, &owned[0]);
    rig.create_task("t-health-rej-md5", "edition", None).await;
    set_health_replace_plan(
        &rig,
        "t-health-rej-md5",
        &album,
        &release,
        &[(owned[0].clone(), 1, 1, 0)],
    )
    .await;
    rig.save_download_policy(DownloadPolicy {
        flac_md5_check: ForensicGateMode::Reject,
        ..DownloadPolicy::default()
    });
    let bad = tagged_copy(&rig, "health-rej-md5", "01 - Track 1.flac", &release, 0);
    write_dynamic_flac(&bad);
    tag_track(
        &bad,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release.tracks[0].recording_id,
        &release.tracks[0].id,
    );
    corrupt_flac_streaminfo_md5(&bad);
    let task = rig
        .acquire
        .journal
        .read_task("t-health-rej-md5")
        .await
        .expect("task read")
        .expect("task exists");
    let report = rig
        .acquire
        .landing
        .land(&task, None, rig.landed(vec![bad]), false)
        .await;
    match report.result {
        LandingResult::Rejected(rejection) => {
            assert_eq!(rejection.code, Reason::Corrupt);
            assert_eq!(rejection.disposition, Disposition::Permanent);
        }
        other => panic!("automatic corrupt MD5 under Reject must stay Reject, got {other:?}"),
    }
    assert_eq!(report.files_imported, 0);

    // 2. Automatic non-picked 1-of-2 suspect transcode stays Hold.
    let release2 = build_release(2, 12_000);
    let rig2 = ForensicsRig::new(release2.clone()).await;
    rig2.save_download_policy(DownloadPolicy::default());
    let owned2 = seed_owned_tracks(
        &rig2,
        "seed-rej-transcode",
        &release2,
        &[(0, "flac_full_01.flac"), (1, "flac_full_02.flac")],
    )
    .await;
    let album2 = album_of_track(&rig2, &owned2[0]);
    rig2.create_task("t-health-rej-transcode", "edition", None)
        .await;
    set_health_replace_plan(
        &rig2,
        "t-health-rej-transcode",
        &album2,
        &release2,
        &[(owned2[0].clone(), 1, 1, 0), (owned2[1].clone(), 1, 2, 1)],
    )
    .await;
    rig2.save_download_policy(DownloadPolicy {
        lossless_transcode_check: ForensicGateMode::Reject,
        ..DownloadPolicy::default()
    });
    let clean = tagged_copy(
        &rig2,
        "health-rej-transcode",
        "01 - Track 1.flac",
        &release2,
        0,
    );
    write_dynamic_flac(&clean);
    tag_track(
        &clean,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        2,
        &release2.tracks[0].recording_id,
        &release2.tracks[0].id,
    );
    let fake = tagged_copy(
        &rig2,
        "health-rej-transcode",
        "02 - Track 2.flac",
        &release2,
        1,
    );
    write_fake_lossless_16k_flac(&fake);
    tag_track(
        &fake,
        "Test Artist",
        "Forensics Album",
        "Track 2",
        2,
        2,
        &release2.tracks[1].recording_id,
        &release2.tracks[1].id,
    );
    let task2 = rig2
        .acquire
        .journal
        .read_task("t-health-rej-transcode")
        .await
        .expect("task read")
        .expect("task exists");
    let report2 = rig2
        .acquire
        .landing
        .land(&task2, None, rig2.landed(vec![clean, fake]), false)
        .await;
    assert!(
        matches!(
            report2.result,
            LandingResult::Held {
                code: Reason::SuspectTranscode,
                ..
            }
        ),
        "per-track suspect transcode under Reject must stay Hold, got {report2:?}"
    );
    assert_eq!(report2.files_imported, 0);

    // 3. Curator Match (`Gate::PersonChoseAlbum`) caps Reject to Hold.
    let release3 = build_release(1, 12_000);
    let rig3 = ForensicsRig::new(release3.clone()).await;
    rig3.save_download_policy(DownloadPolicy::default());
    let owned3 = seed_owned_tracks(
        &rig3,
        "seed-rej-match",
        &release3,
        &[(0, "flac_full_01.flac")],
    )
    .await;
    let album3 = album_of_track(&rig3, &owned3[0]);
    rig3.create_task("t-health-rej-match", "edition", None)
        .await;
    set_health_replace_plan(
        &rig3,
        "t-health-rej-match",
        &album3,
        &release3,
        &[(owned3[0].clone(), 1, 1, 0)],
    )
    .await;
    rig3.save_download_policy(DownloadPolicy {
        flac_md5_check: ForensicGateMode::Reject,
        ..DownloadPolicy::default()
    });
    let held_root = rig3.acquire.held.folders().held.clone();
    std::fs::create_dir_all(&held_root).expect("held root");
    let held_path = plant_flac_copy(&held_root, "health-match-reject.flac");
    tag_track(
        &held_path,
        "Test Artist",
        "Forensics Album",
        "Track 1",
        1,
        1,
        &release3.tracks[0].recording_id,
        &release3.tracks[0].id,
    );
    corrupt_flac_streaminfo_md5(&held_path);
    let entry_id = rig3
        .db
        .write_background("test.insert_health_match_reject", move |tx| {
            use droppedneedle_acquire::held::store::{
                EntryOrigin, GroupKey, HeldRoot, HeldRows, NewEntry, NewFile,
            };
            let rows = HeldRows::new(tx);
            let entry = NewEntry {
                user_id: Some("u-ada".to_owned()),
                origin: EntryOrigin::Download,
                key: GroupKey::Album(RG_ID.to_owned()),
                release_group_mbid: Some(RG_ID.to_owned()),
                recording_mbid: None,
                drop_item_id: None,
                artist_name: Some("Test Artist".to_owned()),
                album_title: Some("Forensics Album".to_owned()),
            };
            let mut file = NewFile::new(
                HeldRoot::Held,
                "health-match-reject.flac",
                Reason::NoAlbumMatch,
                "soulseek",
            );
            file.source_task_id = Some("t-health-rej-match".to_owned());
            let (entry_id, _) = rows.hold(&entry, &[file], 1_700_000_000_000)?;
            Ok::<_, DbError>(entry_id)
        })
        .await
        .expect("insert held health replacement");
    let viewer = HeldViewer {
        user_id: "u-ada".to_owned(),
        admin: true,
    };
    let acted = rig3
        .acquire
        .held
        .match_album(&viewer, entry_id, RG_ID, None, "u-ada")
        .await
        .expect("match runs");
    assert_eq!(acted.imported, 0);
    assert_eq!(
        acted.held,
        vec![Reason::Corrupt],
        "curator match under Reject must cap to Hold"
    );
}

/// A health-replace task skips past corrupt and suspect-transcode copies even
/// while global landing forensics are Off.
#[tokio::test]
async fn health_replace_automatic_blocklist_skips_corrupt_and_suspect_copies_when_forensics_off() {
    use droppedneedle_acquire::downloads::landing_rows::{ImportDecisionRow, ImportOutcome};

    let release = build_release(1, 12_000);
    let rig = ForensicsRig::new(release.clone()).await;
    rig.save_download_policy(DownloadPolicy::default());
    let health_task = rig.create_task("t-health-block", "edition", None).await;
    let normal_task = rig.create_task("t-normal-block", "edition", None).await;
    set_health_replace_plan(
        &rig,
        "t-health-block",
        "al-block",
        &release,
        &[("track-block".to_owned(), 1, 1, 0)],
    )
    .await;
    let corrupt_handle = sample_soulseek_handle("peer-corrupt", "CorruptAlbum");
    let suspect_handle = sample_soulseek_handle("peer-suspect", "SuspectAlbum");
    rig.acquire
        .journal
        .run("test.health_blocklist", move |store| {
            for (attempt, handle, reason) in [
                ("att-corrupt", corrupt_handle, Reason::Corrupt),
                ("att-suspect", suspect_handle, Reason::SuspectTranscode),
            ] {
                store.insert_attempt(
                    attempt,
                    "t-health-block",
                    "soulseek",
                    0,
                    "",
                    &handle,
                    AttemptState::Complete,
                    1_000.0,
                )?;
                store.record_import_decision(&ImportDecisionRow {
                    task_id: "t-health-block".to_owned(),
                    attempt_id: Some(attempt.to_owned()),
                    outcome: ImportOutcome::Rejected,
                    reason_code: Some(reason),
                    checks_json: "[]".to_owned(),
                    missing_positions: "[]".to_owned(),
                    decided_at: 1_000.0,
                    ..Default::default()
                })?;
            }
            Ok(())
        })
        .await
        .expect("rejected copies record");

    let normal = rig
        .acquire
        .journal
        .read_automatic_blocklist(&normal_task, &SourceTag::Soulseek, 1_700_000_100.0)
        .await
        .expect("normal blocklist");
    assert!(
        !normal.blocks_file("peer-corrupt", "CorruptAlbum\\01 - Track 1.flac")
            && !normal.blocks_file("peer-suspect", "SuspectAlbum\\01 - Track 1.flac"),
        "global Off keeps corrupt and suspect copies off the ordinary automatic blocklist"
    );
    let health = rig
        .acquire
        .journal
        .read_automatic_blocklist(&health_task, &SourceTag::Soulseek, 1_700_000_100.0)
        .await
        .expect("health blocklist");
    assert!(
        health.blocks_file("peer-corrupt", "CorruptAlbum\\01 - Track 1.flac"),
        "health replace always skips previously rejected corrupt copies"
    );
    assert!(
        health.blocks_file("peer-suspect", "SuspectAlbum\\01 - Track 1.flac"),
        "health replace always skips previously rejected suspect-transcode copies"
    );
}
