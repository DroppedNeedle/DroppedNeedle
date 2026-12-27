//! Unified search: the library's `local_*` tables joined with MusicBrainz.
//!
//! MusicBrainz answers artists, albums and songs under a deadline, with a
//! stale copy standing in when it is down; library
//! copies attach their local id and the in-library flag, and library rows
//! MusicBrainz did not return still show. Every list ranks through one
//! [`ranking::rank`]: a library row that matches exactly or as a prefix comes
//! first, then a hit whose title is the query, whatever MusicBrainz scored
//! it (it scores an album's tributes and namesakes as high as the album),
//! then, for a person who follows ListenBrainz, what people listen to most
//! among the hits with a fair text score, and only then the text score.
//! Listens are ListenBrainz's counts for the album, or for the song (its
//! album's when it has none of its own), read from the cache only: a
//! count not held yet is fetched in the background for the next search.
//! Without counts the text score decides.
//! A dead MusicBrainz never fails a search: the library hits come back
//! with the bucket status saying why the rest is missing.
//!
//! Local matching is accent- and case-insensitive through the baseline folded
//! columns (`folded_name`, `title_folded`, ...): the query is folded with
//! the same [`fold_text`](droppedneedle_kernel::db::fold::fold_text) the writers
//! use, so a keyboard without accents still finds the artist, and a dash in
//! the query matches whichever dash the title was tagged with. Retired
//! (merged-away) artists and albums never match, and tracks outside the
//! `indexed` availability never match. Empty results are absence, never
//! failure.

mod ranking;

#[cfg(test)]
mod tests;

use std::time::Duration;

use droppedneedle_kernel::db::{Db, DbError};
use rusqlite::params;

use crate::local::models::LibraryPlace;
use crate::local::view::LibraryView;
use crate::metadata::Catalog;
use crate::metadata::search::{RemoteBucket, RemoteHit, RemoteState, SearchFlags, SearchIds};
use crate::metadata::song_links::{self, LinkUnread, SongLink};
use droppedneedle_providers::musicbrainz::OnEmpty;

use self::ranking::{
    Candidate, MAX_LOCAL_JOIN, album_words, art_missing, best, detect_top_result, empty_response,
    first_hits, join, join_page, kind_order, like_contains, like_prefix, match_score, one_per_mbid,
    ranked, remote_hits, slice_of, song_hits_with_view, song_item, status_of, with_grace,
    worst_status,
};
pub(crate) use self::ranking::{Rank, song_hits, song_query};
use super::models::{
    SearchBucketResponse, SearchKind, SearchLinkStatus, SearchRemoteStatus, SearchResponse,
    SearchResultItem, SearchScope, SuggestResponse, SuggestResult,
};
use super::{places, sql};

/// Score for an exact folded-title match. Also the top-result bar.
pub const SCORE_EXACT: i32 = 100;
/// Score for a folded-prefix match. Meets the top-result bar.
pub const SCORE_PREFIX: i32 = 90;
/// Score for a folded-substring match. Ranks, never headlines.
pub const SCORE_SUBSTRING: i32 = 70;
/// Score for a song matched only through its artist or album words.
pub const SCORE_OTHER_FIELD: i32 = 60;
/// The text score a hit needs before its listens rank it: a namesake that
/// barely matches never rises on another album's fame.
pub const LISTENS_FLOOR: i32 = 50;

/// A drill-down bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bucket {
    /// Local artists.
    Artists,
    /// Local albums.
    Albums,
    /// Local tracks.
    Tracks,
}

impl Bucket {
    /// Parse a bucket segment or filter token. Unknown names fail to `None`;
    /// handlers map that to 404 (path) or 400 (filter).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "artists" => Some(Self::Artists),
            "albums" => Some(Self::Albums),
            "tracks" => Some(Self::Tracks),
            _ => None,
        }
    }

    /// Canonical bucket name for echoes.
    pub fn name(self) -> &'static str {
        match self {
            Self::Artists => "artists",
            Self::Albums => "albums",
            Self::Tracks => "tracks",
        }
    }
}

/// Per-bucket caps for one unified search.
#[derive(Debug, Clone, Copy)]
pub struct BucketLimits {
    /// Max artists.
    pub artists: u32,
    /// Max albums.
    pub albums: u32,
    /// Max tracks.
    pub tracks: u32,
}

/// Unified search over one database plus MusicBrainz.
/// Clone shares the database handle and the catalog.
#[derive(Clone)]
pub struct SearchService {
    db: Db,
    remote: Catalog,
}

impl std::fmt::Debug for SearchService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchService").finish_non_exhaustive()
    }
}

/// How long a full search waits for MusicBrainz. Local hits never wait on it.
pub const FULL_SEARCH_DEADLINE: Duration = Duration::from_secs(6);
/// How long typeahead waits for MusicBrainz.
pub const SUGGEST_DEADLINE: Duration = Duration::from_secs(3);
/// How much longer a full search waits for MusicBrainz's songs once the
/// library and the artist and album legs are in. Songs are asked last, so
/// on a host that takes one call a second they would hold the page about
/// two seconds; past this the page answers with the songs bucket
/// `partial`, the fetch carries on into the cache, and the web UI asks
/// again for them.
pub const SONGS_GRACE: Duration = Duration::from_millis(300);

impl SearchService {
    /// Serve searches from this database, and from MusicBrainz through
    /// `remote`.
    pub fn new(db: Db, remote: Catalog) -> Self {
        Self { db, remote }
    }

    /// Ranked hits per selected bucket plus each bucket's standout hit.
    /// Each bucket joins MusicBrainz hits with the library's own (local
    /// copies attach their id and the in-library flag). Albums are ranked
    /// over every hit MusicBrainz's page holds before the cut, so an album
    /// its namesakes push down still shows. MusicBrainz's songs get
    /// [`SONGS_GRACE`] past the other legs, else the bucket answers
    /// `partial` with the library's songs. The library scope leaves
    /// MusicBrainz out. A blank-after-fold query matches nothing.
    pub async fn search(
        &self,
        query: &str,
        limits: BucketLimits,
        buckets: &[Bucket],
        scope: SearchScope,
        view: &LibraryView,
    ) -> Result<SearchResponse, DbError> {
        let user_id = view.user_id();
        let folded = droppedneedle_kernel::db::fold::fold_text(query);
        if folded.is_empty() {
            return Ok(empty_response(None));
        }
        let wants = |bucket: Bucket, limit: u32| buckets.contains(&bucket) && limit > 0;
        if scope == SearchScope::All
            && let Some(link) = song_links::parse(query)
        {
            if !wants(Bucket::Tracks, limits.tracks) {
                return Ok(empty_response(None));
            }
            return self.search_link(&link, limits.tracks, view).await;
        }
        let remote_wants =
            |bucket: Bucket, limit: u32| scope == SearchScope::All && wants(bucket, limit);
        let local = async {
            let mut check = Some(view);
            let mut all_yours = None;
            let artists = if wants(Bucket::Artists, limits.artists) {
                let (rows, seen) = self
                    .search_artists_page(&folded, limits.artists, 0, check.take())
                    .await?;
                all_yours = all_yours.or(seen);
                rows
            } else {
                Vec::new()
            };
            let albums = if wants(Bucket::Albums, limits.albums) {
                let (rows, seen) = self
                    .search_albums_page(&folded, limits.albums, 0, check.take())
                    .await?;
                all_yours = all_yours.or(seen);
                rows
            } else {
                Vec::new()
            };
            let tracks = if wants(Bucket::Tracks, limits.tracks) {
                let (rows, seen) = self
                    .search_tracks(&folded, limits.tracks, 0, check.take())
                    .await?;
                all_yours = all_yours.or(seen);
                rows
            } else {
                Vec::new()
            };
            Ok::<_, DbError>((artists, albums, tracks, all_yours))
        };
        let remote_artists = self.remote_bucket(
            Bucket::Artists,
            query,
            limits.artists,
            0,
            FULL_SEARCH_DEADLINE,
            OnEmpty::AskAgain,
            remote_wants(Bucket::Artists, limits.artists),
        );
        let remote_albums = self.remote_bucket(
            Bucket::Albums,
            query,
            limits.albums,
            0,
            FULL_SEARCH_DEADLINE,
            OnEmpty::AskAgain,
            remote_wants(Bucket::Albums, limits.albums),
        );
        let remote_tracks = self.remote_bucket(
            Bucket::Tracks,
            query,
            limits.tracks,
            0,
            FULL_SEARCH_DEADLINE,
            OnEmpty::AskAgain,
            remote_wants(Bucket::Tracks, limits.tracks),
        );
        // Songs alone have no other leg to wait behind.
        let grace = if remote_wants(Bucket::Artists, limits.artists)
            || remote_wants(Bucket::Albums, limits.albums)
        {
            SONGS_GRACE
        } else {
            FULL_SEARCH_DEADLINE
        };
        let ((local, remote_artists, remote_albums), remote_tracks) = with_grace(
            async { tokio::join!(local, remote_artists, remote_albums) },
            remote_tracks,
            grace,
        )
        .await;
        let (local_artists, local_albums, mut local_tracks, all_yours) = local?;
        let artist_status = status_of(remote_artists.as_ref());
        let album_status = status_of(remote_albums.as_ref());
        let (track_status, remote_tracks) = match remote_tracks {
            Some(bucket) => (status_of(bucket.as_ref()), remote_hits(bucket)),
            None => (SearchRemoteStatus::Partial, Vec::new()),
        };
        let (copies, _) =
            Box::pin(self.library_copies(&folded, &local_tracks, &remote_tracks, None)).await?;
        local_tracks.extend(copies);
        let mut artists = join(local_artists, first_hits(remote_artists, limits.artists));
        let mut albums = join(local_albums, remote_hits(remote_albums));
        let mut tracks = join(local_tracks, remote_tracks);
        self.apply_flags(&mut artists, &mut albums, &mut tracks)
            .await;
        if scope == SearchScope::All {
            // A search whose songs are late fills when they land.
            let fill = track_status != SearchRemoteStatus::Partial;
            self.apply_listens(user_id, &mut albums, &mut tracks, fill)
                .await;
        }
        let mut artists = best(artists, limits.artists, &folded);
        let mut albums = best(albums, limits.albums, &folded);
        let mut tracks = best(tracks, limits.tracks, &folded);
        let rows = artists.iter_mut().chain(&mut albums).chain(&mut tracks);
        places::mark(&self.db, view, all_yours, rows.collect()).await?;
        Ok(SearchResponse {
            top_artist: detect_top_result(&artists, &folded),
            top_album: detect_top_result(&albums, &folded),
            top_track: detect_top_result(&tracks, &folded),
            artists,
            albums,
            tracks,
            artist_status,
            album_status,
            track_status,
            link: None,
        })
    }

    /// The songs a song link names, the library's copies standing in for
    /// the ones it holds, up to `limit`. No other bucket is searched, and
    /// a search that asks for no songs reads no link.
    async fn search_link(
        &self,
        link: &SongLink,
        limit: u32,
        view: &LibraryView,
    ) -> Result<SearchResponse, DbError> {
        let bucket = match self
            .remote
            .search_song_link(link, FULL_SEARCH_DEADLINE)
            .await
        {
            Ok(bucket) => bucket,
            Err(LinkUnread::Unreadable) => {
                return Ok(empty_response(Some(SearchLinkStatus::Unreadable)));
            }
            Err(LinkUnread::NeedsSpotify) => {
                return Ok(empty_response(Some(SearchLinkStatus::NeedsSpotify)));
            }
        };
        let answered = matches!(bucket.state, RemoteState::Ok | RemoteState::Stale);
        let track_status = status_of(Some(&bucket));
        let remote = bucket.hits;
        let link = if remote.is_empty() && answered {
            SearchLinkStatus::NoMatch
        } else {
            SearchLinkStatus::Read
        };
        // Ranked against the song's own title, so the library's copies and
        // exact titles lead.
        let folded = remote
            .first()
            .map(|hit| droppedneedle_kernel::db::fold::fold_text(&hit.title))
            .unwrap_or_default();
        let (local, all_yours) =
            Box::pin(self.library_copies(&folded, &[], &remote, Some(view))).await?;
        let mut tracks = join(local, remote);
        self.apply_flags(&mut [], &mut [], &mut tracks).await;
        self.apply_listens(view.user_id(), &mut [], &mut tracks, true)
            .await;
        let mut tracks = best(tracks, limit, &folded);
        places::mark(&self.db, view, all_yours, tracks.iter_mut().collect()).await?;
        Ok(SearchResponse {
            top_track: tracks.first().cloned(),
            tracks,
            track_status,
            link: Some(link),
            ..empty_response(None)
        })
    }

    /// One page of one bucket: MusicBrainz joined with the library page at
    /// the same offset, falling back to the library's own page when
    /// MusicBrainz fails with nothing stale to show. The standout hit rides
    /// only the first page.
    pub async fn search_bucket(
        &self,
        bucket: Bucket,
        query: &str,
        limit: u32,
        offset: u32,
        view: &LibraryView,
    ) -> Result<SearchBucketResponse, DbError> {
        let folded = droppedneedle_kernel::db::fold::fold_text(query);
        let (mut results, status, all_yours) = if folded.is_empty() {
            (Vec::new(), SearchRemoteStatus::Ok, None)
        } else {
            self.bucket_page(bucket, query, &folded, limit, offset, view)
                .await?
        };
        places::mark(&self.db, view, all_yours, results.iter_mut().collect()).await?;
        let top_result = if offset == 0 {
            detect_top_result(&results, &folded)
        } else {
            None
        };
        Ok(SearchBucketResponse {
            bucket: bucket.name().to_owned(),
            limit,
            offset,
            results,
            top_result,
            status,
        })
    }

    async fn bucket_page(
        &self,
        bucket: Bucket,
        query: &str,
        folded: &str,
        limit: u32,
        offset: u32,
        view: &LibraryView,
    ) -> Result<(Vec<SearchResultItem>, SearchRemoteStatus, Option<bool>), DbError> {
        let remote = self
            .remote_bucket(
                bucket,
                query,
                limit,
                offset,
                FULL_SEARCH_DEADLINE,
                OnEmpty::AskAgain,
                true,
            )
            .await;
        let status = status_of(remote.as_ref());
        let answered = remote
            .as_ref()
            .is_some_and(|bucket| matches!(bucket.state, RemoteState::Ok | RemoteState::Stale));
        if !answered {
            let (local, all_yours) = match bucket {
                Bucket::Artists => {
                    let (rows, seen) = self
                        .search_artists_page(folded, limit, offset, Some(view))
                        .await?;
                    (one_per_mbid(rows), seen)
                }
                Bucket::Albums => {
                    let (rows, seen) = self
                        .search_albums_page(folded, limit, offset, Some(view))
                        .await?;
                    (one_per_mbid(rows), seen)
                }
                Bucket::Tracks => {
                    self.search_tracks(folded, limit, offset, Some(view))
                        .await?
                }
            };
            return Ok((local, status, all_yours));
        }
        // Library copies of the hits on this page attach their ids; the
        // local query is bounded, never the whole library.
        let (joined, page, all_yours) = match bucket {
            Bucket::Artists => {
                let (joined, seen) = self
                    .search_artists_page(folded, MAX_LOCAL_JOIN, 0, Some(view))
                    .await?;
                let page = match slice_of(&joined, limit, offset) {
                    Some(page) => page,
                    None => {
                        self.search_artists_page(folded, limit, offset, None)
                            .await?
                            .0
                    }
                };
                (joined, page, seen)
            }
            Bucket::Albums => {
                let (joined, seen) = self
                    .search_albums_page(folded, MAX_LOCAL_JOIN, 0, Some(view))
                    .await?;
                let page = match slice_of(&joined, limit, offset) {
                    Some(page) => page,
                    None => {
                        self.search_albums_page(folded, limit, offset, None)
                            .await?
                            .0
                    }
                };
                (joined, page, seen)
            }
            Bucket::Tracks => {
                let (mut joined, seen) = self
                    .search_tracks(folded, MAX_LOCAL_JOIN, 0, Some(view))
                    .await?;
                let page = match slice_of(&joined, limit, offset) {
                    Some(page) => page,
                    None => self.search_tracks(folded, limit, offset, None).await?.0,
                };
                let hits = first_hits(remote.clone(), limit);
                let prev: Vec<SearchResultItem> = joined.iter().chain(&page).cloned().collect();
                joined.extend(self.library_copies(folded, &prev, &hits, None).await?.0);
                (joined, page, seen)
            }
        };
        let mut candidates = join_page(&joined, page, first_hits(remote, limit));
        let (mut none, mut other) = (Vec::new(), Vec::new());
        let (artists, albums, tracks) = match bucket {
            Bucket::Artists => (&mut candidates, &mut none, &mut other),
            Bucket::Albums => (&mut none, &mut candidates, &mut other),
            Bucket::Tracks => (&mut none, &mut other, &mut candidates),
        };
        self.apply_flags(artists, albums, tracks).await;
        self.apply_listens(view.user_id(), albums, tracks, true)
            .await;
        let items = ranked(candidates, folded)
            .into_iter()
            .map(|(_, item)| item)
            .collect();
        Ok((items, status, all_yours))
    }

    /// Merged typeahead across buckets, best first. MusicBrainz adds
    /// artists and albums (60% of the limit each) under a short
    /// deadline. Short queries return empty; handlers enforce that first.
    pub async fn suggest(
        &self,
        query: &str,
        limit: u32,
        view: &LibraryView,
    ) -> Result<SuggestResponse, DbError> {
        let folded = droppedneedle_kernel::db::fold::fold_text(query);
        // A link opens on the search page, never in the dropdown.
        if folded.trim().len() < 2 || song_links::parse(query).is_some() {
            return Ok(SuggestResponse {
                results: Vec::new(),
                status: SearchRemoteStatus::Ok,
            });
        }
        let remote_limit = (limit * 3).div_ceil(5);
        let run_remote = folded.trim().chars().count() >= 3;
        let local = async {
            let (artists, all_yours) = self
                .search_artists_page(&folded, limit, 0, Some(view))
                .await?;
            let (albums, _) = self.search_albums_page(&folded, limit, 0, None).await?;
            let (tracks, _) = self.search_tracks(&folded, limit, 0, None).await?;
            Ok::<_, DbError>((artists, albums, tracks, all_yours))
        };
        let remote_artists_fut = async {
            if run_remote {
                self.remote_bucket(
                    Bucket::Artists,
                    query,
                    remote_limit,
                    0,
                    SUGGEST_DEADLINE,
                    OnEmpty::Stop,
                    true,
                )
                .await
            } else {
                None
            }
        };
        let remote_albums_fut = async {
            if run_remote {
                self.remote_bucket(
                    Bucket::Albums,
                    query,
                    remote_limit,
                    0,
                    SUGGEST_DEADLINE,
                    OnEmpty::Stop,
                    true,
                )
                .await
            } else {
                None
            }
        };
        let (local, remote_artists, remote_albums) =
            tokio::join!(local, remote_artists_fut, remote_albums_fut);
        let (local_artists, local_albums, tracks, all_yours) = local?;
        let status = worst_status(
            status_of(remote_artists.as_ref()),
            status_of(remote_albums.as_ref()),
        );
        let mut artists = join(local_artists, first_hits(remote_artists, remote_limit));
        let mut albums = join(local_albums, first_hits(remote_albums, remote_limit));
        self.apply_flags(&mut artists, &mut albums, &mut []).await;
        let mut tracks: Vec<Candidate> = tracks.into_iter().map(Candidate::local).collect();
        let rows = artists.iter_mut().chain(&mut albums).chain(&mut tracks);
        places::mark(
            &self.db,
            view,
            all_yours,
            rows.map(|row| &mut row.item).collect(),
        )
        .await?;
        let mut merged: Vec<(Rank, SuggestResult)> = [artists, albums, tracks]
            .into_iter()
            .flat_map(|bucket| {
                let mut bucket = ranked(bucket, &folded);
                bucket.truncate(limit as usize);
                bucket
            })
            .map(|(rank, item)| (rank, SuggestResult::from_item(item)))
            .collect();
        merged.sort_by_cached_key(|(rank, item)| {
            (
                std::cmp::Reverse(rank.across_buckets()),
                kind_order(item.kind),
                std::cmp::Reverse(rank.releases),
                droppedneedle_kernel::db::fold::fold_text(&item.title),
            )
        });
        merged.truncate(limit as usize);
        Ok(SuggestResponse {
            results: merged.into_iter().map(|(_, item)| item).collect(),
            status,
        })
    }

    /// One MusicBrainz bucket, or `None` when the bucket is not wanted.
    #[allow(clippy::too_many_arguments)]
    async fn remote_bucket(
        &self,
        bucket: Bucket,
        query: &str,
        limit: u32,
        offset: u32,
        deadline: Duration,
        on_empty: OnEmpty,
        wanted: bool,
    ) -> Option<RemoteBucket> {
        if !wanted || limit == 0 {
            return None;
        }
        let catalog = &self.remote;
        match bucket {
            Bucket::Artists => Some(
                catalog
                    .search_artists_remote(query, limit, offset, deadline, on_empty)
                    .await,
            ),
            Bucket::Albums => Some(
                catalog
                    .search_albums_remote(query, limit, offset, deadline, on_empty)
                    .await,
            ),
            Bucket::Tracks => Some(
                catalog
                    .search_tracks_remote(query, limit, offset, deadline, on_empty)
                    .await,
            ),
        }
    }

    /// Give albums and songs with a fair text score their ListenBrainz
    /// listens, for a person who follows ListenBrainz: an album its
    /// group's, a song its own recording's, else its album's. Counts come
    /// from the cache only; a count of zero is no count. Nothing is read,
    /// or fetched, for anyone else.
    async fn apply_listens(
        &self,
        _user_id: &str,
        albums: &mut [Candidate],
        tracks: &mut [Candidate],
        fill: bool,
    ) {
        let fair = |row: &&mut Candidate| row.score() >= LISTENS_FLOOR;
        let groups: Vec<String> = albums
            .iter()
            .chain(tracks.iter())
            .filter(|row| row.score() >= LISTENS_FLOOR)
            .filter_map(Candidate::release_group)
            .collect();
        let recordings: Vec<String> = tracks
            .iter()
            .filter(|row| row.score() >= LISTENS_FLOOR)
            .filter_map(Candidate::recording)
            .collect();
        if groups.is_empty() && recordings.is_empty() {
            return;
        }
        let upstream = self.remote.upstream();
        if upstream.listenbrainz().is_none() {
            return;
        }
        let (groups, recordings) = self
            .remote
            .cached_listen_counts(&groups, &recordings, fill)
            .await;
        let heard = |count: Option<&i64>| count.copied().filter(|count| *count > 0);
        for row in albums.iter_mut().chain(tracks.iter_mut()).filter(fair) {
            let own = heard(
                row.recording()
                    .and_then(|recording| recordings.get(&recording)),
            );
            let album = heard(row.release_group().and_then(|group| groups.get(&group)));
            row.listens = own.or(album);
        }
    }

    /// Fill in library flags for provider hits: owned artists and albums,
    /// and open requests for albums and songs the library lacks. A song the
    /// library holds already carries its library copy ([`Self::library_copies`]).
    async fn apply_flags(
        &self,
        artists: &mut [Candidate],
        albums: &mut [Candidate],
        tracks: &mut [Candidate],
    ) {
        let catalog = &self.remote;
        let ids = |rows: &[Candidate]| -> Vec<String> {
            rows.iter()
                .filter(|row| row.item.id.is_none())
                .filter_map(|row| row.item.musicbrainz_id.clone())
                .collect()
        };
        let (artist_ids, album_ids, track_ids) = (ids(artists), ids(albums), ids(tracks));
        let SearchFlags {
            artists: owned_artists,
            albums: (owned_albums, requested_albums),
            tracks: requested_tracks,
        } = catalog
            .search_flags(SearchIds {
                artists: &artist_ids,
                albums: &album_ids,
                tracks: &track_ids,
            })
            .await;
        let mbid = |item: &SearchResultItem| {
            item.musicbrainz_id
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        for row in artists.iter_mut().filter(|row| row.item.id.is_none()) {
            row.item.in_library = owned_artists.contains(&mbid(&row.item));
        }
        for row in albums.iter_mut().filter(|row| row.item.id.is_none()) {
            let mbid = mbid(&row.item);
            row.item.in_library = owned_albums.contains(&mbid);
            row.item.requested = !row.item.in_library && requested_albums.contains(&mbid);
        }
        for row in tracks.iter_mut().filter(|row| row.item.id.is_none()) {
            row.item.requested = requested_tracks.contains(&mbid(&row.item));
        }
    }

    /// The library's copies of the songs among `remote` that no row in
    /// `local` already names, so every song the library holds shows as its
    /// library copy and plays, never as a song to request. Read by the
    /// recording id pages use, scored against the folded query.
    async fn library_copies(
        &self,
        folded: &str,
        local: &[SearchResultItem],
        remote: &[RemoteHit],
        view: Option<&LibraryView>,
    ) -> Result<(Vec<SearchResultItem>, Option<bool>), DbError> {
        let known: std::collections::HashSet<String> = local
            .iter()
            .filter_map(|row| row.musicbrainz_id.as_deref())
            .map(|mbid| mbid.trim().to_ascii_lowercase())
            .collect();
        let mut wanted: Vec<String> = remote
            .iter()
            .map(|hit| hit.mbid.trim().to_ascii_lowercase())
            .filter(|mbid| !mbid.is_empty() && !known.contains(mbid))
            .collect();
        wanted.sort();
        wanted.dedup();
        if wanted.is_empty() {
            return Ok((Vec::new(), None));
        }
        let wanted_json = serde_json::to_string(&wanted).unwrap_or_else(|_| "[]".to_owned());
        let (exact, prefix, contains) = (
            folded.to_owned(),
            like_prefix(folded),
            like_contains(folded),
        );
        let view = view.cloned();
        let (rows, all_yours) = self
            .db
            .read("search.track_copies", move |conn| {
                let all_yours = places::check_everything(conn, view.as_ref())?;
                let rows = conn
                    .prepare_cached(sql::SONG_HITS_BY_RECORDING.text())?
                    .query_map(
                        params![
                            exact,
                            prefix,
                            contains,
                            wanted_json,
                            i64::from(MAX_LOCAL_JOIN),
                            0i64
                        ],
                        sql::SongHit::read,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, DbError>((rows, all_yours))
            })
            .await?;
        Ok((
            rows.into_iter().map(|row| song_item(row, folded)).collect(),
            all_yours,
        ))
    }

    /// One page of artist hits: live rows whose folded name contains the
    /// folded query, exact first, then prefix, then alphabetical.
    async fn search_artists_page(
        &self,
        folded: &str,
        limit: u32,
        offset: u32,
        view: Option<&LibraryView>,
    ) -> Result<(Vec<SearchResultItem>, Option<bool>), DbError> {
        let (contains, exact, prefix) = (
            like_contains(folded),
            folded.to_owned(),
            like_prefix(folded),
        );
        let view = view.cloned();
        let (rows, all_yours) = self
            .db
            .read("search.artists", move |conn| {
                let all_yours = places::check_everything(conn, view.as_ref())?;
                let rows = conn
                    .prepare_cached(sql::ARTIST_HITS.text())?
                    .query_map(
                        params![contains, exact, prefix, limit, offset],
                        sql::ArtistHit::read,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, DbError>((rows, all_yours))
            })
            .await?;
        Ok((
            rows.into_iter()
                .map(|row| SearchResultItem {
                    kind: SearchKind::Artist,
                    id: Some(row.id),
                    title: row.display_name,
                    artist: None,
                    year: None,
                    musicbrainz_id: row.mbid,
                    in_library: row.owned,
                    place: LibraryPlace::NotHeld,
                    local_album_id: None,
                    requested: false,
                    score: match_score(&row.folded_name, folded),
                    disambiguation: row.disambiguation,
                    type_info: None,
                    art_missing: false,
                    track: None,
                    remote_track: None,
                })
                .collect(),
            all_yours,
        ))
    }

    /// One page of album hits: owned albums matching every word of the query
    /// in their folded title or album-artist name, exact title first. An
    /// album without files is found in the MusicBrainz half, as not in
    /// library.
    async fn search_albums_page(
        &self,
        folded: &str,
        limit: u32,
        offset: u32,
        view: Option<&LibraryView>,
    ) -> Result<(Vec<SearchResultItem>, Option<bool>), DbError> {
        let words = album_words(folded);
        let patterns: Vec<String> = words.iter().map(|word| like_contains(word)).collect();
        let words_json = serde_json::to_string(&patterns).unwrap_or_else(|_| "[]".to_owned());
        let (exact, prefix) = (folded.to_owned(), like_prefix(folded));
        let view = view.cloned();
        let (rows, all_yours) = self
            .db
            .read("search.albums", move |conn| {
                let all_yours = places::check_everything(conn, view.as_ref())?;
                let rows = conn
                    .prepare_cached(sql::ALBUM_HITS.text())?
                    .query_map(
                        params![
                            words_json,
                            exact,
                            prefix,
                            i64::from(limit),
                            i64::from(offset)
                        ],
                        sql::AlbumHit::read,
                    )?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok::<_, DbError>((rows, all_yours))
            })
            .await?;
        Ok((
            rows.into_iter()
                .map(|row| SearchResultItem {
                    kind: SearchKind::Album,
                    id: Some(row.id),
                    title: row.title,
                    artist: row.album_artist_name,
                    year: row.year,
                    art_missing: art_missing(row.own_art, row.mbid.as_deref()),
                    musicbrainz_id: row.mbid,
                    in_library: true,
                    place: LibraryPlace::NotHeld,
                    local_album_id: None,
                    requested: false,
                    score: match_score(&row.title_folded, folded),
                    disambiguation: None,
                    type_info: None,
                    track: None,
                    remote_track: None,
                })
                .collect(),
            all_yours,
        ))
    }

    /// One page of song hits.
    async fn search_tracks(
        &self,
        folded: &str,
        limit: u32,
        offset: u32,
        view: Option<&LibraryView>,
    ) -> Result<(Vec<SearchResultItem>, Option<bool>), DbError> {
        song_hits_with_view(&self.db, folded, limit, offset, view).await
    }
}
