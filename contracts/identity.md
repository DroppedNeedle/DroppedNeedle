# Identity, Matching, Artist Reconciliation and Proof Guide

Read before editing `server/library/src/identity/**`,
`server/library/src/corrections/**`, `server/acquire/src/imports/**`, or any
MBID, album/track match, detach/undo, artist merge, single, or playlist/Spotify
resolution path. Product rules here are settled. (`source_gates.rs` enforces
`library/src/identity/` as the sole writer of identity/match/undo rows and
`library/src/identity/sql.rs` as the single home for identity SQL macros.)

## Album and track identity tiers

Read `server/library/src/identity/mod.rs` and `sql.rs` `//!` for details:

- A person's chosen edition (including v2 pins) is the album's identity.
- Two read tiers: **Usable** (row exists -> pages, playback, compat) and
  **Accepted** (exact release, no match flag, no custom edition -> proof,
  merges, retag joins).
- **Verified recording**: an accepted album + file placed on that release with a
  release track id (never file tags) lives only in `library_track_recordings`
  (trigger-kept). Downstream readers join it and never recompute it. Landings
  store `release_mbid` beside `release_track_mbid`.
- **Ownership**: always use `owns_group!` (`library/src/identity/sql.rs`):
  owned via match row unless it is a guess flagged `NAMED_GROUP_DIFFERS`; owned
  via file tags only when no row and no match flag (or such a guess) exist and
  no file names a different group. Landings never clear a detach or
  `NAMED_GROUP_DIFFERS`.

## Detach, undo, survival and retries

- Manual and imported identities survive rescans and moves (an imported
  group-only match may gain one confirmed edition at most once, with Undo).
  Automatic matches retract on contradiction (with Undo).
- Detaching or undoing an automatic edition sets `DETACHED_BY_PERSON` or
  `AUTOMATIC_EDITION_UNDONE` (`declined_flag!`); identification and landings
  leave it alone until a person chooses an edition or triggers manual identify.
- Unmatched/guessed backlog re-checks follow 1, 3, 7, 14, then 30-day cadence,
  capped at **20 backlog looks per 24 hours** across restarts.
- Unreadable MusicBrainz releases and unavailable AcoustID responses are never
  evidence of absence: wait and retry (unreadable tagged release yields at most
  an unconfirmed guess).

## Matching tie-breakers, singles, merges and "Use anyway"

- A release group named by every file's tags (or a revisable group-only match)
  is searched first and wins close calls; outside releases stay unconfirmed
  guesses.
- **Edition cohort tie-breaking**: prefer a complementary live accepted sibling
  copy in the same group (strictly from local SQLite, 0 extra MB calls) when
  files are disjoint with no contradicting tags and lengths within 2 s (2 s mean
  / 3 s max grace band before saved edition preferences).
- **ISRC tagging-mistake fallback**: tried only when no release fits normally
  and the named release carries neither the file's recording nor track id
  (matching ISRC + title + length within 10 s; existing track ids keep veto;
  never bypasses name gate or live/compilation proof).
- **Song requests**: accept any edition carrying the album's group and recording
  id in a tag-writable format without changing album identity (upgrades still
  require the album's edition; `LocalMetadata` folders keep own edition tags).
- **1-track single album downloads** (`download_type == "album"`): rank
  standalone single folders above tracks inside a non-compilation parent
  album/EP while keeping parent copies eligible (fetching only the paired file,
  verifying artist + title + proof, and retagging as the single; hold
  `AlbumVersionOnly` if tags cannot be written). Track requests
  (`download_type == "track"`) keep `AlbumVersionOnly` hold behavior.
- **Complementary copy auto-merge**: two disjoint live accepted copies on the
  same release (all files placed, neither manually grouped, not kept apart,
  matching hands-off state) merge immediately on acceptance/placement (scan end
  backstop), catalog-only, locking joined files with Undo.
- **"Use anyway"**: curator-forced edition owns the group without placing files
  (`CHOSEN_EDITION_FITS_NO_FILE` until first manual/MBID file match; blocks
  upgrades and auto-management).
- **Empty-album heart/rating carry-over**: moves to a live accepted copy on the
  same release group when nothing is put-backable (keeping target's rating if
  both exist; local-only albums keep theirs).

## Artist reconciliation and merges

Read `server/library/src/corrections/merge_basis.rs` `//!` for details:

- Auto-merging artists requires provider proof (never name similarity), with one
  exact-key rule: two live rows sharing `artist_name_key` (`scan/naming.rs`:
  case, spacing, Latin accents) join at scan end (with Undo) unless separated by
  two distinct MBIDs, self-contradicting ids, or an admin distinct mark
  (excluding sentinels, Various Artists, and Unknown Artist).
- Album-proof exception: accepted MB release ID or album provider proof stands
  in for non-composite, uncontradicted credits. v2 Unknown Artist rows merge
  into built-in Unknown Artist only when unlinked and not marked distinct.
- Every artist merge runs through `retire_artist` with a same-transaction
  `MergeBasis`; retired IDs remain as aliases. Manual link edits never
  auto-merge.

## Playlist and Spotify album proof

Read `server/acquire/src/imports/spotify_albums.rs` and `saved_albums.rs` `//!`:

- File-imported playlists, Spotify sync, and Spotify saved-albums resolve albums
  **only by proof** through cached `AlbumResolver` (ISRC proof, reading track 1
  first and fetching track 2 only if needed on saved albums, or unanimous
  multi-track official release listing) - never by name alone. Unresolved sync
  songs retry at 1, 3, 7, 14, then 30 days.
- Spotify followed-artists import follows an artist only when MusicBrainz links
  exactly one non-special artist to that Spotify URL (`url?resource=` in batches
  of 25, cached 30d fresh / 24h miss), never by name; already-followed artists
  are skipped without rewriting their name or `auto_download` setting.
- Compilation override (`pick_own_group` / `pick_own_group_unproven` in
  `spotify_albums.rs`) prefers the artist's own official album when proven by
  ISRC, with user-reachable "Use Spotify's album" lock-back.

## Hard boundaries

- Never resurrect `DETACHED_BY_PERSON` or `AUTOMATIC_EDITION_UNDONE` via scans,
  file tags, or landings - preserves user corrections.
- Never treat an unreadable MB release or failed AcoustID call as unmatched -
  prevents false clears on outages.
- Never use special-purpose MB artist IDs (Various Artists, unknown, etc.) as
  merge proof or artist row keys - prevents catalog corruption.
- Never request unproven playlist/Spotify albums by name alone - prevents
  downloading the wrong music.
