-- no-transaction
PRAGMA foreign_keys=OFF;

BEGIN IMMEDIATE;

-- Rebuild library_publish_journal to support swap set-aside backups
-- (`source_backup`), two-hop case-only directory renames (`dir_rename`),
-- and undone commit attribution (`undone`), preserving rowids, child
-- foreign keys, indexes, views and triggers. Also add sidecar baseline
-- tracking and the partial local_track_id index on media_playback_events.

CREATE TEMP TABLE _m0193_guard_fk_off (
    ok INTEGER CONSTRAINT guard_foreign_keys_off CHECK (ok = 1)
);
INSERT INTO _m0193_guard_fk_off
SELECT (SELECT foreign_keys FROM pragma_foreign_keys) = 0;

CREATE TEMP TABLE _m0193_guard_version (
    ok INTEGER CONSTRAINT guard_not_applied_yet CHECK (ok = 1)
);
INSERT INTO _m0193_guard_version
SELECT (SELECT user_version FROM pragma_user_version) < 193;

CREATE TEMP TABLE _m0193_pre_orphans (
    child TEXT,
    child_rowid INTEGER,
    parent TEXT
);
INSERT INTO _m0193_pre_orphans (child, child_rowid, parent)
SELECT "table", "rowid", parent FROM pragma_foreign_key_check;
CREATE INDEX _m0193_pre_orphans_key
    ON _m0193_pre_orphans (child, child_rowid, parent);

CREATE TABLE library_publish_journal_new (
    id TEXT PRIMARY KEY,
    bundle_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN (
        'audio','sidecar','artwork','output','delete','remove','put_back','add','dir_rename'
    )),
    source_root TEXT,
    source_rel TEXT,
    dest_root TEXT NOT NULL,
    dest_rel TEXT NOT NULL,
    staged TEXT NOT NULL,
    backup TEXT,
    source_backup TEXT,
    source_sha256 TEXT,
    staged_sha256 TEXT NOT NULL,
    track_id TEXT,
    state TEXT NOT NULL CHECK(state IN (
        'prepared','staged','published','committed','cleaned','compensated','needs_attention',
        'cleanup_pending'
    )),
    seq INTEGER NOT NULL DEFAULT 0,
    fence_revision INTEGER,
    commit_as TEXT CHECK (commit_as IN ('managed', 'imported', 'undone'))
) STRICT;

INSERT INTO library_publish_journal_new (
    rowid, id, bundle_id, kind, source_root, source_rel, dest_root, dest_rel,
    staged, backup, source_backup, source_sha256, staged_sha256, track_id,
    state, seq, fence_revision, commit_as
)
SELECT
    rowid, id, bundle_id, kind, source_root, source_rel, dest_root, dest_rel,
    staged, backup, NULL, source_sha256, staged_sha256, track_id,
    state, seq, fence_revision, commit_as
FROM library_publish_journal;

-- Views and triggers on other tables that reference library_publish_journal
-- must go before the drop/rename so SQLite's schema check passes, then
-- come back verbatim below.
DROP TRIGGER trg_library_publish_outputs_refresh;
DROP TRIGGER trg_library_publish_resolution_fence;
DROP VIEW library_publish_outputs_rule;

DROP TABLE library_publish_journal;

ALTER TABLE library_publish_journal_new RENAME TO library_publish_journal;

CREATE INDEX idx_library_publish_journal_bundle
    ON library_publish_journal(bundle_id);

CREATE INDEX idx_library_publish_journal_fence
    ON library_publish_journal(fence_revision) WHERE fence_revision IS NOT NULL;

CREATE INDEX idx_library_publish_journal_state
    ON library_publish_journal(state);

CREATE INDEX idx_library_publish_journal_track
    ON library_publish_journal(track_id) WHERE track_id IS NOT NULL;

CREATE INDEX idx_library_publish_journal_open
    ON library_publish_journal(state, source_rel)
    WHERE state NOT IN ('cleaned', 'compensated', 'needs_attention');

CREATE VIEW library_publish_outputs_rule
    (journal_id, bundle_id, item_index, output_index, track_id, dest_root, dest_rel,
     sha256, size, kind) AS
SELECT j.id, j.bundle_id, i.key, x.key, json_extract(CASE WHEN i.type = 'object' THEN i.value ELSE '{}' END, '$.track_id'),
       j.dest_root, j.dest_rel, j.staged_sha256, json_extract(CASE WHEN x.type = 'object' THEN x.value ELSE '{}' END, '$.size'),
       json_extract(CASE WHEN x.type = 'object' THEN x.value ELSE '{}' END, '$.kind')
FROM library_publish_journal j
JOIN library_publish_operations o ON o.bundle_id = j.bundle_id
JOIN json_each(CASE WHEN json_valid(o.bundle_json) THEN o.bundle_json ELSE '{}' END,
               '$.items') i
JOIN json_each(CASE WHEN i.type = 'object' THEN i.value ELSE '{}' END, '$.outputs') x
WHERE j.kind = 'output'
  AND json_extract(CASE WHEN x.type = 'object' THEN x.value ELSE '{}' END, '$.dest_root') = j.dest_root
  AND json_extract(CASE WHEN x.type = 'object' THEN x.value ELSE '{}' END, '$.dest_rel') = j.dest_rel
  AND json_extract(CASE WHEN x.type = 'object' THEN x.value ELSE '{}' END, '$.sha256') = j.staged_sha256
  AND json_extract(CASE WHEN x.type = 'object' THEN x.value ELSE '{}' END, '$.kind') IN ('artwork', 'lyrics')
  AND typeof(json_extract(CASE WHEN x.type = 'object' THEN x.value ELSE '{}' END, '$.size')) = 'integer'
  AND json_extract(CASE WHEN x.type = 'object' THEN x.value ELSE '{}' END, '$.size') >= 0
  AND json_extract(CASE WHEN x.type = 'object' THEN x.value ELSE '{}' END, '$.put_back') IS NOT 1
  AND typeof(json_extract(CASE WHEN i.type = 'object' THEN i.value ELSE '{}' END, '$.track_id')) = 'text'
  AND EXISTS (SELECT 1 FROM library_publish_journal k
              WHERE k.bundle_id = j.bundle_id
                AND k.state IN ('committed', 'cleanup_pending', 'cleaned'));

CREATE TRIGGER trg_library_publish_journal_fence_insert
AFTER INSERT ON library_publish_journal
WHEN NEW.track_id IS NOT NULL OR NEW.kind = 'remove'
BEGIN
    UPDATE library_scan_fences SET revision = revision + 1 WHERE singleton = 1;
    UPDATE library_publish_journal
        SET fence_revision = (SELECT revision FROM library_scan_fences WHERE singleton = 1)
        WHERE id = NEW.id;
END;

CREATE TRIGGER trg_library_publish_journal_fence_state
AFTER UPDATE OF state ON library_publish_journal
WHEN NEW.state IS NOT OLD.state AND (NEW.track_id IS NOT NULL OR NEW.kind = 'remove')
BEGIN
    UPDATE library_scan_fences SET revision = revision + 1 WHERE singleton = 1;
    UPDATE library_publish_journal
        SET fence_revision = (SELECT revision FROM library_scan_fences WHERE singleton = 1)
        WHERE id = NEW.id;
END;

CREATE TRIGGER trg_library_publish_resolution_fence
AFTER INSERT ON library_publish_resolutions
WHEN EXISTS (
    SELECT 1 FROM library_publish_journal
    WHERE bundle_id = NEW.bundle_id
      AND (track_id IS NOT NULL OR kind = 'remove')
)
BEGIN
    UPDATE library_scan_fences SET revision = revision + 1 WHERE singleton = 1;
    UPDATE library_publish_journal
        SET fence_revision = (SELECT revision FROM library_scan_fences WHERE singleton = 1)
        WHERE bundle_id = NEW.bundle_id
          AND (track_id IS NOT NULL OR kind = 'remove');
END;

CREATE TRIGGER trg_library_publish_outputs_refresh
INSTEAD OF INSERT ON library_publish_outputs_refresh
WHEN NEW.journal_id IS NOT NULL
BEGIN
    INSERT INTO library_publish_outputs
        (journal_id, bundle_id, item_index, output_index, track_id, dest_root, dest_rel,
         sha256, size, kind)
    SELECT journal_id, bundle_id, item_index, output_index, track_id, dest_root, dest_rel,
           sha256, size, kind
    FROM library_publish_outputs_rule WHERE journal_id = NEW.journal_id
    ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER trg_library_publish_outputs_landed
AFTER UPDATE OF state ON library_publish_journal
WHEN NEW.kind = 'output'
 AND NEW.state IN ('committed', 'cleanup_pending', 'cleaned')
 AND OLD.state NOT IN ('committed', 'cleanup_pending', 'cleaned')
BEGIN
    INSERT INTO library_publish_outputs_refresh (journal_id) VALUES (NEW.id);
END;

CREATE TABLE library_publish_sidecar_baselines (
    track_id TEXT NOT NULL,
    original_root TEXT NOT NULL,
    original_rel TEXT NOT NULL,
    current_root TEXT NOT NULL,
    current_rel TEXT NOT NULL,
    original_sha256 TEXT NOT NULL,
    original_size_bytes INTEGER NOT NULL CHECK (original_size_bytes >= 0),
    blob_sha256 TEXT,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (track_id, original_root, original_rel)
) STRICT;

CREATE INDEX idx_library_publish_sidecar_baselines_current
    ON library_publish_sidecar_baselines(current_root, current_rel);

CREATE INDEX idx_media_playback_events_local_track_id
    ON media_playback_events(local_track_id)
    WHERE local_track_id IS NOT NULL;

CREATE TEMP TABLE _m0193_guard_no_new_orphans (
    ok INTEGER CONSTRAINT guard_no_new_orphans CHECK (ok = 1)
);
INSERT INTO _m0193_guard_no_new_orphans
SELECT NOT EXISTS (
    SELECT 1 FROM (
        SELECT "table" AS child, "rowid" AS child_rowid, parent, COUNT(*) AS found
        FROM pragma_foreign_key_check
        GROUP BY 1, 2, 3
    ) AS now
    WHERE now.found > (
        SELECT COUNT(*) FROM _m0193_pre_orphans saved
        WHERE saved.child = now.child
          AND saved.child_rowid IS now.child_rowid
          AND saved.parent = now.parent
    )
);

DROP TABLE _m0193_guard_no_new_orphans;
DROP TABLE _m0193_pre_orphans;
DROP TABLE _m0193_guard_version;
DROP TABLE _m0193_guard_fk_off;

PRAGMA user_version = 193;

COMMIT;

PRAGMA foreign_keys=ON;
