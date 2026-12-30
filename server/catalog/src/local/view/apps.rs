//! The player apps' reads of one person's library: the reads a Subsonic or
//! Jellyfin list makes with the caller's view, the albums it keeps of
//! rows read by id, and the key its `lastModified` moves with. The lists
//! themselves are in `player.rs`, each statement a family over
//! `holdings::sql::Keep` whose `Everything` text is the read as it is with
//! no view: a caller who sees the whole library and removed nothing pays
//! one head seek in the read's own snapshot and nothing else.

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;
use rusqlite::types::Value;

use super::sql::{RandomPick, ViewRule, ViewWalkRule, view_random_tracks};
use super::tracks::sql::{CheckpointOrder, view_track_marks, view_tracks_from};
use super::{LibraryView, Seen, album_places_known_on_conn, album_places_on_conn};
use crate::local::models::LibraryPlace;
use crate::local::player::{PlayerTrack, first_text};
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

/// Which of the tracks `ids` the person of `view` does not see though their
/// library shows the album, and whether each waits for an admin, in `conn`'s
/// snapshot. Nothing to read for a person who sees every song of their
/// albums.
pub(crate) fn hidden_tracks_on_conn(
    conn: &Connection,
    view: &LibraryView,
    ids: &[String],
) -> rusqlite::Result<HashMap<String, LibraryPlace>> {
    match Seen::with_marks(conn, view)? {
        Some(seen) => hidden_tracks(conn, &seen, ids.iter()),
        None => Ok(HashMap::new()),
    }
}

/// [`hidden_tracks_on_conn`] for a view already read.
pub(crate) fn hidden_tracks<'a>(
    conn: &Connection,
    seen: &Seen,
    ids: impl IntoIterator<Item = &'a String>,
) -> rusqlite::Result<HashMap<String, LibraryPlace>> {
    if !seen.by_song() {
        return Ok(HashMap::new());
    }
    let list = json_list(&ids.into_iter().collect::<Vec<_>>())?;
    let hidden = seen.rows(
        conn,
        super::sql::HIDDEN_AMONG.text(),
        &[list],
        super::sql::HiddenTrack::read,
    )?;
    Ok(hidden
        .into_iter()
        .map(|row| {
            let place = if row.asked {
                LibraryPlace::Waiting
            } else {
                LibraryPlace::OnServer
            };
            (row.track_id, place)
        })
        .collect())
}

/// Where each of the tracks `ids` the server knows stands for the person of
/// `view`, in `conn`'s snapshot: where its album does, but for a song they
/// lack or wait for on an album their library shows.
pub fn song_places_on_conn(
    conn: &Connection,
    view: &LibraryView,
    ids: &[String],
) -> rusqlite::Result<HashMap<String, LibraryPlace>> {
    let placed = droppedneedle_library::holdings::placed_songs(conn, ids)?;
    let albums: Vec<String> = placed.iter().map(|placed| placed.album.clone()).collect();
    let on_albums = album_places_on_conn(conn, view, &albums)?;
    let mut places = HashMap::with_capacity(ids.len());
    for album in placed {
        if let Some(place) = on_albums.get(&album.album) {
            places.extend(album.tracks.into_iter().map(|track| (track, *place)));
        }
    }
    places.extend(hidden_tracks_on_conn(conn, view, ids)?);
    Ok(places)
}

/// The streamable songs of one album a person does not see.
pub(crate) struct HiddenPart {
    pub(crate) tracks: i64,
    pub(crate) seconds: f64,
    pub(crate) bytes: i64,
}

/// The streamable songs of each of `albums` the person of `view` does not
/// see though their library shows the album; albums they see all of are
/// absent.
pub(crate) fn hidden_songs_on_conn(
    conn: &Connection,
    view: &LibraryView,
    albums: &[String],
) -> rusqlite::Result<HashMap<String, HiddenPart>> {
    let Some(seen) = Seen::with_marks(conn, view)? else {
        return Ok(HashMap::new());
    };
    let hidden = seen.rows(
        conn,
        super::sql::HIDDEN_ON_ALBUMS.text(),
        &[json_list(albums)?],
        super::sql::HiddenSongs::read,
    )?;
    Ok(hidden
        .into_iter()
        .map(|row| {
            let part = HiddenPart {
                tracks: row.tracks,
                seconds: row.seconds,
                bytes: row.bytes,
            };
            (row.album_id, part)
        })
        .collect())
}

fn json_list<S: serde::Serialize>(ids: &[S]) -> rusqlite::Result<Value> {
    serde_json::to_string(ids)
        .map(Value::Text)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

/// Drop the tracks of `rows` the view `seen` does not keep: on an album it
/// does not keep, or not seen themselves.
pub(crate) fn keep_tracks<T>(
    conn: &Connection,
    seen: &Seen,
    rows: &mut Vec<T>,
    album_of: impl Fn(&T) -> &String,
    id_of: impl Fn(&T) -> &String,
) -> rusqlite::Result<()> {
    keep_by_album(conn, seen, rows, album_of)?;
    let hidden = hidden_tracks(conn, seen, rows.iter().map(&id_of))?;
    rows.retain(|row| !hidden.contains_key(id_of(row)));
    Ok(())
}

/// Draws of random search keys before a random page sorts instead.
const DRAW_ROUNDS: usize = 4;

/// How many search keys a random page needs per track it asks for before
/// it draws them: below this the library is small enough to sort.
const DRAW_HEADROOM: u128 = 4;

/// Every `step`-th search key `found` answers, kept while walking.
fn checkpoints(mut found: rusqlite::Rows<'_>, step: usize) -> rusqlite::Result<Vec<u64>> {
    let mut marks = Vec::new();
    let mut walked = 0_usize;
    while let Some(row) = found.next()? {
        if walked.is_multiple_of(step) {
            marks.push(unsigned(row.get::<_, i64>(0)?));
        }
        walked += 1;
    }
    Ok(marks)
}

/// The player track pages' own shortcuts.
impl LocalCatalog {
    /// Drop the tracks of `rows` (read whatever the library holds) the person
    /// of `view` does not see though their library shows the album.
    pub async fn without_hidden(
        &self,
        view: &LibraryView,
        rows: Vec<PlayerTrack>,
    ) -> Result<Vec<PlayerTrack>, StoreError> {
        let view = view.clone();
        self.read("player.tracks_hidden", move |conn| {
            let ids: Vec<String> = rows.iter().map(|track| track.id.clone()).collect();
            let hidden = hidden_tracks_on_conn(conn, &view, &ids)?;
            Ok(rows
                .into_iter()
                .filter(|track| !hidden.contains_key(&track.id))
                .collect())
        })
        .await
    }

    /// A deep page in insertion or title order, for the player apps' full
    /// syncs, read with the head in one read. A view that narrows nothing
    /// starts from everyone's checkpoint in either order: every `every`-th
    /// streamable track, remembered per catalog revision. A narrowed view
    /// starts from its own checkpoint: every `every`-th track it keeps in
    /// that order, remembered per catalog revision and change of the
    /// person's library. A warm narrowed page reads its marks and its page
    /// in one snapshot; a cold one is empty at once past its last track.
    /// Either way the page walks fewer than `every` tracks before it starts.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn view_page_from(
        &self,
        view: &LibraryView,
        order: CheckpointOrder,
        limit: u64,
        offset: u64,
        every: u64,
        page: impl FnOnce(&Seen) -> String + Send + 'static,
        values: Vec<Value>,
    ) -> Result<(Vec<String>, Seen), StoreError> {
        let every = every.max(1);
        let step = usize::try_from(every).unwrap_or(usize::MAX);
        let at = usize::try_from(offset / every).unwrap_or(usize::MAX);
        let skip = offset % every;
        let (asked, memo) = (view.clone(), self.catalog_memo());
        let (everyone, seen, revision, page) = self
            .read("player.tracks", move |conn| {
                let seen = Seen::rule_in(conn, &asked)?;
                let revision: i64 = scalar(conn, sql::CATALOG_REVISION.text(), &[])?;
                if seen.is_everything() {
                    let key = format!("player.tracks.checkpoints {order:?} {step}");
                    let marks = match memo.recall_counted(revision, &key) {
                        Some(marks) => marks,
                        None => {
                            let marks = if order == CheckpointOrder::Title {
                                let mut keys = conn.prepare_cached(&view_track_marks(
                                    order,
                                    ViewWalkRule::Everything,
                                ))?;
                                checkpoints(keys.raw_query(), step)?
                            } else {
                                let mut keys =
                                    conn.prepare_cached(sql::PLAYER_NATURAL_KEYS.text())?;
                                checkpoints(keys.raw_query(), step)?
                            };
                            memo.keep_counted(revision, key, marks.clone());
                            marks
                        }
                    };
                    // No checkpoint there: the offset is past the last track.
                    let ids = match marks.get(at) {
                        Some(&from) => seen.rows(
                            conn,
                            &view_tracks_from(order, ViewWalkRule::Everything),
                            &[count(from), count(limit), count(skip)],
                            first_text,
                        )?,
                        None => Vec::new(),
                    };
                    return Ok((Some(ids), seen, revision, None));
                }
                let key = seen.remembered_as(
                    seen.rule(),
                    &format!("player.tracks.marks {order:?} {step}"),
                );
                if let Some(key) = key.as_deref()
                    && let Some(marks) = memo.recall_counted(revision, key)
                {
                    let ids = match marks.get(at) {
                        Some(&from) => {
                            let rule = seen.walk_rule(false);
                            seen.rows(
                                conn,
                                &view_tracks_from(order, rule),
                                &[count(from), count(limit), count(skip)],
                                first_text,
                            )?
                        }
                        None => Vec::new(),
                    };
                    return Ok((Some(ids), seen, revision, None));
                }
                Ok((None, seen, revision, Some((page, values))))
            })
            .await?;
        let (Some((page, values)), None) = (page, &everyone) else {
            return Ok((everyone.unwrap_or_default(), seen));
        };
        let marks_key = format!("player.tracks.marks {order:?} {step}");
        let Some(key) = seen.remembered_as(seen.rule(), &marks_key) else {
            let text = page(&seen);
            let ids = self.seen_ids("player.tracks", &seen, text, values).await?;
            return Ok((ids, seen));
        };
        if offset >= self.stats(view).await?.total_tracks {
            return Ok((Vec::new(), seen));
        }
        let rule = seen.walk_rule(false);
        let reader = seen.clone();
        let marks = self
            .totals_at(Some(revision), key, "player.tracks.marks", move |conn| {
                let mut keys = conn.prepare_cached(&view_track_marks(order, rule))?;
                reader.bind(&mut keys, &[])?;
                checkpoints(keys.raw_query(), step)
            })
            .await?;
        let Some(&from) = marks.get(at) else {
            return Ok((Vec::new(), seen));
        };
        let ids = self
            .seen_ids(
                "player.tracks.from",
                &seen,
                view_tracks_from(order, rule),
                vec![count(from), count(limit), count(skip)],
            )
            .await?;
        if !ids.is_empty() {
            return Ok((ids, seen));
        }
        // Short of its last track, an empty page means the checkpoint's
        // track went since the marks were read: the page from the start
        // answers instead.
        let text = page(&seen);
        let ids = self.seen_ids("player.tracks", &seen, text, values).await?;
        Ok((ids, seen))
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
                            &view_random_tracks(if seen.by_song() {
                                RandomPick::PlayerMembersSongs
                            } else {
                                RandomPick::PlayerMembers
                            }),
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
