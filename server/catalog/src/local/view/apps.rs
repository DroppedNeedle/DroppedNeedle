//! The player apps' reads of one person's library: the reads a Subsonic or
//! Jellyfin list makes with the caller's view, the albums it keeps of
//! rows read by id, and the key its `lastModified` moves with. The lists
//! themselves are in `player.rs`, each statement a family over
//! `holdings::sql::Keep` whose `Everything` text is the read as it is with
//! no view: a caller who sees the whole library and removed nothing pays
//! one head seek in the read's own snapshot and nothing else.

use std::collections::HashSet;

use rusqlite::Connection;
use rusqlite::types::Value;

use super::sql::{RandomPick, ViewRule, view_random_tracks};
use super::{LibraryView, Seen, album_places_known_on_conn};
use crate::local::models::LibraryPlace;
use crate::local::player::first_text;
use crate::local::sql;
use crate::local::store::{LocalCatalog, count, rows, scalar, unsigned};
use crate::local::stores::StoreError;

impl LocalCatalog {
    /// The ids `statement` answers over `values` for `view`, read with the
    /// view's head in one snapshot, and the view as it was read.
    pub(crate) async fn kept_ids(
        &self,
        name: &'static str,
        view: &LibraryView,
        statement: impl FnOnce(&Seen) -> String + Send + 'static,
        values: Vec<Value>,
    ) -> Result<(Vec<String>, Seen), StoreError> {
        let view = view.clone();
        self.read(name, move |conn| {
            let seen = Seen::rule_in(conn, &view)?;
            let ids = seen.rows(conn, &statement(&seen), &values, first_text)?;
            Ok((ids, seen))
        })
        .await
    }

    /// The ids `text` answers over `values` for a view already read.
    pub(crate) async fn seen_ids(
        &self,
        name: &'static str,
        seen: &Seen,
        text: String,
        values: Vec<Value>,
    ) -> Result<Vec<String>, StoreError> {
        let seen = seen.clone();
        self.read(name, move |conn| {
            seen.rows(conn, &text, &values, first_text)
        })
        .await
    }

    /// The count `text` answers over `values` for a view already read.
    pub(crate) async fn seen_count(
        &self,
        name: &'static str,
        seen: &Seen,
        text: String,
        values: Vec<Value>,
    ) -> Result<u64, StoreError> {
        let seen = seen.clone();
        self.read(name, move |conn| seen.scalar::<i64>(conn, &text, &values))
            .await
            .map(unsigned)
    }

    /// The catalog revision and what `view` adds to it: nothing where it
    /// narrows nothing, else the person's library at its latest change.
    /// Together they move whenever the lists `view` keeps can change.
    pub async fn revision_of(&self, view: &LibraryView) -> Result<(i64, String), StoreError> {
        let view = view.clone();
        self.read("player.revision", move |conn| {
            let revision = scalar(conn, sql::CATALOG_REVISION.text(), &[])?;
            Ok((revision, Seen::rule_in(conn, &view)?.memo_key()))
        })
        .await
    }
}

/// Drop the `rows` whose album (`album_of`) the view `seen` does not keep,
/// read in `conn`'s snapshot: the filter of the player reads by id. A view
/// that narrows nothing keeps every row and reads nothing.
pub(crate) fn keep_by_album<T>(
    conn: &Connection,
    seen: &Seen,
    rows: &mut Vec<T>,
    album_of: impl Fn(&T) -> &String,
) -> rusqlite::Result<()> {
    if seen.is_everything() {
        return Ok(());
    }
    let mut ids: Vec<String> = rows.iter().map(|row| album_of(row).clone()).collect();
    ids.sort_unstable();
    ids.dedup();
    let kept: HashSet<String> = album_places_known_on_conn(conn, seen, &ids)?
        .into_iter()
        .filter(|(_, place)| *place == LibraryPlace::Yours)
        .map(|(id, _)| id)
        .collect();
    rows.retain(|row| kept.contains(album_of(row)));
    Ok(())
}

/// Draws of random search keys before a random page sorts instead.
const DRAW_ROUNDS: usize = 4;

/// How many search keys a random page needs per track it asks for before
/// it draws them: below this the library is small enough to sort.
const DRAW_HEADROOM: u128 = 4;

/// The whole library's own shortcuts for a player track page: taken only
/// where the caller's view narrows nothing, each reading the head in its
/// own read so everyone else falls back to the page with their view.
impl LocalCatalog {
    /// A page of the whole library in insertion order at a deep `offset`:
    /// it starts from the checkpoint at or before it, so it walks fewer
    /// than `every` keys before the page. The checkpoints, every
    /// `every`-th search key, are read once per catalog revision. `None`
    /// when `view` narrows the library: the checkpoints count everyone's.
    pub(crate) async fn natural_page_from(
        &self,
        view: &LibraryView,
        limit: u64,
        offset: u64,
        every: u64,
    ) -> Result<Option<(Vec<String>, Seen)>, StoreError> {
        if !view.may_be_everything() {
            return Ok(None);
        }
        let every = every.max(1);
        let step = usize::try_from(every).unwrap_or(usize::MAX);
        let marks = self
            .totals(
                format!("player.tracks.checkpoints {step}"),
                "player.tracks.checkpoints",
                move |conn| {
                    let keys = rows(conn, sql::PLAYER_NATURAL_KEYS.text(), &[], |row| {
                        row.get::<_, i64>(0)
                    })?;
                    Ok(keys.into_iter().step_by(step).map(unsigned).collect())
                },
            )
            .await?;
        let at = usize::try_from(offset / every).unwrap_or(usize::MAX);
        let from = marks.get(at).copied();
        let values = from.map(|from| {
            vec![
                count(from),
                count(from),
                count(limit),
                count(offset % every),
            ]
        });
        let view = view.clone();
        let (ids, seen) = self
            .read("player.tracks", move |conn| {
                let seen = Seen::rule_in(conn, &view)?;
                let ids = match values {
                    Some(values) if seen.is_everything() => rows(
                        conn,
                        sql::PLAYER_NATURAL_PAGE_FROM.text(),
                        &values,
                        first_text,
                    )?,
                    // No checkpoint there: the offset is past the last
                    // track, of everyone's library and so of any view's.
                    _ => Vec::new(),
                };
                Ok((ids, seen))
            })
            .await?;
        Ok((seen.is_everything() || from.is_none()).then_some((ids, seen)))
    }

    /// `limit` streamable tracks picked at random from `view`, in the order
    /// drawn, without sorting every track: for the whole library and
    /// high-share narrowed views, search keys are drawn between the lowest
    /// and highest and kept when streamable and shown by `view`; for small
    /// own libraries (at most 2,000 albums), tracks are picked directly from
    /// the person's own albums; for an empty view, returns empty at once.
    /// `None` when too few are found after a few draws or for non-player
    /// views: the caller sorts instead.
    pub(crate) async fn drawn_tracks(
        &self,
        view: &LibraryView,
        limit: u64,
    ) -> Result<Option<(Vec<String>, Seen)>, StoreError> {
        let span = self
            .totals(
                "player.tracks.key_span".to_owned(),
                "player.tracks.key_span",
                |conn| {
                    let keys = rows(conn, sql::TRACK_KEY_SPAN.text(), &[], |row| {
                        row.get::<_, i64>(0)
                    })?;
                    Ok(keys.into_iter().map(unsigned).collect())
                },
            )
            .await?;
        let (Some(&low), Some(&high)) = (span.first(), span.last()) else {
            return Ok(None);
        };
        let width = u128::from(high.saturating_sub(low)) + 1;
        if limit == 0 || width < u128::from(limit) * DRAW_HEADROOM {
            return Ok(None);
        }
        let wanted = usize::try_from(limit).unwrap_or(usize::MAX);
        let mut drawn = HashSet::new();
        let mut picked = Vec::new();
        let mut known: Option<Seen> = None;
        for _ in 0..DRAW_ROUNDS {
            let missing = wanted - picked.len();
            let mut batch = Vec::new();
            while batch.len() < missing * 2 + 8 && (drawn.len() as u128) < width {
                let key = low + (uuid::Uuid::new_v4().as_u128() % width) as u64;
                if drawn.insert(key) {
                    batch.push(key);
                }
            }
            let list = serde_json::to_string(&batch)
                .map_err(|error| StoreError::Internal(format!("drawn keys: {error}")))?;
            let view = view.clone();
            let was = known.take();
            let (found, seen, done) = self
                .read("player.tracks.drawn", move |conn| {
                    let seen = match was {
                        Some(seen) => seen,
                        None => Seen::rule_in(conn, &view)?,
                    };
                    if seen.is_empty() {
                        return Ok((Vec::new(), seen, true));
                    }
                    if seen.rule() == ViewRule::Mine && !seen.is_whole() && seen.rows <= 2000.0 {
                        let found = seen.rows(
                            conn,
                            &view_random_tracks(RandomPick::PlayerMembers),
                            &[count(limit)],
                            first_text,
                        )?;
                        return Ok((found, seen, true));
                    }
                    if !matches!(seen.rule(), ViewRule::Everything | ViewRule::Mine) {
                        return Ok((Vec::new(), seen, false));
                    }
                    let text = sql::player_drawn_tracks(seen.keep());
                    let found = seen.rows(conn, &text, &[Value::Text(list)], first_text)?;
                    Ok((found, seen, false))
                })
                .await?;
            if done {
                return Ok(Some((found, seen)));
            }
            if !matches!(seen.rule(), ViewRule::Everything | ViewRule::Mine) {
                return Ok(None);
            }
            picked.extend(found.into_iter().take(missing));
            if picked.len() == wanted {
                return Ok(Some((picked, seen)));
            }
            known = Some(seen);
        }
        Ok(None)
    }
}
