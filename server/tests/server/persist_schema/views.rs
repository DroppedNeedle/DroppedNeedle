//! Per-user library view isolation: every registered read of a view-scoped
//! table filters by the reader's view, and sentinel runs prove no hidden
//! album, artist, track, or count leaks across views.

use std::collections::BTreeMap;

use droppedneedle_kernel::db::statement::{Declared, Schema};
use regex::Regex;
use rusqlite::Connection;

use super::statements::REGISTRIES;
use crate::common::ScratchDir;

/// Tables whose rows a person's library narrows: a list or count reading
/// one answers for one person's view unless it is listed below.
const VIEW_TABLES: &[&str] = &[
    "local_albums",
    "local_tracks",
    "local_artists",
    "library_artist_counts",
    "library_artist_album_credits",
    "catalog_track_format_stats",
    "local_track_genres",
];

/// The rule of what is in nobody's library, which binds no person.
const NOBODYS: &str = "FROM auth_users nu WHERE nu.library_mode = 'whole'";

/// Reads of those tables that answer for no one person, by module or by
/// name, each with why. An entry ending in `::` or `_` covers every name it
/// starts.
const NO_VIEW: &[(&[&str], &str)] = &[
    (
        &["droppedneedle_library::"],
        "the library crate's scans, identification, corrections, files and admin work act on the \
         one set of files, never one person's view",
    ),
    (
        &["droppedneedle_tool::"],
        "the offline upgrade and recovery tool serves no person",
    ),
    (
        &["droppedneedle_kernel::"],
        "the job queue and the planner statistics count the server",
    ),
    (
        &["droppedneedle_media::"],
        "a stream, a download and a recorded play reach a file by id; what a person may play is \
         the playback rule, not a list",
    ),
    (
        &["droppedneedle::admin::"],
        "the support bundle counts the server for an admin",
    ),
    (
        &["droppedneedle::settings::"],
        "the library folder settings count the server for an admin",
    ),
    (
        &["droppedneedle::layouts::"],
        "a widget's source is checked by id",
    ),
    (
        &[
            "droppedneedle_acquire::downloads::",
            "droppedneedle_acquire::flows::",
            "droppedneedle_acquire::landing::",
            "droppedneedle_acquire::requests::sql::HELD_BY_OTHERS",
            "droppedneedle_acquire::requests::sql::PLANNED_COPY",
        ],
        "acquisition decides what the server holds",
    ),
    (
        &["droppedneedle_acquire::requests::sql::LIBRARY_BYTES"],
        "the storage quota counts the server",
    ),
    (
        &["droppedneedle_acquire::requests::sql::USER_BYTES"],
        "the storage quota counts a person's downloads",
    ),
    (
        &["droppedneedle_acquire::requests::sql::TASK_PLACED"],
        "a landing reads the songs its task placed",
    ),
    (
        &[
            "droppedneedle_acquire::requests::sql::HELD_ALBUMS",
            "droppedneedle_acquire::requests::sql::ALBUMS_TO_ADD",
            "droppedneedle_acquire::requests::sql::LIVE_ALBUMS",
            "droppedneedle_acquire::requests::sql::ALBUM_TITLE",
            "droppedneedle_acquire::requests::sql::HELD_SONGS",
            "droppedneedle_acquire::requests::sql::END_SONG_WAITS",
            "droppedneedle_acquire::requests::sql::LIBRARY_ADDS",
            "droppedneedle_acquire::requests::sql::LIBRARY_ADDS_PEOPLE",
        ],
        "the held door and a person's Add or Remove read albums and songs by id, and the Approvals card reads \
         asks by person, whatever anyone's library shows",
    ),
    (
        &[
            "droppedneedle_acquire::requests::sql::MIX_LIBRARY_FILES",
            "droppedneedle_acquire::requests::sql::FILES_ADDED_FOR",
            "droppedneedle_catalog::local::sql::OWNED_GROUPS",
        ],
        "the Weekly Mix asks only for what the server lacks; a restricted person's picks are \
         then kept to the albums added for them",
    ),
    (
        &[
            "droppedneedle_catalog::local::admin_library::sql::SEED_ALBUMS",
            "droppedneedle_catalog::local::admin_library::sql::SEED_SONGS",
            "droppedneedle_catalog::local::admin_library::sql::ALBUM_PEOPLE",
            "droppedneedle_catalog::local::admin_library::sql::HELD_ALBUM_IDS",
        ],
        "an admin's library changes read albums by id and every account's place",
    ),
    (
        &["droppedneedle_catalog::artwork::"],
        "a cover or a picture is served by id",
    ),
    (
        &["droppedneedle_catalog::youtube::"],
        "a song's link is read by id",
    ),
    (
        &["droppedneedle_catalog::local::copies::"],
        "a track's copies open from the track, by id",
    ),
    (
        &["droppedneedle_compat::jellyfin::ids::"],
        "the Jellyfin id table names every item once, for all",
    ),
    (
        &[
            "droppedneedle_compat::sql::ARTISTS_WITH_LOCAL_ART",
            "droppedneedle_compat::sql::TRACK_SOUND_TAGS",
        ],
        "artist pictures and curated sound tags are hydrated by id for items already read through \
         the caller's view",
    ),
    (
        &[
            "droppedneedle_catalog::sound::sql::ALBUM_DR_SCORES",
            "droppedneedle_catalog::sound::sql::TRACK_LOUDNESS_BY_IDS",
        ],
        "loudness and per-album DR lens figures are indexed strictly by track or album ids \
         already filtered through the caller's view and AlbumAllow",
    ),
    (
        &[
            "droppedneedle_catalog::collections::sql::COPY_IDS",
            "droppedneedle_catalog::collections::sql::EXPORT_ENTRIES",
        ],
        "a playlist entry is read by id",
    ),
    (
        &["droppedneedle_catalog::collections::sql::MARK_PLAY"],
        "a play is marked by id",
    ),
    (
        &[
            "droppedneedle_catalog::collections::sql::HELD_COPIES",
            "droppedneedle_catalog::collections::sql::LIBRARY_COPY_",
            "droppedneedle_catalog::collections::sql::LINK_LIBRARY_COPY",
            "droppedneedle_catalog::collections::sql::PLAYLISTS_TO_LINK",
        ],
        "a playlist links an entry to any file the server holds",
    ),
    (
        &[
            "droppedneedle_catalog::collections::sql::LIST_COVERS",
            "droppedneedle_catalog::collections::sql::PLAYLIST_COVERS",
        ],
        "a playlist's cover is drawn from its own entries",
    ),
    (
        &["droppedneedle_catalog::collections::sql::TRACKS_"],
        "a playlist plays every song in it, whoever's album it is",
    ),
    (
        &["droppedneedle_catalog::local::rules::sql::CURRENT_ARTISTS"],
        "a rule's artist is resolved by id",
    ),
    (
        &["droppedneedle_catalog::local::rules::sql::TASTE_ARTISTS"],
        "a taste rule's artists are resolved to ids; the songs they lead to are read in the \
         reader's view",
    ),
    (
        &[
            "droppedneedle_catalog::local::rules::sql::TRACK_SEED_PROBE",
            "droppedneedle_catalog::local::rules::albums::sql::ALBUM_SEED_PROBE",
        ],
        "a probe sizes a rule's seeds; the list keeps the view",
    ),
    (
        &["droppedneedle_catalog::local::rules::artists::sql::SMART_ARTIST_SEEDED_"],
        "seeded only where the view narrows nothing (`plan_seen`)",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::ALBUM_PAGE",
            "droppedneedle_catalog::local::sql::ALBUM_KEY_AT",
            "droppedneedle_catalog::local::sql::ALBUM_LETTERS",
            "droppedneedle_catalog::local::sql::ALBUM_COUNT",
            "droppedneedle_catalog::local::sql::FAVORITE_ALBUM_PAGE",
            "droppedneedle_catalog::local::sql::FAVORITE_ALBUM_COUNT",
            "droppedneedle_catalog::local::sql::ARTIST_PAGE",
            "droppedneedle_catalog::local::sql::ARTIST_KEY_AT",
            "droppedneedle_catalog::local::sql::ARTIST_LETTERS",
            "droppedneedle_catalog::local::sql::ARTIST_TOTALS",
            "droppedneedle_catalog::local::sql::ARTIST_SCOPE_COUNT",
            "droppedneedle_catalog::local::sql::FAVORITE_ARTIST_PAGE",
            "droppedneedle_catalog::local::sql::FAVORITE_ARTIST_SCOPE_COUNT",
            "droppedneedle_catalog::local::sql::FAVORITE_ARTIST_TOTALS",
            "droppedneedle_catalog::local::sql::TRACK_PAGE_LIKE",
            "droppedneedle_catalog::local::sql::TRACK_PAGE_WORDS",
            "droppedneedle_catalog::local::sql::TRACK_KEY_AT_LIKE",
            "droppedneedle_catalog::local::sql::TRACK_KEY_AT_WORDS",
            "droppedneedle_catalog::local::sql::TRACK_LETTERS_LIKE",
            "droppedneedle_catalog::local::sql::TRACK_LETTERS_WORDS",
            "droppedneedle_catalog::local::sql::TRACK_COUNT_LIKE",
            "droppedneedle_catalog::local::sql::TRACK_COUNT_WORDS",
            "droppedneedle_catalog::local::sql::FAVORITE_TRACK_PAGE_LIKE",
            "droppedneedle_catalog::local::sql::FAVORITE_TRACK_PAGE_WORDS",
            "droppedneedle_catalog::local::sql::FAVORITE_TRACK_COUNT_LIKE",
            "droppedneedle_catalog::local::sql::FAVORITE_TRACK_COUNT_WORDS",
            "droppedneedle_catalog::local::sql::TRACK_TOTAL",
            "droppedneedle_catalog::local::sql::STATS",
            "droppedneedle_catalog::local::sql::STATS_FORMATS",
            "droppedneedle_catalog::local::sql::RECENT_ALBUM_IDS",
            "droppedneedle_catalog::local::sql::DECADES",
            "droppedneedle_catalog::local::sql::DECADE_COVER_LOCAL",
            "droppedneedle_catalog::local::sql::DECADE_COVER_GROUP",
            "droppedneedle_catalog::local::sql::GENRES",
            "droppedneedle_catalog::local::sql::ALBUM_FORMAT_COUNTS",
            "droppedneedle_catalog::local::sql::LED_ALBUM_COUNT",
            "droppedneedle_catalog::local::sql::APPEARANCE_COUNT",
            "droppedneedle_catalog::local::sql::PLAYER_NATURAL_KEYS",
            "droppedneedle_catalog::local::sql::TRACK_KEY_SPAN",
            "droppedneedle_catalog::local::sql::PLAYER_LISTED_TRACK_COUNT",
        ],
        "everyone's library: only `catalog::local` can name it, and only the files the \
         gates' `EVERYONES_READERS` lists, each where the view narrows nothing",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::ALBUM_BY_ID",
            "droppedneedle_catalog::local::sql::ALBUM_BY_GROUP",
            "droppedneedle_catalog::local::sql::ALBUM_COPIES",
            "droppedneedle_catalog::local::sql::ALBUM_PAGE_STATE",
            "droppedneedle_catalog::local::sql::ALBUM_ROWS",
            "droppedneedle_catalog::local::sql::ALBUM_TRACKS",
            "droppedneedle_catalog::local::sql::ALBUM_TRACKS_IN",
            "droppedneedle_catalog::local::sql::ALBUM_TRACK_COUNT",
            "droppedneedle_catalog::local::sql::ARTIST_BY_ID",
            "droppedneedle_catalog::local::sql::ARTIST_ROWS",
            "droppedneedle_catalog::local::sql::TRACKS_IN",
            "droppedneedle_catalog::local::sql::TRACK_BY_ID",
            "droppedneedle_catalog::local::sql::TRACK_HAS_LYRICS",
            "droppedneedle_catalog::local::sql::CURRENT_ALBUM",
            "droppedneedle_catalog::local::sql::CURRENT_ALBUMS",
            "droppedneedle_catalog::local::sql::CURRENT_ARTIST",
            "droppedneedle_catalog::local::sql::CURRENT_TRACK_ID",
            "droppedneedle_catalog::local::sql::GROUP_FOR_ALBUM",
            "droppedneedle_catalog::local::sql::IS_LOCAL_ARTIST_ID",
            "droppedneedle_catalog::local::sql::LIVE_COPY_BY_GROUP",
            "droppedneedle_catalog::local::sql::ARTIST_FOR_MBID",
            "droppedneedle_catalog::local::sql::ARTISTS_FOR_MBIDS",
            "droppedneedle_catalog::local::sql::ARTIST_ART_IN",
            "droppedneedle_catalog::local::sql::GROUP_ART_IN",
            "droppedneedle_catalog::local::sql::ALBUM_SAMPLE_TRACKS",
            "droppedneedle_catalog::local::sql::ALBUM_EDITION_TRACKS",
            "droppedneedle_catalog::local::sql::ALBUM_ARTIST_CREDITS",
            "droppedneedle_catalog::local::sql::UNLINKED_COPIES",
            "droppedneedle_catalog::local::sql::OWNERS_BY_GROUP",
            "droppedneedle_catalog::local::sql::OWNERS_BY_RELEASE",
            "droppedneedle_catalog::local::sql::ALBUMS_WITH_EDITIONS",
        ],
        "read by id, or by a MusicBrainz id, and marked where it stands",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::PLAYER_TRACKS_IN",
            "droppedneedle_catalog::local::sql::PLAYER_ALBUMS_IN",
            "droppedneedle_catalog::local::sql::PLAYER_ALBUM_TRACK_PAGE",
            "droppedneedle_catalog::local::sql::PLAYER_EXISTING",
            "droppedneedle_catalog::local::sql::PLAYER_ALBUM_IDS",
            "droppedneedle_catalog::local::sql::ARTIST_TAG_IDS",
            "droppedneedle_catalog::local::sql::PLAYER_ALBUM_DISC_TOTALS",
            "droppedneedle_catalog::local::sql::PLAYER_PLAY_STATS",
            "droppedneedle_catalog::local::sql::PLAYER_ARTIST_DURATIONS",
        ],
        "a player app opens an item by id, or reads its tags, durations or plays; a list of \
         the caller's (stars, sound matches) keeps their view over the rows it read \
         (`tracks_by_ids`, `albums_by_ids`)",
    ),
    (
        &["droppedneedle_catalog::local::sql::PLAYABLE_COUNTS"],
        "the scan status counts the server's playable files",
    ),
    (
        &["droppedneedle_catalog::jam::"],
        "a Jam plays every song in its queue; what a person may add to it is the playback rule \
         (`view::playable`)",
    ),
    (
        &["droppedneedle_catalog::local::sql::STATS_EXTRAS"],
        "the review, check-albums and last-scan counts are work on the one set of files, shown to \
         everyone",
    ),
    (
        &["droppedneedle_catalog::local::sql::ARTIST_GAP_ALBUMS"],
        "read by id, or by a MusicBrainz id, and marked where it stands",
    ),
    (
        &["droppedneedle_catalog::local::sql::IMPORT_TRACKS"],
        "a playlist import links each song to any file the server holds, as the playlist links do",
    ),
    (
        &["droppedneedle_catalog::discover::sql::HAS_LOCAL_FILES"],
        "whether any file backs playback, for the server's status row",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::LIBRARY_ARTIST_NAMES",
            "droppedneedle_catalog::discover::sql::LIBRARY_ARTIST_GENRES",
            "droppedneedle_catalog::discover::sql::NAMED_ARTISTS",
        ],
        "an artist's name or tags, read by MusicBrainz id or name",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::SEED_HEARTS",
            "droppedneedle_catalog::discover::sql::SEED_RATINGS",
            "droppedneedle_catalog::discover::sql::SEED_PLAYLIST_ENTRIES",
            "droppedneedle_catalog::discover::engine::sql::HISTORY_ARTISTS",
            "droppedneedle_catalog::discover::home::sql::PLAYED_ALBUMS",
            "droppedneedle_catalog::discover::home::sql::RECENT_PLAYS",
            "droppedneedle_catalog::year::",
        ],
        "a person's own plays, hearts, ratings and playlists, read by id; a shelf of them marks \
         where each album stands",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::PLAYLIST_ENTRIES",
            "droppedneedle_catalog::discover::sql::PLAYLIST_LIBRARY_TRACKS",
            "droppedneedle_catalog::discover::sql::RADIO_MIX_TRACKS",
            "droppedneedle_catalog::discover::sql::MIX_TRACKS_KEPT",
        ],
        "a playlist or a kept Daily Mix plays every song in it",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::PICKS_ARRIVED",
            "droppedneedle_catalog::discover::sql::PICK_PLAYS",
        ],
        "the pick record notes when a pick reached the server and the person's own plays of it",
    ),
    (
        &[
            "droppedneedle_catalog::discover::sql::RELEASE_MARKS",
            "droppedneedle_catalog::discover::ownership::sql::OWNED_ALBUMS",
            "droppedneedle_catalog::discover::ownership::sql::GROUP_COPIES",
            "droppedneedle_catalog::collections::sql::RELEASE_PAGE",
        ],
        "an album is marked held by the server, and placed for the person by its copies' \
         places (`ownership::held_albums`)",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::LOCAL_ALBUM",
            "droppedneedle_catalog::local::sql::LOCAL_ALBUM_TRACKS",
            "droppedneedle_catalog::local::sql::LOCAL_ARTIST",
            "droppedneedle_catalog::local::sql::LOCAL_ARTIST_ALBUMS",
            "droppedneedle_catalog::local::sql::ARTIST_APPEARS",
        ],
        "the catalog pages mark what the server holds (`in_library`) and place it for the \
         reader (`album_places_by_mbid`)",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::IDENTIFIED_ALBUMS",
            "droppedneedle_catalog::local::sql::IDENTIFIED_ALBUMS_SINCE",
            "droppedneedle_catalog::local::sql::IDENTIFIED_ARTISTS",
            "droppedneedle_catalog::local::sql::IDENTIFIED_ARTISTS_SINCE",
        ],
        "the precache warms the server's pages for no person",
    ),
    (
        &[
            "droppedneedle_catalog::local::sql::OWNED_ISRCS",
            "droppedneedle_catalog::local::sql::OWNED_RECORDINGS",
        ],
        "Spotify sync's check of what the server holds decides downloads",
    ),
    (
        &["droppedneedle_catalog::concerts::sql::LIBRARY_ARTISTS"],
        "the events sweep checks every library artist once for the server; each person's feed \
         keeps their own library (`WHOLE_FEED`)",
    ),
    (
        &["droppedneedle_catalog::local::rules::sql::SMART_PLAYLIST_SEEDED_COUNT"],
        "the summary's complement fast path runs only where the view narrows nothing",
    ),
    (
        &["droppedneedle_catalog::discover::page::sql::ALL_OWNERS"],
        "server-wide owner list cached per catalog revision in CatalogMemo and filtered per \
         person's LibraryView in discover/page/library.rs",
    ),
    (
        &["droppedneedle_catalog::search::"],
        "search lists every hit the server holds, ranked as before, and marks where each stands \
         (`search/places.rs`)",
    ),
];

/// Every registered statement that reads a table in [`VIEW_TABLES`] keeps
/// the reader's view: its text applies the rule (`:view_user`), it is the
/// `Everything` combination of a family that takes the view, or it is
/// listed in [`NO_VIEW`]. Then each statement that
/// keeps one person's albums runs over a library with one album they see
/// and one they do not, and must name nothing of the other.
#[test]
fn every_library_read_keeps_the_readers_view() {
    let table = Regex::new(&format!(r"\b(?:{})\b", VIEW_TABLES.join("|"))).unwrap();
    let mut used: BTreeMap<&str, bool> = NO_VIEW
        .iter()
        .flat_map(|(entries, _)| entries.iter().map(|entry| (*entry, false)))
        .collect();
    let mut kept = Vec::new();
    let mut wrong = std::collections::BTreeSet::new();
    for (_, list) in REGISTRIES {
        for file in list() {
            if !matches!(file.schema, Schema::App) {
                continue;
            }
            for declared in file.declared {
                let made = match declared {
                    Declared::Statement(one) => {
                        vec![(one.name().to_owned(), String::new(), one.text().to_owned())]
                    }
                    Declared::Family(family) => family
                        .combinations()
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(choices, text)| (family.name().to_owned(), choices, text))
                        .collect(),
                    Declared::Fragment(_) | Declared::Row(_) => continue,
                };
                for (name, choices, text) in made {
                    if !table.is_match(&text) {
                        continue;
                    }
                    if text.contains(":view_user") || text.contains(NOBODYS) {
                        kept.push((name, choices, text));
                        continue;
                    }
                    if label_items(&choices).contains(&"Everything") {
                        continue;
                    }
                    let listed = used
                        .iter_mut()
                        .filter(|(entry, _)| {
                            name == **entry
                                || ((entry.ends_with("::") || entry.ends_with('_'))
                                    && name.starts_with(**entry))
                        })
                        .map(|(_, seen)| *seen = true)
                        .count();
                    if listed == 0 {
                        wrong.insert(name);
                    }
                }
            }
        }
    }
    for (entry, seen) in &used {
        assert!(
            *seen,
            "{entry}: listed, but no statement it names reads the library"
        );
    }
    assert!(
        wrong.is_empty(),
        "statements that read the library without the reader's view:\n{}",
        wrong.into_iter().collect::<Vec<_>>().join("\n")
    );
    sentinel_sees_only_its_album(&kept);
}

/// Reads whose rows come from taste builds, Discover weekly sets/picks/pools,
/// live event feeds or songs taken out one by one, which the sentinel does not
/// seed: each still keeps only its album whenever it answers. Stale entries that begin returning rows
/// fail the test until removed here.
const QUIET: &[&str] = &[
    "::WHOLE_FEED",
    "::APP_LIST_SET_TRACKS",
    "::GAP_ARTISTS",
    "::PAST_WEEKS_FOUND",
    "::PAST_WEEKS_PAGE",
    "::PAST_WEEKS_RECORD",
    "::SET_PICKS",
    "::HIDDEN_AMONG",
    "::HIDDEN_ON_ALBUMS",
];

/// Where each bind `?` or `?N` of `text` sits, outside quoted literals,
/// with its number.
fn bind_offsets(text: &str) -> Vec<(usize, Option<usize>)> {
    let mut quoted = false;
    text.char_indices()
        .filter_map(|(at, c)| match c {
            '\'' => {
                quoted = !quoted;
                None
            }
            '?' if !quoted => {
                let digits: String = text[at + 1..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                Some((at, digits.parse().ok()))
            }
            _ => None,
        })
        .collect()
}

/// The items of a family combination's label, `(A, B)`, `(A,)` or `A`.
pub(super) fn label_items(label: &str) -> Vec<&str> {
    label
        .trim_start_matches('(')
        .trim_end_matches(')')
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .collect()
}

/// Which albums a statement keeps, from the view choice in its label: the
/// rule, and whether a whole library and an own one each pick it. A plain
/// statement (no label) keeps the person's albums. A `*Songs` choice keeps
/// the albums its plain one does.
fn label_keeps(label: &str) -> Option<(&'static str, bool, bool)> {
    let kept = label_items(label)
        .into_iter()
        .filter_map(|item| match item.replace("Songs", "").as_str() {
            "Mine" | "Walk" => Some(("Mine", true, true)),
            "Members" | "MembersOfYears" | "PlayerMembers" | "LessRestAlbums" | "WalkOwn"
            | "WalkOwnIn" => Some(("Mine", true, false)),
            "LessRemoved" | "WalkWhole" | "WalkWholeNotIn" => Some(("Mine", false, true)),
            "NotMine" | "Rest" | "RestAlbums" => Some(("NotMine", true, true)),
            "LessMembers" | "NotMineOwn" | "RestOwn" => Some(("NotMine", true, false)),
            "Removed" | "RemovedOfYears" | "NotMineWhole" => Some(("NotMine", false, true)),
            "Nobody" => Some(("Nobody", false, false)),
            _ => None,
        })
        .collect::<Vec<_>>();
    match kept.as_slice() {
        [] if label.is_empty() => Some(("Mine", true, true)),
        [one] => Some(*one),
        _ => None,
    }
}

/// The song on the ruby album its reader took out by itself.
const STRAY: &str = "jade-stray";

/// Run each statement of `kept` for every view it serves, over a library
/// of ruby (2 albums, 3 tracks, 2 artists) and three jade albums, with each
/// person's rows set so the view keeps ruby alone. Paired ruby/jade fixtures
/// seed plays, ratings, follows, later pile, long duration, requests, and
/// verified recording identities so privacy isolation is actively exercised
/// rather than vacuously empty. No row may name a jade album, artist or genre,
/// or count past ruby's three tracks, and every non-`QUIET` family must answer
/// a row somewhere (while any `QUIET` entry that answers fails as stale).
/// The reads of someone who took one song out of ruby run once more over it.
fn sentinel_sees_only_its_album(kept: &[(String, String, String)]) {
    let dir = ScratchDir::new("view-sentinel");
    let path = dir.join("app.db");
    crate::common::migrated_db(&path);
    let db = Connection::open(&path).expect("template copy opens");
    let ruby_rec = "11111111-1111-4111-8111-111111111111";
    let jade_rec = "22222222-2222-4222-8222-222222222222";
    let album = |id: &str, artist_prefix: &str, rec_mbid: Option<&str>, extra_track: bool| {
        let artists_sql = if id == artist_prefix {
            format!(
                "INSERT INTO local_artists (id, display_name, folded_name, kind, created_at, \
                 updated_at) VALUES ('{id}-artist', '{id}-artist', '{id}-artist', 'person', 1, 1), \
                 ('{id}-guest', '{id}-guest', '{id}-guest', 'person', 1, 1); \
                 INSERT INTO local_artist_external_identities (local_artist_id, provider, \
                 provider_artist_id, decision_source, selected_at) \
                 VALUES ('{id}-artist', 'musicbrainz', '{id}-artist-mbid', 'automatic', 1);"
            )
        } else {
            String::new()
        };
        let duration = if rec_mbid.is_some() { "480.0" } else { "180.0" };
        let track_identity = match rec_mbid {
            Some(mbid) => format!(
                "INSERT INTO local_track_external_identities (local_track_id, provider, \
                 recording_mbid, release_mbid, release_track_mbid, decision_source, selected_at) \
                 VALUES ('{id}-t', 'musicbrainz', '{mbid}', '{id}-release', \
                 '{id}-release-track', 'automatic', 1);"
            ),
            None => String::new(),
        };
        let second_track = if extra_track {
            format!(
                "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
                 path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
                 artist_name, artist_name_folded, album_title, album_title_folded, \
                 album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
                 duration_seconds, file_format, availability, ingest_source, imported_at, \
                 membership_source) VALUES ('{id}-t2', '{id}', 'r1', '/m/{id}-2', '{id}-2', \
                 'h-{id}-2', 1, 1, 's', '{id} deep cut', '{id} deep cut', \
                 '{artist_prefix}-artist', '{artist_prefix}-artist', '{id}', '{id}', \
                 '{artist_prefix}-artist', '{artist_prefix}-artist', 1, 2, 1994, 180.0, 'flac', \
                 'indexed', 'scan', 1, 'automatic'); \
                 INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
                 VALUES ('{id}-t2', 0, '{artist_prefix}-artist', 'main'); \
                 INSERT INTO local_track_genres (local_track_id, position, name, folded_name, \
                 source) VALUES ('{id}-t2', 0, '{artist_prefix} genre', '{artist_prefix} genre', \
                 'local'), ('{id}-t2', 1, 'common genre', 'common genre', 'local');"
            )
        } else {
            String::new()
        };
        format!(
            "{artists_sql} \
             INSERT INTO local_albums (id, root_id, grouping_key, title, title_folded, \
             album_artist_name, album_artist_name_folded, album_artist_id, year, \
             grouping_source, created_at, updated_at) VALUES ('{id}', 'r1', '{id}', '{id}', \
             '{id}', '{artist_prefix}-artist', '{artist_prefix}-artist', '{artist_prefix}-artist', \
             1994, 'automatic', 1, 1); \
             INSERT INTO local_album_artists (local_album_id, position, local_artist_id, role) \
             VALUES ('{id}', 0, '{artist_prefix}-artist', 'main'); \
             INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
             duration_seconds, file_format, availability, ingest_source, imported_at, \
             membership_source) VALUES ('{id}-t', '{id}', 'r1', '/m/{id}', '{id}', 'h-{id}', 1, \
             1, 's', '{id} song', '{id} song', '{artist_prefix}-artist', '{artist_prefix}-artist', \
             '{id}', '{id}', '{artist_prefix}-artist', '{artist_prefix}-artist', 1, 1, 1994, \
             {duration}, 'flac', 'indexed', 'scan', 1, 'automatic'); \
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             VALUES ('{id}-t', 0, '{artist_prefix}-artist', 'main'), \
             ('{id}-t', 1, '{artist_prefix}-guest', 'guest'); \
             INSERT INTO local_album_external_identities (local_album_id, provider, \
             release_group_mbid, release_mbid, decision_source, selected_at) \
             VALUES ('{id}', 'musicbrainz', '{id}-group', '{id}-release', 'automatic', 1); \
             {track_identity} \
             INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
             VALUES ('{id}-t', 0, '{artist_prefix} genre', '{artist_prefix} genre', 'local'), \
             ('{id}-t', 1, 'common genre', 'common genre', 'local'); \
             {second_track}"
        )
    };
    let user_fixtures = |user: &str| {
        format!(
            "INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) VALUES \
             ('{user}', 'album', 'ruby', 1), ('{user}', 'album', 'ruby2', 2), \
             ('{user}', 'album', 'jade', 3), ('{user}', 'album', 'jade2', 4), \
             ('{user}', 'track', 'ruby-t', 1), ('{user}', 'track', 'jade-t', 2), \
             ('{user}', 'artist', 'ruby-artist', 1), ('{user}', 'artist', 'jade-artist', 2); \
             INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
             local_artist_id, track_name, artist_name, album_name, played_at) VALUES \
             ('{user}-p-r1', '{user}', 'ruby-t', 'ruby', 'ruby-artist', 'ruby song', \
              'ruby-artist', 'ruby', 1000), \
             ('{user}-p-r2', '{user}', 'ruby-t', 'ruby', 'ruby-artist', 'ruby song', \
              'ruby-artist', 'ruby', 32000000000), \
             ('{user}-p-j1', '{user}', 'jade-t', 'jade', 'jade-artist', 'jade song', \
              'jade-artist', 'jade', 1000), \
             ('{user}-p-j2', '{user}', 'jade-t', 'jade', 'jade-artist', 'jade song', \
              'jade-artist', 'jade', 32000000000); \
             INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
             VALUES ('{user}', 'track', 'ruby-t', 5, 1), ('{user}', 'track', 'ruby-t2', 5, 2), \
             ('{user}', 'track', 'jade-t', 5, 1), ('{user}', 'track', 'jade-t2', 5, 2); \
             INSERT INTO acquire_followed_artists (user_id, artist_mbid, artist_mbid_lower, \
             artist_name, auto_download, followed_at, updated_at) VALUES \
             ('{user}', 'ruby-artist-mbid', 'ruby-artist-mbid', 'ruby-artist', 0, 1, 1), \
             ('{user}', 'jade-artist-mbid', 'jade-artist-mbid', 'jade-artist', 0, 1, 1); \
             INSERT INTO catalog_later_albums (user_id, release_group_mbid_lower, \
             release_group_mbid, title, artist_mbid, artist_name, added_at) VALUES \
             ('{user}', 'ruby-group', 'ruby-group', 'ruby', 'ruby-artist-mbid', 'ruby-artist', 1), \
             ('{user}', 'jade-group', 'jade-group', 'jade', 'jade-artist-mbid', 'jade-artist', 2); \
             INSERT INTO request_history_requesters (user_id, musicbrainz_id_lower, requested_at) \
             VALUES ('{user}', 'ruby2-group', 500), ('{user}', 'jade2-group', 500);"
        )
    };
    db.execute_batch(&format!(
        "{}{}{}{}{} INSERT INTO auth_users (id, display_name, role, created_at, library_mode) \
         VALUES ('own', 'O', 'user', 1, 'own'), ('whole', 'W', 'user', 1, 'whole'); \
         INSERT INTO request_history (musicbrainz_id_lower, musicbrainz_id, artist_name, \
         album_title, artist_mbid, requested_at, completed_at, status, request_kind) VALUES \
         ('ruby2-group', 'ruby2-group', 'ruby-artist', 'ruby2', 'ruby-artist-mbid', 500, 1000, \
          'imported', 'album'), \
         ('jade2-group', 'jade2-group', 'jade2-artist', 'jade2', 'jade2-artist-mbid', 500, 1000, \
          'imported', 'album'); \
         INSERT INTO acquire_new_release_feed (release_group_mbid_lower, release_group_mbid, \
         artist_mbid_lower, artist_name, title, primary_type, first_release_date, discovered_at) \
         VALUES \
         ('ruby-group', 'ruby-group', 'ruby-artist-mbid', 'ruby-artist', 'ruby', 'Album', \
          '1994-05-01', 1000), \
         ('jade-group', 'jade-group', 'jade-artist-mbid', 'jade-artist', 'jade', 'Album', \
          '2026-05-01', 2000); \
         {}{}",
        album("ruby", "ruby", Some(ruby_rec), true),
        album("ruby2", "ruby", None, false),
        album("jade", "jade", Some(jade_rec), true),
        album("jade2", "jade2", None, false),
        album("jade3", "jade3", None, false),
        user_fixtures("own"),
        user_fixtures("whole"),
    ))
    .expect("the library seeds");
    // Verify the recording-identity trigger populated library_track_recordings.
    assert_eq!(
        super::scalar(&db, "SELECT COUNT(*) FROM library_track_recordings"),
        2,
        "triggers populate verified recordings for ruby-t and jade-t"
    );
    // Earliest track in title order (`jade deep cut`) so `VIEW_TRACKS_FROM`
    // in `Title` order spans every jade and ruby track alike.
    let first_title_key = super::scalar(
        &db,
        "SELECT search_key FROM local_tracks ORDER BY title_folded ASC, id ASC LIMIT 1",
    );
    let rows = |user: &str, state: &str, albums: &[&str]| {
        albums
            .iter()
            .map(|album| {
                format!(
                    "INSERT INTO library_user_albums (user_id, local_album_id, state, \
                     changed_at) VALUES ('{user}', '{album}', '{state}', 1);"
                )
            })
            .collect::<String>()
    };
    let rubies = ["ruby", "ruby2"];
    let jades = ["jade", "jade2", "jade3"];
    // A jade song on the ruby album, played and rated like the others, that
    // `user` took out by itself.
    let stray = |user: &str| {
        format!(
            "INSERT INTO local_tracks (id, local_album_id, root_id, file_path, relative_path, \
             path_hash, file_size_bytes, file_mtime_ns, stat_revision, title, title_folded, \
             artist_name, artist_name_folded, album_title, album_title_folded, \
             album_artist_name, album_artist_name_folded, disc_number, track_number, year, \
             duration_seconds, file_format, availability, ingest_source, imported_at, \
             membership_source) VALUES ('{STRAY}', 'ruby', 'r1', '/m/{STRAY}', '{STRAY}', \
             'h-{STRAY}', 1, 1, 's', '{STRAY}', '{STRAY}', 'jade-artist', 'jade-artist', 'ruby', \
             'ruby', 'ruby-artist', 'ruby-artist', 1, 3, 1994, 480.0, 'flac', 'indexed', 'scan', \
             1, 'automatic'); \
             INSERT INTO local_track_artists (local_track_id, position, local_artist_id, role) \
             VALUES ('{STRAY}', 0, 'jade-artist', 'main'); \
             INSERT INTO local_track_genres (local_track_id, position, name, folded_name, source) \
             VALUES ('{STRAY}', 0, 'jade genre', 'jade genre', 'local'), \
             ('{STRAY}', 1, 'common genre', 'common genre', 'local'); \
             INSERT INTO catalog_user_favorites (user_id, item_kind, item_id, created_at) \
             VALUES ('{user}', 'track', '{STRAY}', 3); \
             INSERT INTO catalog_user_ratings (user_id, item_kind, item_id, rating, rated_at) \
             VALUES ('{user}', 'track', '{STRAY}', 5, 3); \
             INSERT INTO library_play_history (id, user_id, local_track_id, local_album_id, \
             local_artist_id, track_name, artist_name, album_name, played_at) \
             VALUES ('{user}-p-stray', '{user}', '{STRAY}', 'ruby', 'jade-artist', '{STRAY}', \
             'jade-artist', 'ruby', 1000); \
             INSERT INTO library_user_track_marks (user_id, local_track_id, state, changed_at) \
             VALUES ('{user}', '{STRAY}', 'removed', 1);"
        )
    };
    // Who reads, whether their library is whole, the rule, whether they took
    // a single song out, and the rows that make it keep ruby alone.
    let views = [
        ("own", false, "Mine", false, rows("own", "added", &rubies)),
        ("own", false, "NotMine", false, rows("own", "added", &jades)),
        (
            "whole",
            true,
            "Mine",
            false,
            rows("whole", "removed", &jades),
        ),
        (
            "whole",
            true,
            "NotMine",
            false,
            rows("whole", "removed", &rubies),
        ),
        (
            "own",
            false,
            "Nobody",
            false,
            rows("own", "added", &jades) + &rows("whole", "removed", &rubies),
        ),
        (
            "own",
            false,
            "Mine",
            true,
            rows("own", "added", &rubies) + &stray("own"),
        ),
        (
            "whole",
            true,
            "Mine",
            true,
            rows("whole", "removed", &jades) + &stray("whole"),
        ),
    ];
    let limit = Regex::new(r"\b(LIMIT|OFFSET)$").unwrap();
    let counted = Regex::new(r"count|total").unwrap();
    let mut answered: BTreeMap<&str, bool> = BTreeMap::new();
    let mut wrong = Vec::new();
    let (shown, hidden) = ("ruby", "jade");
    for (user, whole, view_rule, by_song, seed) in &views {
        db.execute_batch(&format!("SAVEPOINT view; {seed}"))
            .expect("the rows seed");
        for (name, choices, text) in kept {
            if !text.starts_with("SELECT") && !text.starts_with("WITH") {
                continue;
            }
            let Some((rule, for_own, for_whole)) = label_keeps(choices) else {
                wrong.push(format!("{name} {choices}: no one view choice in its label"));
                continue;
            };
            // Someone who took a single song out reads by the `*Songs` choices.
            if *by_song && !choices.is_empty() && !choices.contains("Songs") {
                continue;
            }
            if *view_rule != rule
                || (rule != "Nobody" && if *whole { !for_whole } else { !for_own })
            {
                continue;
            }
            let mut statement = db.prepare(text).expect("a registered statement prepares");
            let offsets = bind_offsets(text);
            let total_binds = offsets.len();
            // Each `?` is the next number past every one before it; a name
            // keeps the number it first took. The families read for one
            // artist or one decade read the shown one.
            let text_of = |value: &str| Some(rusqlite::types::Value::Text(value.to_owned()));
            let int_of = |value: i64| Some(rusqlite::types::Value::Integer(value));
            let keyed = |nth: usize| match name.rsplit("::").next() {
                // The reads outside the library lists, by their ids.
                Some("GENRE_ALBUMS" | "GENRE_ARTISTS" | "ARTISTS_FOR_GENRES") if nth == 0 => {
                    text_of("common genre")
                }
                Some("ANNIVERSARY_ALBUMS") if nth == 0 => int_of(1994),
                Some("RADIO_TRACKS_OF_ALBUMS") if nth == 0 => text_of(&format!("{shown}-group")),
                Some("RADIO_TRACKS_BY_IDS") if nth == 0 => text_of(&format!("{shown}-t")),
                Some("RADIO_TRACKS_BY_IDS") if nth == 1 => text_of(STRAY),
                Some("OWNED_ARTISTS" | "RADIO_TRACKS_BY_ARTISTS") if nth < 2 => {
                    text_of(&format!("{shown}-artist-mbid"))
                }
                Some("ARTIST_SONGS") => text_of(&format!("{shown}-artist-mbid")),
                Some(
                    "PLAYER_TITLE_TRACK_PAGE"
                    | "PLAYER_TITLE_TRACK_PAGE_SONGS"
                    | "PLAYER_KEYED_TRACKS_UNPLAYED"
                    | "PLAYER_KEYED_TRACKS_UNPLAYED_SONGS",
                ) if nth == 0 => text_of(&format!("{shown} song")),
                Some("PLAYER_DRAWN_TRACKS") => text_of("[1,2,3,4]"),
                Some("POOL_OWNED_AMONG") => {
                    text_of(&format!(r#"["{shown}-group","{hidden}-group"]"#))
                }
                Some("POOL_ALBUMS_OWNED" | "GAP_HELD" | "MIX_ARTIST_TRACKS") => text_of(&format!(
                    r#"["{shown}-artist-mbid","{hidden}-artist-mbid"]"#
                )),
                Some("ARTISTS_BY_FOLDED_NAME") => text_of(&format!(
                    r#"["{shown}-artist","{shown}-guest","{hidden}-artist","{hidden}-guest"]"#
                )),
                Some(
                    "MIX_TRACKS_BY_ID"
                    | "TRACK_DISPLAYS"
                    | "SOUND_TRACKS_BY_IDS"
                    | "MASTERING_COPY_CANDIDATES",
                ) if nth == 0 => text_of(&format!(r#"["{shown}-t","{hidden}-t","{STRAY}"]"#)),
                Some("APP_LIST_ALBUM_TRACKS" | "SOUND_ALBUMS_BY_IDS" | "HOME_ALBUMS_BY_IDS") => {
                    text_of(&format!(r#"["{shown}","{hidden}"]"#))
                }
                Some("LED_ALBUM_PAGE" | "ARTIST_ALBUM_COUNTS" | "ARTIST_CREDIT_COUNTS") => {
                    text_of(&format!("{shown}-artist"))
                }
                Some("APPEARANCE_PAGE") => text_of(&format!("{shown}-guest")),
                Some("VIEW_DECADE_COVER" | "VIEW_RANDOM_YEAR_TRACKS") => {
                    int_of(1990 + 10 * nth as i64)
                }
                Some("VIEW_GENRE_SEEDED_TRACK_PAGE" | "VIEW_GENRE_TRACK_WALK") if nth == 0 => {
                    text_of("common genre")
                }
                Some("VIEW_ALBUM_FORMAT_PAGE" | "VIEW_TRACK_FORMAT_PAGE") if nth == 0 => {
                    let val = if text.contains("!= ?") {
                        "opus"
                    } else if text.contains("= 0") {
                        ",opus,"
                    } else if text.contains("instr(") {
                        ",flac,"
                    } else {
                        "flac"
                    };
                    text_of(val)
                }
                Some("VIEW_ALBUM_MISSING_PAGE" | "VIEW_ALBUM_MISSING_COUNT") if nth == 0 => {
                    text_of(&format!(r#"["{shown}","{hidden}"]"#))
                }
                Some("VIEW_ALBUM_Q_PAGE") if nth < 2 => text_of("%"),
                Some("VIEW_ARTIST_MIN_TRACKS_PAGE") => int_of(0),
                Some("VIEW_TRACKS_FROM") if nth == 0 => {
                    int_of(if text.contains("c.search_key = ?") {
                        first_title_key
                    } else {
                        1
                    })
                }
                Some(
                    "VIEW_FAVORITE_COUNTS"
                    | "VIEW_FAVORITE_COUNTS_SMALL"
                    | "VIEW_FAVORITE_ALBUM_PAGE"
                    | "VIEW_FAVORITE_ALBUM_COUNT"
                    | "VIEW_FAVORITE_TRACK_PAGE"
                    | "VIEW_FAVORITE_TRACK_COUNT"
                    | "VIEW_FAVORITE_ARTIST_PAGE"
                    | "VIEW_FAVORITE_ARTIST_TOTALS"
                    | "PLAYER_FAVORITE_TRACK_PAGE"
                    | "PLAYER_FAVORITE_TRACK_COUNT"
                    | "PLAYER_FAVORITE_ALBUM_PAGE"
                    | "PLAYER_FAVORITE_ALBUM_COUNT"
                    | "PLAYER_FAVORITE_ARTIST_PAGE"
                    | "PLAYER_FAVORITE_ARTIST_COUNT",
                ) if nth == 0
                    || name.ends_with("::VIEW_FAVORITE_COUNTS")
                    || name.ends_with("::VIEW_FAVORITE_COUNTS_SMALL") =>
                {
                    text_of(user)
                }
                // Rotation lists, ratings summary, Discover shelves, Later pile, releases,
                // and played pages (MineRule::text strips numbers so binds arrive in SQL order).
                Some("ON_REPEAT") => match nth {
                    0 => text_of(user),
                    1 => int_of(0),
                    _ => None,
                },
                Some("A_YEAR_AGO") => match nth {
                    0 => text_of(user),
                    1 => int_of(0),
                    2 => int_of(10_000),
                    _ => None,
                },
                Some("FORGOTTEN_FAVOURITES") => match nth {
                    0 => int_of(1),
                    1 | 2 => int_of(0),
                    3..=6 => text_of(user),
                    7 => int_of(50_000_000_000),
                    _ => None,
                },
                Some("DEEP_CUTS") => match nth {
                    0..=2 => text_of(user),
                    3 => int_of(1),
                    4 | 5 => int_of(0),
                    _ => None,
                },
                Some("FIVE_STARS") => match nth {
                    0 => int_of(1),
                    1 | 2 => int_of(0),
                    3 => text_of(user),
                    _ => None,
                },
                Some("FOLLOWED_ARTISTS") => match nth {
                    0 | 1 => text_of(user),
                    2 => int_of(50_000_000_000),
                    3 => int_of(1),
                    4 | 5 => int_of(0),
                    _ => None,
                },
                Some("LONG_ONES") => match nth {
                    0 => int_of(1),
                    1 | 2 => int_of(0),
                    _ => None,
                },
                Some("DECADE") => match nth {
                    0 | 1 => int_of(1990),
                    2 => int_of(1),
                    3 | 4 => int_of(0),
                    _ => None,
                },
                Some("SMART_RATING_SUMMARY" | "LATER_PAGE" | "SEED_LATER") if nth == 0 => {
                    text_of(user)
                }
                Some("RELEASE_PAGE") => match nth {
                    0 => text_of(user),
                    1 => text_of("1990-01-01"),
                    2 => text_of("2099-12-31"),
                    3 => int_of(0),
                    _ => None,
                },
                Some("SHELF_PLAYED") => match nth {
                    0 => text_of(user),
                    1 => int_of(1),
                    2 => int_of(50_000_000_000),
                    _ => None,
                },
                Some("SHELF_NEVER_PLAYED") => match nth {
                    0 | 2 => text_of(user),
                    1 => int_of(50_000_000_000),
                    _ => None,
                },
                Some("PLAYER_ALBUMS_PLAYED") if nth == 0 => text_of(user),
                Some("PLAYER_HISTORY_ALBUMS") if nth < 2 => text_of(user),
                Some("PLAYER_TRACKS_PLAYED") if nth < 2 => text_of(user),
                Some("PLAYER_KEYED_TRACKS_PLAYED" | "PLAYER_KEYED_TRACKS_PLAYED_SONGS") => {
                    match nth {
                        0 | 1 => text_of(user),
                        2 if text.contains("t.title_folded = ?") => {
                            text_of(&format!("{shown} song"))
                        }
                        2 => text_of(shown),
                        _ => None,
                    }
                }
                Some("PLAYER_TRACKS_OF_RECORDINGS") => {
                    let per_list = (total_binds / 3).max(1);
                    if per_list > 1 && nth % per_list == 1 {
                        text_of(jade_rec)
                    } else {
                        text_of(ruby_rec)
                    }
                }
                _ => None,
            };
            let mut at = 0;
            let mut bound = std::collections::HashSet::new();
            let mut third_bind_at = None;
            for (nth, (offset, number)) in offsets.into_iter().enumerate() {
                if let Some(number) = number {
                    // A numbered bind takes its own place once.
                    at = number;
                    if !bound.insert(number) {
                        continue;
                    }
                } else {
                    at += 1;
                }
                while statement
                    .parameter_name(at)
                    .is_some_and(|named| named.starts_with(':'))
                {
                    at += 1;
                }
                if nth == 2 {
                    third_bind_at = Some(at);
                }
                let before = text[..offset].trim_end();
                let value = if limit.is_match(before) {
                    rusqlite::types::Value::Integer(if before.ends_with("LIMIT") {
                        1000
                    } else {
                        0
                    })
                } else if let Some(key) = keyed(nth) {
                    key
                } else if before.ends_with("MATCH") {
                    rusqlite::types::Value::Text(shown.to_owned())
                } else if before.ends_with("LIKE") {
                    rusqlite::types::Value::Text("%".to_owned())
                } else {
                    rusqlite::types::Value::Null
                };
                statement.raw_bind_parameter(at, value).expect("binds");
            }
            for (named, value) in [
                (
                    ":view_user",
                    rusqlite::types::Value::Text((*user).to_owned()),
                ),
                (
                    ":view_whole",
                    rusqlite::types::Value::Integer(i64::from(*whole)),
                ),
                (":view_open", rusqlite::types::Value::Integer(1)),
            ] {
                if let Some(at) = statement.parameter_index(named).expect("names read") {
                    statement.raw_bind_parameter(at, value).expect("binds");
                }
            }
            let columns: Vec<String> = statement.column_names().map(str::to_lowercase).collect();
            let excludes_owned = name.ends_with("::LATER_PAGE")
                || name.ends_with("::SEED_LATER")
                || name.ends_with("::RELEASE_PAGE");
            let returns_hidden_songs = name.ends_with("::HIDDEN_SONGS_ON_VISIBLE_ALBUMS");
            let mut saw_hidden = false;
            {
                let mut rows = statement.raw_query();
                let found = answered.entry(name).or_default();
                while let Some(row) = rows
                    .next()
                    .unwrap_or_else(|error| panic!("{name} {choices}: {error}"))
                {
                    *found = true;
                    for (column, title) in columns.iter().enumerate() {
                        match row.get_ref(column) {
                            Ok(rusqlite::types::ValueRef::Text(value)) => {
                                let cell = String::from_utf8_lossy(value);
                                if excludes_owned || returns_hidden_songs {
                                    if cell.contains(shown) {
                                        wrong.push(format!(
                                            "{name} {choices} for {user} ({view_rule}): \
                                             failed to exclude owned {cell}"
                                        ));
                                    }
                                    if cell.contains(hidden) {
                                        saw_hidden = true;
                                    }
                                } else if cell.contains(hidden) {
                                    wrong.push(format!(
                                        "{name} {choices} for {user} ({view_rule}): answers {cell}"
                                    ));
                                }
                            }
                            Ok(rusqlite::types::ValueRef::Integer(value))
                                if value > 3 && counted.is_match(title) =>
                            {
                                wrong.push(format!(
                                    "{name} {choices} for {user} ({view_rule}): {title} is {value}"
                                ));
                            }
                            _ => {}
                        }
                    }
                }
            }
            if ((excludes_owned && *view_rule == "Mine")
                || (returns_hidden_songs && *by_song && *view_rule == "Mine"))
                && !saw_hidden
            {
                wrong.push(format!(
                    "{name} {choices} for {user} ({view_rule}): \
                     expected unowned {hidden} row to stay visible"
                ));
            }
            // Keyed played-track reads filter to one title or album id: run a
            // second pass keyed to `jade` so both Title and Album variants
            // actively prove hidden plays never leak through the view.
            if name.ends_with("::PLAYER_KEYED_TRACKS_PLAYED")
                || name.ends_with("::PLAYER_KEYED_TRACKS_PLAYED_SONGS")
            {
                let key_at = third_bind_at.expect("PLAYER_KEYED_TRACKS_PLAYED binds key at #2");
                let hidden_key = if text.contains("t.title_folded = ?") {
                    format!("{hidden} song")
                } else {
                    hidden.to_owned()
                };
                statement
                    .raw_bind_parameter(key_at, rusqlite::types::Value::Text(hidden_key))
                    .expect("binds hidden key");
                let mut hidden_rows = statement.raw_query();
                if hidden_rows
                    .next()
                    .unwrap_or_else(|error| panic!("{name} {choices} (hidden key): {error}"))
                    .is_some()
                {
                    wrong.push(format!(
                        "{name} {choices} for {user} ({view_rule}): \
                         leaked {hidden} row when queried by {hidden} key"
                    ));
                }
            }
        }
        db.execute_batch("ROLLBACK TO view; RELEASE view")
            .expect("the rows go");
    }
    wrong.dedup();
    assert!(
        wrong.is_empty(),
        "rows from outside the view:\n{}",
        wrong.join("\n")
    );
    let silent: Vec<&str> = answered
        .iter()
        .filter(|(name, found)| {
            !**found
                && (!name.contains("SEEDED") || name.ends_with("::VIEW_GENRE_SEEDED_TRACK_PAGE"))
                && !QUIET.iter().any(|quiet| name.ends_with(quiet))
        })
        .map(|(name, _)| *name)
        .collect();
    assert!(
        silent.is_empty(),
        "families that answered nothing for their one album:\n{}",
        silent.join("\n")
    );
    let stale_quiet: Vec<&str> = QUIET
        .iter()
        .copied()
        .filter(|quiet| {
            let mut matched = false;
            let mut any_answered = false;
            for (name, found) in &answered {
                if name.ends_with(quiet) {
                    matched = true;
                    if *found {
                        any_answered = true;
                    }
                }
            }
            !matched || any_answered
        })
        .collect();
    assert!(
        stale_quiet.is_empty(),
        "stale QUIET entries (now return rows or no longer exist; remove from QUIET):\n{}",
        stale_quiet.join("\n")
    );

    // All read-rule macro variants (`view_sees_row!`, `view_own_sees_album!`,
    // `view_own_in_album!`, `view_whole_sees_album!`, `view_whole_not_in_album!`)
    // must agree with `view_sees_album!` across every holding state x mode x open
    // a view binds (a whole library's asks are always open), and a whole
    // library hides exactly its `removed` rows, as its head counts them.
    db.execute_batch(
        "SAVEPOINT rule_grid;
         INSERT INTO auth_users (id, display_name, created_at) VALUES
             ('grid-added', 'G', 1), ('grid-asked', 'G', 1),
             ('grid-removed', 'G', 1), ('grid-none', 'G', 1);
         INSERT INTO library_user_albums (user_id, local_album_id, state, changed_at) VALUES
             ('grid-added', 'ruby', 'added', 1),
             ('grid-asked', 'ruby', 'asked', 1),
             ('grid-removed', 'ruby', 'removed', 1);",
    )
    .expect("grid seed");
    let grid_sql = concat!(
        "SELECT (",
        droppedneedle_library::view_sees_album!("a", "id"),
        ") AS by_album, (",
        droppedneedle_library::view_sees_row!("vm"),
        ") AS by_row, (",
        droppedneedle_library::view_own_sees_album!("a", "id"),
        ") AS own_exists, (",
        droppedneedle_library::view_own_in_album!("a", "id"),
        ") AS own_in, (",
        droppedneedle_library::view_whole_sees_album!("a", "id"),
        ") AS whole_exists, (",
        droppedneedle_library::view_whole_not_in_album!("a", "id"),
        ") AS whole_not_in \
         FROM local_albums a \
         LEFT JOIN library_user_albums vm \
           ON vm.user_id = :view_user AND vm.local_album_id = a.id \
         WHERE a.id = 'ruby'"
    );
    let mut grid_stmt = db.prepare(grid_sql).expect("grid prepares");
    for user in ["grid-added", "grid-asked", "grid-removed", "grid-none"] {
        for whole in [0_i64, 1] {
            for open in [whole, 1] {
                let (by_album, by_row, own_ex, own_in, whole_ex, whole_ni): (
                    bool,
                    bool,
                    bool,
                    bool,
                    bool,
                    bool,
                ) = grid_stmt
                    .query_row(
                        rusqlite::named_params! {
                            ":view_user": user,
                            ":view_whole": whole,
                            ":view_open": open,
                        },
                        |row| {
                            Ok((
                                row.get(0)?,
                                row.get(1)?,
                                row.get(2)?,
                                row.get(3)?,
                                row.get(4)?,
                                row.get(5)?,
                            ))
                        },
                    )
                    .expect("grid row");
                assert_eq!(
                    by_album, by_row,
                    "view_sees_album! vs view_sees_row! disagree for {user} whole={whole} open={open}"
                );
                if whole == 0 {
                    assert_eq!(
                        by_album, own_ex,
                        "view_own_sees_album! disagrees for {user} open={open}"
                    );
                    assert_eq!(
                        by_album, own_in,
                        "view_own_in_album! disagrees for {user} open={open}"
                    );
                } else {
                    assert_eq!(
                        by_album,
                        user != "grid-removed",
                        "a whole library hides only what it removed ({user})"
                    );
                    assert_eq!(
                        by_album, whole_ex,
                        "view_whole_sees_album! disagrees for {user} open={open}"
                    );
                    assert_eq!(
                        by_album, whole_ni,
                        "view_whole_not_in_album! disagrees for {user} open={open}"
                    );
                }
            }
        }
    }
    drop(grid_stmt);
    db.execute_batch("ROLLBACK TO rule_grid; RELEASE rule_grid")
        .expect("grid rollback");
}
