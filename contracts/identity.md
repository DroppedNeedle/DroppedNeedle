# Identity, Matching, Artist Reconciliation and Proof Contract

Triggered by: `server/library/src/identity/**`,
`server/library/src/corrections/**`, `server/acquire/src/imports/**`, or any
MBID, album/track match, detach/undo, artist merge, 1-track single, or
playlist/Spotify album resolution work. Product rules here are settled (not up
for debate). Read `AGENTS.md` first.

## Album and track identity tiers and ownership

- Album/track identities, match state, and undo rows are written ONLY through
  `library/src/identity/` (enforced by `source_gates.rs`).
- A person's chosen edition (including v2 pins) is the album's identity.
- Two read tiers: **Usable** (row exists -> pages, playback, compat) and
  **Accepted** (exact release, no match flag, no custom edition -> proof,
  merges, retag joins).
- **Verified recording** - an accepted album and the file placed on that
  release with a release track id, never file tags - lives only in
  `library_track_recordings` (0222 rule view, trigger-kept). Readers join it
  and never recompute it. Landings store the release they place a file on
  (`release_mbid` beside `release_track_mbid`).
- Ownership uses one macro, `owns_group!` (`library/src/identity/sql.rs`,
  shared by catalog and acquire): owned via match row unless it is a guess
  flagged `NAMED_GROUP_DIFFERS`; owned via file tags ONLY when no row and no
  match flag (or such a guess) and no file names another group. A detached,
  withdrawn, undone, or finished-empty identification is NEVER resurrected by
  tags. Landings never clear a detach or `NAMED_GROUP_DIFFERS`. Accepted tier,
  match flags, and track recording id (row else tag) live once in
  `library/src/identity/sql.rs` (`source_gates.rs` enforces it).

## Detach, undo, survival and backlog re-checks

- Manual and imported identities survive rescans and moves. An imported match
  naming a release group without an edition may gain one edition at most once
  when identification confirms the files fit (keeps source/group, never takes a
  guess, recorded with Undo). Automatic matches remain revisable and retract on
  contradiction (keeping an Undo).
- Detaching a match or undoing an automatic edition to empty sets
  `DETACHED_BY_PERSON` or `AUTOMATIC_EDITION_UNDONE` (`declined_flag!`).
  Identification leaves it alone regardless of file changes until a person
  picks an edition or runs a manual identify job.
- Unmatched or guessed albums retry automatically as backlog work at 1, 3, 7,
  14 days after last look, then every 30 days, capped at **20 backlog looks per
  24 hours** across restarts. Skips manual choices, declined albums, custom
  editions, and Attention jobs.
- Unreadable MusicBrainz releases and unavailable AcoustID responses are NEVER
  evidence of absence: identification and landings wait and retry (unreadable
  tagged release yields at most an unconfirmed guess).

## Matching tie-breakers, ISRC fallback, singles and "Use anyway"

- A release group named by every file's tags (or a revisable group-only match)
  is searched first and wins close calls. Releases outside it stay unconfirmed
  guesses until confirmed by a person or matching file tags.
- **Edition cohort tie-breaking**: prefers a complementary live accepted
  sibling copy in the same release group (loaded strictly from local SQLite, 0
  extra MB calls) when files fit with zero overlapping tracks/recordings, no
  contradicting tags, and known lengths within 2 s, applying a 2 s mean / 3 s
  max track-length grace band before saved edition preferences.
- **ISRC tagging-mistake fallback**: if a file's release id names a release
  whose tracks carry neither its recording id nor track id, match by ISRC when
  a track on that release has it, title fits, and length is within 10 s (track
  number if length unknown). Tried ONLY when no release fits without it; track
  ids present on the release keep their veto; never substitutes for name gate
  or live/compilation proof.
- **Song requests**: accept any edition of the album carrying the album's group
  and recording id in a tag-writable format without changing the album's
  identity (upgrades still require the album's edition; `LocalMetadata` folders
  keep the file's own edition tags while joining the album's copy).
- **1-track single album downloads** (`download_type == "album"` on a group
  with a 1-track release): rank standalone single folders above tracks inside a
  parent album/EP folder while keeping parent copies eligible (fetching only
  the paired file). Landing accepts a track from a non-compilation parent
  album/EP by the same artist when artist, title, and proof (recording MBID,
  ISRC + length <= 10 s, AcoustID, or clean untagged title+artist+length <= 10s
  with no conflicting recording MBID) agree, and retags as the single (holds as
  `AlbumVersionOnly` if `import_write_tags` off, format unwritable, or
  `LocalMetadata`). Single-track requests (`download_type == "track"`) keep
  existing `AlbumVersionOnly` hold behavior.
- **Complementary copy auto-merge**: two live copies accepted on the same
  release, disjoint tracks/recordings, all files placed, neither manually
  grouped (manual merge locks moved files without marking the receiving album
  manually grouped), not kept apart by person/undo, and matching hands-off
  state join immediately on edition acceptance/placement (with scan end as
  backstop). Catalog-only, locks joined files, keeps hearts/ratings/plays/
  playlists, recorded with Undo (restores copy and keeps apart). Locked files
  retagged together with their album follow the retag.
- **"Use anyway"**: curator-forced edition owns the group as a person's choice
  but places no files (clears guessed tracks; files place only via manual match
  or own MBIDs; disc/track/order suggest only). Flagged
  `CHOSEN_EDITION_FITS_NO_FILE` (not accepted, not upgraded, auto-management
  waits) until the first match (and again if its only match is undone). Edition
  Undo reverts choice and matches (file writes undo via Library Management).
- **Empty-album heart/rating carry-over**: album hearts and ratings on an empty
  album with nothing put-backable move to the live accepted copy on the same
  release group (keeping target's rating if both exist; plays stay; local-only
  albums keep theirs; logged in album history).

## Artist reconciliation and merges

- Automatic artist reconciliation requires provider proof (never name
  similarity alone), with one exact-key rule: two live records sharing
  `artist_name_key` (`library/src/scan/naming.rs`: case, spacing, Latin accents
  only) join unless separated by two distinct MBIDs, self-contradicting ids, or
  an admin distinct mark. Un-ided credits attach to exact name+sort, else
  same-name record, never creating duplicates. Same-name joins run at scan end
  (moving plays/favourites/ratings, retaining old id as alias, with Undo that
  reverts unchanged rows and marks distinct). Excludes sentinels, Various
  Artists, and `"Unknown Artist"`. UI shows MB disambiguations for same-name
  distinct artists.
- **Album-proof exception**: accepted MB release ID or stored album provider
  proof may stand in for every credit when uncontradicted and credits are not
  composite/ambiguous.
- **v2 Unknown Artist upgrade exception**: merges into built-in Unknown Artist
  only when carrying no non-special MBID/source link, no real credit/proof id,
  all credits under that name, and not marked distinct (else kept and reported).
- Other records emptied without provider proof never auto-merge; if holding a
  favourite, rating, or play from a scan-recorded move, list in Duplicate
  artists.
- Retired IDs remain as aliases. Every artist merge runs through `retire_artist`
  with a same-transaction `MergeBasis` (`corrections/merge_basis.rs`); only
  same-name joins keep Undo. Manual link set/clear never auto-merges (refuses
  if it would). Special-purpose MB artist IDs (Various Artists, unknown, etc.)
  are never proof and never key an artist row.

## Playlist and Spotify album proof

- File-imported playlist entries gain an album ONLY by proof via
  `acquire/src/imports/playlist_identify.rs` -> cached
  `AlbumResolver::resolve_file_album` (`spotify_albums.rs`). Names alone are
  never proof:
  - With ISRC: release group of a release matching one of the album's title
    forms carrying that ISRC (no type/track-count tiebreak; conflicting ISRCs
    leave unknown).
  - Without proving ISRC: sole release group where up to 5 songs filed under
    that album + first artist each have a title-matching recording credited by
    exact name to the entry's artist/first credit on an official >=2-track
    release under the album's title forms (excluding recordings whose listed
    ISRCs exclude the file's ISRC, 1-track releases, bootlegs, videos,
    truncated searches, and substring-only artist matches). Written only while
    entry still lacks source, file, and album (with recording id when unique).
- Spotify sync resolves albums only by proof via cached `AlbumResolver` (never
  requested by name); unresolved songs show "No album found yet" and retry at
  1, 3, 7, 14, 30 days, then every 30 days.
- Spotify saved-albums import (`acquire/src/imports/saved_albums.rs`) proves
  each album with the same cached `AlbumResolver`, reading track 1's ISRC first
  and fetching track 2 only when track 1 did not prove the album (track ISRCs
  cached in `metadata-cache.db`); held albums are favorited only once `added`
  (never while `asked`), missing proven albums file as one `BatchSource::Import`
  request batch, and unproven albums are sampled to the user, never requested
  by name.
- Spotify followed-artists import follows an artist only when MusicBrainz
  links exactly one non-special artist to that Spotify artist page
  (`AlbumResolver::spotify_artists`, batched `url?resource=` in chunks of 25
  with `artist-rels`, cached 30d fresh / 24h miss in `metadata-cache.db`);
  never by name. New follows store the canonical MusicBrainz artist name
  (falling back to Spotify's non-empty name), and already-followed artists
  are skipped without rewriting their name or `auto_download` setting.
- **Spotify compilation override** (`pick_own_group` / `pick_own_group_unproven`
  in `spotify_albums.rs`): when Spotify files a song on a compilation (type,
  Various Artists, or all MB groups under that title are Compilation/Soundtrack),
  or on an unproven single the ISRC hits list under none of its title forms,
  request it on the artist's own album if MB shows an ISRC-matching recording
  credited first to the recording's first non-special artist on an official
  Album/EP/Single with no secondary type (Album > EP > Single, then earliest;
  ties or disagreements keep Spotify's album). Written onto the playlist entry
  while source row keeps Spotify's album; owner's "Use Spotify's album" locks it
  back and withdraws any waiting solo ask.
