//! The identity commands' statements, the two sets of decision sources
//! every other statement takes from here, and what owning a release group
//! means.

// `sql!` joins one token per part, so a part built by a definition macro
// is written in parentheses.
#![allow(unused_parens, clippy::double_parens)]

use droppedneedle_kernel::db::time::Millis;

use super::DecisionSource;

// What it means for the library to own a release group, once, for the
// catalog and acquisition alike.
//
// An album owns a group when it is live with an indexed file and
//
// - it has a match row on the group, unless that row is a guess flagged
//   `NAMED_GROUP_DIFFERS`: any other flag, a custom edition or a row with
//   no release still counts; or
// - it holds such a guess, or has no row and no flag at all, and its files
//   name the group with no file naming another. A value that is not one
//   well-formed MBID names nothing.
//
// So a match taken off, withdrawn or undone, or a finished identification
// that found nothing, leaves a flag and tags never bring the album back.
//
// Each definition is a macro that expands to a string literal, so it fits
// in `concat!` and in the `sql!` blocks of the crates above this one.

/// The shape of a lowered MBID, for `GLOB`.
#[doc(hidden)]
#[macro_export]
macro_rules! mbid_shape {
    () => {
        "[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]-\
         [0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]-\
         [0-9a-f][0-9a-f][0-9a-f][0-9a-f]-[0-9a-f][0-9a-f][0-9a-f][0-9a-f]\
         [0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]"
    };
}

/// The decision sources that are a person's choice, for `IN`.
#[doc(hidden)]
#[macro_export]
macro_rules! persons_choice {
    () => {
        "('manual','legacy_import')"
    };
}

/// A track's recording id as pages, players and lookups read it: its match
/// row's, else the id in the file's own tags, over a track identity alias
/// and a track alias. A row of any source counts, a guess's included, so
/// the id is shown, sent and used to find a file, and never stored as
/// identity or used to identify or own anything.
#[macro_export]
macro_rules! recording_mbid {
    ($identity:literal, $track:literal) => {
        concat!(
            "COALESCE(",
            $identity,
            ".recording_mbid, ",
            $track,
            ".embedded_recording_mbid)"
        )
    };
}

/// The album, a column holding its id, carries a match flag of any state.
#[macro_export]
macro_rules! match_flagged {
    ($album_id:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM library_album_match_state mfs WHERE mfs.local_album_id = ",
            $album_id,
            ")"
        )
    };
}

/// The album, a column holding its id, carries a match flag in `$state`:
/// `unconfirmed` (a best guess) or `unmatched` (nothing fits).
#[macro_export]
macro_rules! match_flag_state {
    ($album_id:literal, $state:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM library_album_match_state mfst WHERE mfst.local_album_id = ",
            $album_id,
            " AND mfst.state = '",
            $state,
            "')"
        )
    };
}

/// Live albums holding a guess their files' tags contradict on a release
/// group: `album_id`, `title` and the lowered `group_mbid`. Owning nothing
/// through the guess, such an album settles no want for the group, though
/// the person may have it. `$test` finishes the comparison of the lowered
/// group, as in [`owns_group!`].
#[macro_export]
macro_rules! doubted_guesses {
    ($test:literal) => {
        concat!(
            "SELECT dge.local_album_id AS album_id, dgb.title AS title, \
             lower(dge.release_group_mbid) AS group_mbid \
             FROM local_album_external_identities dge \
             JOIN local_albums dgb ON dgb.id = dge.local_album_id \
             WHERE lower(dge.release_group_mbid) ",
            $test,
            " AND dge.provider = 'musicbrainz' \
             AND EXISTS (SELECT 1 FROM library_album_match_state dgs \
             WHERE dgs.local_album_id = dge.local_album_id \
             AND dgs.reason_code = 'NAMED_GROUP_DIFFERS') \
             AND +dgb.retired_into_album_id IS NULL AND +dgb.has_indexed_track = 1"
        )
    };
}

/// The album, a column holding its id, holds a guess its files' tags
/// contradict (flagged `NAMED_GROUP_DIFFERS`): its row names no copy of the
/// group it guessed.
#[macro_export]
macro_rules! named_group_guess {
    ($album_id:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM library_album_match_state ngg WHERE ngg.local_album_id = ",
            $album_id,
            " AND ngg.reason_code = 'NAMED_GROUP_DIFFERS')"
        )
    };
}

/// The album, a column holding its id, carries the flag a person's
/// decline left: they took its match off (`DETACHED_BY_PERSON`), or an
/// admin undid its automatic edition and nothing was put back
/// (`AUTOMATIC_EDITION_UNDONE`).
#[macro_export]
macro_rules! declined_flag {
    ($album_id:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM library_album_match_state dcf WHERE dcf.local_album_id = ",
            $album_id,
            " AND dcf.reason_code IN ('DETACHED_BY_PERSON', 'AUTOMATIC_EDITION_UNDONE'))"
        )
    };
}

/// The album's last identification found its files' own ids ruling out
/// every release MusicBrainz offered (`CONFLICTING_TRACK_EVIDENCE`): the
/// albums whose files' ISRCs the scan reads again.
#[macro_export]
macro_rules! stuck_on_ids {
    ($album_id:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM library_album_match_state sid WHERE sid.local_album_id = ",
            $album_id,
            " AND sid.reason_code = 'CONFLICTING_TRACK_EVIDENCE')"
        )
    };
}

/// An album's match is accepted, over an album identity alias: it names a
/// release, the album carries no match flag, and no custom edition is
/// active on it. Any decision source counts. Proof, merges and retag joins
/// read this tier; pages, playback and compat need only a row.
#[doc(hidden)]
#[macro_export]
macro_rules! accepted {
    ($identity:literal) => {
        concat!(
            "trim(COALESCE(",
            $identity,
            ".release_mbid, '')) <> '' \
             AND NOT EXISTS (SELECT 1 FROM library_album_match_state acs \
             WHERE acs.local_album_id = ",
            $identity,
            ".local_album_id) \
             AND NOT EXISTS (SELECT 1 FROM library_custom_edition_active acc \
             WHERE acc.local_album_id = ",
            $identity,
            ".local_album_id)"
        )
    };
}
pub(crate) use crate::accepted;

/// The indexed tracks that hold a recording on proof: `track_id`, the
/// album's `album_id` and its `created_at`, for ordering the holders of one
/// recording. `$test` finishes the comparison of a lowered recording, as in
/// [`owns_group!`], and `$provider` names the provider compared and read
/// for a file's own tags. A track's match row names it on an album whose
/// match is accepted, or a file with no match row is tagged with it. A
/// guess holds nothing.
#[macro_export]
macro_rules! holds_recording {
    ($test:literal, $provider:literal) => {
        concat!(
            "SELECT hit.id AS track_id, hab.id AS album_id, \
             hab.created_at AS album_created_at \
             FROM local_track_external_identities hi \
             JOIN local_tracks hit ON hit.id = hi.local_track_id \
             JOIN local_albums hab ON hab.id = hit.local_album_id \
             JOIN local_album_external_identities he \
             ON he.local_album_id = hit.local_album_id AND he.provider = ",
            $provider,
            " WHERE lower(hi.recording_mbid) ",
            $test,
            " AND hi.provider = ",
            $provider,
            " AND +hit.availability = 'indexed' AND ",
            $crate::accepted!("he"),
            " UNION ALL SELECT hit.id, hab.id, hab.created_at \
             FROM local_tracks hit \
             JOIN local_albums hab ON hab.id = hit.local_album_id \
             WHERE hit.embedded_recording_mbid IS NOT NULL \
             AND lower(hit.embedded_recording_mbid) ",
            $test,
            " AND +hit.availability = 'indexed' AND NOT EXISTS (SELECT 1 \
             FROM local_track_external_identities hx \
             WHERE hx.local_track_id = hit.id AND hx.provider = ",
            $provider,
            ")"
        )
    };
}

/// An album identification has not reached yet, over an album alias: no
/// match row and no flag row of any state. Only then may a file's own tags
/// stand in for the album's identity.
#[macro_export]
macro_rules! not_yet_identified {
    ($album:literal) => {
        concat!(
            "NOT EXISTS (SELECT 1 FROM local_album_external_identities nyi_e \
             WHERE nyi_e.local_album_id = ",
            $album,
            ".id AND nyi_e.provider = 'musicbrainz') \
             AND NOT EXISTS (SELECT 1 FROM library_album_match_state nyi_s \
             WHERE nyi_s.local_album_id = ",
            $album,
            ".id)"
        )
    };
}

/// Another indexed file of the track's album names another group, over a
/// track alias.
#[macro_export]
macro_rules! names_another_group {
    ($track:literal) => {
        concat!(
            "EXISTS (SELECT 1 FROM local_tracks oga WHERE oga.local_album_id = ",
            $track,
            ".local_album_id AND +oga.availability = 'indexed' \
             AND lower(trim(oga.embedded_release_group_mbid)) GLOB '",
            $crate::mbid_shape!(),
            "' AND lower(trim(oga.embedded_release_group_mbid)) <> lower(trim(",
            $track,
            ".embedded_release_group_mbid)))"
        )
    };
}

/// The albums that own a group: `album_id` and the lowered `group_mbid`,
/// one row per album and group. `$test` finishes the comparison of a lowered
/// group: `= ?1`, or `= +column` correlated (the plus drops the column's
/// affinity, which would keep the planner off the index), is a keyed probe
/// through the two lowered indexes, and `IN (SELECT g FROM asked)` a list.
/// The whole set is [`all_owners!`].
#[macro_export]
macro_rules! owns_group {
    ($test:literal) => {
        concat!(
            "SELECT oge.local_album_id AS album_id, lower(oge.release_group_mbid) AS group_mbid \
             FROM local_album_external_identities oge \
             JOIN local_albums ogb ON ogb.id = oge.local_album_id \
             WHERE lower(oge.release_group_mbid) ",
            $test,
            " AND oge.provider = 'musicbrainz' \
             AND +ogb.retired_into_album_id IS NULL AND +ogb.has_indexed_track = 1 \
             AND NOT EXISTS (SELECT 1 FROM library_album_match_state ogn \
             WHERE ogn.local_album_id = oge.local_album_id \
             AND ogn.reason_code = 'NAMED_GROUP_DIFFERS') \
             UNION SELECT ogt.local_album_id, lower(ogt.embedded_release_group_mbid) \
             FROM local_tracks ogt JOIN local_albums ogb ON ogb.id = ogt.local_album_id \
             WHERE ogt.embedded_release_group_mbid IS NOT NULL \
             AND lower(ogt.embedded_release_group_mbid) ",
            $test,
            " AND +ogt.availability = 'indexed' \
             AND +ogb.retired_into_album_id IS NULL \
             AND lower(trim(ogt.embedded_release_group_mbid)) GLOB '",
            $crate::mbid_shape!(),
            "' AND (EXISTS (SELECT 1 FROM library_album_match_state ogn \
             WHERE ogn.local_album_id = ogt.local_album_id \
             AND ogn.reason_code = 'NAMED_GROUP_DIFFERS') OR (",
            $crate::not_yet_identified!("ogb"),
            ")) AND NOT ",
            $crate::names_another_group!("ogt")
        )
    };
}

/// The albums a lookup by release group may open, over the same finish of
/// the comparison as [`owns_group!`]: every live or file-less copy with a
/// row on the group, unless it is a guess flagged `NAMED_GROUP_DIFFERS`,
/// and every album that owns the group.
#[macro_export]
macro_rules! group_copies {
    ($test:literal) => {
        concat!(
            "SELECT gce.local_album_id FROM local_album_external_identities gce \
             WHERE lower(gce.release_group_mbid) ",
            $test,
            " AND gce.provider = 'musicbrainz' \
             AND NOT EXISTS (SELECT 1 FROM library_album_match_state gcn \
             WHERE gcn.local_album_id = gce.local_album_id \
             AND gcn.reason_code = 'NAMED_GROUP_DIFFERS') \
             UNION SELECT album_id FROM (",
            $crate::owns_group!($test),
            ")"
        )
    };
}

/// The one album a lookup by release group opens, of [`group_copies!`]:
/// live, a copy with files first, then one a person chose, then the
/// oldest. The catalog pages, playback, downloads and removals read it, so
/// each opens the album the others say is in the library.
#[macro_export]
macro_rules! copy_of_group {
    ($test:literal) => {
        concat!(
            "SELECT gcb.id FROM local_albums gcb \
             LEFT JOIN local_album_external_identities gco ON gco.local_album_id = gcb.id \
             AND gco.provider = 'musicbrainz' AND lower(gco.release_group_mbid) ",
            $test,
            " WHERE gcb.id IN (",
            $crate::group_copies!($test),
            ") AND +gcb.retired_into_album_id IS NULL \
             ORDER BY gcb.has_indexed_track DESC, \
             COALESCE(gco.decision_source, '') NOT IN ",
            $crate::persons_choice!(),
            ", gcb.created_at, gcb.id LIMIT 1"
        )
    };
}

/// Every album that owns a group, with the group: [`owns_group!`]'s rule
/// read album by album, so the whole set costs one pass over the tagged
/// files. Only whole-library reads use it; the pair test holds the two to
/// one answer.
#[macro_export]
macro_rules! all_owners {
    () => {
        concat!(
            "SELECT oae.local_album_id AS album_id, lower(oae.release_group_mbid) AS group_mbid \
             FROM local_album_external_identities oae \
             JOIN local_albums oab ON oab.id = oae.local_album_id \
             WHERE oae.provider = 'musicbrainz' \
             AND +oab.retired_into_album_id IS NULL AND +oab.has_indexed_track = 1 \
             AND NOT EXISTS (SELECT 1 FROM library_album_match_state oan \
             WHERE oan.local_album_id = oae.local_album_id \
             AND oan.reason_code = 'NAMED_GROUP_DIFFERS') \
             UNION ALL SELECT oat.local_album_id, min(lower(oat.embedded_release_group_mbid)) \
             FROM local_tracks oat JOIN local_albums oab ON oab.id = oat.local_album_id \
             WHERE oat.embedded_release_group_mbid IS NOT NULL \
             AND +oat.availability = 'indexed' AND +oab.retired_into_album_id IS NULL \
             AND lower(trim(oat.embedded_release_group_mbid)) GLOB '",
            $crate::mbid_shape!(),
            "' GROUP BY oat.local_album_id \
             HAVING min(lower(trim(oat.embedded_release_group_mbid))) \
             = max(lower(trim(oat.embedded_release_group_mbid))) \
             AND (EXISTS (SELECT 1 FROM library_album_match_state oan \
             WHERE oan.local_album_id = oat.local_album_id \
             AND oan.reason_code = 'NAMED_GROUP_DIFFERS') OR (",
            $crate::not_yet_identified!("oab"),
            "))"
        )
    };
}

/// Every album that holds a recording on proof, with the recording and the
/// track's title and artist: [`holds_recording!`]'s rule read album by
/// album, so the whole set costs one pass over the matched files. Only
/// whole-library reads use it. A track's match row names the recording on
/// an album whose match is accepted, or a file with no match row is tagged
/// with it. A guess holds nothing, and a value that is not one well-formed
/// MBID names nothing.
#[macro_export]
macro_rules! all_recordings {
    () => {
        concat!(
            "SELECT hab.id AS album_id, lower(trim(hai.recording_mbid)) AS recording_mbid, \
             hat.title AS track_title, COALESCE(hat.artist_name, '') AS track_artist \
             FROM local_track_external_identities hai \
             JOIN local_tracks hat ON hat.id = hai.local_track_id \
             JOIN local_albums hab ON hab.id = hat.local_album_id \
             JOIN local_album_external_identities hae \
             ON hae.local_album_id = hat.local_album_id AND hae.provider = 'musicbrainz' \
             WHERE hai.provider = 'musicbrainz' \
             AND lower(trim(hai.recording_mbid)) GLOB '",
            $crate::mbid_shape!(),
            "' AND +hat.availability = 'indexed' \
             AND +hab.retired_into_album_id IS NULL AND +hab.has_indexed_track = 1 \
             AND ",
            $crate::accepted!("hae"),
            " UNION ALL SELECT hab.id, lower(trim(hat.embedded_recording_mbid)), hat.title, \
             COALESCE(hat.artist_name, '') \
             FROM local_tracks hat \
             JOIN local_albums hab ON hab.id = hat.local_album_id \
             WHERE hat.embedded_recording_mbid IS NOT NULL \
             AND lower(trim(hat.embedded_recording_mbid)) GLOB '",
            $crate::mbid_shape!(),
            "' AND +hat.availability = 'indexed' \
             AND +hab.retired_into_album_id IS NULL AND +hab.has_indexed_track = 1 \
             AND NOT EXISTS (SELECT 1 FROM local_track_external_identities hx \
             WHERE hx.local_track_id = hat.id AND hx.provider = 'musicbrainz')"
        )
    };
}

/// An album that is live and has at least one indexed track, over an album
/// alias. The web UI's lists, their counts, Check albums, Copies,
/// membership, search, Discover and follows all read this one rule. Every
/// album still opens by its id.
#[macro_export]
macro_rules! owned_album {
    ($album:literal) => {
        concat!(
            "+",
            $album,
            ".retired_into_album_id IS NULL AND +",
            $album,
            ".has_indexed_track = 1"
        )
    };
}

/// Same rule as [`owned_album!`] without the unary `+` index barrier, for
/// queries that should read a partial covering index on live albums with
/// indexed tracks directly.
#[macro_export]
macro_rules! owned_album_indexed {
    ($album:literal) => {
        concat!(
            $album,
            ".retired_into_album_id IS NULL AND ",
            $album,
            ".has_indexed_track = 1"
        )
    };
}

/// The `asked(g)` table an [`owns_group!`] list form reads,
/// one bound lowered group per row, ready to go before its `SELECT`.
pub fn asked_groups(len: droppedneedle_kernel::db::statement::ListLen) -> String {
    format!(
        "WITH asked(g) AS (VALUES {}) ",
        vec!["(?)"; len.get()].join(",")
    )
}

/// Filter an [`owns_group!`] query for use inside `EXISTS (...)` or
/// `NOT EXISTS (...)`: pushes `filter` (an ` AND ...` predicate on `ogb.id`)
/// into both arms and turns `UNION` into `UNION ALL`, avoiding SQLite's
/// per-row `MERGE (UNION)` co-routine and its two temporary B-tree sorts
/// while preserving the exact `EXISTS` truth value.
pub fn owns_group_exists(owners: &str, filter: &str) -> String {
    if filter.is_empty() {
        return owners.to_owned();
    }
    match owners.split_once(" UNION SELECT ") {
        Some((left, right)) => format!("{left}{filter} UNION ALL SELECT {right}{filter}"),
        None => format!("SELECT 1 FROM ({owners}) o WHERE 1 = 1{filter}"),
    }
}

droppedneedle_kernel::sql! {
    /// Decision sources automatic work may replace: identification's own
    /// rows and ids the tags carried. Checked against
    /// [`DecisionSource::is_revisable`](super::DecisionSource::is_revisable).
    pub(crate) fragment REVISABLE = "('automatic','embedded')";
    /// Decision sources that are a person's choice, made now or carried
    /// over from v2. Checked against
    /// [`DecisionSource::is_persons_choice`](super::DecisionSource::is_persons_choice).
    pub(crate) fragment PERSONS = (persons_choice!());
    /// The guard of a track row write: an automatic or embedded write never
    /// replaces a person's row; a person's write replaces any.
    pub(super) fragment KEEPS_PERSONS_TRACK = "WHERE excluded.decision_source NOT IN " + REVISABLE + " \
             OR local_track_external_identities.decision_source IN " + REVISABLE;
    /// The track table, read through its album index. With no planner
    /// statistics (before the first ANALYZE) the list-order index led by
    /// `availability` looks as good, and would walk every indexed track.
    pub(super) fragment ALBUM_TRACKS = "local_tracks t \
             INDEXED BY idx_local_tracks_album_availability";
    /// A match v2 carried over from its older catalog that names a
    /// well-formed release group but no edition, which identification may
    /// give an edition of that group, once. Over album `a` and its match
    /// row `i` (the caller binds the provider): the album is live, has no
    /// custom edition, no match flag of any kind (a detach, an undone
    /// edition), no review waiting or settled, and no edition found this
    /// way before, on it or an album merged or retired into it, so a
    /// person's Undo stays undone.
    pub(crate) fragment CARRIED_EDITION_OPEN = "i.decision_source = 'legacy_import' \
             AND trim(COALESCE(i.release_mbid, '')) = '' \
             AND lower(i.release_group_mbid) GLOB '" + (mbid_shape!()) + "' \
             AND a.retired_into_album_id IS NULL \
             AND NOT EXISTS (SELECT 1 FROM library_custom_edition_active cea \
                 WHERE cea.local_album_id = a.id) \
             AND NOT " + (match_flagged!("a.id")) + " \
             AND NOT EXISTS (SELECT 1 FROM library_identify_reviews cer \
                 WHERE cer.local_album_id = a.id \
                 AND cer.state IN ('pending','rejected','dismissed','excluded')) \
             AND NOT EXISTS (SELECT 1 FROM library_catalog_actions cef \
                 WHERE (cef.local_album_id = a.id \
                     OR cef.local_album_id IN (SELECT alias FROM local_album_aliases \
                         WHERE local_album_id = a.id AND kind = 'merged_album') \
                     OR cef.local_album_id IN (SELECT id FROM local_albums \
                         WHERE retired_into_album_id = a.id)) \
                 AND cef.action_kind = 'automatic_exact_edition' \
                 AND cef.reason_code = 'CARRIED_EDITION_FOUND')";

    /// Whether the album (`?1`, provider `?2`) still holds a carried match
    /// of group `?3` with no edition that may be given one.
    pub(super) CARRIED_EDITION_STILL_OPEN = "SELECT EXISTS (SELECT 1 FROM local_albums a \
             JOIN local_album_external_identities i \
                 ON i.local_album_id = a.id AND i.provider = ?2 \
             WHERE a.id = ?1 AND lower(i.release_group_mbid) = lower(?3) AND "
             + CARRIED_EDITION_OPEN + ")";
    /// Give the album's (`?1`, provider `?2`) carried match of group `?4`
    /// release `?3`, keeping its source, its group and who chose it.
    pub(super) FILL_CARRIED_RELEASE = "UPDATE local_album_external_identities \
             SET release_mbid = ?3, row_revision = row_revision + 1 \
             WHERE local_album_id = ?1 AND provider = ?2 AND decision_source = 'legacy_import' \
             AND trim(COALESCE(release_mbid, '')) = '' \
             AND lower(release_group_mbid) = lower(?4)";

    /// Who decided the album's match (`?1`, provider `?2`).
    pub(super) ALBUM_SOURCE = "SELECT decision_source FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2";
    /// Whether the album (`?1`) has a match (provider `?2`).
    pub(super) HAS_ALBUM_ROW = "SELECT EXISTS (SELECT 1 FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2)";
    /// Delete the album's match, whoever made it.
    pub(super) DELETE_ALBUM_ROW = "DELETE FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2";
    /// Delete the album's match when it is revisable.
    pub(super) DELETE_REVISABLE_ALBUM_ROW = "DELETE FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2 AND decision_source IN " + REVISABLE;
    pub(super) FORGET_AUTOMATIC_UNDO =
        "DELETE FROM library_automatic_edition_undo WHERE local_album_id = ?1";
    pub(super) FORGET_CHOICE_UNDO =
        "DELETE FROM library_edition_choice_undo WHERE local_album_id = ?1";

    /// The revision a new or moved album match row starts at: one past the
    /// catalog revision, which is raised to a match's revision before the
    /// match leaves its album
    /// ([`raise_catalog`](crate::catalog_revision::raise_catalog)). An
    /// album's match never takes a revision it had before, so a page that
    /// read an earlier match cannot pass for the new one.
    pub(super) fragment NEXT_REVISION = "(SELECT COALESCE(MAX(value), 0) + 1 \
             FROM library_catalog_revision)";

    /// Seal an automatic album match (`?1`, provider `?2`, group `?3`,
    /// release `?4`, at `?5`), never over a person's. An automatic row that
    /// already names that group and release is left as it is: its matcher
    /// stamp and attempt are bookkeeping, not a change of match.
    pub(super) SEAL_ALBUM = "INSERT INTO local_album_external_identities (local_album_id, \
             provider, release_group_mbid, release_mbid, decision_source, selected_at, \
             row_revision) VALUES (?1, ?2, ?3, ?4, 'automatic', ?5, " + NEXT_REVISION + ") \
             ON CONFLICT (local_album_id, provider) DO UPDATE SET \
             release_group_mbid = excluded.release_group_mbid, \
             release_mbid = excluded.release_mbid, decision_source = 'automatic', \
             matcher_version = NULL, attempt_id = NULL, selected_by_user_id = NULL, \
             selected_at = excluded.selected_at, row_revision = row_revision + 1 \
             WHERE local_album_external_identities.decision_source IN " + REVISABLE + " \
             AND (local_album_external_identities.decision_source <> 'automatic' \
             OR local_album_external_identities.release_group_mbid \
                 IS NOT excluded.release_group_mbid \
             OR local_album_external_identities.release_mbid IS NOT excluded.release_mbid \
             OR local_album_external_identities.selected_by_user_id IS NOT NULL)";
    /// Seal an automatic track match (`?1`, provider `?2`, recording `?3`,
    /// release `?4`, release track `?5`, at `?6`) on a file the album
    /// (`?7`) holds, never over a person's. An automatic row that already
    /// names that recording, release and release track is left as it is,
    /// its disc and position on that track and its attempt included.
    pub(super) SEAL_TRACK = "INSERT INTO local_track_external_identities (local_track_id, \
             provider, recording_mbid, release_mbid, release_track_mbid, decision_source, \
             selected_at, row_revision) \
             SELECT t.id, ?2, ?3, ?4, ?5, 'automatic', ?6, 1 FROM local_tracks t \
             WHERE t.id = ?1 AND t.local_album_id = ?7 AND t.availability = 'indexed' \
             ON CONFLICT (local_track_id, provider) DO UPDATE SET \
             recording_mbid = excluded.recording_mbid, release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid, \
             medium_position = NULL, release_track_position = NULL, \
             decision_source = 'automatic', attempt_id = NULL, \
             selected_at = excluded.selected_at, row_revision = row_revision + 1 \
             WHERE local_track_external_identities.decision_source IN " + REVISABLE + " \
             AND (local_track_external_identities.decision_source <> 'automatic' \
             OR local_track_external_identities.recording_mbid IS NOT excluded.recording_mbid \
             OR local_track_external_identities.release_mbid IS NOT excluded.release_mbid \
             OR local_track_external_identities.release_track_mbid \
                 IS NOT excluded.release_track_mbid)";

    /// Save an album's match. The write itself refuses to put an
    /// automatic or embedded row over a person's.
    pub(super) SAVE_ALBUM_IDENTITY = "INSERT INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, release_mbid, decision_source, \
             selected_at, row_revision) VALUES (?1, ?2, ?3, ?4, ?5, ?6, " + NEXT_REVISION + ") \
             ON CONFLICT (local_album_id, provider) DO UPDATE SET \
             release_group_mbid = excluded.release_group_mbid, \
             release_mbid = excluded.release_mbid, \
             decision_source = excluded.decision_source, selected_at = excluded.selected_at, \
             row_revision = local_album_external_identities.row_revision + 1 \
             WHERE excluded.decision_source NOT IN " + REVISABLE + " \
             OR local_album_external_identities.decision_source IN " + REVISABLE;
    /// Save a track's match, guarded like the album's.
    pub(super) SAVE_TRACK_IDENTITY = "INSERT INTO local_track_external_identities \
             (local_track_id, provider, recording_mbid, release_mbid, release_track_mbid, \
             decision_source, selected_at, row_revision) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT (local_track_id, provider) DO UPDATE SET \
             recording_mbid = excluded.recording_mbid, release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid, \
             decision_source = excluded.decision_source, \
             selected_at = excluded.selected_at, \
             row_revision = excluded.row_revision " + KEEPS_PERSONS_TRACK;
    /// The album a track (`?1`) is on.
    pub(super) TRACK_ALBUM = "SELECT local_album_id FROM local_tracks WHERE id = ?1";

    /// Accept an automatic exact edition (`?1`, provider `?2`, group `?3`,
    /// release `?4`, at `?5`). An automatic row that already names that
    /// group and release is left as it is.
    pub(super) ACCEPT_ALBUM = "INSERT INTO local_album_external_identities (local_album_id, \
             provider, release_group_mbid, release_mbid, decision_source, selected_at, \
             row_revision) VALUES (?1, ?2, ?3, ?4, 'automatic', ?5, " + NEXT_REVISION + ") \
             ON CONFLICT (local_album_id, provider) DO UPDATE SET \
             release_group_mbid = excluded.release_group_mbid, \
             release_mbid = excluded.release_mbid, decision_source = 'automatic', \
             selected_by_user_id = NULL, selected_at = excluded.selected_at, \
             row_revision = row_revision + 1 \
             WHERE local_album_external_identities.decision_source <> 'automatic' \
             OR local_album_external_identities.release_group_mbid \
                 IS NOT excluded.release_group_mbid \
             OR local_album_external_identities.release_mbid IS NOT excluded.release_mbid \
             OR local_album_external_identities.selected_by_user_id IS NOT NULL";
    /// Place a file (`?1`) the album (`?9`) holds on its release track
    /// (provider `?2`, recording `?3`, release `?4`, release track `?5`,
    /// disc `?6`, position `?7`, at `?8`), never over a person's row. An
    /// automatic row that already reads so is left as it is.
    pub(super) PLACE_TRACK = "INSERT INTO local_track_external_identities (local_track_id, \
             provider, recording_mbid, release_mbid, release_track_mbid, medium_position, \
             release_track_position, decision_source, selected_at, row_revision) \
             SELECT t.id, ?2, ?3, ?4, ?5, ?6, ?7, 'automatic', ?8, 1 FROM local_tracks t \
             WHERE t.id = ?1 AND t.local_album_id = ?9 AND t.availability = 'indexed' \
             ON CONFLICT (local_track_id, provider) DO UPDATE SET \
             recording_mbid = excluded.recording_mbid, release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid, \
             medium_position = excluded.medium_position, \
             release_track_position = excluded.release_track_position, \
             decision_source = excluded.decision_source, selected_at = excluded.selected_at, \
             row_revision = row_revision + 1 \
             WHERE local_track_external_identities.decision_source IN " + REVISABLE + " \
             AND (local_track_external_identities.decision_source <> 'automatic' \
             OR local_track_external_identities.recording_mbid IS NOT excluded.recording_mbid \
             OR local_track_external_identities.release_mbid IS NOT excluded.release_mbid \
             OR local_track_external_identities.release_track_mbid \
                 IS NOT excluded.release_track_mbid \
             OR local_track_external_identities.medium_position \
                 IS NOT excluded.medium_position \
             OR local_track_external_identities.release_track_position \
                 IS NOT excluded.release_track_position)";
    /// Take a file (`?1`) the album (`?4`) holds off any release track, at
    /// `?2` (provider `?3`), unless the row is a person's. A row already
    /// off every release track is left as it is.
    pub(super) UNPLACE_TRACK = "UPDATE local_track_external_identities SET release_mbid = NULL, \
             release_track_mbid = NULL, medium_position = NULL, \
             release_track_position = NULL, selected_at = ?2, \
             row_revision = row_revision + 1 WHERE local_track_id = ?1 AND provider = ?3 \
             AND decision_source IN " + REVISABLE + " \
             AND (release_mbid IS NOT NULL OR release_track_mbid IS NOT NULL \
             OR medium_position IS NOT NULL OR release_track_position IS NOT NULL) \
             AND local_track_id IN (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?4 AND t.availability = 'indexed')";
    pub(super) DROP_REMAP =
        "DELETE FROM library_edition_remap_queue WHERE local_album_id = ?1";
    /// The release tracks of release `?3` that a person's rows of the
    /// album's (`?1`) indexed files hold (provider `?2`), with the file.
    pub(super) PERSONS_HELD_ON_RELEASE = "SELECT t.id, i.release_track_mbid \
             FROM " + ALBUM_TRACKS + " JOIN local_track_external_identities i \
             ON i.local_track_id = t.id AND i.provider = ?2 \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed' \
             AND i.decision_source IN " + PERSONS + " \
             AND lower(i.release_mbid) = lower(?3) \
             AND trim(COALESCE(i.release_track_mbid, '')) <> ''";
    /// Take the album's (`?1`) revisable rows that name a release other
    /// than `?2` (any release, when `?2` is NULL) off it, as automatic, at
    /// `?3` (provider `?4`); the recording stays.
    pub(super) SEAL_UNPLACE_ELSEWHERE = "UPDATE local_track_external_identities \
             SET release_mbid = NULL, release_track_mbid = NULL, medium_position = NULL, \
             release_track_position = NULL, decision_source = 'automatic', selected_at = ?3, \
             row_revision = row_revision + 1 \
             WHERE provider = ?4 AND decision_source IN " + REVISABLE + " \
             AND release_mbid IS NOT NULL \
             AND (?2 IS NULL OR lower(release_mbid) <> lower(?2)) \
             AND local_track_id IN (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed')";
    /// Delete the album's (`?1`) automatic rows that name release `?2`
    /// (provider `?3`).
    pub(super) DELETE_AUTOMATIC_ON_RELEASE = "DELETE FROM local_track_external_identities \
             WHERE provider = ?3 AND decision_source = 'automatic' \
             AND lower(release_mbid) = lower(?2) \
             AND local_track_id IN (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed')";
    /// Take the album's (`?1`) rows the tags carried off release `?2`, at
    /// `?3` (provider `?4`); the recording stays.
    pub(super) UNPLACE_EMBEDDED_ON_RELEASE = "UPDATE local_track_external_identities \
             SET release_mbid = NULL, release_track_mbid = NULL, medium_position = NULL, \
             release_track_position = NULL, selected_at = ?3, row_revision = row_revision + 1 \
             WHERE provider = ?4 AND decision_source = 'embedded' \
             AND lower(release_mbid) = lower(?2) \
             AND local_track_id IN (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed')";

    /// Clear the album's match flag.
    pub(super) CLEAR_FLAG = "DELETE FROM library_album_match_state WHERE local_album_id = ?1";
    /// Set the album's match flag (`?1`, state `?2`, reason `?3`, release
    /// `?4`, candidates `?5`, at `?6`). A flag that already reads so is
    /// left as it is.
    pub(super) SET_FLAG = "INSERT INTO library_album_match_state (local_album_id, state, \
             reason_code, release_mbid, candidates_json, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT (local_album_id) DO UPDATE SET state = excluded.state, \
             reason_code = excluded.reason_code, release_mbid = excluded.release_mbid, \
             candidates_json = excluded.candidates_json, updated_at = excluded.updated_at \
             WHERE library_album_match_state.state IS NOT excluded.state \
             OR library_album_match_state.reason_code IS NOT excluded.reason_code \
             OR library_album_match_state.release_mbid IS NOT excluded.release_mbid \
             OR library_album_match_state.candidates_json IS NOT excluded.candidates_json";

    /// Keep the automatic-edition undo for the album (`?5`, provider `?6`):
    /// what the seal replaced (`?2`, `?3`), keyed to the revisions it left,
    /// with its job (`?7`) and reason (`?8`), at `?4`. One live undo per
    /// album: a later seal replaces it.
    pub(super) KEEP_AUTOMATIC_UNDO = "INSERT INTO library_automatic_edition_undo (id, \
             local_album_id, job_id, prior_identity_json, prior_track_identities_json, \
             expected_post_album_revision, expected_post_identity_revision, reason_code, \
             created_at) \
             SELECT ?1, a.id, ?7, ?2, ?3, a.row_revision, i.row_revision, ?8, ?4 \
             FROM local_albums a JOIN local_album_external_identities i \
             ON i.local_album_id = a.id AND i.provider = ?6 WHERE a.id = ?5 \
             ON CONFLICT (local_album_id) DO UPDATE SET id = excluded.id, \
             job_id = excluded.job_id, evidence_id = NULL, \
             prior_identity_json = excluded.prior_identity_json, \
             prior_track_identities_json = excluded.prior_track_identities_json, \
             expected_post_album_revision = excluded.expected_post_album_revision, \
             expected_post_identity_revision = excluded.expected_post_identity_revision, \
             reason_code = excluded.reason_code, created_at = excluded.created_at, \
             consumed_at = NULL, consumed_action_id = NULL";

    /// The copy of one release group (`?1`, lowercase; provider `?2`) the
    /// library shows and acquisition follows, the one album
    /// [`copy_of_group!`] opens, with its row on the group. An album owned
    /// through its files' tags holds no such row: its release and source
    /// read NULL, and no other copy's release stands in. A copy with no
    /// indexed files is no copy here: [`copy_of_group!`] ranks those with
    /// files first, and an album whose files were removed keeps no claim.
    pub(super) COPY_SHOWN = "SELECT b.id AS local_album_id, e.release_mbid, e.decision_source, \
             (SELECT COUNT(*) FROM local_tracks t WHERE t.local_album_id = b.id \
              AND t.availability = 'indexed') AS file_count \
             FROM local_albums b LEFT JOIN local_album_external_identities e \
             ON e.local_album_id = b.id AND e.provider = ?2 \
             AND lower(e.release_group_mbid) = ?1 AND NOT " + (named_group_guess!("b.id")) + " \
             WHERE b.id = (" + (copy_of_group!("= ?1")) + ") AND b.has_indexed_track = 1";
    /// Whether any album owns release group `?1` (lowered).
    pub(super) GROUP_OWNED = "SELECT EXISTS (" + (owns_group!("= ?1")) + ")";
    /// The oldest live album holding recording `?1` (lowered) on proof: its
    /// match row (provider `?2`) names it on an album whose match is
    /// accepted, or it has no match row and its file's own tags name it. A
    /// guess's recording holds nothing.
    pub(super) RECORDING_ALBUM = "SELECT r.album_id FROM ("
        + (holds_recording!("= ?1", "?2")) + ") r JOIN local_albums ra ON ra.id = r.album_id \
         WHERE " + (owned_album!("ra")) + " ORDER BY r.album_created_at, r.album_id LIMIT 1";
    /// The live album a local-only album would repeat: one titled `?1` by
    /// `?2` (both folded), one that owns release group `?3` (lowered), or
    /// one the scan keyed on its release, `?4` (`mbid:` and the lowered
    /// id). A NULL `?3` or `?4` matches nothing.
    pub(super) LOCAL_TWIN = "SELECT b.title, COALESCE(b.album_artist_name, '') AS album_artist_name \
             FROM local_albums b WHERE " + (owned_album!("b")) + " \
             AND ((b.title_folded = ?1 AND b.album_artist_name_folded = ?2) \
             OR b.grouping_key = ?4 \
             OR b.id IN (SELECT album_id FROM (" + (owns_group!("= ?3")) + "))) \
             ORDER BY b.created_at, b.id LIMIT 1";
    /// Whether the album (`?1`) carries a flag a landing must keep: a
    /// person's detach, an undone automatic edition, or a guess the files
    /// contradict.
    pub(super) FLAG_A_LANDING_KEEPS = "SELECT EXISTS (SELECT 1 FROM library_album_match_state \
             WHERE local_album_id = ?1 \
             AND reason_code IN ('NAMED_GROUP_DIFFERS', 'DETACHED_BY_PERSON', \
             'AUTOMATIC_EDITION_UNDONE'))";

    // -----------------------------------------------------------------
    // Reads.
    // -----------------------------------------------------------------

    /// One album's match (`?1`, provider `?2`).
    pub(super) ALBUM_IDENTITY = "SELECT release_group_mbid, release_mbid, decision_source, \
             row_revision FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2";
    /// One track's match (`?1`, provider `?2`).
    pub(super) TRACK_IDENTITY = "SELECT recording_mbid, release_mbid, release_track_mbid, \
             decision_source, row_revision FROM local_track_external_identities \
             WHERE local_track_id = ?1 AND provider = ?2";
    /// The album's match row (`?1`, provider `?2`), every column an undo
    /// puts back.
    pub(super) ALBUM_ROW = "SELECT release_group_mbid, release_mbid, decision_source, \
             matcher_version, attempt_id, selected_by_user_id, selected_at, row_revision \
             FROM local_album_external_identities WHERE local_album_id = ?1 AND provider = ?2";
    /// The rows of the album's (`?1`) indexed files (provider `?2`).
    pub(super) TRACK_ROWS = "SELECT i.local_track_id, i.recording_mbid, i.release_mbid, \
             i.release_track_mbid, i.medium_position, i.release_track_position, \
             i.decision_source, i.attempt_id, i.selected_at \
             FROM local_track_external_identities i \
             JOIN " + ALBUM_TRACKS + " ON t.id = i.local_track_id \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed' AND i.provider = ?2 \
             ORDER BY i.local_track_id";
    /// One file's row (`?1`, provider `?2`).
    pub(super) TRACK_ROW = "SELECT local_track_id, recording_mbid, release_mbid, \
             release_track_mbid, medium_position, release_track_position, decision_source, \
             attempt_id, selected_at FROM local_track_external_identities \
             WHERE local_track_id = ?1 AND provider = ?2";
    /// The album match's row revision (`?1`, provider `?2`).
    pub(super) IDENTITY_REVISION = "SELECT row_revision FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2";
    /// The album's (`?1`) indexed files.
    pub(super) INDEXED_TRACKS = "SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed' ORDER BY t.id";
    /// The album's (`?1`) indexed files placed on a track of release `?2`
    /// (provider `?3`).
    pub(super) MAPPED_TRACKS = "SELECT t.id FROM " + ALBUM_TRACKS + " \
             JOIN local_track_external_identities i \
             ON i.local_track_id = t.id AND i.provider = ?3 \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed' \
             AND lower(i.release_mbid) = lower(?2) \
             AND trim(COALESCE(i.release_track_mbid, '')) <> '' ORDER BY t.id";
    /// The album's (`?1`) files whose match by hand stands, with the
    /// release track each holds (provider `?2`). The row the hand match
    /// wrote is `manual`, so only such a row stands for it, and only on
    /// the album's current release.
    pub(super) HAND_MATCHES_STANDING = "SELECT h.local_track_id, i.release_track_mbid \
             FROM library_track_hand_matches h \
             JOIN " + ALBUM_TRACKS + " ON t.id = h.local_track_id \
             JOIN local_track_external_identities i \
             ON i.local_track_id = h.local_track_id AND i.provider = ?2 \
             JOIN local_album_external_identities a \
             ON a.local_album_id = ?1 AND a.provider = ?2 \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed' \
             AND i.decision_source = 'manual' AND lower(i.release_mbid) = lower(h.release_mbid) \
             AND lower(h.release_mbid) = lower(a.release_mbid) \
             AND lower(i.release_track_mbid) = lower(h.release_track_mbid) \
             ORDER BY h.local_track_id";
    /// The revisions an automatic-edition undo of the album (`?1`,
    /// provider `?2`) is still live at: only for the row the automatic
    /// seal wrote.
    pub(super) LIVE_AUTOMATIC_UNDO = "SELECT u.expected_post_album_revision, \
             u.expected_post_identity_revision FROM library_automatic_edition_undo u \
             JOIN local_albums a ON a.id = u.local_album_id \
             JOIN local_album_external_identities i \
             ON i.local_album_id = u.local_album_id AND i.provider = ?2 \
             WHERE u.local_album_id = ?1 AND u.consumed_at IS NULL \
             AND i.decision_source = 'automatic' \
             AND i.row_revision = u.expected_post_identity_revision \
             AND a.row_revision = u.expected_post_album_revision";
    /// Whether the album's (`?1`, provider `?2`) choice undo still answers
    /// to its identity.
    pub(super) UNDO_AVAILABLE = "SELECT EXISTS(SELECT 1 FROM library_edition_choice_undo u \
             LEFT JOIN local_album_external_identities i \
             ON i.local_album_id = u.local_album_id AND i.provider = ?2 \
             WHERE u.local_album_id = ?1 \
             AND COALESCE(i.row_revision, 0) = u.expected_identity_revision)";
    /// The newest stored release document (provider `?1`, kind `?2`, id
    /// `?3`, input hash `?4`) fetched at or after `?5`.
    pub(super) STORED_RELEASE = "SELECT canonical_payload_json \
             FROM library_management_metadata_snapshots \
             WHERE provider = ?1 AND entity_kind = ?2 AND entity_id = ?3 \
             AND input_hash = ?4 AND fetched_at >= ?5 ORDER BY fetched_at DESC LIMIT 1";

    // -----------------------------------------------------------------
    // The undo snapshot and the choice undo.
    // -----------------------------------------------------------------

    pub(super) MATCH_STATE_ROW = "SELECT state, reason_code, release_mbid, candidates_json, \
             updated_at FROM library_album_match_state WHERE local_album_id = ?1";
    pub(super) EXCLUSION_ROW = "SELECT reason, excluded_by_user_id, excluded_at, row_revision \
             FROM library_management_exclusions WHERE local_album_id = ?1";
    pub(super) CUSTOM_ACTIVE =
        "SELECT manifest_id FROM library_custom_edition_active WHERE local_album_id = ?1";
    pub(super) HAS_CUSTOM = "SELECT EXISTS(SELECT 1 FROM library_custom_edition_active \
             WHERE local_album_id = ?1)";
    pub(super) REMAP_ROW = "SELECT release_mbid, chosen_by_user_id, origin, queued_at \
             FROM library_edition_remap_queue WHERE local_album_id = ?1";
    /// Keep the album's one choice undo (id `?1`, album `?2`, audit row
    /// `?3`, prior album row `?4`, tracks `?5`, match state `?6`, keyed to
    /// identity revision `?7`, at `?8`, hold `?9`).
    pub(super) KEEP_CHOICE_UNDO = "INSERT INTO library_edition_choice_undo (id, \
             local_album_id, action_id, prior_identity_json, prior_tracks_json, \
             prior_match_state_json, expected_identity_revision, created_at, prior_hold_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
             ON CONFLICT (local_album_id) DO UPDATE SET id = excluded.id, \
             action_id = excluded.action_id, prior_identity_json = excluded.prior_identity_json, \
             prior_tracks_json = excluded.prior_tracks_json, \
             prior_match_state_json = excluded.prior_match_state_json, \
             expected_identity_revision = excluded.expected_identity_revision, \
             created_at = excluded.created_at, prior_hold_json = excluded.prior_hold_json";
    /// A choice undo carried through the identification its change queued.
    /// A record without the mark is not carried.
    pub(super) fragment CARRIED =
        "COALESCE(json_extract(prior_hold_json, '$.carried'), 0) = 1";
    /// Key the album's (`?1`) carried undo still at revision `?2` to `?3`
    /// and clear its mark.
    pub(super) CARRY_CHOICE_UNDO = "UPDATE library_edition_choice_undo \
             SET expected_identity_revision = ?3, \
             prior_hold_json = json_set(prior_hold_json, '$.carried', json('false')) \
             WHERE local_album_id = ?1 AND expected_identity_revision = ?2 AND " + CARRIED;
    /// Key the album's (`?1`) carried undo still at revision `?2` to `?3`,
    /// keeping its mark.
    pub(super) KEEP_CARRIED_CHOICE_UNDO = "UPDATE library_edition_choice_undo \
             SET expected_identity_revision = ?3 \
             WHERE local_album_id = ?1 AND expected_identity_revision = ?2 AND " + CARRIED;
    /// Forget the album's (`?1`) choice undo unless it is carried and at
    /// revision `?2`.
    pub(super) FORGET_UNCARRIED_CHOICE_UNDO = "DELETE FROM library_edition_choice_undo \
             WHERE local_album_id = ?1 AND NOT (expected_identity_revision = ?2 AND " + CARRIED
             + ")";
    pub(super) CHOICE_UNDO = "SELECT id, prior_identity_json, prior_tracks_json, \
             prior_match_state_json, expected_identity_revision, prior_hold_json \
             FROM library_edition_choice_undo WHERE local_album_id = ?1";
    /// The album's (`?1`) choice undo at revision `?2` that an automatic
    /// acceptance kept for itself.
    pub(super) CHOICE_UNDO_AT = "SELECT u.id, u.prior_match_state_json \
             FROM library_edition_choice_undo u \
             JOIN library_catalog_actions a ON a.id = u.action_id \
             WHERE u.local_album_id = ?1 AND u.expected_identity_revision = ?2 \
             AND a.action_kind = 'automatic_exact_edition'";
    /// Mark the album's (`?1`) choice undo at revision `?2` carried.
    pub(super) MARK_CARRIED = "UPDATE library_edition_choice_undo \
             SET prior_hold_json = json_set(COALESCE(prior_hold_json, '{}'), '$.carried', \
             json('true')) WHERE local_album_id = ?1 AND expected_identity_revision = ?2";
    pub(super) CONSUME_CHOICE_UNDO = "DELETE FROM library_edition_choice_undo WHERE id = ?1";
    pub(super) DELETE_EXCLUSION =
        "DELETE FROM library_management_exclusions WHERE local_album_id = ?1";
    /// Put back the album's (`?1`) "leave unmanaged" (reason `?2`, by `?3`
    /// or else the one undoing, `?5`, at `?4`), with no name when neither is
    /// an account. `WHERE true` is what lets SQLite parse the upsert.
    pub(super) RESTORE_EXCLUSION = "INSERT INTO library_management_exclusions (local_album_id, \
             reason, excluded_by_user_id, excluded_at, row_revision) \
             SELECT ?1, ?2, chooser, ?4, 1 FROM (SELECT COALESCE( \
             (SELECT id FROM auth_users WHERE id = ?3), \
             (SELECT id FROM auth_users WHERE id = ?5)) AS chooser) WHERE true \
             ON CONFLICT (local_album_id) DO UPDATE SET reason = excluded.reason, \
             excluded_by_user_id = excluded.excluded_by_user_id, \
             excluded_at = excluded.excluded_at, row_revision = row_revision + 1";
    pub(super) DROP_CUSTOM =
        "DELETE FROM library_custom_edition_active WHERE local_album_id = ?1";
    /// Make manifest `?2` the album's (`?1`) custom edition again, at `?3`,
    /// unless the manifest is gone.
    pub(super) RESTORE_CUSTOM = "INSERT INTO library_custom_edition_active (local_album_id, \
             manifest_id, activated_at, row_revision) SELECT ?1, id, ?3, 1 \
             FROM library_custom_edition_manifests WHERE id = ?2 AND local_album_id = ?1 \
             ON CONFLICT (local_album_id) DO UPDATE SET manifest_id = excluded.manifest_id, \
             activated_at = excluded.activated_at, row_revision = row_revision + 1";
    /// Put back the album's (`?1`) queued placement (release `?2`, chosen
    /// by `?3`, queued at `?4`, origin `?5`), to run at once.
    pub(super) RESTORE_REMAP = "INSERT INTO library_edition_remap_queue (local_album_id, \
             release_mbid, chosen_by_user_id, queued_at, origin) \
             VALUES (?1, ?2, (SELECT id FROM auth_users WHERE id = ?3), ?4, ?5) \
             ON CONFLICT (local_album_id) DO UPDATE SET release_mbid = excluded.release_mbid, \
             chosen_by_user_id = excluded.chosen_by_user_id, queued_at = excluded.queued_at, \
             attempts = 0, not_before_at = 0, last_code = NULL, origin = excluded.origin";
    pub(super) PUT_MATCH_STATE = "INSERT INTO library_album_match_state (local_album_id, \
             state, reason_code, release_mbid, candidates_json, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
    /// Write a snapshot track row back (`?1` .. `?10`); an existing row
    /// takes the next revision, and a pruned attempt restores as none.
    pub(super) RESTORE_TRACK_ROW = "INSERT INTO local_track_external_identities \
             (local_track_id, provider, recording_mbid, release_mbid, release_track_mbid, \
             medium_position, release_track_position, decision_source, attempt_id, \
             selected_at, row_revision) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, \
             (SELECT id FROM library_identification_attempts WHERE id = ?9), ?10, 1) \
             ON CONFLICT (local_track_id, provider) DO UPDATE SET \
             recording_mbid = excluded.recording_mbid, release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid, \
             medium_position = excluded.medium_position, \
             release_track_position = excluded.release_track_position, \
             decision_source = excluded.decision_source, attempt_id = excluded.attempt_id, \
             selected_at = excluded.selected_at, row_revision = row_revision + 1";
    pub(super) DELETE_TRACK_ROW = "DELETE FROM local_track_external_identities \
             WHERE local_track_id = ?1 AND provider = ?2";
    /// Write a snapshot album row back (`?1` .. `?9`).
    pub(super) RESTORE_ALBUM_ROW = "INSERT INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, release_mbid, decision_source, \
             matcher_version, attempt_id, selected_by_user_id, selected_at, row_revision) \
             VALUES (?1, ?9, ?2, ?3, ?4, ?5, \
             (SELECT id FROM library_identification_attempts WHERE id = ?6), \
             (SELECT id FROM auth_users WHERE id = ?7), ?8, " + NEXT_REVISION + ") \
             ON CONFLICT (local_album_id, provider) DO UPDATE SET \
             release_group_mbid = excluded.release_group_mbid, \
             release_mbid = excluded.release_mbid, \
             decision_source = excluded.decision_source, \
             matcher_version = excluded.matcher_version, attempt_id = excluded.attempt_id, \
             selected_by_user_id = excluded.selected_by_user_id, \
             selected_at = excluded.selected_at, row_revision = row_revision + 1";

    // -----------------------------------------------------------------
    // The automatic-edition undo.
    // -----------------------------------------------------------------

    pub(super) AUTOMATIC_UNDO = "SELECT id, prior_identity_json, prior_track_identities_json, \
             expected_post_album_revision, expected_post_identity_revision \
             FROM library_automatic_edition_undo \
             WHERE local_album_id = ?1 AND consumed_at IS NULL";
    pub(super) ALBUM_REVISION = "SELECT row_revision FROM local_albums WHERE id = ?1";
    /// Put the prior album row back over the automatic one (`?1` .. `?9`).
    pub(super) PUT_BACK_ALBUM_ROW = "UPDATE local_album_external_identities \
             SET release_group_mbid = ?2, release_mbid = ?3, decision_source = ?4, \
             matcher_version = ?5, \
             attempt_id = (SELECT id FROM library_identification_attempts WHERE id = ?6), \
             selected_by_user_id = (SELECT id FROM auth_users WHERE id = ?7), \
             selected_at = ?8, row_revision = row_revision + 1 \
             WHERE local_album_id = ?1 AND provider = ?9";
    pub(super) CONSUME_AUTOMATIC_UNDO = "UPDATE library_automatic_edition_undo \
             SET consumed_at = ?2, consumed_action_id = ?3 WHERE id = ?1";

    // -----------------------------------------------------------------
    // A person's commands.
    // -----------------------------------------------------------------

    /// Seal the album (`?1`, provider `?2`) as a person's: group `?3`,
    /// release `?4` (or none), chosen by `?5` when an account, at `?6`.
    pub(super) SEAL_PERSONS_ALBUM = "INSERT INTO local_album_external_identities \
             (local_album_id, provider, release_group_mbid, release_mbid, decision_source, \
             selected_by_user_id, selected_at, row_revision) VALUES (?1, ?2, ?3, ?4, 'manual', \
             (SELECT id FROM auth_users WHERE id = ?5), ?6, " + NEXT_REVISION + ") \
             ON CONFLICT (local_album_id, provider) DO UPDATE SET \
             release_group_mbid = excluded.release_group_mbid, \
             release_mbid = excluded.release_mbid, decision_source = 'manual', \
             selected_by_user_id = excluded.selected_by_user_id, \
             selected_at = excluded.selected_at, row_revision = row_revision + 1";
    /// Place a file (`?1`) the album (`?9`) holds on its release track as
    /// the person's (provider `?2`, recording `?3`, release `?4`, release
    /// track `?5`, disc `?6`, position `?7`, at `?8`).
    pub(super) PLACE_CHOSEN_TRACK = "INSERT INTO local_track_external_identities \
             (local_track_id, provider, recording_mbid, release_mbid, release_track_mbid, \
             medium_position, release_track_position, decision_source, selected_at, \
             row_revision) \
             SELECT t.id, ?2, ?3, ?4, ?5, ?6, ?7, 'manual', ?8, 1 FROM local_tracks t \
             WHERE t.id = ?1 AND t.local_album_id = ?9 AND t.availability = 'indexed' \
             ON CONFLICT (local_track_id, provider) DO UPDATE SET \
             recording_mbid = excluded.recording_mbid, release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid, \
             medium_position = excluded.medium_position, \
             release_track_position = excluded.release_track_position, \
             decision_source = excluded.decision_source, selected_at = excluded.selected_at, \
             row_revision = row_revision + 1";
    /// Take a file (`?1`) the album (`?4`) holds off any release track, as
    /// the person's, at `?2` (provider `?3`).
    pub(super) UNPLACE_CHOSEN_TRACK = "UPDATE local_track_external_identities \
             SET release_mbid = NULL, release_track_mbid = NULL, medium_position = NULL, \
             release_track_position = NULL, decision_source = 'manual', selected_at = ?2, \
             row_revision = row_revision + 1 WHERE local_track_id = ?1 AND provider = ?3 \
             AND local_track_id IN (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?4 AND t.availability = 'indexed')";
    /// Take every indexed file of the album (`?1`) off its release track
    /// as the person's, at `?2` (provider `?3`).
    pub(super) UNPLACE_ALBUM_TRACKS = "UPDATE local_track_external_identities \
             SET release_mbid = NULL, release_track_mbid = NULL, medium_position = NULL, \
             release_track_position = NULL, decision_source = 'manual', selected_at = ?2, \
             row_revision = row_revision + 1 WHERE provider = ?3 AND local_track_id IN \
             (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed')";
    /// Make the album's (`?1`) revisable match the person's (`?2`), at
    /// `?3` (provider `?4`); a v2 choice already is one and stays as it is.
    pub(super) CONFIRM_ALBUM = "UPDATE local_album_external_identities \
             SET decision_source = 'manual', \
             selected_by_user_id = (SELECT id FROM auth_users WHERE id = ?2), selected_at = ?3, \
             row_revision = row_revision + 1 WHERE local_album_id = ?1 AND provider = ?4 \
             AND decision_source IN " + REVISABLE;
    /// Make the revisable rows of the album's (`?1`) indexed files the
    /// person's, at `?2` (provider `?3`).
    pub(super) CONFIRM_TRACKS = "UPDATE local_track_external_identities \
             SET decision_source = 'manual', selected_at = ?2, row_revision = row_revision + 1 \
             WHERE provider = ?3 AND decision_source IN " + REVISABLE + " \
             AND local_track_id IN (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed')";
    /// Hand the album's (`?1`) match back to automatic choice, at `?2`
    /// (provider `?3`).
    pub(super) HAND_BACK_ALBUM = "UPDATE local_album_external_identities \
             SET decision_source = 'automatic', selected_by_user_id = NULL, selected_at = ?2, \
             row_revision = row_revision + 1 WHERE local_album_id = ?1 AND provider = ?3";
    /// Hand the person's rows of the album's (`?1`) indexed files back to
    /// automatic choice, at `?2` (provider `?3`); rows the tags carried
    /// keep their source.
    pub(super) HAND_BACK_TRACKS = "UPDATE local_track_external_identities \
             SET decision_source = 'automatic', selected_at = ?2, row_revision = row_revision + 1 \
             WHERE provider = ?3 AND decision_source IN " + PERSONS + " \
             AND local_track_id IN (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed')";
    /// The album (`?1`) keeps its release group as the person's (`?2`),
    /// at `?3`, and loses its exact release (provider `?4`).
    pub(super) LEAVE_ALBUM_UNMANAGED = "UPDATE local_album_external_identities \
             SET release_mbid = NULL, decision_source = 'manual', selected_by_user_id = ?2, \
             selected_at = ?3, row_revision = row_revision + 1 \
             WHERE local_album_id = ?1 AND provider = ?4";
    /// Keep the album (`?1`) out of Library Management, by `?2` at `?3`.
    pub(super) EXCLUDE_ALBUM = "INSERT INTO library_management_exclusions (local_album_id, \
             reason, excluded_by_user_id, excluded_at, row_revision) \
             VALUES (?1, 'administrator_choice', ?2, ?3, 1) \
             ON CONFLICT (local_album_id) DO UPDATE SET reason = excluded.reason, \
             excluded_by_user_id = excluded.excluded_by_user_id, \
             excluded_at = excluded.excluded_at, row_revision = row_revision + 1";
    /// Delete the rows of the album's (`?1`) indexed files (provider `?2`).
    pub(super) DELETE_ALBUM_TRACK_ROWS = "DELETE FROM local_track_external_identities \
             WHERE provider = ?2 AND local_track_id IN \
             (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed')";
    /// Mark the album (`?1`) unmatched with reason `?2`, at `?3`.
    pub(super) MARK_UNMATCHED = "INSERT INTO library_album_match_state (local_album_id, state, \
             reason_code, release_mbid, candidates_json, updated_at) \
             VALUES (?1, 'unmatched', ?2, NULL, '[]', ?3) \
             ON CONFLICT (local_album_id) DO UPDATE SET state = 'unmatched', \
             reason_code = excluded.reason_code, release_mbid = NULL, candidates_json = '[]', \
             updated_at = excluded.updated_at";
    /// Mark the album (`?1`) unmatched with reason `?2`, at `?3`, keeping
    /// the candidates of a flag it carries already.
    pub(super) MARK_UNMATCHED_KEEPING_CANDIDATES = "INSERT INTO library_album_match_state \
             (local_album_id, state, reason_code, release_mbid, candidates_json, updated_at) \
             VALUES (?1, 'unmatched', ?2, NULL, '[]', ?3) \
             ON CONFLICT (local_album_id) DO UPDATE SET state = 'unmatched', \
             reason_code = excluded.reason_code, release_mbid = NULL, \
             updated_at = excluded.updated_at";
    /// Clear the album's (`?1`) match flag when its reason is `?2`.
    pub(super) CLEAR_FLAG_WITH_REASON = "DELETE FROM library_album_match_state \
             WHERE local_album_id = ?1 AND reason_code = ?2";
    /// Clear the album's (`?1`) flag left by a chosen edition's placement
    /// that failed (`CHOSEN_EDITION_*`).
    pub(super) CLEAR_CHOSEN_FLAG = "DELETE FROM library_album_match_state \
             WHERE local_album_id = ?1 AND reason_code LIKE 'CHOSEN\\_EDITION\\_%' ESCAPE '\\'";
    /// Keep what a match by hand of file `?1` (release `?2`, release track
    /// `?3`, prior row `?4`, by `?5`, at `?6` ms) needs for its undo.
    pub(super) KEEP_HAND_MATCH = "INSERT INTO library_track_hand_matches (local_track_id, \
             release_mbid, release_track_mbid, prior_identity_json, matched_by_user_id, \
             matched_at) VALUES (?1, ?2, ?3, ?4, (SELECT id FROM auth_users WHERE id = ?5), ?6) \
             ON CONFLICT (local_track_id) DO UPDATE SET release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid, \
             prior_identity_json = excluded.prior_identity_json, \
             matched_by_user_id = excluded.matched_by_user_id, matched_at = excluded.matched_at";
    pub(super) FORGET_HAND_MATCH =
        "DELETE FROM library_track_hand_matches WHERE local_track_id = ?1";
    /// Forget the matches by hand of the album's (`?1`) indexed files.
    pub(super) FORGET_ALBUM_HAND_MATCHES = "DELETE FROM library_track_hand_matches \
             WHERE local_track_id IN (SELECT t.id FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed')";
    /// The matches by hand of the album's (`?1`) indexed files, every
    /// column an undo puts back.
    pub(super) ALBUM_HAND_MATCHES = "SELECT h.local_track_id, h.release_mbid, \
             h.release_track_mbid, h.prior_identity_json, h.matched_by_user_id, h.matched_at \
             FROM library_track_hand_matches h JOIN " + ALBUM_TRACKS + " \
             ON t.id = h.local_track_id \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed' \
             ORDER BY h.local_track_id";
    /// Write one track row (`?1` .. `?9`); an existing row takes the next
    /// revision, never an automatic or embedded row over a person's.
    pub(super) UPSERT_TRACK = "INSERT INTO local_track_external_identities (local_track_id, \
             provider, recording_mbid, release_mbid, release_track_mbid, medium_position, \
             release_track_position, decision_source, selected_at, row_revision) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1) \
             ON CONFLICT (local_track_id, provider) DO UPDATE SET \
             recording_mbid = excluded.recording_mbid, release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid, \
             medium_position = excluded.medium_position, \
             release_track_position = excluded.release_track_position, \
             decision_source = excluded.decision_source, selected_at = excluded.selected_at, \
             row_revision = row_revision + 1 " + KEEPS_PERSONS_TRACK;

    // -----------------------------------------------------------------
    // Custom editions.
    // -----------------------------------------------------------------

    /// The album (`?1`) as a manifest freezes it, with its artist's match
    /// when a person chose it (provider `?2`).
    pub(super) CUSTOM_ALBUM_FACTS = "SELECT a.title, \
             COALESCE(a.album_artist_name, '') AS album_artist_name, \
             i.provider_artist_id, a.album_artist_sort_name, a.year, a.original_release_date, \
             a.primary_genre, a.is_compilation, a.row_revision FROM local_albums a \
             LEFT JOIN local_artist_external_identities i \
             ON i.local_artist_id = a.album_artist_id AND i.provider = ?2 \
             AND i.decision_source IN " + PERSONS + " WHERE a.id = ?1";
    pub(super) TRACK_RECORDING = "SELECT recording_mbid FROM local_track_external_identities \
             WHERE local_track_id = ?1 AND provider = ?2";
    pub(super) TRACK_RECORDING_REVISION = "SELECT recording_mbid, row_revision \
             FROM local_track_external_identities WHERE local_track_id = ?1 AND provider = ?2";
    pub(super) NEXT_MANIFEST_VERSION = "SELECT COALESCE(MAX(version), 0) + 1 \
             FROM library_custom_edition_manifests WHERE local_album_id = ?1";
    pub(super) MANIFEST_TRACKS = "SELECT id, row_revision, stat_revision, \
             COALESCE(tag_revision, '') AS tag_revision, title, \
             COALESCE(artist_name, '') AS artist_name, album_title, \
             disc_number, track_number, embedded_artist_mbid, file_format, duration_seconds, \
             album_artist_name, year, genre, title_sort, artist_sort, album_sort, \
             album_artist_sort, disc_subtitle, is_compilation \
             FROM local_tracks WHERE local_album_id = ?1 AND availability = 'indexed'";
    pub(super) INSERT_MANIFEST = "INSERT INTO library_custom_edition_manifests (id, \
             local_album_id, version, release_group_mbid, album_title, album_artist_name, \
             artist_mbid, album_metadata_json, source_album_revision, source_identity_revision, \
             input_revision, content_hash, selected_candidate_key, sealed_by_user_id, sealed_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)";
    pub(super) INSERT_MANIFEST_TRACK = "INSERT INTO library_custom_edition_tracks (manifest_id, \
             ordinal, local_track_id, source_track_revision, source_identity_revision, \
             stat_revision, tag_revision, title, artist_name, album_title, album_artist_name, \
             disc_number, track_number, recording_mbid, artist_mbid, album_artist_mbid, \
             metadata_json, file_format, duration_seconds) VALUES \
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)";
    pub(super) ACTIVATE_CUSTOM = "INSERT INTO library_custom_edition_active (local_album_id, \
             manifest_id, activated_at, row_revision) VALUES (?1, ?2, ?3, 1) \
             ON CONFLICT (local_album_id) DO UPDATE SET manifest_id = excluded.manifest_id, \
             activated_at = excluded.activated_at, row_revision = row_revision + 1";

    // -----------------------------------------------------------------
    // Editions waiting for their files to be placed.
    // -----------------------------------------------------------------

    pub(super) NEXT_REMAP = "SELECT local_album_id, release_mbid, chosen_by_user_id, attempts, \
             origin FROM library_edition_remap_queue WHERE not_before_at <= ?1 \
             ORDER BY queued_at, local_album_id LIMIT 1";
    pub(super) REMAP_ASK = "SELECT release_mbid, origin FROM library_edition_remap_queue \
             WHERE local_album_id = ?1";
    /// Whether the album's (`?1`, provider `?2`) match is a person's and
    /// names release `?3`.
    pub(super) REMAP_HOLDS = "SELECT EXISTS(SELECT 1 FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2 AND decision_source IN " + PERSONS
             + " AND lower(release_mbid) = lower(?3))";
    pub(super) RETRY_REMAP = "UPDATE library_edition_remap_queue SET attempts = attempts + 1, \
             not_before_at = ?2, last_code = ?3 WHERE local_album_id = ?1";
    /// Hand the remap's own sealed row (`?1`, release `?4`, provider `?3`)
    /// back to automatic choice at `?2`. Only a `manual` row on that release
    /// goes back. Only a release-group pin's remap gives up; v2 pins land
    /// as `manual` too, but are queued "place only", which never does.
    pub(super) GIVE_UP_ALBUM = "UPDATE local_album_external_identities \
             SET decision_source = 'automatic', selected_by_user_id = NULL, selected_at = ?2, \
             row_revision = row_revision + 1 WHERE local_album_id = ?1 AND provider = ?3 \
             AND decision_source = 'manual' AND lower(release_mbid) = lower(?4)";
    /// The given-up choice's own unplaced rows of the album (`?1`) go back
    /// to automatic choice at `?2` (provider `?3`).
    pub(super) GIVE_UP_TRACKS = "UPDATE local_track_external_identities \
             SET decision_source = 'automatic', selected_at = ?2, row_revision = row_revision + 1 \
             WHERE provider = ?3 AND decision_source = 'manual' AND release_mbid IS NULL \
             AND local_track_id IN (SELECT id FROM local_tracks WHERE local_album_id = ?1)";
    pub(super) KEEP_UNPLACEABLE = "INSERT INTO library_album_match_state (local_album_id, \
             state, reason_code, release_mbid, candidates_json, updated_at) \
             VALUES (?1, 'unmatched', ?2, ?3, '[]', ?4) \
             ON CONFLICT (local_album_id) DO UPDATE SET state = excluded.state, \
             reason_code = excluded.reason_code, release_mbid = excluded.release_mbid, \
             updated_at = excluded.updated_at";
    /// Flag the album (`?1`) unmatched with reason `?2` on release `?3`, at
    /// `?4`, unless it carries a flag already.
    pub(super) FLAG_UNPLACEABLE = "INSERT INTO library_album_match_state (local_album_id, \
             state, reason_code, release_mbid, candidates_json, updated_at) \
             VALUES (?1, 'unmatched', ?2, ?3, '[]', ?4) \
             ON CONFLICT (local_album_id) DO NOTHING";
    pub(super) QUEUE_REMAP = "INSERT INTO library_edition_remap_queue (local_album_id, \
             release_mbid, chosen_by_user_id, queued_at, origin) \
             VALUES (?1, lower(?2), (SELECT id FROM auth_users WHERE id = ?3), ?4, ?5) \
             ON CONFLICT (local_album_id) DO UPDATE SET release_mbid = excluded.release_mbid, \
             chosen_by_user_id = excluded.chosen_by_user_id, queued_at = excluded.queued_at, \
             attempts = 0, not_before_at = 0, last_code = NULL, origin = excluded.origin";
    /// The release a person's match of the album (`?1`, provider `?2`)
    /// names, while no custom edition is active on it.
    pub(super) PLACEMENT_RELEASE = "SELECT lower(release_mbid) \
             FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2 AND decision_source IN " + PERSONS
             + " AND trim(release_mbid) <> '' \
             AND NOT EXISTS (SELECT 1 FROM library_custom_edition_active c \
             WHERE c.local_album_id = ?1)";
    /// Whether an indexed file of the album (`?1`) is not placed on release
    /// `?3` (provider `?2`).
    pub(super) HAS_UNPLACED_FILE = "SELECT EXISTS(SELECT 1 FROM " + ALBUM_TRACKS + " \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed' AND NOT EXISTS \
             (SELECT 1 FROM local_track_external_identities i WHERE i.local_track_id = t.id \
             AND i.provider = ?2 AND lower(trim(i.release_mbid)) = lower(trim(?3)) \
             AND i.release_track_mbid IS NOT NULL))";
    pub(super) QUEUE_PLACEMENT = "INSERT INTO library_edition_remap_queue (local_album_id, \
             release_mbid, chosen_by_user_id, queued_at, origin) VALUES (?1, ?2, NULL, ?3, ?4) \
             ON CONFLICT (local_album_id) DO NOTHING";
    pub(super) ALBUM_RELEASE = "SELECT release_mbid FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2";
    /// The album's (`?1`) indexed files already on release `?3` (provider
    /// `?2`), with the release track each holds.
    pub(super) HELD_ON_RELEASE = "SELECT t.id, i.release_track_mbid FROM " + ALBUM_TRACKS + " \
             JOIN local_track_external_identities i \
             ON i.local_track_id = t.id AND i.provider = ?2 \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed' \
             AND lower(i.release_mbid) = lower(?3) AND i.release_track_mbid IS NOT NULL";

    // -----------------------------------------------------------------
    // Two rows of one album: a scan's follow and a merge.
    // -----------------------------------------------------------------

    /// The album's (`?1`, provider `?2`) match as settling two rows reads
    /// it: group and release folded, and who decided it.
    pub(super) MATCH_OF = "SELECT lower(release_group_mbid), \
             lower(NULLIF(trim(release_mbid), '')), decision_source \
             FROM local_album_external_identities WHERE local_album_id = ?1 AND provider = ?2";
    /// The album (`?1`) carries the flag a person's decline left.
    pub(super) DECLINED = "SELECT " + (declined_flag!("?1"));
    pub(super) MANAGEMENT_QUEUED = "SELECT EXISTS(SELECT 1 \
             FROM library_management_automatic_queue WHERE local_album_id = ?1)";
    /// Move the reviews a person closed on `?1` to `?2`.
    pub(super) MOVE_CLOSED_REVIEWS = "UPDATE library_identify_reviews SET local_album_id = ?2 \
             WHERE local_album_id = ?1 AND state <> 'pending'";
    pub(super) DROP_REVIEWS = "DELETE FROM library_identify_reviews WHERE local_album_id = ?1";
    pub(super) DROP_PENDING_REVIEWS = "DELETE FROM library_identify_reviews \
             WHERE local_album_id = ?1 AND state = 'pending'";
    /// Close the album's (`?1`) waiting reviews as dismissed by nobody, at
    /// `?2` ms.
    pub(super) DISMISS_PENDING_REVIEWS = "UPDATE library_identify_reviews \
             SET state = 'dismissed', resolved_by_user_id = NULL, updated_at = ?2 \
             WHERE local_album_id = ?1 AND state = 'pending'";
    pub(super) REMAP_TO_CARRY = "SELECT release_mbid, chosen_by_user_id, origin \
             FROM library_edition_remap_queue WHERE local_album_id = ?1";
    /// The highest match revision either album (`?1`, `?2`) holds.
    pub(super) SHARED_REVISION = "SELECT COALESCE(MAX(row_revision), 0) \
             FROM local_album_external_identities WHERE local_album_id IN (?1, ?2)";
    /// Delete the album's (`?1`) match rows of every provider.
    pub(super) DELETE_ALBUM_ROWS = "DELETE FROM local_album_external_identities \
             WHERE local_album_id = ?1";
    /// Put the match of `?1` on `?2` at the next revision.
    pub(super) CARRY_ALBUM_ROW = "UPDATE local_album_external_identities \
             SET local_album_id = ?2, row_revision = " + NEXT_REVISION + " \
             WHERE local_album_id = ?1";
    pub(super) MOVE_MATCH_STATE = "UPDATE library_album_match_state SET local_album_id = ?2 \
             WHERE local_album_id = ?1";
    /// Put the match state of `?1` on `?2` as well, in place of what `?2`
    /// had.
    pub(super) COPY_MATCH_STATE = "INSERT INTO library_album_match_state (local_album_id, \
             state, reason_code, release_mbid, candidates_json, updated_at) \
             SELECT ?2, state, reason_code, release_mbid, candidates_json, updated_at \
             FROM library_album_match_state WHERE local_album_id = ?1 \
             ON CONFLICT (local_album_id) DO UPDATE SET state = excluded.state, \
             reason_code = excluded.reason_code, release_mbid = excluded.release_mbid, \
             candidates_json = excluded.candidates_json, updated_at = excluded.updated_at";
    pub(super) SET_REMAP_ORIGIN = "UPDATE library_edition_remap_queue SET origin = ?2 \
             WHERE local_album_id = ?1";

    // -----------------------------------------------------------------
    // Corrections, repairs and imports.
    // -----------------------------------------------------------------

    /// Move the edition of `?1` (provider `?3`) onto `?2`, at the next
    /// revision.
    pub(super) MOVE_EDITION_ROW = "UPDATE local_album_external_identities \
             SET local_album_id = ?2, row_revision = " + NEXT_REVISION + " \
             WHERE local_album_id = ?1 AND provider = ?3";
    /// Drop the match state of `?2` when `?1` has one to move onto it.
    pub(super) MAKE_ROOM_FOR_MATCH_STATE = "DELETE FROM library_album_match_state \
             WHERE local_album_id = ?2 AND EXISTS (SELECT 1 FROM library_album_match_state \
             WHERE local_album_id = ?1)";
    /// Drop the queued placement of `?2` when `?1` has one to move onto it.
    pub(super) MAKE_ROOM_FOR_REMAP = "DELETE FROM library_edition_remap_queue \
             WHERE local_album_id = ?2 AND EXISTS (SELECT 1 FROM library_edition_remap_queue \
             WHERE local_album_id = ?1)";
    pub(super) MOVE_REMAP = "UPDATE library_edition_remap_queue SET local_album_id = ?2 \
             WHERE local_album_id = ?1";
    /// Take file `?3` off a release track unless that track is on release
    /// `?2` (none: off any release; provider `?1`).
    pub(super) SETTLE_TRACK = "DELETE FROM local_track_external_identities \
             WHERE provider = ?1 AND release_mbid IS NOT NULL \
             AND (?2 IS NULL OR lower(release_mbid) <> lower(?2)) AND local_track_id = ?3";
    /// Who decided the album's (`?1`, provider `?3`) match when it names
    /// release `?2`.
    pub(super) SOURCE_NAMING_RELEASE = "SELECT decision_source \
             FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?3 AND release_mbid = ?2";
    /// A person's link of the album (`?1`, provider `?2`, group `?3`,
    /// release `?4`, matcher `?5`, attempt `?6`, by `?7`, at `?8`).
    pub(super) LINK_ALBUM = "INSERT INTO local_album_external_identities (local_album_id, \
             provider, release_group_mbid, release_mbid, decision_source, matcher_version, \
             attempt_id, selected_by_user_id, selected_at, row_revision) \
             VALUES (?1, ?2, ?3, ?4, 'manual', ?5, ?6, ?7, ?8, " + NEXT_REVISION + ")";
    /// A person's link of file `?1` of album `?10` on its release track
    /// (provider `?2`, recording `?3`, release `?4`, release track `?5`,
    /// disc `?6`, position `?7`, attempt `?8`, at `?9`).
    pub(super) LINK_TRACK = "INSERT INTO local_track_external_identities (local_track_id, \
             provider, recording_mbid, release_mbid, release_track_mbid, medium_position, \
             release_track_position, decision_source, attempt_id, selected_at) \
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, 'manual', ?8, ?9 \
             WHERE EXISTS (SELECT 1 FROM local_tracks WHERE id = ?1 AND local_album_id = ?10) \
             ON CONFLICT (local_track_id, provider) DO UPDATE SET \
             recording_mbid = excluded.recording_mbid, release_mbid = excluded.release_mbid, \
             release_track_mbid = excluded.release_track_mbid, \
             medium_position = excluded.medium_position, \
             release_track_position = excluded.release_track_position, \
             decision_source = excluded.decision_source, attempt_id = excluded.attempt_id, \
             selected_at = excluded.selected_at, \
             row_revision = local_track_external_identities.row_revision + 1";

    // -----------------------------------------------------------------
    // Folding a split v2 album, and its undo.
    // -----------------------------------------------------------------

    /// Delete file `?1`'s v2 choice (provider `?2`).
    pub(super) DROP_LEGACY_TRACK_ROW = "DELETE FROM local_track_external_identities \
             WHERE local_track_id = ?1 AND provider = ?2 AND decision_source = 'legacy_import'";
    pub(super) GROUPING_LOCKED = "SELECT grouping_locked FROM local_albums WHERE id = ?1";
    /// The audit row `?1` of a fold (reason `?2`) and the album it kept.
    pub(super) FOLD_ACTION = "SELECT before_json, local_album_id FROM library_catalog_actions \
             WHERE id = ?1 AND reason_code = ?2";
    /// Whether album `?1` is retired into `?2`.
    pub(super) RETIRED_INTO = "SELECT EXISTS(SELECT 1 FROM local_albums \
             WHERE id = ?1 AND retired_into_album_id = ?2)";
    /// Whether file `?1` is still an indexed file of album `?2`.
    pub(super) INDEXED_ON = "SELECT EXISTS(SELECT 1 FROM local_tracks \
             WHERE id = ?1 AND local_album_id = ?2 AND availability = 'indexed')";
    /// Bring the album `?1` back from retirement (grouping lock `?2`, at
    /// `?3`).
    pub(super) UNRETIRE_ALBUM = "UPDATE local_albums SET retired_into_album_id = NULL, \
             grouping_locked = ?2, updated_at = ?3, row_revision = row_revision + 1 \
             WHERE id = ?1";
    /// Move file `?2` back onto album `?1`.
    pub(super) MOVE_TRACK_TO = "UPDATE local_tracks SET local_album_id = ?1, \
             row_revision = row_revision + 1 WHERE id = ?2";
    pub(super) TOUCH_ALBUM = "UPDATE local_albums SET updated_at = ?2, \
             row_revision = row_revision + 1 WHERE id = ?1";
    /// The album's (`?1`) takeover mark.
    pub(super) TAKEOVER_ROW = "SELECT cause, noticed_at, handed_back_at \
             FROM library_album_takeovers WHERE local_album_id = ?1";
    /// Put a takeover mark back on the album (`?1`, cause `?2`, noticed at
    /// `?3`, handed back at `?4`), unless it has one.
    pub(super) RESTORE_TAKEOVER = "INSERT INTO library_album_takeovers (local_album_id, \
             cause, noticed_at, handed_back_at) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (local_album_id) DO NOTHING";
    /// Whether file `?1` holds a person's match (provider `?2`), or was
    /// matched by hand.
    pub(super) PERSONS_TRACK = "SELECT EXISTS(SELECT 1 FROM local_track_external_identities \
             WHERE local_track_id = ?1 AND provider = ?2 AND decision_source IN " + PERSONS
             + ") OR EXISTS(SELECT 1 FROM library_track_hand_matches WHERE local_track_id = ?1)";
    /// Whether a fold of album `?1`, or of an album merged into it since,
    /// was undone (audit kind `?2`).
    pub(super) FOLD_UNDONE = "SELECT EXISTS(SELECT 1 FROM library_catalog_actions \
             WHERE action_kind = ?2 AND (local_album_id = ?1 \
             OR local_album_id IN (SELECT alias FROM local_album_aliases \
             WHERE local_album_id = ?1 AND kind = 'merged_album') \
             OR local_album_id IN (SELECT id FROM local_albums \
             WHERE retired_into_album_id = ?1)))";
    /// Forget that album `?1` was merged into `?2`.
    pub(super) DROP_MERGED_ALIAS = "DELETE FROM local_album_aliases \
             WHERE alias = ?1 AND local_album_id = ?2 AND kind = 'merged_album'";

    // -----------------------------------------------------------------
    // Copies of one edition: files that land join the copy, and copies
    // split across folders join at a scan's end.
    // -----------------------------------------------------------------

    /// The live copies on release `?1` (lowered, provider `?2`) new files
    /// may join: accepted, or a person's choice with no custom edition. A
    /// person's choice first, then the oldest.
    pub(super) COPIES_ON_RELEASE = "SELECT b.id AS local_album_id, e.release_mbid \
             FROM local_album_external_identities e \
             JOIN local_albums b ON b.id = e.local_album_id \
             WHERE e.provider = ?2 AND lower(trim(e.release_mbid)) = ?1 AND "
             + (owned_album!("b")) + " \
             AND NOT EXISTS (SELECT 1 FROM library_custom_edition_active c \
             WHERE c.local_album_id = b.id) \
             AND (e.decision_source IN " + PERSONS + " OR NOT " + (match_flagged!("b.id")) + ") \
             ORDER BY e.decision_source NOT IN " + PERSONS + ", b.created_at, b.id";
    /// The release track and recording of each indexed file of the album
    /// (`?1`, provider `?2`), lowered.
    pub(super) COPY_HOLDS = "SELECT lower(trim(i.release_track_mbid)) AS release_track, \
             lower(trim(" + (recording_mbid!("i", "t")) + ")) AS recording \
             FROM " + ALBUM_TRACKS + " \
             LEFT JOIN local_track_external_identities i \
             ON i.local_track_id = t.id AND i.provider = ?2 \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed'";
    /// Releases (lowered) at least two live copies with an accepted match
    /// name (provider `?1`).
    pub(super) SPLIT_RELEASES = "SELECT lower(trim(e.release_mbid)) \
             FROM local_album_external_identities e \
             JOIN local_albums b ON b.id = e.local_album_id \
             WHERE e.provider = ?1 AND " + (owned_album!("b")) + " AND " + (accepted!("e")) + " \
             GROUP BY lower(trim(e.release_mbid)) HAVING COUNT(*) > 1";
    /// The live copies with an accepted match on release `?1` (lowered,
    /// provider `?2`), in the order `copy_of_group!` reads them.
    pub(super) SPLIT_COPIES = "SELECT b.id FROM local_album_external_identities e \
             JOIN local_albums b ON b.id = e.local_album_id \
             WHERE e.provider = ?2 AND lower(trim(e.release_mbid)) = ?1 AND "
             + (owned_album!("b")) + " AND " + (accepted!("e")) + " \
             ORDER BY e.decision_source NOT IN " + PERSONS + ", b.created_at, b.id";
    /// Live copies with an accepted match in release group `?1` (lowered,
    /// provider `?2`) other than album `?3`, in the order `copy_of_group!`
    /// reads them: a person's choice first, then the oldest.
    pub(super) SIBLING_COPIES_FOR_GROUP = "SELECT b.id AS local_album_id, \
             lower(trim(e.release_mbid)) AS release_mbid \
             FROM local_album_external_identities e \
             JOIN local_albums b ON b.id = e.local_album_id \
             WHERE e.provider = ?2 AND lower(e.release_group_mbid) = ?1 AND b.id <> ?3 AND "
             + (owned_album!("b")) + " AND " + (accepted!("e")) + " \
             ORDER BY e.decision_source NOT IN " + PERSONS + ", b.created_at, b.id";
    /// Whether an indexed file of album `?1` and one of album `?2` share a
    /// release track or a recording (provider `?3`).
    pub(super) COPIES_SHARE = "SELECT EXISTS(SELECT 1 FROM local_tracks a \
             JOIN local_tracks b ON b.local_album_id = ?2 AND b.availability = 'indexed' \
             LEFT JOIN local_track_external_identities ia \
             ON ia.local_track_id = a.id AND ia.provider = ?3 \
             LEFT JOIN local_track_external_identities ib \
             ON ib.local_track_id = b.id AND ib.provider = ?3 \
             WHERE a.local_album_id = ?1 AND a.availability = 'indexed' \
             AND (NULLIF(lower(trim(ia.release_track_mbid)), '') \
             = NULLIF(lower(trim(ib.release_track_mbid)), '') \
             OR NULLIF(lower(trim(" + (recording_mbid!("ia", "a")) + ")), '') \
             = NULLIF(lower(trim(" + (recording_mbid!("ib", "b")) + ")), '')))";
    /// Every file of album `?1`, whatever its availability.
    pub(super) ALBUM_FILES = "SELECT id, membership_source, membership_locked FROM local_tracks \
             WHERE local_album_id = ?1 ORDER BY id";
    /// Put file `?2` back on album `?1` with its grouping (`?3`, locked
    /// `?4`).
    pub(super) RESTORE_MEMBERSHIP = "UPDATE local_tracks SET local_album_id = ?1, \
             membership_source = ?3, membership_locked = ?4, row_revision = row_revision + 1 \
             WHERE id = ?2";
    /// The aliases that open album `?1`.
    pub(super) ALBUM_ALIASES = "SELECT alias FROM local_album_aliases \
             WHERE local_album_id = ?1 ORDER BY alias";
    /// The albums retired into album `?1`.
    pub(super) RETIRED_INTO_ALBUM = "SELECT id FROM local_albums \
             WHERE retired_into_album_id = ?1 ORDER BY id";
    /// Point alias `?2` back at album `?1` while it opens album `?3`.
    pub(super) RESTORE_ALIAS = "UPDATE local_album_aliases SET local_album_id = ?1 \
             WHERE alias = ?2 AND local_album_id = ?3";
    /// Retire album `?2` into album `?1` again while it is retired into
    /// album `?3`.
    pub(super) RESTORE_RETIREE = "UPDATE local_albums SET retired_into_album_id = ?1 \
             WHERE id = ?2 AND retired_into_album_id = ?3";
    /// Album `?1`'s place in the automatic management queue: whether it is
    /// stamped as retagged by hand.
    pub(super) QUEUE_ROW = "SELECT retag_followed_at IS NOT NULL \
             FROM library_management_automatic_queue WHERE local_album_id = ?1";
    /// The files of album `?1` matched by hand.
    pub(super) HAND_MATCHED_ON = "SELECT h.local_track_id FROM library_track_hand_matches h \
             JOIN local_tracks t ON t.id = h.local_track_id WHERE t.local_album_id = ?1 \
             ORDER BY h.local_track_id";
    /// Whether file `?1` was matched by hand.
    pub(super) HAND_MATCHED = "SELECT EXISTS(SELECT 1 FROM library_track_hand_matches \
             WHERE local_track_id = ?1)";
    /// Whether file `?1` is on album `?2`.
    pub(super) ON_ALBUM = "SELECT EXISTS(SELECT 1 FROM local_tracks \
             WHERE id = ?1 AND local_album_id = ?2)";
    /// Whether album `?1` has a "leave unmanaged" row.
    pub(super) HAS_EXCLUSION = "SELECT EXISTS(SELECT 1 FROM library_management_exclusions \
             WHERE local_album_id = ?1)";

    // -----------------------------------------------------------------
    // The checks a repair made, read again inside its command.
    // -----------------------------------------------------------------

    /// The live album's (`?1`) row revision, while it has an indexed file.
    pub(super) LIVE_ALBUM_REVISION = "SELECT row_revision FROM local_albums \
             WHERE id = ?1 AND retired_into_album_id IS NULL AND EXISTS \
             (SELECT 1 FROM local_tracks WHERE local_album_id = ?1 AND availability = 'indexed')";
    /// The album's (`?1`, provider `?2`) match, for the identity hash.
    pub(super) ALBUM_HASH_ROW = "SELECT release_group_mbid, release_mbid, decision_source, \
             row_revision FROM local_album_external_identities \
             WHERE local_album_id = ?1 AND provider = ?2";
    /// The album's (`?1`) indexed files' matches (provider `?2`), for the
    /// identity hash.
    pub(super) TRACK_HASH_ROWS = "SELECT t.id, i.recording_mbid, i.release_mbid, \
             i.release_track_mbid, i.medium_position, i.release_track_position, \
             i.decision_source, i.row_revision FROM " + ALBUM_TRACKS + " \
             JOIN local_track_external_identities i \
             ON i.local_track_id = t.id AND i.provider = ?2 \
             WHERE t.local_album_id = ?1 AND t.availability = 'indexed' ORDER BY t.id";

    // -----------------------------------------------------------------
    // What the reads answer.
    // -----------------------------------------------------------------

    pub(super) row AlbumIdentityRow for [ALBUM_IDENTITY] {
        release_group_mbid: String,
        release_mbid: Option<String>,
        decision_source: DecisionSource,
        row_revision: i64,
    }
    pub(super) row TrackIdentityRow for [TRACK_IDENTITY] {
        recording_mbid: String,
        release_mbid: Option<String>,
        release_track_mbid: Option<String>,
        decision_source: DecisionSource,
        row_revision: i64,
    }
    pub(super) row PriorAlbumRow for [ALBUM_ROW] {
        release_group_mbid: Option<String>,
        release_mbid: Option<String>,
        decision_source: Option<DecisionSource>,
        matcher_version: Option<String>,
        attempt_id: Option<String>,
        selected_by_user_id: Option<String>,
        selected_at: Option<Millis>,
        row_revision: Option<i64>,
    }
    pub(super) row PriorTrackRow for [TRACK_ROWS, TRACK_ROW] {
        local_track_id: String,
        recording_mbid: Option<String>,
        release_mbid: Option<String>,
        release_track_mbid: Option<String>,
        medium_position: Option<i64>,
        release_track_position: Option<i64>,
        decision_source: Option<DecisionSource>,
        attempt_id: Option<String>,
        selected_at: Option<Millis>,
    }
    pub(super) row AlbumHashRow for [ALBUM_HASH_ROW] {
        release_group_mbid: String,
        release_mbid: Option<String>,
        decision_source: DecisionSource,
        row_revision: i64,
    }
    pub(super) row TrackHashRow for [TRACK_HASH_ROWS] {
        id: String,
        recording_mbid: String,
        release_mbid: Option<String>,
        release_track_mbid: Option<String>,
        medium_position: Option<i64>,
        release_track_position: Option<i64>,
        decision_source: DecisionSource,
        row_revision: i64,
    }
    pub(super) row HandMatchStanding for [HAND_MATCHES_STANDING] {
        local_track_id: String,
        release_track_mbid: String,
    }
    pub(super) row LiveAutomaticUndo for [LIVE_AUTOMATIC_UNDO] {
        expected_post_album_revision: i64,
        expected_post_identity_revision: i64,
    }
    pub(super) row ReleaseCopy for [COPIES_ON_RELEASE, SIBLING_COPIES_FOR_GROUP] {
        local_album_id: String,
        release_mbid: String,
    }
    pub(super) row FileMembership for [ALBUM_FILES] {
        id: String,
        membership_source: String,
        membership_locked: bool,
    }
    pub(super) row CopyHolds for [COPY_HOLDS] {
        release_track: Option<String>,
        recording: Option<String>,
    }
    pub(super) row LocalTwinRow for [LOCAL_TWIN] {
        title: String,
        album_artist_name: String,
    }
    pub(super) row CopyRow for [COPY_SHOWN] {
        local_album_id: String,
        release_mbid: Option<String>,
        decision_source: Option<DecisionSource>,
        file_count: i64,
    }
    pub(super) row CustomAlbumFacts for [CUSTOM_ALBUM_FACTS] {
        title: String,
        album_artist_name: String,
        provider_artist_id: Option<String>,
        album_artist_sort_name: Option<String>,
        year: Option<i64>,
        original_release_date: Option<String>,
        primary_genre: Option<String>,
        is_compilation: bool,
        row_revision: i64,
    }
    pub(super) row TrackRecordingRevision for [TRACK_RECORDING_REVISION] {
        recording_mbid: String,
        row_revision: i64,
    }
    pub(super) row ManifestTrackRow for [MANIFEST_TRACKS] {
        id: String,
        row_revision: i64,
        stat_revision: String,
        tag_revision: String,
        title: String,
        artist_name: String,
        album_title: String,
        disc_number: i64,
        track_number: i64,
        embedded_artist_mbid: Option<String>,
        file_format: String,
        duration_seconds: Option<f64>,
        album_artist_name: Option<String>,
        year: Option<i64>,
        genre: Option<String>,
        title_sort: Option<String>,
        artist_sort: Option<String>,
        album_sort: Option<String>,
        album_artist_sort: Option<String>,
        disc_subtitle: Option<String>,
        is_compilation: bool,
    }
    pub(super) row StoredExclusion for [EXCLUSION_ROW] {
        reason: String,
        excluded_by_user_id: Option<String>,
        excluded_at: Millis,
        row_revision: i64,
    }
    pub(super) row StoredRemap for [REMAP_ROW] {
        release_mbid: String,
        chosen_by_user_id: Option<String>,
        origin: String,
        queued_at: Millis,
    }
    pub(super) row StoredHandMatch for [ALBUM_HAND_MATCHES] {
        local_track_id: String,
        release_mbid: String,
        release_track_mbid: String,
        prior_identity_json: Option<String>,
        matched_by_user_id: Option<String>,
        matched_at: i64,
    }
    pub(super) row StoredMatchState for [MATCH_STATE_ROW] {
        state: String,
        reason_code: String,
        release_mbid: Option<String>,
        candidates_json: String,
        updated_at: Millis,
    }
    pub(super) row ChoiceUndoAt for [CHOICE_UNDO_AT] {
        id: String,
        prior_match_state_json: Option<String>,
    }
    pub(super) row ChoiceUndoRow for [CHOICE_UNDO] {
        id: String,
        prior_identity_json: Option<String>,
        prior_tracks_json: String,
        prior_match_state_json: Option<String>,
        expected_identity_revision: i64,
        prior_hold_json: Option<String>,
    }
    pub(super) row AutomaticUndoRow for [AUTOMATIC_UNDO] {
        id: String,
        prior_identity_json: Option<String>,
        prior_track_identities_json: String,
        expected_post_album_revision: i64,
        expected_post_identity_revision: i64,
    }
    /// Highest match revision among the forgotten albums (`?1`, JSON array).
    pub(super) FORGET_MAX_ALBUM_REVISION = "SELECT COALESCE(MAX(row_revision), 0) \
             FROM local_album_external_identities \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    /// Clear active custom editions for the forgotten albums (`?1`, JSON array).
    pub(super) FORGET_CUSTOM_EDITION_ACTIVE = "DELETE FROM library_custom_edition_active \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    /// Clear custom edition track snapshots owned by the forgotten albums (`?1`, JSON array).
    pub(super) FORGET_CUSTOM_EDITION_TRACKS = "DELETE FROM library_custom_edition_tracks \
             WHERE manifest_id IN (SELECT id FROM library_custom_edition_manifests \
                 WHERE local_album_id IN (SELECT value FROM json_each(?1)))";
    /// Clear custom edition manifests owned by the forgotten albums (`?1`, JSON array).
    pub(super) FORGET_CUSTOM_EDITION_MANIFESTS = "DELETE FROM library_custom_edition_manifests \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    /// Clear external identities of the forgotten tracks (`?1`, JSON array).
    pub(super) FORGET_TRACK_IDENTITIES = "DELETE FROM local_track_external_identities \
             WHERE local_track_id IN (SELECT value FROM json_each(?1))";
    /// Clear external identities of the forgotten albums (`?1`, JSON array).
    pub(super) FORGET_ALBUM_IDENTITIES = "DELETE FROM local_album_external_identities \
             WHERE local_album_id IN (SELECT value FROM json_each(?1))";
    /// Detach any surviving album identities from forgotten identification attempts (`?1`, JSON array).
    pub(super) FORGET_DETACH_ALBUM_ATTEMPTS = "UPDATE local_album_external_identities \
             SET attempt_id = NULL \
             WHERE attempt_id IN (SELECT value FROM json_each(?1))";
    /// Detach any surviving track identities from forgotten identification attempts (`?1`, JSON array).
    pub(super) FORGET_DETACH_TRACK_ATTEMPTS = "UPDATE local_track_external_identities \
             SET attempt_id = NULL \
             WHERE attempt_id IN (SELECT value FROM json_each(?1))";
}
