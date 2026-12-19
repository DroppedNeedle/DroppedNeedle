//! Identity lookups on [`LocalCatalog`]: identifier resolution for album
//! status and track resolution, membership, and the stats extras.
//!
//! Identifiers here are what a catalog page holds: a local album id, a
//! legacy alias, or a MusicBrainz release-group or release id (compared
//! case-insensitively through the `lower(...)` expression indexes on the
//! album identities). Retired (merged) albums resolve to the album they
//! merged into. Absence is an empty answer, never failure. Ownership and
//! open requests are the catalog pages' own reads, so a card and a
//! membership check never disagree.

use std::collections::{HashMap, HashSet};

use droppedneedle_kernel::db::statement::ListLen;
use rusqlite::types::Value;

use super::models::UnlinkedCopy;
use super::sql;
use super::store::{LocalCatalog, first, rows, texts, track_row, unsigned};
use super::stores::{ArtistRecord, StatsExtras, StoreError, TrackRecord};
use super::view::LibraryView;

/// Most ids bound into one `IN (...)` list.
const MAX_BINDS: usize = 500;

/// Lowercase, trimmed, de-duplicated, blanks dropped.
fn lowered(ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    ids.iter()
        .map(|id| id.trim().to_lowercase())
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .collect()
}

/// Which owners statement a lookup runs.
#[derive(Clone, Copy)]
enum Owners {
    /// By release group.
    Group,
    /// By release.
    Release,
}

impl LocalCatalog {
    /// Review, local-only and last-scan totals.
    pub async fn stats_extras(&self) -> Result<StatsExtras, StoreError> {
        let (reviews, guesses, not_found, looks_wrong, to_check, local_only, last_scan): (
            i64,
            i64,
            i64,
            i64,
            i64,
            i64,
            Option<f64>,
        ) = self
            .read("library.stats.extras", |conn| {
                let mut statement = conn.prepare_cached(sql::STATS_EXTRAS.text())?;
                statement.query_row([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                    ))
                })
            })
            .await?;
        Ok(StatsExtras {
            review_count: unsigned(reviews),
            guess_count: unsigned(guesses),
            not_found_count: unsigned(not_found),
            looks_wrong_count: unsigned(looks_wrong),
            check_count: unsigned(to_check),
            local_only_count: unsigned(local_only),
            last_scan_at: last_scan,
        })
    }

    /// `(album id, matched id)` pairs for one owners statement over
    /// lowercase ids, one read per chunk.
    async fn owners(
        &self,
        owners: Owners,
        lowered: &[String],
    ) -> Result<Vec<(String, String)>, StoreError> {
        let mut found = Vec::new();
        for chunk in lowered.chunks(MAX_BINDS) {
            let values = texts(chunk);
            found.extend(
                self.read("library.lookups.owners", move |conn| {
                    let len = ListLen::new(values.len());
                    let text = match owners {
                        Owners::Group => sql::owners_by_group(len),
                        Owners::Release => sql::owners_by_release(len),
                    };
                    rows(conn, &text, &values, |row| Ok((row.get(0)?, row.get(1)?)))
                })
                .await?,
            );
        }
        Ok(found)
    }

    /// `(album id, lowercase group)` for every album that owns one of
    /// `groups`, by the one ownership rule.
    pub async fn group_owners(
        &self,
        groups: &[String],
    ) -> Result<Vec<(String, String)>, StoreError> {
        self.owners(Owners::Group, &lowered(groups)).await
    }

    /// `(album id, lowercase release)` for every owned album identified as
    /// one of `releases`.
    pub(crate) async fn release_owners(
        &self,
        releases: &[String],
    ) -> Result<Vec<(String, String)>, StoreError> {
        self.owners(Owners::Release, releases).await
    }

    /// The one live local album each identifier names. Identifiers that
    /// name nothing, or a MusicBrainz id held by more than one album, are
    /// left out rather than guessed.
    pub async fn resolve_albums(
        &self,
        identifiers: &[String],
    ) -> Result<HashMap<String, String>, StoreError> {
        let mut seen = HashSet::new();
        let asked: Vec<String> = identifiers
            .iter()
            .filter(|identifier| seen.insert(identifier.as_str()))
            .cloned()
            .collect();
        let mut resolved = HashMap::new();
        let mut pending = Vec::new();
        // One statement answers a whole chunk of local ids and aliases.
        for chunk in asked.chunks(MAX_BINDS) {
            let values = texts(chunk);
            let answers: Vec<(String, Option<String>)> = self
                .read("library.lookups.direct", move |conn| {
                    rows(
                        conn,
                        &sql::current_albums(ListLen::new(values.len())),
                        &values,
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                })
                .await?;
            let mut answers: HashMap<String, Option<String>> = answers.into_iter().collect();
            for identifier in chunk {
                match answers.remove(identifier).flatten() {
                    Some(album_id) => {
                        resolved.insert(identifier.clone(), album_id);
                    }
                    None => pending.push(identifier.clone()),
                }
            }
        }
        if pending.is_empty() {
            return Ok(resolved);
        }
        // A MusicBrainz id resolves only when exactly one live album
        // holds it: several owners are separate editions, and picking
        // one would play the wrong copy.
        let needles = lowered(&pending);
        let mut candidates: HashMap<String, HashSet<String>> = HashMap::new();
        for owners in [Owners::Group, Owners::Release] {
            for (album_id, matched) in self.owners(owners, &needles).await? {
                candidates.entry(matched).or_default().insert(album_id);
            }
        }
        for identifier in pending {
            if let Some(albums) = candidates.get(&identifier.trim().to_lowercase())
                && albums.len() == 1
                && let Some(album_id) = albums.iter().next()
            {
                resolved.insert(identifier, album_id.clone());
            }
        }
        Ok(resolved)
    }

    /// Every live local album an identifier covers for the album status
    /// view: the album a local id or alias names, else every owned album
    /// holding the MusicBrainz release group (or release), ordered by id
    /// with the group's copy that playback opens first, else the group's
    /// live copy without files.
    pub async fn status_albums(&self, identifier: &str) -> Result<Vec<String>, StoreError> {
        if let Some(album_id) = self.current_album(identifier).await? {
            return Ok(vec![album_id]);
        }
        let needle = lowered(&[identifier.to_owned()]);
        let Some(group) = needle.first() else {
            return Ok(Vec::new());
        };
        for owners in [Owners::Group, Owners::Release] {
            let mut albums: Vec<String> = self
                .owners(owners, &needle)
                .await?
                .into_iter()
                .map(|(album_id, _)| album_id)
                .collect();
            if !albums.is_empty() {
                albums.sort();
                albums.dedup();
                if let Owners::Group = owners
                    && let Some(copy) = self.copy_of_group(group).await?
                    && let Some(at) = albums.iter().position(|album| *album == copy)
                {
                    let copy = albums.remove(at);
                    albums.insert(0, copy);
                }
                return Ok(albums);
            }
        }
        Ok(self.copy_of_group(group).await?.into_iter().collect())
    }

    /// Up to three owned albums with no MusicBrainz match whose folded
    /// title and album artist are the ones given, oldest first. A name is
    /// never proof, so this only points a person at a copy they may hold.
    pub async fn unlinked_copies(
        &self,
        title_folded: &str,
        artist_folded: &str,
    ) -> Result<Vec<UnlinkedCopy>, StoreError> {
        let values = texts(&[title_folded.to_owned(), artist_folded.to_owned()]);
        self.read("library.lookups.unlinked_copies", move |conn| {
            rows(conn, sql::UNLINKED_COPIES.text(), &values, |row| {
                let row = sql::UnlinkedCopyRow::read(row)?;
                Ok(UnlinkedCopy {
                    id: row.id,
                    title: row.title,
                    track_count: unsigned(row.track_count),
                    format: row.format,
                })
            })
        })
        .await
    }

    /// The album a lookup by one lowercase release group opens, with or
    /// without files, by the ranking playback and downloads share.
    async fn copy_of_group(&self, group: &str) -> Result<Option<String>, StoreError> {
        let values = vec![Value::Text(group.to_owned())];
        self.read("library.lookups.live_copy", move |conn| {
            first(conn, sql::LIVE_COPY_BY_GROUP.text(), &values, |row| {
                row.get(0)
            })
        })
        .await
    }

    /// The album each of `groups` (lowercase release groups) opens, by the
    /// ranking of [`Self::copy_of_group`], in one read. A group that opens
    /// none has no entry.
    pub(crate) async fn copies_of_groups(
        &self,
        groups: Vec<String>,
    ) -> Result<HashMap<String, String>, StoreError> {
        self.read("library.lookups.live_copies", move |conn| {
            let mut copies = HashMap::new();
            for group in groups {
                let values = vec![Value::Text(group.clone())];
                if let Some(album) = first(conn, sql::LIVE_COPY_BY_GROUP.text(), &values, |row| {
                    row.get(0)
                })? {
                    copies.insert(group, album);
                }
            }
            Ok(copies)
        })
        .await
    }

    /// The live album a local id or alias names now: the album itself, the
    /// album a merge pointed its alias at, or the album it was retired into.
    /// None when the id names nothing live.
    pub async fn current_album(&self, id: &str) -> Result<Option<String>, StoreError> {
        let values = vec![Value::Text(id.to_owned())];
        self.read("library.lookups.direct", move |conn| {
            first(conn, sql::CURRENT_ALBUM.text(), &values, |row| row.get(0))
        })
        .await
    }

    /// The live artist a local id or alias names now, in the same order as
    /// [`LocalCatalog::current_album`].
    pub async fn current_artist(&self, id: &str) -> Result<Option<String>, StoreError> {
        let values = vec![Value::Text(id.to_owned())];
        self.read("library.lookups.direct", move |conn| {
            first(conn, sql::CURRENT_ARTIST.text(), &values, |row| row.get(0))
        })
        .await
    }

    /// The live artist linked to a MusicBrainz artist id, compared without
    /// case. None when no live artist carries it.
    pub async fn artist_for_mbid(&self, mbid: &str) -> Result<Option<String>, StoreError> {
        let values = vec![Value::Text(mbid.to_owned())];
        self.read("library.lookups.artist_mbid", move |conn| {
            first(conn, sql::ARTIST_FOR_MBID.text(), &values, |row| row.get(0))
        })
        .await
    }

    /// The live artist linked to each of `mbids` that has one, in one read:
    /// by the MusicBrainz id lowercased.
    pub async fn artists_for_mbids(
        &self,
        mbids: &[String],
    ) -> Result<HashMap<String, String>, StoreError> {
        if mbids.is_empty() {
            return Ok(HashMap::new());
        }
        let values = vec![Value::Text(
            serde_json::to_string(mbids).unwrap_or_else(|_| "[]".to_owned()),
        )];
        let found = self
            .read("library.lookups.artist_mbids", move |conn| {
                rows(conn, sql::ARTISTS_FOR_MBIDS.text(), &values, |row| {
                    sql::ArtistForMbid::read(row).map(|found| (found.mbid, found.artist_id))
                })
            })
            .await?;
        Ok(found.into_iter().collect())
    }

    /// Live artists by id with their counts over the view, in `ids` order;
    /// unknown ids drop out.
    pub async fn artists_by_ids(
        &self,
        view: &LibraryView,
        ids: &[String],
    ) -> Result<Vec<ArtistRecord>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let view = view.clone();
        let wanted = ids.to_vec();
        self.read("library.artists.list", move |conn| {
            let seen = super::view::Seen::rule_in(conn, &view)?;
            super::sqlite::hydrate_artists_on_conn(conn, &seen, &wanted, false)
        })
        .await
    }

    /// The artists among `ids` that `view` keeps, in `ids` order, at most
    /// `limit`, each with the counts the view keeps. A narrowed view keeps
    /// an artist that leads or appears on one of its albums; one that
    /// narrows nothing keeps the first `limit`, as a read with no view.
    pub async fn kept_artists(
        &self,
        view: &LibraryView,
        ids: &[String],
        limit: usize,
    ) -> Result<Vec<ArtistRecord>, StoreError> {
        if ids.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let view = view.clone();
        let wanted = ids.to_vec();
        self.read("library.artists.list", move |conn| {
            let seen = super::view::Seen::rule_in(conn, &view)?;
            if seen.is_everything() {
                let first = &wanted[..limit.min(wanted.len())];
                return super::sqlite::hydrate_artists_on_conn(conn, &seen, first, false);
            }
            let mut artists = super::sqlite::hydrate_artists_on_conn(conn, &seen, &wanted, false)?;
            artists.retain(|artist| artist.album_count > 0 || artist.appearance_album_count > 0);
            artists.truncate(limit);
            Ok(artists)
        })
        .await
    }

    /// The release groups among `groups`, as the catalog spells them, that
    /// a live album with a folder image or an embedded picture is
    /// identified as.
    pub async fn release_groups_with_art(
        &self,
        groups: &[String],
    ) -> Result<HashSet<String>, StoreError> {
        self.each_with_art(groups, sql::group_art_in, "library.lookups.group_art")
            .await
    }

    /// The artists among `ids` with a live album of indexed tracks, led or
    /// credited, that has a folder image or an embedded picture.
    pub async fn artists_with_album_art(
        &self,
        ids: &[String],
    ) -> Result<HashSet<String>, StoreError> {
        self.each_with_art(ids, sql::artist_art_in, "library.lookups.artist_art")
            .await
    }

    /// The ids one of the art statements answers, one read per chunk.
    async fn each_with_art(
        &self,
        ids: &[String],
        statement: fn(ListLen) -> String,
        name: &'static str,
    ) -> Result<HashSet<String>, StoreError> {
        let mut found = HashSet::new();
        for chunk in ids.chunks(MAX_BINDS) {
            let values = texts(chunk);
            found.extend(
                self.read(name, move |conn| {
                    rows(
                        conn,
                        &statement(ListLen::new(values.len())),
                        &values,
                        |row| row.get::<_, String>(0),
                    )
                })
                .await?,
            );
        }
        Ok(found)
    }

    /// Streamable tracks of the albums, ordered by album id, disc, track.
    pub async fn album_tracks_batch(
        &self,
        album_ids: &[String],
    ) -> Result<Vec<TrackRecord>, StoreError> {
        let mut tracks = Vec::new();
        for chunk in album_ids.chunks(MAX_BINDS) {
            let values = texts(chunk);
            tracks.extend(
                self.read("library.lookups.tracks", move |conn| {
                    rows(
                        conn,
                        &sql::album_tracks_in(ListLen::new(values.len())),
                        &values,
                        track_row,
                    )
                })
                .await?,
            );
        }
        Ok(tracks)
    }
}
