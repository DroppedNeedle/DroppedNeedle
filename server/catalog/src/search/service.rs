//! Unified search: the library's `local_*` tables joined with MusicBrainz.
//!
//! MusicBrainz answers artists, albums and songs under a deadline, with a
//! stale copy standing in when it is down; library
//! copies attach their local id and the in-library flag, and library rows
//! MusicBrainz did not return still show. Every list ranks through one
//! [`rank`]: a library row that matches exactly or as a prefix comes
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

use std::time::Duration;

use droppedneedle_kernel::db::{Db, DbError};
use rusqlite::params;
use rusqlite::types::Value;

use crate::metadata::Catalog;
use crate::metadata::search::{
    RemoteBucket, RemoteHit, RemoteKind, RemoteState, SearchFlags, SearchIds,
};
use crate::metadata::song_links::{self, LinkUnread, SongLink};
use droppedneedle_providers::musicbrainz::OnEmpty;

use super::models::{
    SearchBucketResponse, SearchKind, SearchLinkStatus, SearchRemoteStatus,
    SearchRemoteTrackDetail, SearchResponse, SearchResultItem, SearchScope, SearchTrackDetail,
    SuggestResponse, SuggestResult,
};
use super::{places, sql};
use crate::local::models::LibraryPlace;
use crate::local::sqlite::{any_dash, dashes_as_spaces};
use crate::local::view::LibraryView;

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

/// One page of song hits for a folded query, ranked by [`song_query`].
/// The page is cut on `local_tracks` alone; identities, artwork and the
/// track artist are read for the page's rows only.
pub(crate) async fn song_hits(
    db: &Db,
    folded: &str,
    limit: u32,
    offset: u32,
) -> Result<Vec<SearchResultItem>, DbError> {
    Ok(song_hits_with_view(db, folded, limit, offset, None)
        .await?
        .0)
}

async fn song_hits_with_view(
    db: &Db,
    folded: &str,
    limit: u32,
    offset: u32,
    view: Option<&LibraryView>,
) -> Result<(Vec<SearchResultItem>, Option<bool>), DbError> {
    let (text, binds) = song_query(folded, limit, offset);
    let view = view.cloned();
    let (rows, all_yours) = db
        .read("search.tracks", move |conn| {
            let all_yours = places::check_everything(conn, view.as_ref())?;
            let rows = conn
                .prepare_cached(&text)?
                .query_map(rusqlite::params_from_iter(binds), sql::SongHit::read)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok::<_, DbError>((rows, all_yours))
        })
        .await?;
    Ok((
        rows.into_iter().map(|row| song_item(row, folded)).collect(),
        all_yours,
    ))
}

/// One library song row as a search hit, scored against the folded query.
fn song_item(row: sql::SongHit, folded: &str) -> SearchResultItem {
    SearchResultItem {
        kind: SearchKind::Track,
        id: Some(row.id),
        title: row.title,
        artist: row.artist_name,
        year: row.year,
        musicbrainz_id: row.mbid,
        in_library: true,
        place: LibraryPlace::NotHeld,
        local_album_id: None,
        requested: false,
        score: song_score(&row.title_folded, folded),
        disambiguation: None,
        type_info: None,
        art_missing: art_missing(row.own_art, row.release_group_mbid.as_deref()),
        track: Some(SearchTrackDetail {
            album_id: row.local_album_id,
            album_title: row.album_title,
            artist_id: row.artist_id,
            release_group_mbid: row.release_group_mbid,
            disc_number: row.disc_number,
            track_number: row.track_number,
            duration_seconds: row.duration_seconds,
            format: row.file_format,
            cover_available: row.cover_available,
        }),
        remote_track: None,
    }
}

/// Whether a library album is known to have no cover: no art of its own
/// that the album artwork route serves (a folder image or an embedded
/// picture), and no release group for the release-group route to try.
fn art_missing(own_art: bool, release_group_mbid: Option<&str>) -> bool {
    !own_art && release_group_mbid.is_none_or(|mbid| mbid.trim().is_empty())
}

/// The song search statement for one page and its binds, in order.
///
/// A query with a word of 3+ characters goes through the FTS index: every
/// word must appear in the title, artist or album. One with only shorter
/// words ("U2", "xx") goes through [`sql::SONG_HITS_SHORT`]. Either way the
/// candidates drive the read: the availability test is kept off its index
/// (`+`), which would otherwise walk every streamable track. Songs rank
/// exact title, title prefix, title containing the query, then songs matched
/// only through their artist or album; ties go by title, then artist, then
/// id, so offset pages never repeat or skip a row.
pub(crate) fn song_query(folded: &str, limit: u32, offset: u32) -> (String, Vec<Value>) {
    let mut binds: Vec<Value> = [
        folded.to_owned(),
        like_prefix(folded),
        like_contains(folded),
    ]
    .into_iter()
    .map(Value::Text)
    .collect();
    let text = match crate::local::sqlite::TextSearch::parse(folded) {
        Some(search) => {
            let short_json =
                serde_json::to_string(&search.short_words).unwrap_or_else(|_| "[]".to_owned());
            binds.extend([Value::Text(search.fts), Value::Text(short_json)]);
            sql::SONG_HITS_WORDS.text().to_owned()
        }
        None => {
            binds.extend([
                Value::Text(folded.to_owned()),
                Value::Text(format!("{folded}\u{10FFFF}")),
                Value::Integer(i64::from(limit) + i64::from(offset)),
                Value::Text(folded.to_owned()),
            ]);
            sql::SONG_HITS_SHORT.text().to_owned()
        }
    };
    binds.extend([
        Value::Integer(i64::from(limit)),
        Value::Integer(i64::from(offset)),
    ]);
    (text, binds)
}

/// The most words an album query matches one by one; the rest are
/// dropped, so a long query stays within SQLite's limits.
const ALBUM_WORDS_MAX: usize = 16;

/// The words an album query matches one by one: its folded text split on
/// whitespace, without words that hold no letter or digit (a lone "-" or
/// "&" between words) and without repeats, or the whole text when that
/// leaves none.
fn album_words(folded: &str) -> Vec<&str> {
    let mut words: Vec<&str> = Vec::new();
    for word in folded.split_whitespace() {
        if words.len() == ALBUM_WORDS_MAX {
            break;
        }
        if word.chars().any(char::is_alphanumeric) && !words.contains(&word) {
            words.push(word);
        }
    }
    if words.is_empty() {
        words.push(folded);
    }
    words
}

/// LIKE pattern matching rows containing the folded query. Wildcards in
/// the query match literally, never as patterns; a dash matches any dash.
fn like_contains(folded: &str) -> String {
    format!("%{}%", any_dash(&escape_like(folded)))
}

/// LIKE pattern matching rows starting with the folded query.
fn like_prefix(folded: &str) -> String {
    format!("{}%", any_dash(&escape_like(folded)))
}

/// Escape the LIKE metacharacters so query text matches literally.
fn escape_like(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        if matches!(character, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Score one folded title against the folded query: exact is 100, prefix
/// is 90, anything else that matched is a substring at 70. Any dash, or a
/// space, in one stands for any dash in the other, as the patterns match.
fn match_score(title_folded: &str, query_folded: &str) -> i32 {
    let (title_folded, query_folded) = (
        &dashes_as_spaces(title_folded),
        &dashes_as_spaces(query_folded),
    );
    if title_folded == query_folded {
        SCORE_EXACT
    } else if title_folded.starts_with(query_folded) {
        SCORE_PREFIX
    } else {
        SCORE_SUBSTRING
    }
}

/// Score one song's folded title against the folded query, matching the
/// tiers [`song_query`] ranks by.
fn song_score(title_folded: &str, query_folded: &str) -> i32 {
    if dashes_as_spaces(title_folded).contains(&dashes_as_spaces(query_folded)) {
        match_score(title_folded, query_folded)
    } else {
        SCORE_OTHER_FIELD
    }
}

/// Sort order for merged suggestions: artists, then albums, then tracks.
fn kind_order(kind: SearchKind) -> u8 {
    match kind {
        SearchKind::Artist => 0,
        SearchKind::Album => 1,
        SearchKind::Track => 2,
    }
}

/// The standout hit of a ranked list: the best hit headlines only when it
/// scores 90+ and its tokens overlap the query's, allowing prefix matches for
/// partial typeahead.
fn detect_top_result(items: &[SearchResultItem], query_folded: &str) -> Option<SearchResultItem> {
    let best = items.first()?;
    if best.score < SCORE_PREFIX {
        return None;
    }
    let title_folded = droppedneedle_kernel::db::fold::fold_text(&best.title);
    let query_tokens = search_tokens(query_folded);
    let title_tokens = search_tokens(&title_folded);
    if query_tokens.is_empty() || title_tokens.is_empty() {
        return None;
    }
    if tokens_match(&query_tokens, &title_tokens) {
        Some(best.clone())
    } else {
        None
    }
}

/// Tokenize for top-result overlap: folded text split on whitespace and
/// dashes, with non-alphanumeric runs dropped.
fn search_tokens(folded: &str) -> Vec<String> {
    dashes_as_spaces(folded)
        .split_whitespace()
        .map(|token| token.chars().filter(|c| c.is_alphanumeric()).collect())
        .filter(|token: &String| !token.is_empty())
        .collect()
}

/// Token overlap allowing prefix matches in either direction.
fn tokens_match(query_tokens: &[String], title_tokens: &[String]) -> bool {
    const MIN_PREFIX: usize = 2;
    let covers = |needles: &[String], haystack: &[String]| {
        needles.iter().all(|needle| {
            haystack.iter().any(|candidate| {
                needle == candidate || (needle.len() >= MIN_PREFIX && candidate.starts_with(needle))
            })
        })
    };
    covers(query_tokens, title_tokens) || covers(title_tokens, query_tokens)
}

impl SuggestResult {
    /// Shrink a full hit to its typeahead shape.
    fn from_item(item: SearchResultItem) -> Self {
        Self {
            kind: item.kind,
            title: item.title,
            artist: item.artist,
            year: item.year,
            id: item.id,
            musicbrainz_id: item.musicbrainz_id,
            in_library: item.in_library,
            place: item.place,
            local_album_id: item.local_album_id,
            requested: item.requested,
            disambiguation: item.disambiguation,
            score: item.score,
        }
    }
}

/// Library hits fetched to join one MusicBrainz drill-down page.
const MAX_LOCAL_JOIN: u32 = 100;

/// A bucket's MusicBrainz hits; none when the bucket was not searched.
fn remote_hits(bucket: Option<RemoteBucket>) -> Vec<RemoteHit> {
    bucket.map(|bucket| bucket.hits).unwrap_or_default()
}

/// A bucket's first `limit` MusicBrainz hits in MusicBrainz's order: a
/// "see all" page ends where the next one starts, so ranking past the cut
/// would drop hits no page shows, and suggest keeps its shares.
fn first_hits(bucket: Option<RemoteBucket>, limit: u32) -> Vec<RemoteHit> {
    let mut hits = remote_hits(bucket);
    hits.truncate(limit as usize);
    hits
}

/// One MusicBrainz hit as an unflagged search row.
fn remote_item(hit: RemoteHit) -> SearchResultItem {
    SearchResultItem {
        kind: match hit.kind {
            RemoteKind::Artist => SearchKind::Artist,
            RemoteKind::Album => SearchKind::Album,
            RemoteKind::Track => SearchKind::Track,
        },
        id: None,
        title: hit.title,
        artist: hit.artist,
        year: hit.year,
        musicbrainz_id: Some(hit.mbid),
        in_library: false,
        place: LibraryPlace::NotHeld,
        local_album_id: None,
        requested: false,
        score: hit.score,
        disambiguation: hit.disambiguation,
        type_info: hit.type_info,
        art_missing: false,
        track: None,
        remote_track: hit.track.map(|track| SearchRemoteTrackDetail {
            release_group_mbid: track.release_group_mbid,
            release_mbid: track.release_mbid,
            album_title: track.album_title,
            duration_seconds: track.duration_seconds,
            artist_mbid: track.artist_mbid,
        }),
    }
}

/// Where a hit ranks in its bucket; a higher rank sorts first. Search,
/// "see all" and suggest all rank through [`rank`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Rank {
    /// A library copy that matched exactly or as a prefix: above every
    /// row that lacks one.
    boosted: bool,
    /// The title is the query: above every row whose title is not.
    exact: bool,
    /// ListenBrainz listens: more wins, a count beats none.
    listens: Option<i64>,
    /// The better of the library tier and the MusicBrainz score, or the
    /// exact score when the title is the query.
    score: i32,
    /// How many releases the group holds, for a hit whose title is the
    /// query: more wins a tie. `None` when not an exact title or not known.
    releases: Option<u32>,
    /// The library holds it: wins a tie.
    library: bool,
}

/// Rank one hit from its library match tier (one of the `SCORE_*` values,
/// when a library row matched), its MusicBrainz score (when MusicBrainz
/// returned it) and whether the library holds it. A library row that
/// matches exactly or as a prefix ranks above every other row; the rest,
/// substring matches included, go by the better of the two scores, and a
/// tie goes to the library. Equal ranks are then ordered by title.
pub(crate) fn rank(local_tier: Option<i32>, remote_score: Option<i32>, in_library: bool) -> Rank {
    Rank {
        boosted: local_tier.is_some_and(|tier| tier >= SCORE_PREFIX),
        exact: false,
        listens: None,
        score: local_tier.max(remote_score).unwrap_or(0),
        releases: None,
        library: in_library || local_tier.is_some(),
    }
}

impl Rank {
    /// The rank of a hit whose title is the query: the exact score, whatever
    /// MusicBrainz gave it, and the group's release count for the tie.
    fn exact_title(self, releases: Option<u32>) -> Self {
        Self {
            exact: true,
            score: SCORE_EXACT,
            releases,
            ..self
        }
    }

    /// The rank as compared across buckets. A release count says nothing
    /// about an artist or a song, so it never puts an album above one.
    fn across_buckets(self) -> Self {
        Self {
            releases: None,
            ..self
        }
    }
}

/// A hit before ranking, with what matched it on each side.
#[derive(Debug, Clone)]
struct Candidate {
    item: SearchResultItem,
    /// Library match tier, when a library row matched.
    local_tier: Option<i32>,
    /// MusicBrainz relevance, when MusicBrainz returned it.
    remote_score: Option<i32>,
    /// How many releases the group holds, when MusicBrainz said.
    releases: Option<u32>,
    /// ListenBrainz listens, when it had a count.
    listens: Option<i64>,
}

impl Candidate {
    /// A library row; its score is its match tier.
    fn local(item: SearchResultItem) -> Self {
        Self {
            local_tier: Some(item.score),
            remote_score: None,
            releases: None,
            listens: None,
            item,
        }
    }

    /// The score the hit shows: the better of the two sides.
    fn score(&self) -> i32 {
        self.local_tier.max(self.remote_score).unwrap_or(0)
    }

    /// Its rank; `exact_title` says its folded title is the folded query.
    fn rank(&self, exact_title: bool) -> Rank {
        let rank = Rank {
            listens: self.listens,
            ..rank(self.local_tier, self.remote_score, self.item.in_library)
        };
        if exact_title {
            rank.exact_title(self.releases)
        } else {
            rank
        }
    }

    /// The release group the row's listens count for: an album's own, a
    /// song's album.
    fn release_group(&self) -> Option<String> {
        let group = match self.item.kind {
            SearchKind::Album => self.item.musicbrainz_id.as_deref(),
            SearchKind::Track => self
                .item
                .track
                .as_ref()
                .and_then(|track| track.release_group_mbid.as_deref())
                .or_else(|| {
                    self.item
                        .remote_track
                        .as_ref()
                        .map(|track| track.release_group_mbid.as_str())
                }),
            SearchKind::Artist => None,
        };
        group
            .map(str::trim)
            .filter(|group| !group.is_empty())
            .map(str::to_ascii_lowercase)
    }

    /// The recording the row's listens count for: a song's own.
    fn recording(&self) -> Option<String> {
        match self.item.kind {
            SearchKind::Track => self.item.musicbrainz_id.as_deref(),
            SearchKind::Album | SearchKind::Artist => None,
        }
        .map(str::trim)
        .filter(|recording| !recording.is_empty())
        .map(str::to_ascii_lowercase)
    }
}

/// Rank a bucket for the folded query, best first: each row shows the
/// better of its two scores, and equal ranks go by folded title.
fn ranked(candidates: Vec<Candidate>, query_folded: &str) -> Vec<(Rank, SearchResultItem)> {
    let mut rows: Vec<(Rank, String, SearchResultItem)> = candidates
        .into_iter()
        .map(|candidate| {
            let title = droppedneedle_kernel::db::fold::fold_text(&candidate.item.title);
            let rank = candidate.rank(dashes_as_spaces(&title) == dashes_as_spaces(query_folded));
            let score = candidate.score();
            let mut item = candidate.item;
            item.score = score;
            (rank, title, item)
        })
        .collect();
    rows.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    rows.into_iter()
        .map(|(rank, _, item)| (rank, item))
        .collect()
}

/// The best `limit` rows of a bucket for the folded query.
fn best(candidates: Vec<Candidate>, limit: u32, query_folded: &str) -> Vec<SearchResultItem> {
    ranked(candidates, query_folded)
        .into_iter()
        .take(limit as usize)
        .map(|(_, item)| item)
        .collect()
}

/// Give each MusicBrainz hit the id and match tier of its library copy,
/// when one exists. Returns the hits and which library rows were claimed:
/// every copy of a release group that has a MusicBrainz hit is claimed,
/// not just the first, so a library holding two editions of one album
/// never adds a second row for it. A song's hit claims only its first
/// copy: each file of a song is a row of its own.
fn attach_local(remote: Vec<RemoteHit>, local: &[SearchResultItem]) -> (Vec<Candidate>, Vec<bool>) {
    let mut claimed = vec![false; local.len()];
    let hits = remote
        .into_iter()
        .map(|hit| {
            let releases = hit.releases;
            let mut hit = remote_item(hit);
            let remote_score = Some(hit.score);
            let mut local_tier = None;
            let mbid = hit
                .musicbrainz_id
                .as_deref()
                .map(str::trim)
                .filter(|mbid| !mbid.is_empty())
                .map(str::to_owned);
            if let Some(mbid) = mbid {
                for (index, row) in local.iter().enumerate() {
                    let same = row
                        .musicbrainz_id
                        .as_deref()
                        .is_some_and(|id| id.trim().eq_ignore_ascii_case(&mbid));
                    if !same || claimed[index] || (row.kind == SearchKind::Track && hit.in_library)
                    {
                        continue;
                    }
                    if !hit.in_library {
                        hit.id = row.id.clone();
                        hit.in_library = true;
                        // A song the library holds plays the library's copy.
                        hit.track = row.track.clone();
                        hit.remote_track = None;
                    }
                    local_tier = local_tier.max(Some(row.score));
                    claimed[index] = true;
                }
            }
            Candidate {
                item: hit,
                local_tier,
                remote_score,
                releases,
                listens: None,
            }
        })
        .collect();
    (hits, claimed)
}

/// Keep the first library row per MusicBrainz id. Two copies of one
/// release group (two editions on disk) read as one search hit; rows
/// without a MusicBrainz id (or a blank one) are all kept, and so are
/// songs: two files of one recording are two rows.
fn one_per_mbid(rows: impl IntoIterator<Item = SearchResultItem>) -> Vec<SearchResultItem> {
    let mut seen = std::collections::HashSet::new();
    rows.into_iter()
        .filter(|row| match row.musicbrainz_id.as_deref().map(str::trim) {
            _ if row.kind == SearchKind::Track => true,
            Some(mbid) if !mbid.is_empty() => seen.insert(mbid.to_ascii_lowercase()),
            _ => true,
        })
        .collect()
}

/// Join MusicBrainz hits with library hits, unranked: library copies
/// attach to their MusicBrainz hit and the rest of the library hits join
/// the bucket, one per release group.
fn join(local: Vec<SearchResultItem>, remote: Vec<RemoteHit>) -> Vec<Candidate> {
    let (mut rows, claimed) = attach_local(remote, &local);
    rows.extend(
        one_per_mbid(
            local
                .into_iter()
                .zip(claimed)
                .filter(|(_, claimed)| !claimed)
                .map(|(row, _)| row),
        )
        .into_iter()
        .map(Candidate::local),
    );
    rows
}

/// One "see all" page, unranked: this page's MusicBrainz hits, with ids
/// from the library rows in `joined`, plus the library's own rows at the
/// same offset (`page`) that no hit here claimed. Library rows page in
/// step with MusicBrainz, so each shows on exactly one page whatever
/// MusicBrainz returns, and a page stays full while library rows remain.
fn join_page(
    joined: &[SearchResultItem],
    page: Vec<SearchResultItem>,
    remote: Vec<RemoteHit>,
) -> Vec<Candidate> {
    let local: Vec<SearchResultItem> = joined.iter().cloned().chain(page).collect();
    let (mut rows, claimed) = attach_local(remote, &local);
    // The page repeats rows of `joined`: one a hit took there is taken here.
    let taken: std::collections::HashSet<String> = local
        .iter()
        .zip(&claimed)
        .filter(|(_, claimed)| **claimed)
        .filter_map(|(row, _)| row.id.clone())
        .collect();
    rows.extend(
        one_per_mbid(
            local
                .into_iter()
                .zip(claimed)
                .skip(joined.len())
                .filter(|(row, claimed)| {
                    !claimed && row.id.as_ref().is_none_or(|id| !taken.contains(id))
                })
                .map(|(row, _)| row),
        )
        .into_iter()
        .map(Candidate::local),
    );
    rows
}

/// The rows at `offset` of a best-first library list fetched from offset
/// 0, or `None` when the list was cut before the page ends.
fn slice_of(rows: &[SearchResultItem], limit: u32, offset: u32) -> Option<Vec<SearchResultItem>> {
    let end = offset.checked_add(limit)?;
    if end > MAX_LOCAL_JOIN && rows.len() >= MAX_LOCAL_JOIN as usize {
        return None;
    }
    let start = (offset as usize).min(rows.len());
    let end = (end as usize).min(rows.len());
    Some(rows[start..end].to_vec())
}

/// Run `main` and `side` together and, once `main` is done, wait at most
/// `grace` more for `side`: `None` when it is still running then. Dropping
/// a MusicBrainz leg never cancels its fetch, which runs on its own task
/// and keeps its answer in the provider cache for the next ask.
async fn with_grace<A, B>(
    main: impl Future<Output = A>,
    side: impl Future<Output = B>,
    grace: Duration,
) -> (A, Option<B>) {
    // Boxed: the legs are large futures, and a search runs inside a
    // request's future.
    let (main, side) = (Box::pin(main), Box::pin(side));
    let (done, finished) = tokio::sync::oneshot::channel::<()>();
    let main = async move {
        let out = main.await;
        let _ = done.send(());
        out
    };
    let side = async move {
        tokio::select! {
            biased;
            out = side => Some(out),
            _ = async {
                let _ = finished.await;
                tokio::time::sleep(grace).await;
            } => None,
        }
    };
    tokio::join!(main, side)
}

/// A response with no hits, every status ok, and `link`.
fn empty_response(link: Option<SearchLinkStatus>) -> SearchResponse {
    SearchResponse {
        artists: Vec::new(),
        albums: Vec::new(),
        tracks: Vec::new(),
        top_artist: None,
        top_album: None,
        top_track: None,
        artist_status: SearchRemoteStatus::Ok,
        album_status: SearchRemoteStatus::Ok,
        track_status: SearchRemoteStatus::Ok,
        link,
    }
}

/// The wire status of one MusicBrainz bucket. No bucket (not wanted)
/// reads as `ok`.
fn status_of(bucket: Option<&RemoteBucket>) -> SearchRemoteStatus {
    match bucket.map(|bucket| bucket.state) {
        None | Some(RemoteState::Ok) => SearchRemoteStatus::Ok,
        Some(RemoteState::Stale) => SearchRemoteStatus::Stale,
        Some(RemoteState::Timeout) => SearchRemoteStatus::Timeout,
        Some(RemoteState::Error) => SearchRemoteStatus::Error,
    }
}

/// The worse of two bucket statuses, for the single typeahead status.
fn worst_status(left: SearchRemoteStatus, right: SearchRemoteStatus) -> SearchRemoteStatus {
    let rank = |status: SearchRemoteStatus| match status {
        SearchRemoteStatus::Ok => 0,
        SearchRemoteStatus::Stale => 1,
        SearchRemoteStatus::Partial => 2,
        SearchRemoteStatus::Timeout => 3,
        SearchRemoteStatus::Error => 4,
    };
    if rank(right) > rank(left) {
        right
    } else {
        left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn album(id: Option<&str>, mbid: Option<&str>, score: i32) -> SearchResultItem {
        SearchResultItem {
            kind: SearchKind::Album,
            id: id.map(str::to_owned),
            title: "Visions".to_owned(),
            artist: None,
            year: None,
            musicbrainz_id: mbid.map(str::to_owned),
            in_library: id.is_some(),
            place: LibraryPlace::NotHeld,
            local_album_id: None,
            requested: false,
            score,
            disambiguation: None,
            type_info: None,
            art_missing: false,
            track: None,
            remote_track: None,
        }
    }

    #[test]
    fn join_emits_one_row_per_release_group() {
        let local = vec![
            album(Some("copy-1"), Some("rg-1"), 100),
            album(Some("copy-2"), Some("RG-1"), 100),
            album(Some("other-1"), Some("rg-2"), 90),
            album(Some("other-2"), Some("rg-2"), 90),
            album(Some("loose"), None, 70),
        ];
        let remote = vec![RemoteHit {
            kind: RemoteKind::Album,
            mbid: "RG-1".to_owned(),
            title: "Visions".to_owned(),
            artist: None,
            year: None,
            disambiguation: None,
            type_info: None,
            score: 95,
            releases: None,
            track: None,
        }];
        let merged = best(join(local, remote), 10, "vis");
        let ids: Vec<_> = merged
            .iter()
            .map(|row| (row.id.as_deref(), row.musicbrainz_id.as_deref()))
            .collect();
        assert_eq!(
            ids,
            vec![
                (Some("copy-1"), Some("RG-1")),
                (Some("other-1"), Some("rg-2")),
                (Some("loose"), None),
            ]
        );
    }

    /// Each row: a hit that must rank strictly above another, as (library
    /// tier, MusicBrainz score, held by the library).
    #[test]
    fn rank_puts_good_library_matches_first() {
        type Hit = (Option<i32>, Option<i32>, bool);
        let library = |tier: i32| -> Hit { (Some(tier), None, true) };
        let remote = |score: i32| -> Hit { (None, Some(score), false) };
        let claimed = |tier: i32, score: i32| -> Hit { (Some(tier), Some(score), true) };
        let cases: [(&str, Hit, Hit); 12] = [
            ("exact beats a perfect remote", library(100), remote(100)),
            ("prefix beats a perfect remote", library(90), remote(100)),
            ("exact beats a weak remote", library(100), remote(20)),
            ("exact beats prefix", library(100), library(90)),
            ("a strong remote beats substring", remote(95), library(70)),
            ("substring beats a weak remote", library(70), remote(60)),
            (
                "substring wins a tie with a remote",
                library(70),
                remote(70),
            ),
            (
                "a claimed prefix copy is boosted",
                claimed(90, 40),
                remote(100),
            ),
            (
                "a claimed substring takes the better score",
                claimed(70, 95),
                remote(90),
            ),
            (
                "a claimed substring is not boosted",
                library(90),
                claimed(70, 100),
            ),
            (
                "an owned remote wins a tie",
                (None, Some(80), true),
                remote(80),
            ),
            (
                "a weak claimed substring keeps its tier",
                claimed(70, 40),
                remote(69),
            ),
        ];
        for (name, above, below) in cases {
            let above = rank(above.0, above.1, above.2);
            let below = rank(below.0, below.1, below.2);
            assert!(above > below, "{name}: {above:?} vs {below:?}");
        }
        assert_eq!(
            rank(Some(70), Some(50), true),
            rank(Some(70), None, true),
            "a weak claimed substring ties its unclaimed copy"
        );
    }

    #[test]
    fn equal_ranks_go_by_title_and_show_the_ranked_score() {
        let titled = |title: &str, item: SearchResultItem| SearchResultItem {
            title: title.to_owned(),
            ..item
        };
        let rows = vec![
            Candidate::local(titled("Zebra", album(Some("z"), None, 70))),
            Candidate {
                item: titled("Moon", album(None, Some("rg-m"), 95)),
                local_tier: Some(SCORE_SUBSTRING),
                remote_score: Some(95),
                releases: None,
                listens: None,
            },
            Candidate::local(titled("Ábaco", album(Some("a"), None, 70))),
        ];
        let order: Vec<(String, i32)> = ranked(rows, "o")
            .into_iter()
            .map(|(_, item)| (item.title, item.score))
            .collect();
        assert_eq!(
            order,
            vec![
                ("Moon".to_owned(), 95),
                ("Ábaco".to_owned(), 70),
                ("Zebra".to_owned(), 70),
            ]
        );
    }
}
