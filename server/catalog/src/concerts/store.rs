//! SQLite access for the concerts feed.
//!
//! Tables: `catalog_live_event_feed` is the shared feed, one row per
//! (source, listing, artist) so a festival bill shows up under every
//! followed co-headliner; `catalog_artist_event_checks` is the per-artist
//! sweep cursor, one per source; `catalog_artist_event_resolutions` and
//! `catalog_artist_event_source_ids` cache each source's resolution
//! (negative ones too, so the seven-day TTL applies to "not on Ticketmaster"
//! as well); `catalog_event_cities` and `catalog_event_seen_marks` are per
//! user. Times are unix milliseconds.
//!
//! Reads go through the pool. Writes go through the writer lane: the sweep
//! on the background lane, user actions on the foreground lane. No network
//! call ever happens inside a write.

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension as _, params};

use super::matching::{EventRow, MatchBasis, StoredConcert, SweepArtist};
use super::models::{EventCity, EventSource};
use super::providers::Resolution;
use super::sql;
use crate::local::view::LibraryView;
use crate::local::view::kept::mine_rows;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use rusqlite::types::Value;

/// A store failure. The text goes to the log only.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Lock contention outlived the busy timeout; the caller may retry.
    #[error("database busy during {0}")]
    Busy(String),
    /// Anything else.
    #[error("concerts store failure: {0}")]
    Internal(String),
}

impl From<DbError> for StoreError {
    fn from(error: DbError) -> Self {
        match error {
            DbError::Busy { operation } => Self::Busy(operation),
            other => Self::Internal(other.to_string()),
        }
    }
}

fn stored_concert(row: sql::FeedColumns) -> StoredConcert {
    StoredConcert {
        event: EventRow {
            source: row.source,
            source_event_id: row.source_event_id,
            artist_mbid_lower: row.artist_mbid_lower,
            artist_name: row.artist_name,
            event_name: row.event_name,
            local_date: row.local_date,
            status: row.status,
            confidence: row.match_confidence,
            venue_name: row.venue_name,
            city: row.city,
            region: row.region,
            country_code: row.country_code,
            latitude: row.latitude,
            longitude: row.longitude,
            start_text: row.start_text,
            ticket_url: row.ticket_url,
        },
        artist_mbid: row.link_mbid,
        first_seen: row.discovered_at.0,
    }
}

/// One artist's last sweep check on a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckState {
    /// Lowercase artist MBID.
    pub artist_mbid_lower: String,
    /// When the check ran, unix milliseconds.
    pub last_checked_at: i64,
    /// Whether the source answered (`None` for a legacy cursor without one).
    pub last_status: Option<CheckOutcome>,
}

/// One artist's cached resolution on a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolutionState {
    /// Lowercase artist MBID.
    pub artist_mbid_lower: String,
    /// How the artist resolved.
    pub basis: MatchBasis,
    /// When the resolution was cached, unix milliseconds.
    pub resolved_at: i64,
}

/// The concerts tables in the application database.
#[derive(Clone, Debug)]
pub struct ConcertsStore {
    db: Db,
}

impl ConcertsStore {
    /// Store over the serving runtime's database.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    async fn read<R, F>(&self, name: &'static str, op: F) -> Result<R, StoreError>
    where
        F: FnOnce(&Connection) -> Result<R, DbError> + Send + 'static,
        R: Send + 'static,
    {
        self.db.read(name, op).await.map_err(StoreError::from)
    }

    // -- sweep set -----------------------------------------------------------

    /// Every distinct followed artist, keyed by lowercase MBID.
    pub async fn followed_artists(&self) -> Result<Vec<SweepArtist>, StoreError> {
        self.read("concerts followed artists", |conn| {
            let artists = conn
                .prepare_cached(sql::FOLLOWED_ARTISTS.text())?
                .query_map([], sql::FollowedArtist::read)?
                .map(|row| {
                    row.map(|row| SweepArtist {
                        mbid: row.artist_mbid,
                        mbid_lower: row.artist_mbid_lower,
                        name: row.artist_name,
                        followed: true,
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(artists)
        })
        .await
    }

    /// Every library artist with a MusicBrainz identity that leads or is
    /// credited on a live album with indexed tracks (library sweep scope).
    pub async fn library_artists(&self) -> Result<Vec<SweepArtist>, StoreError> {
        self.read("concerts library artists", |conn| {
            let artists = conn
                .prepare_cached(sql::LIBRARY_ARTISTS.text())?
                .query_map([], sql::LibraryArtist::read)?
                .map(|row| {
                    row.map(|row| SweepArtist {
                        mbid: row.mbid,
                        mbid_lower: row.mbid_lower,
                        name: row.name,
                        followed: false,
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(artists)
        })
        .await
    }

    /// Lowercase MBID to last check on `source` in unix milliseconds, for
    /// least-recently-checked-first rotation. Never-checked artists are absent.
    pub async fn cursor_ages(
        &self,
        source: EventSource,
    ) -> Result<HashMap<String, i64>, StoreError> {
        self.read("concerts cursor ages", move |conn| {
            let ages = conn
                .prepare_cached(sql::CURSOR_AGES.text())?
                .query_map(params![source], sql::CursorAge::read)?
                .map(|row| row.map(|row| (row.artist_mbid_lower, row.last_checked_at.0)))
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            Ok(ages)
        })
        .await
    }

    /// Last check time and outcome for artists on `source` checked since
    /// `since_ms` (unix milliseconds, exclusive).
    pub async fn check_states(
        &self,
        source: EventSource,
        since_ms: i64,
    ) -> Result<Vec<CheckState>, StoreError> {
        self.read("concerts check states", move |conn| {
            let states = conn
                .prepare_cached(sql::CHECK_STATES.text())?
                .query_map(params![source, since_ms], sql::CheckStateRow::read)?
                .map(|row| {
                    row.map(|row| CheckState {
                        artist_mbid_lower: row.artist_mbid_lower,
                        last_checked_at: row.last_checked_at.0,
                        last_status: row.last_status,
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(states)
        })
        .await
    }

    /// Cached resolutions on `source` fresh since `since_ms` or with a check
    /// since `since_ms` (unix milliseconds, exclusive).
    pub async fn resolution_states(
        &self,
        source: EventSource,
        since_ms: i64,
    ) -> Result<Vec<ResolutionState>, StoreError> {
        self.read("concerts resolution states", move |conn| {
            let states = conn
                .prepare_cached(sql::RESOLUTION_STATES.text())?
                .query_map(params![source, since_ms], sql::ResolutionStateRow::read)?
                .map(|row| {
                    row.map(|row| ResolutionState {
                        artist_mbid_lower: row.artist_mbid_lower,
                        basis: row.match_basis,
                        resolved_at: row.resolved_at.0,
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(states)
        })
        .await
    }

    /// Users following an artist, for the `concerts_new` fan-out.
    pub async fn followers(&self, artist_mbid_lower: &str) -> Result<Vec<String>, StoreError> {
        let artist = artist_mbid_lower.to_owned();
        self.read("concerts followers", move |conn| {
            let users = conn
                .prepare_cached(sql::FOLLOWERS.text())?
                .query_map(params![artist], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(users)
        })
        .await
    }

    // -- source resolutions --------------------------------------------------

    /// An artist's cached resolution on `source` and when it was made (unix
    /// milliseconds), if any.
    pub async fn resolution(
        &self,
        source: EventSource,
        artist_mbid_lower: &str,
    ) -> Result<Option<(Resolution, i64)>, StoreError> {
        let artist = artist_mbid_lower.to_owned();
        self.read("concerts resolution", move |conn| {
            // Read the resolution header and its source ids under one snapshot
            // so a concurrent replacement cannot split them across versions.
            let Some(row) = conn
                .query_row(
                    sql::RESOLUTION.text(),
                    params![source, artist],
                    sql::ResolutionColumns::read,
                )
                .optional()?
            else {
                return Ok(None);
            };
            let ids = conn
                .prepare_cached(sql::RESOLUTION_IDS.text())?
                .query_map(params![source, artist], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            Ok(Some((
                Resolution {
                    basis: row.match_basis,
                    ids,
                },
                row.resolved_at.0,
            )))
        })
        .await
    }

    /// Cache a resolution on `source` (negative results included), stamped
    /// `now` in unix milliseconds. Its ids replace the old ones.
    pub async fn set_resolution(
        &self,
        source: EventSource,
        artist_mbid_lower: &str,
        resolution: Resolution,
        now: i64,
    ) -> Result<(), StoreError> {
        let artist = artist_mbid_lower.to_owned();
        self.db
            .write(Lane::Background, "concerts resolution", move |tx| {
                tx.execute(
                    sql::SAVE_RESOLUTION.text(),
                    params![source, artist, resolution.basis, Millis(now)],
                )?;
                tx.execute(sql::DELETE_RESOLUTION_IDS.text(), params![source, artist])?;
                for id in &resolution.ids {
                    tx.execute(
                        sql::INSERT_RESOLUTION_ID.text(),
                        params![source, artist, id],
                    )?;
                }
                Ok::<_, DbError>(())
            })
            .await
            .map_err(StoreError::from)
    }

    /// Forget an artist's cached resolution on `source` (its ids cascade).
    pub async fn delete_resolution(
        &self,
        source: EventSource,
        artist_mbid_lower: &str,
    ) -> Result<(), StoreError> {
        let artist = artist_mbid_lower.to_owned();
        self.db
            .write(Lane::Background, "concerts delete resolution", move |tx| {
                tx.execute(sql::DELETE_RESOLUTION.text(), params![source, artist])?;
                Ok::<_, DbError>(())
            })
            .await
            .map_err(StoreError::from)
    }

    // -- feed ----------------------------------------------------------------

    /// Every source's rows for one artist.
    pub async fn artist_events(
        &self,
        artist_mbid_lower: &str,
    ) -> Result<Vec<EventRow>, StoreError> {
        let artist = artist_mbid_lower.to_owned();
        let rows = self
            .read("concerts artist events", move |conn| {
                let rows = conn
                    .prepare_cached(sql::ARTIST_EVENTS.text())?
                    .query_map(params![artist], sql::FeedColumns::read)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            })
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| stored_concert(row).event)
            .collect())
    }

    /// Apply one source's sweep of one artist in one transaction: delete
    /// the vanished keys, upsert the current rows (keeping `discovered_at`
    /// on conflict), and stamp the artist's cursor for `source` ok, at
    /// `now` in unix milliseconds.
    pub async fn apply_sweep(
        &self,
        source: EventSource,
        artist_mbid_lower: &str,
        upserts: Vec<EventRow>,
        deletes: Vec<String>,
        now: i64,
    ) -> Result<(), StoreError> {
        let artist = artist_mbid_lower.to_owned();
        self.db
            .write(Lane::Background, "concerts apply sweep", move |tx| {
                for id in &deletes {
                    tx.execute(sql::DELETE_EVENT.text(), params![source, id, artist])?;
                }
                for row in &upserts {
                    tx.execute(
                        sql::UPSERT_EVENT.text(),
                        params![
                            row.source.as_str(),
                            row.source_event_id,
                            row.artist_mbid_lower,
                            row.artist_name,
                            row.event_name,
                            row.venue_name,
                            row.city,
                            row.region,
                            row.country_code,
                            row.latitude,
                            row.longitude,
                            row.start_text,
                            row.local_date,
                            row.status.as_str(),
                            row.ticket_url,
                            row.confidence.as_str(),
                            Millis(now),
                        ],
                    )?;
                }
                upsert_cursor(tx, source, &artist, now, CheckOutcome::Ok, None)?;
                Ok::<_, DbError>(())
            })
            .await
            .map_err(StoreError::from)
    }

    /// Record a failed check on the artist's cursor for `source` at `now`
    /// (unix milliseconds). The artist waits for the next sweep; there is no
    /// in-sweep retry.
    pub async fn record_failure(
        &self,
        source: EventSource,
        artist_mbid_lower: &str,
        error: String,
        now: i64,
    ) -> Result<(), StoreError> {
        let artist = artist_mbid_lower.to_owned();
        self.db
            .write(Lane::Background, "concerts record failure", move |tx| {
                upsert_cursor(tx, source, &artist, now, CheckOutcome::Error, Some(&error))?;
                Ok::<_, DbError>(())
            })
            .await
            .map_err(StoreError::from)
    }

    /// Delete rows dated strictly before `cutoff_local_date`.
    pub async fn prune_before(&self, cutoff_local_date: String) -> Result<usize, StoreError> {
        self.db
            .write(Lane::Background, "concerts prune", move |tx| {
                Ok::<_, DbError>(tx.execute(sql::PRUNE_EVENTS.text(), params![cutoff_local_date])?)
            })
            .await
            .map_err(StoreError::from)
    }

    /// Feed rows on or after `min_local_date`, oldest first. `user_id`
    /// narrows to that user's follows (carrying the follow's MBID);
    /// `None` reads the whole feed (library scope) with lowercase MBIDs,
    /// keeping what `view`'s library shows.
    pub async fn concerts(
        &self,
        user_id: Option<&str>,
        view: &LibraryView,
        min_local_date: &str,
    ) -> Result<Vec<StoredConcert>, StoreError> {
        let user_id = user_id.map(str::to_owned);
        let view = view.clone();
        let min_local_date = min_local_date.to_owned();
        let rows = self
            .read("concerts list", move |conn| {
                let rows = match &user_id {
                    Some(user_id) => conn
                        .prepare_cached(sql::FOLLOWED_FEED.text())?
                        .query_map(params![user_id, min_local_date], sql::FeedColumns::read)?
                        .collect::<rusqlite::Result<Vec<_>>>()?,
                    None => mine_rows(
                        conn,
                        &view,
                        sql::whole_feed,
                        &[Value::Text(min_local_date)],
                        sql::FeedColumns::read,
                    )?,
                };
                Ok(rows)
            })
            .await?;
        Ok(rows.into_iter().map(stored_concert).collect())
    }

    // -- per user ------------------------------------------------------------

    /// The user's cities in picker order.
    pub async fn cities(&self, user_id: &str) -> Result<Vec<EventCity>, StoreError> {
        let user_id = user_id.to_owned();
        self.read("concerts cities", move |conn| {
            let cities = conn
                .prepare_cached(sql::CITIES.text())?
                .query_map(params![user_id], sql::CityColumns::read)?
                .map(|row| {
                    row.map(|row| EventCity {
                        city_name: row.city_name,
                        latitude: row.latitude,
                        longitude: row.longitude,
                        radius_km: row.radius_km,
                        country_code: row.country_code,
                    })
                })
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(cities)
        })
        .await
    }

    /// Replace the user's cities. A repeated coordinate keeps its first entry.
    pub async fn replace_cities(
        &self,
        user_id: &str,
        cities: Vec<EventCity>,
    ) -> Result<(), StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .write(Lane::Foreground, "concerts replace cities", move |tx| {
                tx.execute(sql::DELETE_CITIES.text(), params![user_id])?;
                for (position, city) in cities.iter().enumerate() {
                    tx.execute(
                        sql::INSERT_CITY.text(),
                        params![
                            user_id,
                            city.city_name,
                            city.country_code,
                            city.latitude,
                            city.longitude,
                            city.radius_km,
                            position as i64,
                        ],
                    )?;
                }
                Ok::<_, DbError>(())
            })
            .await
            .map_err(StoreError::from)
    }

    /// When the user last opened the events page, in unix milliseconds; 0
    /// for never.
    pub async fn seen_at(&self, user_id: &str) -> Result<i64, StoreError> {
        let user_id = user_id.to_owned();
        let seen: Option<Millis> = self
            .read("concerts seen at", move |conn| {
                let seen = conn
                    .query_row(sql::SEEN_AT.text(), params![user_id], |row| row.get(0))
                    .optional()?;
                Ok(seen)
            })
            .await?;
        Ok(seen.map_or(0, |Millis(at)| at))
    }

    /// Stamp the user's seen marker at `now`, in unix milliseconds.
    pub async fn mark_seen(&self, user_id: &str, now: i64) -> Result<(), StoreError> {
        let user_id = user_id.to_owned();
        self.db
            .write(Lane::Foreground, "concerts mark seen", move |tx| {
                tx.execute(sql::MARK_SEEN.text(), params![user_id, Millis(now)])?;
                Ok::<_, DbError>(())
            })
            .await
            .map_err(StoreError::from)
    }
}

/// How an artist's last check ended, as its cursor row stores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckOutcome {
    /// The source answered.
    Ok,
    /// The check failed; its error text sits beside it.
    Error,
}

droppedneedle_kernel::spelled!(CheckOutcome {
    Ok => "ok",
    Error => "error",
});

fn upsert_cursor(
    tx: &rusqlite::Transaction<'_>,
    source: EventSource,
    artist_mbid_lower: &str,
    now: i64,
    outcome: CheckOutcome,
    error: Option<&str>,
) -> rusqlite::Result<()> {
    tx.execute(
        sql::UPSERT_CURSOR.text(),
        params![source, artist_mbid_lower, Millis(now), outcome, error],
    )?;
    Ok(())
}
