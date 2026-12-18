//! The statements of one person's library lists, and the two slots the
//! shared list families take to read them.
//!
//! What a person sees is one rule, in `droppedneedle_library::holdings`.
//! A statement applies it through [`ViewRule::on`], which writes it on an
//! album id column, or through [`ViewLead`], which also says which rows
//! the statement starts from. `Everything` writes nothing, so a list over
//! the whole server is the text it would be with no slot at all.
//!
//! The rule's values are named binds (`:view_user`, `:view_whole`,
//! `:view_open`), so a slot moves no other bind; [`super::Seen`] binds
//! them by name and the rest in order.

#![allow(unused_parens)]

use droppedneedle_library::{in_nobodys_library, member_rows, view_sees_album};

use crate::local::sql::{
    ALBUM_FORMAT_COUNTS, ALBUM_RELEASE_KEY, ALBUM_RELEASE_YEAR, DECADES, FAVORITE_ALBUMS,
    FAVORITE_ARTISTS, FAVORITE_TRACKS, GENRES, LIVE_TRACK, LIVE_TRACK_WALK, appearance_page,
    led_album_page, musicbrainz, owned_album, track_codec,
};

droppedneedle_kernel::sql_choice! {
    /// Which albums a statement keeps.
    pub(crate) enum ViewRule {
        /// Every album the server holds: the statement without the rule.
        Everything,
        /// The ones the person's library shows.
        Mine,
        /// The ones it does not show.
        NotMine,
        /// The ones no account's library shows.
        Nobody,
    }
}

impl ViewRule {
    /// The rule on the album id column `album_id`, as ` AND ...`.
    pub(crate) fn on(self, album_id: &str) -> String {
        match self {
            Self::Everything => String::new(),
            Self::Mine => format!(" AND {}", SEES.replace("@.id", album_id)),
            Self::NotMine => format!(" AND NOT ({})", SEES.replace("@.id", album_id)),
            Self::Nobody => format!(
                " AND {}",
                in_nobodys_library!("@").replace("@.id", album_id)
            ),
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// Which rows a list starts from, and which albums it keeps.
    pub(crate) enum ViewLead {
        /// Every row, as a list with no view.
        Everything,
        /// The list's own order, keeping what the person sees.
        Walk,
        /// The person's own albums.
        Members,
        /// The list's own order, keeping what the person does not see.
        Rest,
        /// Every album the person does not see.
        RestAlbums,
        /// The albums a whole-library person removed.
        Removed,
        /// Every album no account's library shows.
        Nobody,
    }
}

impl ViewLead {
    /// The albums this lead keeps, as a rule.
    pub(crate) fn rule(self) -> ViewRule {
        match self {
            Self::Everything => ViewRule::Everything,
            Self::Walk | Self::Members => ViewRule::Mine,
            Self::Rest | Self::RestAlbums | Self::Removed => ViewRule::NotMine,
            Self::Nobody => ViewRule::Nobody,
        }
    }

    /// The albums `a` a list reads: its `FROM`, and what it adds to the
    /// end of the `WHERE`. The caller keeps its own owned-album test.
    pub(crate) fn albums(self) -> (&'static str, String) {
        match self {
            Self::Everything | Self::Walk | Self::Rest | Self::RestAlbums | Self::Nobody => {
                ("local_albums a", self.rule().on("a.id"))
            }
            Self::Members => (
                PERSONS_ALBUMS,
                concat!(" AND ", member_rows!("mine")).to_owned(),
            ),
            Self::Removed => (PERSONS_ALBUMS, REMOVED_ROWS.to_owned()),
        }
    }

    /// The tracks `t` a list reads, as [`ViewLead::albums`]. The caller
    /// keeps its own live-track test.
    pub(crate) fn tracks(self) -> (&'static str, String) {
        match self {
            Self::Everything | Self::Walk | Self::Rest => {
                ("local_tracks t", self.rule().on("t.local_album_id"))
            }
            Self::RestAlbums | Self::Nobody => (
                ALBUMS_TRACKS,
                format!(" AND {}{}", owned_album!("va"), self.rule().on("va.id")),
            ),
            Self::Members => (
                PERSONS_TRACKS,
                concat!(" AND ", member_rows!("mine")).to_owned(),
            ),
            Self::Removed => (PERSONS_TRACKS, REMOVED_ROWS.to_owned()),
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// The albums a total is counted over: a lead that reads every row it
    /// counts, never a walk that stops at a page.
    pub(crate) enum ViewTally {
        /// Every album: the total with no view.
        Everything,
        /// The person's own albums.
        Members,
        /// Every album the person does not see.
        RestAlbums,
        /// The albums a whole-library person removed.
        Removed,
        /// Every album no account's library shows.
        Nobody,
    }
}

impl ViewTally {
    /// The lead that reads these albums.
    pub(crate) fn lead(self) -> ViewLead {
        match self {
            Self::Everything => ViewLead::Everything,
            Self::Members => ViewLead::Members,
            Self::RestAlbums => ViewLead::RestAlbums,
            Self::Removed => ViewLead::Removed,
            Self::Nobody => ViewLead::Nobody,
        }
    }
}

droppedneedle_kernel::sql_choice! {
    /// How suggestions pick tracks at random from a person's view.
    pub(crate) enum RandomPick {
        /// Any track of the person's own albums.
        Members,
        /// A track of theirs from some years.
        MembersOfYears,
        /// A track from some years, in the view.
        Years,
    }
}

droppedneedle_kernel::sql_choice! {
    /// The artists an artist list reads and the two counts it sorts and
    /// scopes by. Everyone's are the kept `library_artist_counts`. One
    /// view's are counted from its albums, or, where the other albums are
    /// fewer, are the kept counts less what those hold.
    pub(crate) enum ArtistTally {
        /// The kept counts.
        Everything,
        /// Counted from the person's own albums.
        Members,
        /// Counted from every album the person does not see.
        RestAlbums,
        /// Counted from the albums a whole-library person removed.
        Removed,
        /// Counted from every album no account's library shows.
        Nobody,
        /// The kept counts less the person's own albums.
        LessMembers,
        /// The kept counts less every album the person does not see.
        LessRestAlbums,
        /// The kept counts less the albums a whole-library person removed.
        LessRemoved,
    }
}

impl ArtistTally {
    /// The artists a view counts from the albums of `tally`, or with `less`
    /// from all the others.
    pub(crate) fn of(tally: ViewTally, less: bool) -> Self {
        match (tally, less) {
            (ViewTally::Members, false) => Self::Members,
            (ViewTally::Members, true) => Self::LessMembers,
            (ViewTally::RestAlbums, false) => Self::RestAlbums,
            (ViewTally::RestAlbums, true) => Self::LessRestAlbums,
            (ViewTally::Removed, false) => Self::Removed,
            (ViewTally::Removed, true) => Self::LessRemoved,
            (ViewTally::Nobody, _) => Self::Nobody,
            (ViewTally::Everything, _) => Self::Everything,
        }
    }

    /// The albums the tally counts, and whether it takes them away.
    fn counted(self) -> Option<(ViewLead, bool)> {
        match self {
            Self::Everything => None,
            Self::Members => Some((ViewLead::Members, false)),
            Self::RestAlbums => Some((ViewLead::RestAlbums, false)),
            Self::Removed => Some((ViewLead::Removed, false)),
            Self::Nobody => Some((ViewLead::Nobody, false)),
            Self::LessMembers => Some((ViewLead::Members, true)),
            Self::LessRestAlbums => Some((ViewLead::RestAlbums, true)),
            Self::LessRemoved => Some((ViewLead::Removed, true)),
        }
    }

    /// The albums this view's artists are credited on, as a rule.
    pub(crate) fn rule(self) -> ViewRule {
        match self {
            Self::Everything => ViewRule::Everything,
            Self::Members | Self::LessRestAlbums | Self::LessRemoved => ViewRule::Mine,
            Self::RestAlbums | Self::Removed | Self::LessMembers => ViewRule::NotMine,
            Self::Nobody => ViewRule::Nobody,
        }
    }

    /// The table of artists as `s`, with the columns of
    /// `library_artist_counts` a list reads.
    pub(crate) fn table(self) -> &'static str {
        match self {
            Self::Everything => "library_artist_counts s",
            _ => "view_artists s",
        }
    }

    /// The common table expressions [`ArtistTally::table`] needs, after a
    /// statement's own. An artist leads an album as its first album artist
    /// or any other one, once; an appearance is the kept credit pair's.
    pub(crate) fn with(self) -> String {
        let Some((lead, less)) = self.counted() else {
            return String::new();
        };
        let (from, clause) = lead.albums();
        let counted = format!(
            ", view_albums(id, leader) AS MATERIALIZED ( \
                SELECT a.id, a.album_artist_id FROM {from} WHERE {}{clause} \
            ), view_counts(artist_id, album_count, appearance_count) AS MATERIALIZED ( \
                SELECT artist_id, SUM(led), SUM(appears) FROM ( \
                    SELECT va.leader AS artist_id, 1 AS led, 0 AS appears FROM view_albums va \
                    UNION ALL \
                    SELECT laa.local_artist_id, 1, 0 FROM view_albums va \
                    CROSS JOIN local_album_artists laa ON laa.local_album_id = va.id \
                    WHERE laa.local_artist_id != va.leader \
                    AND NOT EXISTS (SELECT 1 FROM local_album_artists lae \
                        WHERE lae.local_album_id = laa.local_album_id \
                        AND lae.local_artist_id = laa.local_artist_id \
                        AND lae.position < laa.position) \
                    UNION ALL \
                    SELECT p.local_artist_id, 0, 1 FROM view_albums va \
                    CROSS JOIN library_artist_album_credits p ON p.local_album_id = va.id \
                    WHERE +p.appearance = 1 \
                ) GROUP BY artist_id \
            ), view_artists(local_artist_id, folded_name, album_count, appearance_count) AS ",
            owned_album!("a"),
        );
        if less {
            // Every kept row leads an album or appears on one, so an
            // artist with neither left is not in this view.
            format!(
                "{counted}( \
                    SELECT c.local_artist_id, c.folded_name, \
                    c.album_count - COALESCE(v.album_count, 0), \
                    c.appearance_count - COALESCE(v.appearance_count, 0) \
                    FROM library_artist_counts c \
                    LEFT JOIN view_counts v ON v.artist_id = c.local_artist_id \
                    WHERE c.album_count > COALESCE(v.album_count, 0) \
                    OR c.appearance_count > COALESCE(v.appearance_count, 0) \
                ) "
            )
        } else {
            format!(
                "{counted}( \
                    SELECT v.artist_id, r.folded_name, v.album_count, v.appearance_count \
                    FROM view_counts v CROSS JOIN local_artists r ON r.id = v.artist_id \
                    WHERE r.retired_into_artist_id IS NULL \
                ) "
            )
        }
    }
}

/// Whether artist `r` leads an album the rule keeps.
pub(crate) fn leads(rule: ViewRule) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM local_albums la WHERE la.album_artist_id = r.id AND {}{}) \
         OR EXISTS (SELECT 1 FROM local_album_artists laa \
         JOIN local_albums lb ON lb.id = laa.local_album_id \
         WHERE laa.local_artist_id = r.id AND {}{}))",
        owned_album!("la"),
        rule.on("la.id"),
        owned_album!("lb"),
        rule.on("lb.id"),
    )
}

/// Whether artist `r` appears, without leading, on an album the rule keeps.
pub(crate) fn appears(rule: ViewRule) -> String {
    format!(
        "EXISTS (SELECT 1 FROM library_artist_album_credits pa \
         WHERE pa.local_artist_id = r.id AND pa.appearance = 1{})",
        rule.on("pa.local_album_id"),
    )
}

droppedneedle_kernel::sql! {
    /// The rule over a column of table `@`, written once over literals:
    /// [`ViewRule::on`] puts the column in its place.
    fragment SEES = (view_sees_album!("@", "id"));
    /// A person's rows as the albums a list starts from.
    fragment PERSONS_ALBUMS =
        "library_user_albums mine CROSS JOIN local_albums a ON a.id = mine.local_album_id";
    /// A person's rows as the tracks a list starts from.
    fragment PERSONS_TRACKS = "library_user_albums mine \
        CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
        ON t.local_album_id = mine.local_album_id";
    /// The tracks of albums read first, as `va`.
    fragment ALBUMS_TRACKS = "local_albums va \
        CROSS JOIN local_tracks t INDEXED BY idx_local_tracks_album_availability \
        ON t.local_album_id = va.id";
    /// The rows of a whole library's removed albums.
    fragment REMOVED_ROWS = " AND mine.user_id = :view_user AND mine.state = 'removed'";
    /// Person `:view_user`'s latest change stamp, or none with no row: one
    /// seek on their latest change. It moves with every write of theirs
    /// (`NEXT_STAMP`); a write that changes their rows without it moves
    /// `catalog_revision`, so the two key what their head counts.
    pub(super) LATEST_STAMP = "SELECT MAX(m.changed_at) FROM library_user_albums m \
         WHERE m.user_id = :view_user";
    /// Whether an album can be in nobody's library at all: none is while a
    /// whole-library account has removed nothing.
    pub(super) ANY_IN_NOBODYS = "SELECT NOT EXISTS (SELECT 1 FROM auth_users u \
         WHERE u.library_mode = 'whole' AND NOT EXISTS (SELECT 1 FROM library_user_albums m \
         WHERE m.user_id = u.id AND m.state = 'removed'))";
    /// Where each of a JSON list of albums (`?`) stands for the person:
    /// whether their library shows it, and whether they asked for it.
    pub(super) ALBUM_PLACES = (concat!(
        "SELECT q.value AS album_id, ",
        view_sees_album!("q", "value"),
        " AS seen, EXISTS (SELECT 1 FROM library_user_albums w WHERE w.user_id = :view_user \
         AND w.local_album_id = q.value AND w.state = 'asked') AS asked FROM json_each(?) q"
    ));
    pub(super) row AlbumPlaceRow for [ALBUM_PLACES] {
        album_id: String,
        seen: bool,
        asked: bool,
    }
    /// Albums per primary format, most first.
    family VIEW_ALBUM_FORMATS = view_album_formats;
    /// Genres by track count, name tiebreak.
    family VIEW_GENRES = view_genres;
    /// Streamable tracks and their bytes per file format.
    family VIEW_TRACK_FORMATS = view_track_formats;
    /// Owned albums per decade, oldest first.
    family VIEW_DECADES = view_decades;
    /// The newest album of a decade with art of its own, or with a
    /// release group to ask for one.
    family VIEW_DECADE_COVER = view_decade_cover;
    /// The newest albums of an own library, by when each joined it.
    pub(crate) OWN_RECENT_ALBUM_IDS = (concat!(
        "SELECT a.id FROM library_user_albums mine INDEXED BY idx_library_user_albums_changed \
         CROSS JOIN local_albums a ON a.id = mine.local_album_id WHERE ",
        member_rows!("mine"), " AND ", owned_album!("a"),
        " ORDER BY mine.changed_at DESC, mine.local_album_id DESC LIMIT ?"
    ));
    /// The newest albums a whole library shows, walking the creation index.
    pub(crate) VIEW_RECENT_ALBUM_IDS = (concat!(
        "SELECT a.id FROM local_albums a WHERE ", owned_album!("a"), " AND ",
        view_sees_album!("a", "id"), " ORDER BY a.created_at DESC, a.id DESC LIMIT ?"
    ));
    /// The person's (bound three times) favourites per kind, counted as
    /// their Favourites lists count them: listed albums, streamable tracks
    /// and listed artists, each the rule keeps.
    family VIEW_FAVORITE_COUNTS = view_favorite_counts;
    /// Streamable tracks picked at random, of any year or of some.
    family VIEW_RANDOM_TRACKS = view_random_tracks;
    /// How many listed albums an artist leads: that page's binds, -1 last.
    family VIEW_LED_ALBUM_COUNT = view_led_album_count;
    /// How many albums an artist appears on: that page's binds, -1 last.
    family VIEW_APPEARANCE_COUNT = view_appearance_count;
}

/// Albums per primary format, as `ALBUM_FORMAT_COUNTS`.
pub(crate) fn view_album_formats(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return ALBUM_FORMAT_COUNTS.text().to_owned();
    }
    let (from, clause) = tally.lead().albums();
    format!(
        "SELECT a.primary_format AS format, COUNT(*) AS albums FROM {from} \
         WHERE {} AND a.primary_format IS NOT NULL{clause} GROUP BY 1 ORDER BY 2 DESC, 1",
        owned_album!("a"),
    )
}

/// Genres with their tracks and albums, as `GENRES`.
pub(crate) fn view_genres(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return GENRES.text().to_owned();
    }
    let (from, clause) = tally.lead().tracks();
    format!(
        "SELECT g.folded_name AS folded_name, MIN(g.name) AS name, COUNT(*) AS track_count, \
         COUNT(DISTINCT t.local_album_id) AS album_count \
         FROM {from} CROSS JOIN local_track_genres g ON g.local_track_id = t.id \
         WHERE {LIVE_TRACK_WALK}{clause} GROUP BY g.folded_name ORDER BY track_count DESC, name ASC"
    )
}

/// Streamable tracks and their bytes per format, under the names
/// `catalog_track_format_stats` keeps everyone's by.
pub(crate) fn view_track_formats(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return "SELECT file_format AS format, indexed_tracks AS tracks, indexed_bytes AS bytes \
                FROM catalog_track_format_stats WHERE indexed_tracks > 0"
            .to_owned();
    }
    let (from, clause) = tally.lead().tracks();
    format!(
        "SELECT LOWER({}) AS format, COUNT(*) AS tracks, \
         COALESCE(SUM(t.file_size_bytes), 0) AS bytes \
         FROM {from} WHERE {LIVE_TRACK_WALK}{clause} GROUP BY 1",
        track_codec!("t"),
    )
}

/// Owned albums per decade, as `DECADES`.
pub(crate) fn view_decades(tally: ViewTally) -> String {
    if tally == ViewTally::Everything {
        return DECADES.text().to_owned();
    }
    let (from, clause) = tally.lead().albums();
    format!(
        "SELECT ({ALBUM_RELEASE_YEAR} / 10 * 10) AS decade, COUNT(*) AS album_count FROM {from} \
         WHERE {} AND {ALBUM_RELEASE_KEY} > ''{clause} GROUP BY decade ORDER BY decade ASC",
        owned_album!("a"),
    )
}

/// The decade `[?, ?)`'s newest album with a folder image or an embedded
/// picture, or with `linked` one with a release group.
pub(crate) fn view_decade_cover(lead: ViewLead, linked: bool) -> String {
    let (from, clause) = lead.albums();
    let art = if linked {
        concat!(
            "SELECT 1 FROM local_album_external_identities ae WHERE ae.local_album_id = a.id AND ",
            musicbrainz!("ae"),
            " AND trim(ae.release_group_mbid) != ''"
        )
    } else {
        "SELECT 1 FROM local_album_artwork w \
         WHERE w.local_album_id = a.id AND w.source IN ('folder', 'embedded')"
    };
    format!(
        "SELECT a.id FROM {from} WHERE {} \
         AND {ALBUM_RELEASE_KEY} >= printf('%04d', ?) AND {ALBUM_RELEASE_KEY} < printf('%04d', ?) \
         AND EXISTS ({art}){clause} \
         ORDER BY {ALBUM_RELEASE_KEY} DESC, a.created_at DESC, a.id DESC LIMIT 1",
        owned_album!("a"),
    )
}

/// Tracks at random: of some years, from the first to the last (bound
/// first), then the limit.
pub(crate) fn view_random_tracks(pick: RandomPick) -> String {
    let (from, clause) = match pick {
        RandomPick::Members | RandomPick::MembersOfYears => ViewLead::Members.tracks(),
        // The years' own index: the view keeps most of them.
        RandomPick::Years => (
            "local_tracks t INDEXED BY idx_local_tracks_year_id",
            ViewRule::Mine.on("t.local_album_id"),
        ),
    };
    let years = match pick {
        RandomPick::Members => "",
        RandomPick::MembersOfYears | RandomPick::Years => " AND t.year BETWEEN ? AND ?",
    };
    format!(
        "SELECT t.id FROM {from} WHERE {LIVE_TRACK_WALK}{clause}{years} ORDER BY random() LIMIT ?"
    )
}

/// [`VIEW_FAVORITE_COUNTS`] for the rule.
pub(crate) fn view_favorite_counts(rule: ViewRule) -> String {
    let artists = match rule {
        ViewRule::Everything => String::new(),
        _ => format!(" WHERE ({} OR {})", leads(rule), appears(rule)),
    };
    format!(
        "SELECT 'album' AS kind, COUNT(*) AS total FROM {FAVORITE_ALBUMS} WHERE {}{} \
         UNION ALL SELECT 'track', COUNT(*) FROM {FAVORITE_TRACKS} WHERE {LIVE_TRACK}{} \
         UNION ALL SELECT 'artist', COUNT(*) FROM {FAVORITE_ARTISTS} \
         CROSS JOIN library_artist_counts s ON s.local_artist_id = r.id{artists}",
        owned_album!("a"),
        rule.on("a.id"),
        rule.on("t.local_album_id"),
    )
}

/// How many albums [`led_album_page`] lists for the rule.
pub(crate) fn view_led_album_count(rule: ViewRule) -> String {
    format!("SELECT COUNT(*) FROM ({})", led_album_page(rule, false))
}

/// How many albums [`appearance_page`] lists for the rule.
pub(crate) fn view_appearance_count(rule: ViewRule) -> String {
    format!("SELECT COUNT(*) FROM ({})", appearance_page(rule, false))
}
