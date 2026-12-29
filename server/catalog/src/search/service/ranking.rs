//! Search query builders, scoring, ranking, remote/local joining, and response
//! assembly helpers for [`SearchService`](super::SearchService).

use std::time::Duration;

use droppedneedle_kernel::db::{Db, DbError};
use rusqlite::types::Value;

use crate::local::models::LibraryPlace;
use crate::local::sqlite::{any_dash, dashes_as_spaces};
use crate::local::view::LibraryView;
use crate::metadata::search::{RemoteBucket, RemoteHit, RemoteKind, RemoteState};

use super::super::models::{
    SearchKind, SearchLinkStatus, SearchRemoteStatus, SearchRemoteTrackDetail, SearchResponse,
    SearchResultItem, SearchTrackDetail, SuggestResult,
};
use super::super::{places, sql};
use super::{SCORE_EXACT, SCORE_OTHER_FIELD, SCORE_PREFIX, SCORE_SUBSTRING};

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

pub(super) async fn song_hits_with_view(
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
pub(super) fn song_item(row: sql::SongHit, folded: &str) -> SearchResultItem {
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
            bit_depth: row.bit_depth,
            bit_rate: row.bit_rate,
            sample_rate: row.sample_rate,
            channels: row.channels,
            cover_available: row.cover_available,
        }),
        remote_track: None,
    }
}

/// Whether a library album is known to have no cover: no art of its own
/// that the album artwork route serves (a folder image or an embedded
/// picture), and no release group for the release-group route to try.
pub(super) fn art_missing(own_art: bool, release_group_mbid: Option<&str>) -> bool {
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
pub(super) fn album_words(folded: &str) -> Vec<&str> {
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
pub(super) fn like_contains(folded: &str) -> String {
    format!("%{}%", any_dash(&escape_like(folded)))
}

/// LIKE pattern matching rows starting with the folded query.
pub(super) fn like_prefix(folded: &str) -> String {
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
pub(super) fn match_score(title_folded: &str, query_folded: &str) -> i32 {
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
pub(super) fn kind_order(kind: SearchKind) -> u8 {
    match kind {
        SearchKind::Artist => 0,
        SearchKind::Album => 1,
        SearchKind::Track => 2,
    }
}

/// The standout hit of a ranked list: the best hit headlines only when it
/// scores 90+ and its tokens overlap the query's, allowing prefix matches for
/// partial typeahead.
pub(super) fn detect_top_result(
    items: &[SearchResultItem],
    query_folded: &str,
) -> Option<SearchResultItem> {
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
    pub(super) fn from_item(item: SearchResultItem) -> Self {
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
pub(super) const MAX_LOCAL_JOIN: u32 = 100;

/// A bucket's MusicBrainz hits; none when the bucket was not searched.
pub(super) fn remote_hits(bucket: Option<RemoteBucket>) -> Vec<RemoteHit> {
    bucket.map(|bucket| bucket.hits).unwrap_or_default()
}

/// A bucket's first `limit` MusicBrainz hits in MusicBrainz's order: a
/// "see all" page ends where the next one starts, so ranking past the cut
/// would drop hits no page shows, and suggest keeps its shares.
pub(super) fn first_hits(bucket: Option<RemoteBucket>, limit: u32) -> Vec<RemoteHit> {
    let mut hits = remote_hits(bucket);
    hits.truncate(limit as usize);
    hits
}

/// One MusicBrainz hit as an unflagged search row.
pub(super) fn remote_item(hit: RemoteHit) -> SearchResultItem {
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
    pub(super) listens: Option<i64>,
    /// The better of the library tier and the MusicBrainz score, or the
    /// exact score when the title is the query.
    score: i32,
    /// How many releases the group holds, for a hit whose title is the
    /// query: more wins a tie. `None` when not an exact title or not known.
    pub(super) releases: Option<u32>,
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
    pub(super) fn exact_title(self, releases: Option<u32>) -> Self {
        Self {
            exact: true,
            score: SCORE_EXACT,
            releases,
            ..self
        }
    }

    /// The rank as compared across buckets. A release count says nothing
    /// about an artist or a song, so it never puts an album above one.
    pub(super) fn across_buckets(self) -> Self {
        Self {
            releases: None,
            ..self
        }
    }
}

/// A hit before ranking, with what matched it on each side.
#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub(super) item: SearchResultItem,
    /// Library match tier, when a library row matched.
    pub(super) local_tier: Option<i32>,
    /// MusicBrainz relevance, when MusicBrainz returned it.
    pub(super) remote_score: Option<i32>,
    /// How many releases the group holds, when MusicBrainz said.
    pub(super) releases: Option<u32>,
    /// ListenBrainz listens, when it had a count.
    pub(super) listens: Option<i64>,
}

impl Candidate {
    /// A library row; its score is its match tier.
    pub(super) fn local(item: SearchResultItem) -> Self {
        Self {
            local_tier: Some(item.score),
            remote_score: None,
            releases: None,
            listens: None,
            item,
        }
    }

    /// The score the hit shows: the better of the two sides.
    pub(super) fn score(&self) -> i32 {
        self.local_tier.max(self.remote_score).unwrap_or(0)
    }

    /// Its rank; `exact_title` says its folded title is the folded query.
    pub(super) fn rank(&self, exact_title: bool) -> Rank {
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
    pub(super) fn release_group(&self) -> Option<String> {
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
    pub(super) fn recording(&self) -> Option<String> {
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
pub(super) fn ranked(
    candidates: Vec<Candidate>,
    query_folded: &str,
) -> Vec<(Rank, SearchResultItem)> {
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
pub(super) fn best(
    candidates: Vec<Candidate>,
    limit: u32,
    query_folded: &str,
) -> Vec<SearchResultItem> {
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
pub(super) fn one_per_mbid(
    rows: impl IntoIterator<Item = SearchResultItem>,
) -> Vec<SearchResultItem> {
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
pub(super) fn join(local: Vec<SearchResultItem>, remote: Vec<RemoteHit>) -> Vec<Candidate> {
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
pub(super) fn join_page(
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
pub(super) fn slice_of(
    rows: &[SearchResultItem],
    limit: u32,
    offset: u32,
) -> Option<Vec<SearchResultItem>> {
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
pub(super) async fn with_grace<A, B>(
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
pub(super) fn empty_response(link: Option<SearchLinkStatus>) -> SearchResponse {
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
pub(super) fn status_of(bucket: Option<&RemoteBucket>) -> SearchRemoteStatus {
    match bucket.map(|bucket| bucket.state) {
        None | Some(RemoteState::Ok) => SearchRemoteStatus::Ok,
        Some(RemoteState::Stale) => SearchRemoteStatus::Stale,
        Some(RemoteState::Timeout) => SearchRemoteStatus::Timeout,
        Some(RemoteState::Error) => SearchRemoteStatus::Error,
    }
}

/// The worse of two bucket statuses, for the single typeahead status.
pub(super) fn worst_status(
    left: SearchRemoteStatus,
    right: SearchRemoteStatus,
) -> SearchRemoteStatus {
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
