# Files, Library Management, Scanning, Imports and Audio Contract

Triggered by: `server/library/**`, `server/acquire/src/landing/**`,
`server/acquire/src/import_folder/**`, `server/sound/**`, or any file
read/write/move/delete, symlink, recycle bin, tag, loudness, or `EditionMode`
change. Product rules here are settled (not up for debate). Read `AGENTS.md`
first.

## Staged publisher and file safety

- Scanning and identification NEVER write music files.
- Every library file mutation (tags, artwork, renames, moves, removals, Undo)
  goes through the staged publisher in `server/library/src/publish/`.
  `server/scripts/library-file-gate.sh` enforces no bypasses in `library/src`.
- Publisher phases keep their crash-injection tests. Archive extraction rejects
  path traversal and symlinks and enforces size limits.
- **OS-enforced non-overwrite**: never overwrite an occupied destination
  automatically; enforced via OS placement calls (`RENAME_NOREPLACE`), not
  TOCTOU pre-checks (filesystems lacking it warn).
- **Durable journaling**: write the journal row durably (`Durable`) before
  moving any file, preserve file permission bits, and record every directory
  created by a publish right after creation and before writing into it. Forward
  or crash unwind removes ONLY those newly created directories, deepest first
  and only while empty (never pre-existing folders). Completed removals are not
  unwinds and DO remove empty folders left behind up to the library root (never
  through symlinks, never holding other music, never under an offline root).
- **Symlink confinement**: admin-set root paths (library folder, configured
  recycle bin) may traverse symlinks, but nothing beneath them may follow a
  symlink. All reads/copies/unlinks of library, cover, scan folder, download,
  or import files go through the no-follow opener `kernel/src/beneath.rs`
  (`open_file_beneath`) or `acquire/src/landing/confine.rs`. Offline roots or
  roots resolving inside/overlapping another library root take no file changes.
  The sole symlink followed is a library root's `.recycle`, only after verifying
  its target lies outside every library and download folder.
- **Archive cover replace (sole opt-in overwrite exception)**: with "Use the
  edition's archive cover" on, a run may replace the single `cover.*` in an
  album's exclusive folder (never a shared folder) with Cover Art Archive front
  art for an accepted exact release not marked "Looks wrong", via the publisher
  (old file goes to recycle bin; Undo and Restore originals restore it).

## Recycle bin and removals

- An unreachable configured recycle bin makes removals and upgrades wait; NEVER
  fall back to a library folder's `.recycle`.
- A configured recycle bin is identified by DroppedNeedle's marker file left on
  first use. A path with prior records or v2 usage (or journal copies) but no
  marker (e.g. unmounted share) is treated as absent until an admin explicitly
  accepts and marks it.
- Removals move matching sidecars (folder's Library Management patterns, or
  default list) to the bin alongside music, and Put back restores them.
  Track-named sidecars go only when no other music file of that name remains
  (disk or catalog); folder sidecars go only when no music remains below it. An
  unfinished Put back holds only the bin copies it needs (or might use).
- A bin copy is permanently deleted ONLY when its recorded identity (device,
  inode, size, mtime, ctime) still matches or its bytes match the plan hash.
  Sole exception: unreferenced v2 entry folders deleted by date in name after
  retention or admin Empty Bin, only at top of `.recycle` or a marked bin, and
  only while holding plain files only.

## Library management, previews, tags and publish freshness

- **Single-write import coordination**: `TypedLibrary` keeps independent
  per-aspect import switches (`import_write_tags`, `import_embed_artwork`,
  `import_external_cover`, `import_move_sidecars`) separate from the import
  naming script and decoupled from `LocalMetadata`, coordinating with automatic
  Library Management so imports write once.
- **Folder casing**: imports and management canonicalize destination ancestors
  via `publish::paths::canonicalize_existing_ancestors` (`AncestorDirCache`
  shared across one preview or import batch with `begin_album()` per album):
  existing on-disk folders always win, brand-new folders settle to the first
  decided spelling across the batch at any depth, and single-album case-only
  renames stay scoped to that album. Fails closed on symlinks, non-dirs,
  `.recycle`/`.droppedneedle-*`, and twin folders. A publish-time race refuses
  with `PublishError::Collision` carrying `Detail::folder_case` (both full
  folder prefixes), surfaced as `FOLDER_CASE_COLLISION`; serialized via
  `InFlightRegistry::try_claim_with_ancestors`.
- **Unmatched local-tag management**: manual organize and tag editor operate on
  unmatched albums via synthetic `local:<album_id>` manifest
  (`library/src/management/custom.rs`) without minting fake MBIDs; automatic
  runs skip unmatched albums unless `unmatched_albums` is `local_tags`.
- **`already_organized` folder cover tracking**: tracked via
  `library_track_management_state.applied_folder_artwork_hash` (written cover
  `blob_sha256` or folder hash; advanced on zero-artwork wide previews only
  when profile matches and tracks local folder art). Unmatched (`local:`)
  folder covers load strictly via `open_file_beneath` after validating
  track-folder membership and rejecting recycle bins.
- **Inline publish freshness & cache carry-forward**: `commit_bundle` refreshes
  `local_tracks` inline, updates `library_folder_digests` and live
  `WatcherState` after cleanup, and carries forward
  `library_loudness_measurements` and `library_sound_analyses` across pure
  moves and `AudioDigest`-verified tag writes.
- **Safe tag healing & swap placement**: intra-album track swaps/shifts stage
  through `.swap-bak` / `SwapSource` before `RENAME_NOREPLACE`; opt-in
  `normalize_tags` requires `AudioDigest` verification and stores header-only
  raw bytes in `UndoDir`.
- **ID3v2.3 / ID3v2.4 & Vorbis rules**: pure ID3v2.3 MP3s stay ID3v2.3 on
  single-valued writes (`Isrc`/`TSRC` and `IPLS` included) and auto-upgrade to
  ID3v2.4 with a preview warning when tags are mixed or a write sets multiple
  values on text/`TXXX` frames other than `TSRC` (refusing cleanly if unmovable
  `LINK`/chapter frames block upgrade). Unrelated tags survive every mutation
  except empty Vorbis comments (`NAME=`), which read as absent and are dropped
  on write. Edits replacing non-UTF-8 Vorbis values succeed cleanly (capturing
  raw-header Undo for existing library tracks), untouched non-UTF-8 Vorbis
  values or vendors refuse unless `normalize_tags` heals them via pure
  byte-level FLAC/Ogg rewrite (Windows-1252 with raw-header Undo), and
  `drop_import::put_off` preserves `Reason::TagsUnsupported` with sanitized detail and without temp paths.
- **Previews & Undo**: manual Apply uses the exact sealed preview and rejects
  stale state. Sole exception (`management/fill_in.rs`): applying a person's
  cache-only preview may add the `listenbrainz`, `lrclib`, `cover` and
  `replaygain` answers it deferred, stored before any file is touched, when
  each value goes into an empty field (or makes a change the preview showed),
  a cover only into a file that embeds no picture, and every file keeps its
  sealed pins, paths, sidecars, warnings and other fields (the one kind of
  warning it may add is that a source it asked did not answer, or that
  ReplayGain was not written, for whatever reason). A file with
  nothing planned is checked by its scanned size and mtime and a ctime no
  newer than the album's pinned files. Otherwise the sealed items publish
  unchanged; the result names whatever was not added. Unapplied previews drop
  plan items 1 day after expiry (keeping job, snapshot, History). Never treat
  Undo as a rollback of later external edits. Automatic work requires an
  enabled root, matching trigger, an accepted exact MB release (or allowed
  custom edition), and a track mapping for every affected file.
- **Deferred vs unanswered sources**: a plan lists each outside source it has
  no answer from in `deferred_sources`. Only a source the plan asked
  (`LiveSources`) and that did not answer also adds a "could not be reached"
  or "could not be read" warning, which makes the file a warning. A source a
  cache-only plan did not ask (`AlbumExtras::unasked`) adds neither; a file
  with one is still not counted as organized. ReplayGain counts as unasked
  for a file only while that file is also in `replaygain_deferred`.
- **Publish checks & `catalog_revision`**: check track root, path,
  availability, stat revision, album, and identity (revision + ids) before
  staging and again inside commit. `catalog_revision` is a monotonic change
  counter bumped inside catalog-changing commits via
  `catalog_revision::bump_catalog` (plugin file add/take-back skips it) and
  serves as the high-water mark for album match revisions (`raise_catalog` on
  removal, never lowered). Event loops wait on `Db::commits`, never timers.

## Scanning, live albums and forgetting

- Web UI lists an album only while live and holding files via `owned_album!`
  (`library/src/identity/sql.rs`). Removed albums leave lists immediately and
  return via Put back; every album still opens by id.
- Admins may forget a live album with zero indexed files once nothing remains
  put-backable in the bin and no scan, unsettled publish, live work, or
  surviving custom edition references it (`library/src/removal/forget.rs`):
  album hearts/ratings move to a live copy accepted on the same release group,
  plays and playlist entries unlink while keeping song details, disk is
  untouched, and album/track rows delete. The repairs loop prunes empty
  duplicate copies the same way (accepted same group, no excluded tracks, no
  open retag) after 1 day missing or when its library folder was removed.
- **Scan missingness**: judged in one place (`walked_past!` in
  `library/src/scan/sqlite_store/`), never under a refused link scope
  (`refused_scope!`, which also keeps tracks out of the mass-missing guard) and
  never while a publish journal row naming the track/path is open, unhandled
  attention, or written after the scope's walk began (stamped by trigger).
- **Moved-track continuation**: occurs only in the late pass
  (`scan_end_continue_moved` via unambiguous two-way `find_moved_track` timed
  by `release_join::judge`), reading already-missing rows without marking
  tracks gone.
- **Untagged album artist**: files without an album artist tag use `"Various
  Artists"` if flagged compilation, else artist stripped of `"feat."`/`"ft."`/
  `"featuring"` (`untagged_album_artist` in `library/src/scan/naming.rs`);
  existing rows already storing the plain artist tag preserve it to prevent
  album splits on rescan.

## Landings, EditionMode, local-only imports and import folder

- Acquire never replaces a file on an album tagging would refuse, or an
  unmatched album whose files name different groups (new file held; only manual
  import overrides, quality comparison still runs).
- **Local-only upload / import-folder placement**: if identification cannot
  place an album, place local-only when every file agrees on one album + album
  artist (tags or `Artist - Album` folder) and no live album matches that name,
  release, or release group; otherwise hold. Filed via import naming script
  keeping original tags, joins/replaces nothing, no match/flag, offered to
  identification on commit. Downloads that fail to fit their request are NEVER
  placed local-only.
- **`EditionMode::AnyOfGroup` vs `Pinned`** (explicit on `TaskPlan` and
  `JobPayload`): default 1-click album downloads, non-upgrade downloads over
  automatic `BestFit` matches, and upgrades of unsettled copies run
  `AnyOfGroup` (preferred release tried first, any official release in the same
  group accepted, other groups refused). `Pinned` applies when explicitly
  picked by a person, over a `Manual`/v2-pinned copy, or for "Get missing
  tracks"/upgrades on a settled release. If a `Pinned` download lands tagged as
  another pressing of the same group with identical track count and canonical
  MB recordings, accept and retag to the pinned edition (hold if
  `import_write_tags` off, unwritable format, or `EffectivePolicy::LocalMetadata`);
  genuine mismatches hold when `picked_by_person && attempt_pinned` and fail
  over without quarantine when automatic. Legacy `plan_json` without
  `edition_mode` keeps `planned_album`/`is_for` guards and falls back to
  `release_preferred` (absent = pin).
- **Joining live copies**: files landing with no target copy and replacing no
  track join an existing live copy on that release (chosen once in library
  import planning): accepted or person-chosen match, holding none of those
  tracks, person's choice first then oldest (never guesses, other editions,
  custom editions, or empty copies).
- **Import folder** (`acquire/src/import_folder/`): admin-set folder not
  overlapping/inside/holding any library, bin, download, or app folder (fails
  closed if overlapping/unwritable/unknown). Takes one non-dot album folder at
  a time once quiet for 3 minutes, never while a scan runs, via drop import
  steps (unplaced -> local-only). Files leave the folder ONLY once the publish
  journal holds their exact bytes hashed beneath the folder and unchanged up to
  unlink. Unowned, admin-only, active only while still configured.

## Loudness and sound analysis

- **Loudness**: `library_loudness_measurements`, written only by
  `library/src/loudness/` (reads via no-follow opener, never writes files,
  yields to scans). Valid only while `stat_revision` matches the track; a tag
  write planned from it also needs the live file's size and mtime to match the
  scan (`sweep::as_scanned`). Web player reads only `GET /api/v3/library/tracks/{id}/loudness` (measured first,
  tags second; album loudness computed on read, never stored).
- **Sound analysis**: `library/src/sound/` + `sound/src/` (ONNX `MSD_musicnn`
  embedded in binary, SHA-256 checked, never downloaded), admin opt-in (off by
  default). Reads library files only via `beneath.rs`, never writes files,
  yields to scans, pending loudness work, and active transcodes. Rows in
  `library_sound_analyses` match track `stat_revision` and carry analysis
  version (new versions swap in only once covering every indexed track). Sound
  vectors are NEVER track identity (no merges, links, or dedupe;
  `nothing_joins_tracks_on_a_sound_vector` enforces only `library/src/sound/`
  reads it).
