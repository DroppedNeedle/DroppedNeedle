# Files, Library Management, Scanning, Imports and Audio Guide

Read before editing `server/library/**`, `server/acquire/src/landing/**`,
`server/acquire/src/import_folder/**`, `server/sound/**`, or any file mutation,
symlink, recycle bin, tag, loudness, sound, or `EditionMode` path.
(`server/scripts/library-file-gate.sh` enforces publisher-only writes in
`library/src`; `source_gates.rs` guards sound-vector isolation.)

## Staged publisher and file safety

- Every library file mutation (tags, artwork, renames, moves, removals, Undo)
  goes through `server/library/src/publish/`, keeping crash-injection tests.
- **OS non-overwrite**: enforce via OS placement (`RENAME_NOREPLACE`), never
  TOCTOU pre-checks. Archive extraction rejects traversal/symlinks and enforces
  size caps.
- **Durable journaling**: write the `Durable` journal row before moving any
  file, preserve permission bits, and record every newly created directory right
  after creation. Unwinds remove only those new empty directories; completed
  removals remove empty folders left behind up to the library root (never
  through symlinks or offline roots).
- **Symlink confinement**: admin-configured roots (library folder, recycle bin)
  may traverse symlinks, nothing beneath them may. All reads/copies/unlinks go
  through `kernel/src/beneath.rs` (`open_file_beneath`) or
  `acquire/src/landing/confine.rs`. Offline or overlapping roots take no file
  writes. Sole followed symlink: a root's `.recycle`, verified outside all
  library and download folders.
- **Archive cover replace** (sole opt-in overwrite): with "Use the edition's
  archive cover" on, a run may replace the single `cover.*` in an album's
  exclusive folder (never a shared folder) with Cover Art Archive front art for
  an accepted exact release not marked "Looks wrong", via the publisher (old
  file goes to recycle bin; Undo/Restore restores it).

## Recycle bin and removals

- An unreachable or unmarked configured recycle bin makes removals and upgrades
  wait; never fall back to `.recycle`. A path with prior records/v2 usage and no
  DroppedNeedle marker waits until an admin accepts and marks it.
- Removals move matching sidecars alongside music and Put back restores them
  (track sidecars only when no music of that stem remains; folder sidecars only
  when no music remains below).
- Permanently delete a bin copy only when its recorded identity (dev, inode,
  size, mtime, ctime) or bytes match the plan hash (sole exception: unreferenced
  v2 dated folders at top of a marked bin holding plain files only).

## Library management, tags and publish freshness

Read the owning module's `//!` for detailed mechanics:

- **Single-write import coordination**: `TypedLibrary` keeps independent
  per-aspect import switches (`import_write_tags`, `import_embed_artwork`,
  `import_external_cover`, `import_move_sidecars`) decoupled from
  `LocalMetadata` so imports and automatic management write once.
- **Folder casing**: `library/src/publish/paths.rs` (`AncestorDirCache`,
  `FOLDER_CASE_COLLISION`, `InFlightRegistry::try_claim_with_ancestors`).
- **Custom & unmatched local-tag management**: `library/src/management/custom.rs`
  (`custom:` and `local:` manifests without fake MBIDs).
- **Already-organized & folder art tracking**: `library/src/management/organized.rs`
  (`applied_folder_artwork_hash`). Unmatched (`local:`) folder covers load
  strictly via `open_file_beneath` after validating track-folder membership and
  rejecting recycle bins.
- **Inline publish freshness**: `commit_bundle` refreshes `local_tracks`,
  `library_folder_digests`, and live `WatcherState` inline, and carries forward
  `library_loudness_measurements` and `library_sound_analyses` across pure moves
  and `AudioDigest`-verified tag writes.
- **Tag rules & healing**: `library/src/tags/save/mod.rs` (ID3v2.3 preservation /
  v2.4 upgrade, Vorbis UTF-8 healing via opt-in `normalize_tags` with
  `AudioDigest` verification + header-only `UndoDir`, unrelated tags preserved;
  intra-album swaps stage through `.swap-bak` / `SwapSource`; `drop_import::put_off`
  preserves `Reason::TagsUnsupported` with sanitized detail and no temp paths).
- **Previews, deferred sources & Undo**: manual Apply uses the exact sealed
  preview (sole exception: cache-only fill-in in
  `library/src/management/fill_in.rs`; deferred vs unasked rules in
  `library/src/management/enrich.rs`). Unapplied previews drop items 1 day after
  expiry. Never treat Undo as a rollback of later external edits.
- **Publish checks & `catalog_revision`**: re-check track root, path,
  availability, stat revision, album, and identity before staging and inside
  commit. Bump `catalog_revision` inside catalog-changing commits
  (`bump_catalog`; plugin file add/take-back skips it; `raise_catalog` on
  removal, never lowered). Background loops wait on `Db::commits`, not timers.

## Scanning, landings and import folder

- **Small-machine envelope (2 CPU / 1 GB RAM / 100k tracks)**: stream directory
  walks and tag reads in bounded batches; avoid holding whole-library maps in
  RAM. Yield loudness and sound analysis CPU work to scans and active transcodes.
- **Live albums & forgetting**: web UI lists live albums with files via
  `owned_album!` (`library/src/identity/sql.rs`). Empty-album forgetting and
  1-day duplicate pruning live in `library/src/removal/forget.rs`.
- **Scan missingness & moves**: missingness is judged once (`walked_past!` /
  `refused_scope!` in `library/src/scan/sqlite_store/`), never over open publish
  journals or refused links. Moved-track continuation runs only in the late pass
  (`scan_end_continue_moved`). Untagged album artist uses `untagged_album_artist`
  (`library/src/scan/naming.rs`), preserving existing plain rows to avoid splits.
- **`EditionMode::AnyOfGroup` vs `Pinned`** (on `TaskPlan` and `JobPayload`):
  default 1-click downloads and upgrades of unsettled copies use `AnyOfGroup`
  (any official release in the group accepted); explicit user picks,
  `Manual`/v2-pinned copies, and missing-track/settled upgrades use `Pinned`.
  A `Pinned` download tagged as another pressing of the same group with
  identical track count and canonical MB recordings retags to the pinned edition
  (or holds if tags can't be written); genuine mismatches hold when
  person-picked and fail over when automatic. Legacy `plan_json` without
  `edition_mode` keeps `planned_album`/`is_for` guards and falls back to
  `release_preferred` (absent = pin).
- **Local-only imports, joining & import folder**: acquire never replaces files
  on tag-refused or mixed-group albums. Local-only placement applies only to
  unmatched uploads/import-folder drops with unanimous album + album artist and
  no matching live album (never to failed downloads). Unpinned landings join an
  accepted/person-chosen live copy on the same release holding none of those
  tracks - person's choice first then oldest (never guesses, other editions,
  custom editions, or empty copies). Import folder rules live in
  `acquire/src/import_folder/mod.rs`.

## Loudness and sound analysis

- **Loudness** (`library/src/loudness/`): reads via `beneath.rs`, never writes
  files, valid while `stat_revision` matches (tag writes also verify live size/
  mtime). Web player reads `/api/v3/library/tracks/{id}/loudness` (measured
  first, tags second; album loudness computed on read).
- **Sound analysis** (`library/src/sound/` + `sound/src/`): embedded SHA-256
  verified ONNX `MSD_musicnn` (never downloaded), admin opt-in (off by default),
  reads via `beneath.rs`, swaps new versions in only at full indexed coverage.

## Hard boundaries

- Scanning, identification, loudness, and sound analysis never write music
  files - read-only pipeline guarantee.
- Never overwrite an occupied destination automatically or follow symlinks under
  library, bin, download, or import roots - data loss and traversal prevention.
- Never fall back to `.recycle` when a configured recycle bin is unreachable or
  unmarked - prevents writing into the wrong mount.
- Never join, merge, or deduplicate tracks on sound vectors - vectors are
  similarity only, never identity.
