//! The concerts feed's statements.

use droppedneedle_kernel::db::time::Millis;

use super::matching::{Confidence, MatchBasis};
use super::models::{ConcertStatus, EventSource};
use super::store::CheckOutcome;
use crate::local::view::sql::MineRule;

droppedneedle_kernel::sql! {
    /// Every distinct followed artist, keyed by lowercase MBID.
    pub(super) FOLLOWED_ARTISTS = "SELECT artist_mbid_lower, MIN(artist_mbid) AS artist_mbid, \
             MIN(artist_name) AS artist_name FROM acquire_followed_artists \
             GROUP BY artist_mbid_lower ORDER BY artist_mbid_lower";
    pub(super) row FollowedArtist for [FOLLOWED_ARTISTS] {
        artist_mbid_lower: String,
        artist_mbid: String,
        artist_name: String,
    }
    /// Library artists with a MusicBrainz identity on a live album with
    /// indexed tracks: the server's sweep scope, for everyone.
    pub(super) LIBRARY_ARTISTS = "SELECT lower(e.provider_artist_id) AS mbid_lower, \
             MIN(e.provider_artist_id) AS mbid, MIN(a.display_name) AS name \
             FROM local_artist_external_identities e \
             JOIN local_artists a ON a.id = e.local_artist_id \
             JOIN local_album_artists credit ON credit.local_artist_id = e.local_artist_id \
             JOIN local_albums b ON b.id = credit.local_album_id \
             WHERE e.provider = 'musicbrainz' AND e.provider_artist_id != '' \
             AND a.retired_into_artist_id IS NULL AND b.retired_into_album_id IS NULL \
             AND EXISTS (SELECT 1 FROM local_tracks t WHERE t.local_album_id = b.id \
             AND t.availability = 'indexed') \
             GROUP BY lower(e.provider_artist_id) ORDER BY 1";
    pub(super) row LibraryArtist for [LIBRARY_ARTISTS] {
        mbid_lower: String,
        mbid: String,
        name: String,
    }
    /// Last check time per artist checked on one source.
    pub(super) CURSOR_AGES = "SELECT artist_mbid_lower, last_checked_at FROM catalog_artist_event_checks \
             WHERE source = ?1 AND last_checked_at IS NOT NULL";
    pub(super) row CursorAge for [CURSOR_AGES] {
        artist_mbid_lower: String,
        last_checked_at: Millis,
    }
    /// Last check time and outcome per artist checked on one source since
    /// `?2` (unix milliseconds).
    pub(super) CHECK_STATES = "SELECT artist_mbid_lower, last_checked_at, last_status \
             FROM catalog_artist_event_checks WHERE source = ?1 \
             AND last_checked_at IS NOT NULL AND last_checked_at > ?2";
    pub(super) row CheckStateRow for [CHECK_STATES] {
        artist_mbid_lower: String,
        last_checked_at: Millis,
        last_status: Option<CheckOutcome>,
    }
    /// Cached resolutions on one source that are fresh since `?2` or have a
    /// check since `?2`.
    pub(super) RESOLUTION_STATES = "SELECT r.artist_mbid_lower, r.match_basis, r.resolved_at \
             FROM catalog_artist_event_resolutions r WHERE r.source = ?1 \
             AND (r.resolved_at > ?2 OR EXISTS (SELECT 1 FROM catalog_artist_event_checks c \
             WHERE c.source = r.source AND c.artist_mbid_lower = r.artist_mbid_lower \
             AND c.last_checked_at > ?2))";
    pub(super) row ResolutionStateRow for [RESOLUTION_STATES] {
        artist_mbid_lower: String,
        match_basis: MatchBasis,
        resolved_at: Millis,
    }
    /// Forget an artist's resolution on one source; its ids cascade.
    pub(super) DELETE_RESOLUTION = "DELETE FROM catalog_artist_event_resolutions \
             WHERE source = ?1 AND artist_mbid_lower = ?2";
    /// Users following an artist.
    pub(super) FOLLOWERS = "SELECT user_id FROM acquire_followed_artists WHERE artist_mbid_lower = ? \
             ORDER BY user_id";
    /// An artist's cached resolution on one source.
    pub(super) RESOLUTION = "SELECT match_basis, resolved_at FROM catalog_artist_event_resolutions \
             WHERE source = ?1 AND artist_mbid_lower = ?2";
    pub(super) row ResolutionColumns for [RESOLUTION] {
        match_basis: MatchBasis,
        resolved_at: Millis,
    }
    /// The source artist ids of a cached resolution.
    pub(super) RESOLUTION_IDS = "SELECT source_artist_id FROM catalog_artist_event_source_ids \
             WHERE source = ?1 AND artist_mbid_lower = ?2 ORDER BY source_artist_id";
    /// Cache a resolution; its ids are replaced beside it.
    pub(super) SAVE_RESOLUTION = "INSERT INTO catalog_artist_event_resolutions \
                     (source, artist_mbid_lower, match_basis, resolved_at) VALUES (?1, ?2, ?3, ?4) \
                     ON CONFLICT(source, artist_mbid_lower) DO UPDATE SET \
                     match_basis = excluded.match_basis, resolved_at = excluded.resolved_at";
    /// Forget a resolution's ids.
    pub(super) DELETE_RESOLUTION_IDS = "DELETE FROM catalog_artist_event_source_ids \
                     WHERE source = ?1 AND artist_mbid_lower = ?2";
    /// Cache one source artist id.
    pub(super) INSERT_RESOLUTION_ID = "INSERT OR IGNORE INTO catalog_artist_event_source_ids \
                     (source, artist_mbid_lower, source_artist_id) VALUES (?1, ?2, ?3)";
    /// Every source's rows for one artist.
    pub(super) ARTIST_EVENTS = "SELECT " + FEED_COLUMNS + ", f.artist_mbid_lower AS link_mbid \
             FROM catalog_live_event_feed f WHERE f.artist_mbid_lower = ?1";
    /// Delete one feed row.
    pub(super) DELETE_EVENT = "DELETE FROM catalog_live_event_feed WHERE source = ?1 AND source_event_id = ?2 \
                         AND artist_mbid_lower = ?3";
    /// Insert or update one feed row, keeping when it was first seen.
    pub(super) UPSERT_EVENT = "INSERT INTO catalog_live_event_feed (source, source_event_id, \
                         artist_mbid_lower, artist_name, event_name, venue_name, city, region, \
                         country_code, latitude, longitude, start_text, local_date, status, \
                         ticket_url, match_confidence, discovered_at, updated_at) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, \
                         ?15, ?16, ?17, ?17) \
                         ON CONFLICT(source, source_event_id, artist_mbid_lower) DO UPDATE SET \
                         artist_name = excluded.artist_name, event_name = excluded.event_name, \
                         venue_name = excluded.venue_name, city = excluded.city, \
                         region = excluded.region, country_code = excluded.country_code, \
                         latitude = excluded.latitude, longitude = excluded.longitude, \
                         start_text = excluded.start_text, local_date = excluded.local_date, \
                         status = excluded.status, ticket_url = excluded.ticket_url, \
                         match_confidence = excluded.match_confidence, \
                         updated_at = excluded.updated_at";
    /// Delete feed rows dated before a day.
    pub(super) PRUNE_EVENTS = "DELETE FROM catalog_live_event_feed WHERE local_date < ?1";
    /// A user's cities in picker order.
    pub(super) CITIES = "SELECT city_name, country_code, latitude, longitude, radius_km \
             FROM catalog_event_cities WHERE user_id = ? ORDER BY position";
    pub(super) row CityColumns for [CITIES] {
        city_name: String,
        country_code: Option<String>,
        latitude: f64,
        longitude: f64,
        radius_km: f64,
    }
    /// Forget a user's cities.
    pub(super) DELETE_CITIES = "DELETE FROM catalog_event_cities WHERE user_id = ?1";
    /// Add one city; a repeated coordinate keeps its first entry.
    pub(super) INSERT_CITY = "INSERT INTO catalog_event_cities (user_id, city_name, country_code, \
                         latitude, longitude, radius_km, position) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                         ON CONFLICT(user_id, latitude, longitude) DO NOTHING";
    /// When the user last opened the events page.
    pub(super) SEEN_AT = "SELECT seen_at FROM catalog_event_seen_marks WHERE user_id = ?";
    /// Stamp the user's seen marker.
    pub(super) MARK_SEEN = "INSERT INTO catalog_event_seen_marks (user_id, seen_at) VALUES (?1, ?2) \
                     ON CONFLICT(user_id) DO UPDATE SET seen_at = excluded.seen_at";
    /// Stamp an artist's sweep cursor.
    pub(super) UPSERT_CURSOR = "INSERT INTO catalog_artist_event_checks (source, artist_mbid_lower, \
         last_checked_at, last_status, last_error) VALUES (?1, ?2, ?3, ?4, ?5) \
         ON CONFLICT(source, artist_mbid_lower) DO UPDATE SET \
         last_checked_at = excluded.last_checked_at, last_status = excluded.last_status, \
         last_error = excluded.last_error";
    /// The feed row columns.
    fragment FEED_COLUMNS = "f.source, f.source_event_id, f.artist_mbid_lower, f.artist_name, \
    f.event_name, f.venue_name, f.city, f.region, f.country_code, f.latitude, f.longitude, \
    f.start_text, f.local_date, f.status, f.ticket_url, f.match_confidence, f.discovered_at";
    /// Feed rows on or after a day for one user's follows, carrying the
    /// follow's MBID, oldest first.
    pub(super) FOLLOWED_FEED = "SELECT " + FEED_COLUMNS + ", u.artist_mbid AS link_mbid FROM catalog_live_event_feed f \
                 JOIN acquire_followed_artists u ON u.artist_mbid_lower = f.artist_mbid_lower \
                 AND u.user_id = ?1 WHERE f.local_date >= ?2 ORDER BY f.local_date ASC, f.event_name ASC";
    /// The whole feed's rows, up to the person's own test.
    fragment WHOLE_FEED_HEAD = "SELECT " + FEED_COLUMNS + ", f.artist_mbid_lower AS link_mbid \
                 FROM catalog_live_event_feed f WHERE f.local_date >= ?1";
    /// The whole feed on or after a day, with lowercase MBIDs, oldest first,
    /// less the artists a narrowed library leaves out.
    family WHOLE_FEED = whole_feed;
    pub(super) row FeedColumns for [FOLLOWED_FEED, ARTIST_EVENTS] {
        source: EventSource,
        source_event_id: String,
        artist_mbid_lower: String,
        artist_name: String,
        event_name: String,
        venue_name: Option<String>,
        city: Option<String>,
        region: Option<String>,
        country_code: Option<String>,
        latitude: Option<f64>,
        longitude: Option<f64>,
        start_text: Option<String>,
        local_date: String,
        status: ConcertStatus,
        ticket_url: Option<String>,
        match_confidence: Confidence,
        discovered_at: Millis,
        link_mbid: String,
    }
}

/// `WHOLE_FEED`: binds the first day. Everyone's feed holds the gigs of
/// every artist anyone follows or the library credits. A narrowed library
/// keeps the person's follows and the artists it shows; a whole one less
/// removals also keeps every artist it never credited, so it loses only
/// the artists whose every credit it removed.
pub(super) fn whole_feed(rule: MineRule) -> String {
    let credited = |kept: &str| {
        format!(
            "EXISTS (SELECT 1 FROM local_artist_external_identities e \
             JOIN library_artist_album_credits c ON c.local_artist_id = e.local_artist_id \
             WHERE lower(e.provider_artist_id) = +f.artist_mbid_lower \
             AND e.provider = 'musicbrainz'{kept})"
        )
    };
    let followed = "EXISTS (SELECT 1 FROM acquire_followed_artists u \
         WHERE u.user_id = :view_user AND u.artist_mbid_lower = f.artist_mbid_lower)";
    let kept = credited(&rule.walk().on_credit("c", false));
    let theirs = match rule {
        MineRule::Everything => String::new(),
        MineRule::WalkWhole | MineRule::WalkWholeSongs => {
            format!(" AND ({followed} OR {kept} OR NOT {})", credited(""))
        }
        MineRule::WalkOwn | MineRule::WalkOwnSongs => format!(" AND ({followed} OR {kept})"),
    };
    rule.text(format!(
        "{WHOLE_FEED_HEAD}{theirs} ORDER BY f.local_date ASC, f.event_name ASC"
    ))
}
