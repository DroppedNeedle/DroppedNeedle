//! Library handlers: favorites, scrobble, queues,
//! bookmarks, info, lyrics, genres, user, scan, discovery.

mod browse;

pub use self::browse::{
    album_info, artist_info, effective_username, find_sonic_path, genres, lyrics,
    lyrics_by_song_id, nothing_kept, scan_status, similar_songs, similar_songs_query,
    similar_songs2, songs_by_genre, sonic_similar_tracks, start_scan, top_songs, user,
};

use super::browse::validate_music_folder;
use super::error::{NOT_FOUND, SubsonicError};
use super::ids::{IdKind, decode, decode_expect};
use super::models::{SBookmark, SPlayQueue, SPlayQueueByIndex, SSearchResult, Wrap};
use super::params::SubsonicParameters;
use super::{Ctx, Outcome};
use crate::subsonic::store::Kept;

/// Max play-queue items.
pub const MAX_QUEUE_ITEMS: usize = 500;
/// Max media position in ms.
pub const MAX_MEDIA_POSITION_MS: i64 = 604_800_000;

/// Kinds star/setRating accept.
pub const FAVORITE_KINDS: &[IdKind] = &[IdKind::Artist, IdKind::Album, IdKind::Track];

/// An album, artist or track id as it is now: the old id of a merged
/// album or artist, an alias, or the old id of a missing track that
/// continued into another, becomes the id of the one that holds it. An id
/// nothing live holds is kept, so it answers as an unknown id does.
pub async fn current_id(
    ctx: &Ctx<'_>,
    kind: IdKind,
    internal: String,
) -> Result<String, SubsonicError> {
    if !matches!(kind, IdKind::Album | IdKind::Artist | IdKind::Track) {
        return Ok(internal);
    }
    Ok(ctx
        .store
        .current_id(kind, &internal)
        .await
        .map_err(Ctx::store_err)?
        .unwrap_or(internal))
}

/// Track ids as they are now, in order
/// ([`super::store::SubsonicStore::current_tracks`]).
pub(crate) async fn current_tracks(
    ctx: &Ctx<'_>,
    file_ids: Vec<String>,
) -> Result<Vec<String>, SubsonicError> {
    ctx.store
        .current_tracks(file_ids)
        .await
        .map_err(Ctx::store_err)
}

/// (kind, internal id) pairs from `id` (prefix-routed) + `albumId` +
/// `artistId`. Non-favorite `id` prefixes are ignored.
fn collect_star_targets(ctx: &Ctx<'_>) -> Result<Vec<(IdKind, String)>, SubsonicError> {
    let mut targets = Vec::new();
    for sid in ctx.plist("id")? {
        let (kind, internal) = decode(&sid)?;
        if FAVORITE_KINDS.contains(&kind) {
            targets.push((kind, internal));
        }
    }
    for sid in ctx.plist("albumId")? {
        targets.push((IdKind::Album, decode_expect(&sid, IdKind::Album)?));
    }
    for sid in ctx.plist("artistId")? {
        targets.push((IdKind::Artist, decode_expect(&sid, IdKind::Artist)?));
    }
    Ok(targets)
}

/// Validated star targets, each album and artist at its current id and
/// every target once: empty -> 10, unknown target -> 70.
pub async fn validated_star_targets(ctx: &Ctx<'_>) -> Result<Vec<(IdKind, String)>, SubsonicError> {
    let mut targets = Vec::new();
    for (kind, internal) in collect_star_targets(ctx)? {
        let target = (kind, current_id(ctx, kind, internal).await?);
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    if targets.is_empty() {
        return Err(SubsonicError::new(
            10,
            "At least one favorite target is required",
        ));
    }
    let missing = ctx
        .store
        .missing_targets(&targets)
        .await
        .map_err(Ctx::store_err)?;
    if !missing.is_empty() {
        return Err(SubsonicError::new(NOT_FOUND, "Favorite target not found"));
    }
    Ok(targets)
}

/// Star (`add=true`) or unstar.
pub async fn star(ctx: &Ctx<'_>, add: bool) -> Result<Outcome, SubsonicError> {
    let targets = validated_star_targets(ctx).await?;
    let user_id = ctx.user()?.user_id().to_owned();
    ctx.store
        .apply_favorites(&user_id, &targets, add)
        .await
        .map_err(Ctx::store_err)?;
    Ok(Outcome::ok())
}

/// Starred artists/albums/songs (dead links skipped).
pub async fn starred_lists(
    ctx: &Ctx<'_>,
) -> Result<
    (
        Vec<super::views::ViewArtist>,
        Vec<super::views::ViewAlbum>,
        Vec<super::views::ViewTrack>,
    ),
    SubsonicError,
> {
    let user_id = ctx.user()?.user_id().to_owned();
    let artist_ids: Vec<String> = ctx
        .store
        .list_favorites(&user_id, IdKind::Artist)
        .await
        .map_err(Ctx::store_err)?
        .into_iter()
        .map(|(mbid, _)| mbid)
        .collect();
    let artists = ctx
        .store
        .get_artists_by_ids(&artist_ids)
        .await
        .map_err(Ctx::store_err)?;
    let album_ids: Vec<String> = ctx
        .store
        .list_favorites(&user_id, IdKind::Album)
        .await
        .map_err(Ctx::store_err)?
        .into_iter()
        .map(|(rg, _)| rg)
        .collect();
    let albums = ctx
        .store
        .get_albums_by_ids(&album_ids)
        .await
        .map_err(Ctx::store_err)?;
    let track_ids: Vec<String> = ctx
        .store
        .list_favorites(&user_id, IdKind::Track)
        .await
        .map_err(Ctx::store_err)?
        .into_iter()
        .map(|(fid, _)| fid)
        .collect();
    let tracks_by_id = ctx
        .store
        .get_tracks_by_file_ids(Kept::Library, &track_ids)
        .await
        .map_err(Ctx::store_err)?;
    let songs: Vec<super::views::ViewTrack> = track_ids
        .iter()
        .filter_map(|fid| tracks_by_id.get(fid).cloned())
        .collect();
    Ok((artists, albums, songs))
}

/// ID3 starred.
pub async fn starred2(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    validate_music_folder(&ctx.params)?;
    let (artists, albums, songs) = starred_lists(ctx).await?;
    Outcome::keyed(
        "starred2",
        SSearchResult {
            artist: artists
                .iter()
                .map(|artist| ctx.artist_id3(artist))
                .collect(),
            album: albums.iter().map(super::views::to_album_id3).collect(),
            song: songs.iter().map(|track| ctx.child(track)).collect(),
        },
    )
}

/// File-structure starred.
pub async fn starred(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    validate_music_folder(&ctx.params)?;
    let (artists, albums, songs) = starred_lists(ctx).await?;
    Outcome::keyed(
        "starred",
        SSearchResult {
            artist: artists
                .iter()
                .map(|artist| ctx.artist_file(artist))
                .collect(),
            album: albums.iter().map(super::views::to_album_child).collect(),
            song: songs.iter().map(|track| ctx.child(track)).collect(),
        },
    )
}

/// Set the caller's rating of an artist, album or track at its current
/// id, 1 to 5, or clear it with 0. An unknown target is 70.
pub async fn set_rating(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let rating = ctx
        .pint("rating", None, Some(0), Some(5))?
        .ok_or_else(|| SubsonicError::missing("rating"))?;
    let (kind, internal) = decode(&ctx.p("id")?.unwrap_or_default())?;
    let internal = current_id(ctx, kind, internal).await?;
    let missing = ctx
        .store
        .missing_targets(&[(kind, internal.clone())])
        .await
        .map_err(Ctx::store_err)?;
    if !FAVORITE_KINDS.contains(&kind) || !missing.is_empty() {
        return Err(SubsonicError::new(NOT_FOUND, "Rating target not found"));
    }
    let rating =
        u8::try_from(rating).map_err(|_| SubsonicError::new(10, "Rating must be 0 to 5"))?;
    let user_id = ctx.user()?.user_id().to_owned();
    ctx.store
        .set_rating(&user_id, kind, &internal, rating)
        .await
        .map_err(Ctx::store_err)?;
    Ok(Outcome::ok())
}

/// Scrobble: `time[]` is positionally parallel to `id[]` (a count
/// mismatch is code 0); `submission=false` records now-playing for the
/// first id only.
pub async fn scrobble(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let ids = ctx.plist("id")?;
    if ids.is_empty() {
        return Err(SubsonicError::missing("id"));
    }
    let times = ctx.plist("time")?;
    if !times.is_empty() && times.len() != ids.len() {
        return Err(SubsonicError::new(
            0,
            format!(
                "Wrong number of timestamps: {}, should be {}",
                times.len(),
                ids.len()
            ),
        ));
    }
    let mut timestamps = Vec::new();
    for value in &times {
        let single = SubsonicParameters::new(vec![("time".to_owned(), value.clone())]);
        timestamps.push(single.integer("time", None, Some(0), Some(9_007_199_254_740_991))?);
    }
    let submission = ctx.pbool("submission", true)?;
    let client = ctx.p("c")?;
    let user_id = ctx.user()?.user_id().to_owned();
    let user_name = ctx.user()?.display_name().to_owned();
    if !submission {
        let fid = decode_expect(&ids[0], IdKind::Track)?;
        let fid = current_id(ctx, IdKind::Track, fid).await?;
        ctx.store
            .now_playing(&fid, &user_id, client.as_deref(), &user_name)
            .await
            .map_err(Ctx::store_err)?;
        return Ok(Outcome::ok());
    }
    // Every id is resolved before the first play is recorded, so a busy
    // read answers before anything is written and asking again records
    // each play once.
    let mut plays = Vec::with_capacity(ids.len());
    for (index, sid) in ids.iter().enumerate() {
        let fid = decode_expect(sid, IdKind::Track)?;
        let fid = current_id(ctx, IdKind::Track, fid).await?;
        let played_at = timestamps
            .get(index)
            .copied()
            .flatten()
            .map(|ms| ms as f64 / 1000.0);
        plays.push((fid, played_at));
    }
    for (fid, played_at) in plays {
        ctx.store
            .scrobble(&fid, &user_id, client.as_deref(), played_at, &user_name)
            .await
            .map_err(Ctx::store_err)?;
    }
    Ok(Outcome::ok())
}

/// Presence: song children plus username/minutesAgo/playerId/playerName.
pub async fn now_playing(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let rows = ctx
        .store
        .compat_now_playing()
        .await
        .map_err(Ctx::store_err)?;
    let now = ctx.now_unix;
    let mut entries = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(track) = ctx
            .store
            .get_track(&row.file_id)
            .await
            .map_err(Ctx::store_err)?
        else {
            continue;
        };
        entries.push(super::models::SNowPlayingEntry {
            child: ctx.child(&track),
            username: row.user_name.clone(),
            minutesAgo: ((now - row.updated_at) / 60.0).max(0.0) as i64,
            playerId: index as i64,
            playerName: row.source.clone().or_else(|| row.device_name.clone()),
        });
    }
    Outcome::keyed("nowPlaying", Wrap("entry", entries))
}

/// Playback report (extension playbackReport:1): GET, form, or JSON
/// (the HTTP layer flattens allowed JSON fields into params).
pub async fn report_playback(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    if ctx
        .params
        .one_of("mediaType", &["song", "podcast"], None)?
        .as_deref()
        != Some("song")
    {
        return Err(SubsonicError::new(
            10,
            "Only song playback reports are supported",
        ));
    }
    let file_id = decode_expect(&ctx.p("mediaId")?.unwrap_or_default(), IdKind::Track)?;
    let file_id = current_id(ctx, IdKind::Track, file_id).await?;
    let position_ms = ctx.pint("positionMs", None, Some(0), Some(MAX_MEDIA_POSITION_MS))?;
    if position_ms.is_none() {
        return Err(SubsonicError::missing("positionMs"));
    }
    let state = ctx
        .params
        .one_of("state", &["starting", "playing", "paused", "stopped"], None)?;
    if state.is_none() {
        return Err(SubsonicError::missing("state"));
    }
    ctx.pfloat("playbackRate", Some(1.0), Some(0.01), Some(16.0))?;
    let user_id = ctx.user()?.user_id().to_owned();
    let user_name = ctx.user()?.display_name().to_owned();
    ctx.store
        .report_playback(
            &file_id,
            &user_id,
            &user_name,
            &ctx.p("c")?.unwrap_or_default(),
            position_ms.unwrap_or(0),
            &state.unwrap_or_default(),
            ctx.pbool("ignoreScrobble", false)?,
        )
        .await
        .map_err(Ctx::store_err)?;
    Ok(Outcome::ok())
}

/// Validated queue ids: at most 500, all tracks, mapped to their current
/// ids. Unknown ids are stored as sent and left out on read.
pub async fn validated_queue_ids(ctx: &Ctx<'_>) -> Result<Vec<String>, SubsonicError> {
    let ids = ctx.plist("id")?;
    if ids.len() > MAX_QUEUE_ITEMS {
        return Err(SubsonicError::new(
            10,
            "Play queue exceeds the 500 item limit",
        ));
    }
    let file_ids = ids
        .iter()
        .map(|sid| decode_expect(sid, IdKind::Track))
        .collect::<Result<Vec<_>, _>>()?;
    current_tracks(ctx, file_ids).await
}

/// Queue entries the library can play now ([`crate::queues::kept`]), the
/// returned queue carrying the position to resume at.
pub async fn queue_entries(
    ctx: &Ctx<'_>,
) -> Result<
    (
        super::records::QueueState,
        Vec<super::models::SChild>,
        Option<usize>,
    ),
    SubsonicError,
> {
    let user_id = ctx.user()?.user_id().to_owned();
    let mut queue = ctx
        .store
        .get_play_queue(&user_id)
        .await
        .map_err(Ctx::store_err)?;
    let mapped = ctx
        .store
        .get_tracks_by_file_ids(Kept::Any, &queue.file_ids)
        .await
        .map_err(Ctx::store_err)?;
    let (tracks, current_index, position_ms) = crate::queues::kept(&queue, &mapped);
    let tracks = tracks.into_iter().map(|track| ctx.child(track)).collect();
    queue.position_ms = position_ms;
    Ok((queue, tracks, current_index))
}

/// The spot a queue save sends, milliseconds. An empty one is the start,
/// as the spec says, and one a client keeps in floating point is rounded,
/// so neither refuses the whole queue.
fn queue_position(ctx: &Ctx<'_>) -> Result<i64, SubsonicError> {
    if ctx.p("position")?.is_some_and(|raw| raw.is_empty()) {
        return Ok(0);
    }
    let position = ctx.pfloat(
        "position",
        Some(0.0),
        Some(0.0),
        Some(MAX_MEDIA_POSITION_MS as f64),
    )?;
    Ok(position.unwrap_or(0.0).round() as i64)
}

/// Saved queue (current is a song id; position only when non-empty).
pub async fn get_play_queue(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let (queue, tracks, current_index) = queue_entries(ctx).await?;
    let current = current_index
        .and_then(|index| tracks.get(index))
        .map(|child| child.id.clone());
    Outcome::keyed(
        "playQueue",
        SPlayQueue {
            username: effective_username(ctx.user()?),
            changed: super::views::iso(Some(queue.updated_at as i64))
                .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned()),
            changedBy: queue.changed_by_client,
            current,
            position: current_index.map(|_| queue.position_ms),
            entry: tracks,
        },
    )
}

/// Save the queue: `current` must reference a queued song for
/// non-empty queues and must be absent for empty ones.
pub async fn save_play_queue(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let file_ids = validated_queue_ids(ctx).await?;
    let current = ctx.p("current")?;
    let position = queue_position(ctx)?;
    let mut current_index = None;
    if !file_ids.is_empty() {
        let Some(current) = current else {
            return Err(SubsonicError::new(
                10,
                "current is required for a non-empty play queue",
            ));
        };
        let current_file_id = decode_expect(&current, IdKind::Track)?;
        let current_file_id = current_id(ctx, IdKind::Track, current_file_id).await?;
        current_index = Some(
            file_ids
                .iter()
                .position(|fid| *fid == current_file_id)
                .ok_or_else(|| SubsonicError::new(10, "current must reference a queued song"))?,
        );
    } else if current.is_some() {
        return Err(SubsonicError::new(
            10,
            "current is invalid for an empty play queue",
        ));
    }
    let user_id = ctx.user()?.user_id().to_owned();
    ctx.store
        .replace_play_queue(
            &user_id,
            &file_ids,
            current_index,
            position,
            &ctx.p("c")?.unwrap_or_default(),
        )
        .await
        .map_err(Ctx::store_err)?;
    Ok(Outcome::ok())
}

/// Saved queue by index (extension indexBasedQueue:1).
pub async fn get_play_queue_by_index(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let (queue, tracks, current_index) = queue_entries(ctx).await?;
    Outcome::keyed(
        "playQueueByIndex",
        SPlayQueueByIndex {
            username: effective_username(ctx.user()?),
            changed: super::views::iso(Some(queue.updated_at as i64))
                .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned()),
            changedBy: queue.changed_by_client,
            currentIndex: current_index.map(|index| index as i64),
            position: current_index.map(|_| queue.position_ms),
            entry: tracks,
        },
    )
}

/// Save the queue by index.
pub async fn save_play_queue_by_index(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let file_ids = validated_queue_ids(ctx).await?;
    let current_index = ctx.pint(
        "currentIndex",
        None,
        Some(0),
        Some(MAX_QUEUE_ITEMS as i64 - 1),
    )?;
    let position = queue_position(ctx)?;
    if !file_ids.is_empty() && current_index.is_none() {
        return Err(SubsonicError::new(
            10,
            "currentIndex is required for a non-empty play queue",
        ));
    }
    if current_index.is_some_and(|index| index as usize >= file_ids.len()) {
        return Err(SubsonicError::new(
            10,
            "currentIndex is outside the play queue",
        ));
    }
    let user_id = ctx.user()?.user_id().to_owned();
    ctx.store
        .replace_play_queue(
            &user_id,
            &file_ids,
            current_index.map(|index| index as usize),
            position,
            &ctx.p("c")?.unwrap_or_default(),
        )
        .await
        .map_err(Ctx::store_err)?;
    Ok(Outcome::ok())
}

/// Bookmarks (dead links skipped; pinned fields always present).
pub async fn get_bookmarks(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let user_id = ctx.user()?.user_id().to_owned();
    let records = ctx
        .store
        .list_bookmarks(&user_id)
        .await
        .map_err(Ctx::store_err)?;
    let file_ids = records
        .iter()
        .map(|record| record.file_id.clone())
        .collect::<Vec<_>>();
    let mapped = ctx
        .store
        .get_tracks_by_file_ids(Kept::Any, &file_ids)
        .await
        .map_err(Ctx::store_err)?;
    let mut bookmarks = Vec::new();
    for bookmark in &records {
        let Some(track) = mapped.get(&bookmark.file_id) else {
            continue;
        };
        bookmarks.push(SBookmark {
            position: bookmark.position_ms,
            username: effective_username(ctx.user()?),
            created: super::views::iso(Some(bookmark.created_at))
                .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned()),
            changed: super::views::iso(Some(bookmark.changed_at))
                .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned()),
            entry: ctx.child(track),
            comment: (!bookmark.comment.is_empty()).then(|| bookmark.comment.clone()),
        });
    }
    Outcome::keyed("bookmarks", Wrap("bookmark", bookmarks))
}

/// Create or update a bookmark.
pub async fn create_bookmark(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let file_id = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Track)?;
    let file_id = current_id(ctx, IdKind::Track, file_id).await?;
    let position = ctx.pint("position", None, Some(0), Some(MAX_MEDIA_POSITION_MS))?;
    if position.is_none() {
        return Err(SubsonicError::missing("position"));
    }
    let comment = ctx
        .params
        .string_max("comment", Some(""), 4096)?
        .unwrap_or_default();
    let user_id = ctx.user()?.user_id().to_owned();
    let missing = ctx
        .store
        .missing_targets(&[(IdKind::Track, file_id.clone())])
        .await
        .map_err(Ctx::store_err)?;
    if !missing.is_empty() {
        return Err(SubsonicError::new(NOT_FOUND, "Bookmark song not found"));
    }
    ctx.store
        .upsert_bookmark(&user_id, &file_id, position.unwrap_or(0), &comment)
        .await
        .map_err(Ctx::store_err)?;
    Ok(Outcome::ok())
}

/// Delete a bookmark (the song must exist).
pub async fn delete_bookmark(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let file_id = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Track)?;
    let file_id = current_id(ctx, IdKind::Track, file_id).await?;
    let user_id = ctx.user()?.user_id().to_owned();
    let missing = ctx
        .store
        .missing_targets(&[(IdKind::Track, file_id.clone())])
        .await
        .map_err(Ctx::store_err)?;
    if !missing.is_empty() {
        return Err(SubsonicError::new(NOT_FOUND, "Bookmark song not found"));
    }
    ctx.store
        .delete_bookmark(&user_id, &file_id)
        .await
        .map_err(Ctx::store_err)?;
    Ok(Outcome::ok())
}
