-- Add v3 audio forensics, mastering metrics, and 80-bin waveform columns to
-- library_loudness_measurements, sparse 100k indexes for Audio Health and
-- playback failure radar, and widen acquire_held_files for forensic hold
-- reasons and persisted forensic evidence. No table references
-- acquire_held_files, so it is rebuilt safely inside the runner's transaction.

ALTER TABLE library_loudness_measurements ADD COLUMN dr_score REAL
    CHECK (dr_score IS NULL OR (outcome = 'measured' AND dr_score >= 0.0 AND dr_score <= 60.0));
ALTER TABLE library_loudness_measurements ADD COLUMN lra_lu REAL
    CHECK (lra_lu IS NULL OR (outcome = 'measured' AND lra_lu >= 0.0 AND lra_lu <= 100.0));
ALTER TABLE library_loudness_measurements ADD COLUMN true_peak_dbtp REAL
    CHECK (true_peak_dbtp IS NULL OR (outcome = 'measured' AND true_peak_dbtp >= -120.0 AND true_peak_dbtp <= 24.0));
ALTER TABLE library_loudness_measurements ADD COLUMN flac_md5_status TEXT
    CHECK (flac_md5_status IS NULL OR (outcome = 'measured' AND flac_md5_status IN ('pass', 'fail', 'unset')));
ALTER TABLE library_loudness_measurements ADD COLUMN transcode_verdict TEXT
    CHECK (transcode_verdict IS NULL OR (outcome = 'measured' AND transcode_verdict IN ('clean', 'suspect', 'upsampled_hires', 'inconclusive')));
ALTER TABLE library_loudness_measurements ADD COLUMN spectral_cutoff_hz INTEGER
    CHECK (spectral_cutoff_hz IS NULL OR (outcome = 'measured' AND spectral_cutoff_hz >= 0));
ALTER TABLE library_loudness_measurements ADD COLUMN transcode_confidence REAL
    CHECK (transcode_confidence IS NULL OR (outcome = 'measured' AND transcode_confidence >= 0.0 AND transcode_confidence <= 1.0));
ALTER TABLE library_loudness_measurements ADD COLUMN bit_depth_padded INTEGER
    CHECK (bit_depth_padded IS NULL OR (outcome = 'measured' AND bit_depth_padded IN (0, 1)));
ALTER TABLE library_loudness_measurements ADD COLUMN effective_bit_depth INTEGER
    CHECK (effective_bit_depth IS NULL OR (outcome = 'measured' AND effective_bit_depth BETWEEN 1 AND 64));
ALTER TABLE library_loudness_measurements ADD COLUMN unmeasurable_reason TEXT
    CHECK (unmeasurable_reason IS NULL OR (outcome = 'unmeasurable' AND unmeasurable_reason IN ('undecodable', 'truncated', 'out_of_time', 'reshaped')));
ALTER TABLE library_loudness_measurements ADD COLUMN waveform BLOB
    CHECK (waveform IS NULL OR (outcome = 'measured' AND length(waveform) <= 256));

CREATE INDEX idx_loudness_version_outcome
    ON library_loudness_measurements(measure_version, outcome);

CREATE INDEX idx_loudness_issues_corrupt_md5
    ON library_loudness_measurements(measured_at DESC, local_track_id DESC, stat_revision)
    WHERE flac_md5_status = 'fail';

CREATE INDEX idx_loudness_issues_unmeasurable
    ON library_loudness_measurements(measured_at DESC, local_track_id DESC, stat_revision)
    WHERE outcome = 'unmeasurable';

CREATE INDEX idx_loudness_issues_transcode
    ON library_loudness_measurements(measured_at DESC, local_track_id DESC, stat_revision)
    WHERE transcode_verdict = 'suspect';

CREATE INDEX idx_loudness_issues_padded
    ON library_loudness_measurements(measured_at DESC, local_track_id DESC, stat_revision)
    WHERE bit_depth_padded = 1;

CREATE INDEX idx_media_playback_events_failed_track
    ON media_playback_events(local_track_id, ended_at DESC)
    WHERE ended_by = 'failed' AND local_track_id IS NOT NULL;

CREATE TABLE acquire_held_files_new (
    id INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL REFERENCES acquire_held_entries(id) ON DELETE CASCADE,
    root TEXT NOT NULL CHECK (root IN ('held', 'drop', 'import')),
    path TEXT NOT NULL,
    original_name TEXT NOT NULL,
    release_mbid TEXT,
    release_track_mbid TEXT,
    recording_mbid TEXT,
    disc_number INTEGER,
    track_number INTEGER,
    track_title TEXT,
    file_format TEXT,
    duration_seconds REAL,
    expected_duration_seconds REAL,
    evidence_title TEXT,
    evidence_artist TEXT,
    evidence_score REAL,
    source TEXT NOT NULL,
    source_task_id TEXT,
    reason TEXT NOT NULL CHECK (reason IN (
        'weak_match', 'no_artist_evidence', 'mostly_unmatched', 'tag_mismatch',
        'fingerprint_mismatch', 'fingerprint_unconfirmed', 'album_version_only',
        'no_release', 'no_tracks', 'corrupt', 'version_lower_quality',
        'no_better_than_yours', 'owned_elsewhere', 'owned_on_album', 'album_needs_check',
        'no_album_match', 'album_not_found', 'tags_disagree', 'not_chosen_edition',
        'samples', 'too_many_files', 'interrupted', 'import_failed',
        'held_by_earlier_version', 'format_not_listed', 'suspect_transcode',
        'lower_dynamic_range', 'target_occupied',
        'upgrade_blocked', 'library_changed', 'library_unavailable',
        'naming_script_failed', 'library_folder_missing', 'library_off', 'local_fault',
        'tags_unsupported', 'musicbrainz_unavailable', 'acoustid_unavailable')),
    reason_detail TEXT,
    state TEXT NOT NULL CHECK (state IN ('held', 'imported', 'already_owned', 'discarded')),
    created_at INTEGER NOT NULL,
    resolved_at INTEGER,
    file_size INTEGER,
    file_modified_at INTEGER,
    sample_rate INTEGER,
    bit_depth INTEGER,
    bit_rate INTEGER,
    forensic_dr_score REAL CHECK (forensic_dr_score IS NULL OR (forensic_dr_score >= 0.0 AND forensic_dr_score <= 60.0)),
    forensic_existing_dr_score REAL CHECK (forensic_existing_dr_score IS NULL OR (forensic_existing_dr_score >= 0.0 AND forensic_existing_dr_score <= 60.0)),
    forensic_cutoff_hz INTEGER CHECK (forensic_cutoff_hz IS NULL OR forensic_cutoff_hz >= 0),
    forensic_confidence REAL CHECK (forensic_confidence IS NULL OR (forensic_confidence >= 0.0 AND forensic_confidence <= 1.0)),
    forensic_md5_mismatch INTEGER CHECK (forensic_md5_mismatch IS NULL OR forensic_md5_mismatch IN (0, 1))
) STRICT;

INSERT INTO acquire_held_files_new (
    id, entry_id, root, path, original_name, release_mbid, release_track_mbid,
    recording_mbid, disc_number, track_number, track_title, file_format, duration_seconds,
    expected_duration_seconds, evidence_title, evidence_artist, evidence_score, source,
    source_task_id, reason, reason_detail, state, created_at, resolved_at, file_size,
    file_modified_at, sample_rate, bit_depth, bit_rate)
SELECT
    id, entry_id, root, path, original_name, release_mbid, release_track_mbid,
    recording_mbid, disc_number, track_number, track_title, file_format, duration_seconds,
    expected_duration_seconds, evidence_title, evidence_artist, evidence_score, source,
    source_task_id, reason, reason_detail, state, created_at, resolved_at, file_size,
    file_modified_at, sample_rate, bit_depth, bit_rate
FROM acquire_held_files;

DROP TABLE acquire_held_files;

ALTER TABLE acquire_held_files_new RENAME TO acquire_held_files;

CREATE INDEX idx_acquire_held_files_entry ON acquire_held_files(entry_id, state);

CREATE INDEX idx_acquire_held_files_task ON acquire_held_files(source_task_id, state);

CREATE TRIGGER download_activity_held_file_insert
AFTER INSERT ON acquire_held_files
BEGIN
    UPDATE download_activity_global_revision SET revision = revision + 1 WHERE singleton = 1;
    INSERT INTO download_activity_user_revisions (user_id, revision)
    SELECT user_id, 1 FROM acquire_held_entries
    WHERE id = NEW.entry_id AND user_id IS NOT NULL
    ON CONFLICT(user_id) DO UPDATE SET revision = revision + 1;
END;

CREATE TRIGGER download_activity_held_file_state
AFTER UPDATE OF state, reason ON acquire_held_files
WHEN OLD.state IS NOT NEW.state OR OLD.reason IS NOT NEW.reason
BEGIN
    UPDATE download_activity_global_revision SET revision = revision + 1 WHERE singleton = 1;
    INSERT INTO download_activity_user_revisions (user_id, revision)
    SELECT user_id, 1 FROM acquire_held_entries
    WHERE id = NEW.entry_id AND user_id IS NOT NULL
    ON CONFLICT(user_id) DO UPDATE SET revision = revision + 1;
END;

PRAGMA user_version = 247;
