//! Library handlers: playlists, favorites, scrobble, queues,
//! bookmarks, info, lyrics, genres, user, scan, discovery.

use super::browse::validate_music_folder;
use super::error::{NOT_AUTHORIZED, NOT_FOUND, SubsonicError};
use super::ids::{IdKind, decode, decode_expect, encode};
use super::models::{
    SAgent, SAlbumInfo, SArtistInfo, SBookmark, SCue, SCueLine, SLyrics, SLyricsLine, SPlayQueue,
    SPlayQueueByIndex, SPlaylist, SScanStatus, SSearchResult, SSimilarArtist, SSonicMatch,
    SStructuredLyrics, SUser, Wrap,
};
use super::params::SubsonicParameters;
use super::picture::{INFO_SIZES, PictureKind};
use super::records::{PlaylistDetail, PlaylistEntry, PlaylistRecord};
use super::views::{ViewTrack, iso};
use super::{Ctx, Outcome};
use crate::library::{CompatError, SoundSeed};
use crate::subsonic::principal::CompatPrincipal;
use droppedneedle_library::tags::lyrics::{AgentRole, LyricsKind, LyricsTrack};

/// Max play-queue items.
pub const MAX_QUEUE_ITEMS: usize = 500;
/// Max media position in ms.
pub const MAX_MEDIA_POSITION_MS: i64 = 604_800_000;

/// Kinds star/setRating accept.
pub const FAVORITE_KINDS: &[IdKind] = &[IdKind::Artist, IdKind::Album, IdKind::Track];

/// Playlist detail with streamable entries only: legacy/outbound
/// entries and dead file links are skipped, and the count matches what
/// is served (#181).
pub async fn playlist_detail(
    ctx: &Ctx<'_>,
    detail: &PlaylistDetail,
) -> Result<SPlaylist, SubsonicError> {
    let tracks: Vec<ViewTrack> = served_entries(ctx, &detail.tracks)
        .await?
        .into_iter()
        .map(|(_, track)| track)
        .collect();
    let owner = if detail.is_owner {
        ctx.user()?.username().to_owned()
    } else {
        detail.owner_name.clone()
    };
    Ok(playlist_view(
        ctx,
        &detail.record,
        &tracks,
        owner,
        detail.can_edit,
    ))
}

/// The entries of `entries` an app is served, in order, with their
/// tracks: those with a library file whose track is live. An app's
/// indexes and its rewrites count these alone, so the songs it never sees
/// (waiting for a download, or a file that is gone) are never touched.
async fn served_entries(
    ctx: &Ctx<'_>,
    entries: &[PlaylistEntry],
) -> Result<Vec<(String, ViewTrack)>, SubsonicError> {
    let file_ids: Vec<String> = entries
        .iter()
        .filter_map(|entry| entry.library_file_id.clone())
        .collect();
    if file_ids.is_empty() {
        return Ok(Vec::new());
    }
    let by_id = ctx
        .store
        .get_tracks_by_file_ids(&file_ids)
        .await
        .map_err(Ctx::store_err)?;
    Ok(entries
        .iter()
        .filter_map(|entry| {
            let file_id = entry.library_file_id.as_deref()?;
            let track = by_id.get(file_id)?.clone();
            Some((entry.id.clone(), track))
        })
        .collect())
}

/// A playlist with the tracks it serves.
fn playlist_view(
    ctx: &Ctx<'_>,
    record: &PlaylistRecord,
    tracks: &[ViewTrack],
    owner: String,
    can_edit: bool,
) -> SPlaylist {
    let total = tracks
        .iter()
        .map(|track| track.duration_seconds.round() as i64)
        .sum::<i64>();
    let songs = tracks
        .iter()
        .map(|track| ctx.child(track))
        .collect::<Vec<_>>();
    SPlaylist {
        id: encode(IdKind::Playlist, &record.id),
        name: record.name.clone(),
        comment: None,
        owner: Some(owner),
        public: Some(record.is_public),
        readonly: !can_edit,
        songCount: songs.len() as i64,
        duration: Some(total),
        created: record.created_at.clone(),
        changed: record.changed_at.clone(),
        coverArt: Some(encode(IdKind::Playlist, &record.id)),
        entry: Some(songs),
    }
}

/// The playlists the caller may read, with streamable-only counts (#181).
pub async fn playlists(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let user_id = ctx.user()?.user_id().to_owned();
    let views = ctx
        .store
        .get_all_playlists(&user_id)
        .await
        .map_err(Ctx::store_err)?;
    let mut out = Vec::new();
    for view in &views {
        let record = &view.record;
        let owner = if view.is_owner {
            ctx.user()?.username().to_owned()
        } else {
            view.owner_name.clone()
        };
        let (song_count, duration) = (view.song_count, view.duration);
        out.push(SPlaylist {
            id: encode(IdKind::Playlist, &record.id),
            name: record.name.clone(),
            comment: None,
            owner: Some(owner),
            public: Some(record.is_public),
            readonly: !view.can_edit,
            songCount: song_count,
            duration: Some(duration),
            created: record.created_at.clone(),
            changed: record.changed_at.clone(),
            coverArt: Some(encode(IdKind::Playlist, &record.id)),
            entry: None,
        });
    }
    Outcome::keyed("playlists", Wrap("playlist", out))
}

/// Playlist detail.
pub async fn playlist(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let pid = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Playlist)?;
    let user_id = ctx.user()?.user_id().to_owned();
    let detail = ctx
        .store
        .get_playlist_with_tracks(&pid, &user_id)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Playlist not found"))?;
    Outcome::keyed("playlist", playlist_detail(ctx, &detail).await?)
}

/// Create a playlist, or rewrite the songs it serves when `playlistId` is
/// given: songs the app is not shown stay where they are. Every read comes
/// first and the change is one write with nothing read
/// back, so a busy answer means nothing was written and asking again is
/// safe. The answer lists the songs as read before the write.
pub async fn create_playlist(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let user_id = ctx.user()?.user_id().to_owned();
    let song_file_ids = ctx
        .plist("songId")?
        .iter()
        .map(|sid| decode_expect(sid, IdKind::Track))
        .collect::<Result<Vec<_>, _>>()?;
    let song_file_ids = current_tracks(ctx, song_file_ids).await?;
    let by_id = ctx
        .store
        .get_tracks_by_file_ids(&song_file_ids)
        .await
        .map_err(Ctx::store_err)?;
    let tracks: Vec<ViewTrack> = song_file_ids
        .iter()
        .filter_map(|fid| by_id.get(fid).cloned())
        .collect();
    let mut other_owner = None;
    let record = match ctx.p("playlistId")? {
        Some(playlist_id) => {
            let pid = decode_expect(&playlist_id, IdKind::Playlist)?;
            let name = ctx.p("name")?;
            other_owner = ctx
                .store
                .other_owner_name(&pid, &user_id)
                .await
                .map_err(Ctx::store_err)?;
            // Only the songs the app was shown are rewritten; on a playlist
            // the caller may not read, the write refuses as it always has.
            let shown = match ctx
                .store
                .get_playlist_with_tracks(&pid, &user_id)
                .await
                .map_err(Ctx::store_err)?
            {
                Some(detail) => served_entries(ctx, &detail.tracks).await?,
                None => Vec::new(),
            };
            let served = shown.into_iter().map(|(id, _)| id).collect();
            ctx.store
                .replace_playlist(&pid, &user_id, name.as_deref(), served, &song_file_ids)
                .await
                .map_err(Ctx::store_err)?
        }
        None => {
            let name = ctx.p("name")?.unwrap_or_default();
            if name.is_empty() {
                return Err(SubsonicError::missing("name"));
            }
            ctx.store
                .create_playlist(&name, &user_id, &song_file_ids)
                .await
                .map_err(Ctx::store_err)?
        }
    };
    let owner = match other_owner {
        Some(name) => name,
        None => ctx.user()?.username().to_owned(),
    };
    Outcome::keyed(
        "playlist",
        playlist_view(ctx, &record, &tracks, owner, true),
    )
}

/// Update a playlist: rename, visibility, remove-by-index, append. Every
/// read and check comes first, and each kind of change is one write. A
/// request asking for more than one kind makes more than one write, so
/// after the first lands a busy database answers as a failure: a busy
/// answer tells the app nothing was done and to ask again.
pub async fn update_playlist(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let pid = decode_expect(&ctx.p("playlistId")?.unwrap_or_default(), IdKind::Playlist)?;
    let user_id = ctx.user()?.user_id().to_owned();
    let add_file_ids = ctx
        .plist("songIdToAdd")?
        .iter()
        .map(|sid| decode_expect(sid, IdKind::Track))
        .collect::<Result<Vec<_>, _>>()?;
    let add_file_ids = current_tracks(ctx, add_file_ids).await?;
    let mut remove_indices = Vec::new();
    for value in ctx.plist("songIndexToRemove")? {
        let single = SubsonicParameters::new(vec![("songIndexToRemove".to_owned(), value)]);
        remove_indices.push(single.integer(
            "songIndexToRemove",
            None,
            Some(0),
            Some(2_147_483_647),
        )?);
    }
    let public = match ctx.p("public")? {
        Some(public) => {
            let single = SubsonicParameters::new(vec![("public".to_owned(), public)]);
            Some(single.boolean("public", false)?)
        }
        None => None,
    };
    // Indexes are read against a playlist the caller may edit. On any other
    // the remove is still sent, so it answers the usual refusal whatever
    // the index and never hints at the playlist's length.
    let (remove_ids, not_theirs) = if remove_indices.is_empty() {
        (Vec::new(), false)
    } else {
        match ctx
            .store
            .get_playlist_tracks(&pid, &user_id)
            .await
            .map_err(Ctx::store_err)?
        {
            Some(entries) => {
                let served = served_entries(ctx, &entries).await?;
                (
                    remove_indices
                        .into_iter()
                        .flatten()
                        .filter_map(|index| served.get(index as usize).map(|(id, _)| id.clone()))
                        .collect::<Vec<_>>(),
                    false,
                )
            }
            None => (Vec::new(), true),
        }
    };
    let mut wrote = false;
    let failed = |wrote: bool| {
        move |err: CompatError| Ctx::store_err(if wrote { err.after_write() } else { err })
    };
    if let Some(name) = ctx.p("name")? {
        ctx.store
            .update_playlist(&pid, &user_id, &name)
            .await
            .map_err(failed(wrote))?;
        wrote = true;
    }
    if let Some(is_public) = public {
        ctx.store
            .set_playlist_public(&pid, &user_id, is_public)
            .await
            .map_err(failed(wrote))?;
        wrote = true;
    }
    if !remove_ids.is_empty() || not_theirs {
        ctx.store
            .remove_playlist_tracks(&pid, &user_id, &remove_ids)
            .await
            .map_err(failed(wrote))?;
        wrote = true;
    }
    if !add_file_ids.is_empty() {
        ctx.store
            .add_playlist_files(&pid, &add_file_ids, &user_id)
            .await
            .map_err(failed(wrote))?;
    }
    Ok(Outcome::ok())
}

/// Delete a playlist.
pub async fn delete_playlist(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let pid = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Playlist)?;
    let user_id = ctx.user()?.user_id().to_owned();
    ctx.store
        .delete_playlist(&pid, &user_id)
        .await
        .map_err(Ctx::store_err)?;
    Ok(Outcome::ok())
}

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

/// Track ids as they are now, one read each, in order.
pub(crate) async fn current_tracks(
    ctx: &Ctx<'_>,
    file_ids: Vec<String>,
) -> Result<Vec<String>, SubsonicError> {
    let mut current = Vec::with_capacity(file_ids.len());
    for file_id in file_ids {
        current.push(current_id(ctx, IdKind::Track, file_id).await?);
    }
    Ok(current)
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
        .get_tracks_by_file_ids(&track_ids)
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

/// Validated queue ids: at most 500, all tracks, as they are now.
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

/// The queued songs the library still holds, with the current index and
/// position moved to match. As on Navidrome, a song the library no longer
/// holds never fails the whole save: it is left out, and when it was
/// current the next song becomes current, from its start.
async fn known_queue(
    ctx: &Ctx<'_>,
    file_ids: Vec<String>,
    current: usize,
    position: i64,
) -> Result<(Vec<String>, Option<usize>, i64), SubsonicError> {
    let unique: Vec<(IdKind, String)> = file_ids
        .iter()
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .map(|fid| (IdKind::Track, (*fid).clone()))
        .collect();
    let missing: std::collections::HashSet<String> = ctx
        .store
        .missing_targets(&unique)
        .await
        .map_err(Ctx::store_err)?
        .into_iter()
        .map(|(_, fid)| fid)
        .collect();
    let before = file_ids[..current]
        .iter()
        .filter(|fid| !missing.contains(*fid))
        .count();
    let position = if missing.contains(&file_ids[current]) {
        0
    } else {
        position
    };
    let kept: Vec<String> = file_ids
        .into_iter()
        .filter(|fid| !missing.contains(fid))
        .collect();
    let current = (!kept.is_empty()).then(|| before.min(kept.len() - 1));
    Ok((kept, current, position))
}

/// Queue entries with stale file ids filtered and the current index
/// remapped (out-of-range current falls back to 0).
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
    let queue = ctx
        .store
        .get_play_queue(&user_id)
        .await
        .map_err(Ctx::store_err)?;
    let mapped = ctx
        .store
        .get_tracks_by_file_ids(&queue.file_ids)
        .await
        .map_err(Ctx::store_err)?;
    let mut tracks = Vec::new();
    let mut retained = Vec::new();
    for (index, file_id) in queue.file_ids.iter().enumerate() {
        if let Some(track) = mapped.get(file_id) {
            tracks.push(ctx.child(track));
            retained.push(index);
        }
    }
    let mut current_index = None;
    if !tracks.is_empty() {
        current_index = queue
            .current_index
            .and_then(|current| retained.iter().position(|index| *index == current))
            .or(Some(0));
    }
    Ok((queue, tracks, current_index))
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
    let position = ctx
        .pint("position", Some(0), Some(0), Some(MAX_MEDIA_POSITION_MS))?
        .unwrap_or(0)
        .max(0);
    let (file_ids, current_index, position) = if !file_ids.is_empty() {
        let Some(current) = current else {
            return Err(SubsonicError::new(
                10,
                "current is required for a non-empty play queue",
            ));
        };
        let current_file_id = decode_expect(&current, IdKind::Track)?;
        let current_file_id = current_id(ctx, IdKind::Track, current_file_id).await?;
        let index = file_ids
            .iter()
            .position(|fid| *fid == current_file_id)
            .ok_or_else(|| SubsonicError::new(10, "current must reference a queued song"))?;
        known_queue(ctx, file_ids, index, position).await?
    } else if current.is_some() {
        return Err(SubsonicError::new(
            10,
            "current is invalid for an empty play queue",
        ));
    } else {
        (file_ids, None, position)
    };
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
    let position = ctx
        .pint("position", Some(0), Some(0), Some(MAX_MEDIA_POSITION_MS))?
        .unwrap_or(0)
        .max(0);
    if !file_ids.is_empty() && current_index.is_none() {
        return Err(SubsonicError::new(
            10,
            "currentIndex is required for a non-empty play queue",
        ));
    }
    let (file_ids, current_index, position) = match current_index {
        None => (file_ids, None, position),
        Some(index) if index as usize >= file_ids.len() => {
            return Err(SubsonicError::new(
                10,
                "currentIndex is outside the play queue",
            ));
        }
        Some(index) => known_queue(ctx, file_ids, index as usize, position).await?,
    };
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
        .get_tracks_by_file_ids(&file_ids)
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

/// Login name, falling back to the display name in queue, bookmark and
/// user responses.
pub fn effective_username(user: &CompatPrincipal) -> String {
    if user.username().is_empty() {
        user.display_name().to_owned()
    } else {
        user.username().to_owned()
    }
}

/// Artist info: projected MBID or an empty string (else the raw mbid when
/// it looks like one) plus small/medium/large open picture links, and up
/// to `count` similar artists the library holds, from the similar-artists
/// answer Discover keeps (kept rows only: an artist with none has none,
/// and nothing is asked for). `includeNotPresent` is parsed and ignored:
/// an artist the library lacks has nothing to open.
pub async fn artist_info(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let mbid = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Artist)?;
    let mbid = current_id(ctx, IdKind::Artist, mbid).await?;
    let count = ctx
        .pint("count", Some(20), Some(0), Some(500))?
        .unwrap_or(20)
        .max(0) as usize;
    ctx.pbool("includeNotPresent", false)?;
    let (artist, _) = ctx
        .store
        .get_artist_with_albums(&mbid)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Artist not found"))?;
    let music_brainz_id = if artist.provider_identity_projected {
        Some(artist.musicbrainz_artist_id.clone().unwrap_or_default())
    } else if artist.artist_mbid.contains('-') {
        Some(artist.artist_mbid.clone())
    } else {
        None
    };
    let [small, medium, large] = INFO_SIZES
        .map(|size| ctx.picture_link(PictureKind::Artist, &artist.artist_mbid, size, None));
    let id3 = ctx.endpoint_name == "getartistinfo2";
    let key = if id3 { "artistInfo2" } else { "artistInfo" };
    let similar = match artist
        .musicbrainz_artist_id
        .as_deref()
        .filter(|_| artist.provider_identity_projected && count > 0)
    {
        Some(artist_mbid) => ctx
            .store
            .similar_artists(artist_mbid, count)
            .await
            .map_err(Ctx::store_err)?,
        None => Vec::new(),
    };
    let similar_artist = similar
        .iter()
        .filter(|similar| similar.artist_mbid != artist.artist_mbid)
        .map(|similar| {
            if id3 {
                SSimilarArtist::Id3(ctx.artist_id3(similar))
            } else {
                SSimilarArtist::File(ctx.artist_file(similar))
            }
        })
        .collect();
    Outcome::keyed(
        key,
        SArtistInfo {
            biography: None,
            musicBrainzId: music_brainz_id,
            lastFmUrl: None,
            smallImageUrl: small,
            mediumImageUrl: medium,
            largeImageUrl: large,
            similarArtist: similar_artist,
        },
    )
}

/// Album info: projected MBID or an empty string (else the raw rg mbid)
/// plus sized open picture links.
pub async fn album_info(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let rg = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Album)?;
    let rg = current_id(ctx, IdKind::Album, rg).await?;
    let album = ctx
        .store
        .get_album(&rg)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Album not found"))?;
    let [small, medium, large] = INFO_SIZES.map(|size| {
        ctx.picture_link(
            PictureKind::Album,
            &album.rg_mbid,
            size,
            album.cover_version.as_deref(),
        )
    });
    let music_brainz_id = if album.provider_identity_projected {
        Some(album.musicbrainz_album_id.clone().unwrap_or_default())
    } else {
        Some(album.rg_mbid.clone())
    };
    Outcome::keyed(
        "albumInfo",
        SAlbumInfo {
            notes: None,
            musicBrainzId: music_brainz_id,
            lastFmUrl: None,
            smallImageUrl: small,
            mediumImageUrl: medium,
            largeImageUrl: large,
        },
    )
}

/// Structured lyrics (extension songLyrics:1 and 2); no lyrics -> empty
/// list. Without `enhanced` the answer is songLyrics:1: the main track
/// only, lines with their starts. With it, the main track then each
/// translation and pronunciation, each with its kind, line ends and word
/// timing.
pub async fn lyrics_by_song_id(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let file_id = decode_expect(&ctx.p("id")?.unwrap_or_default(), IdKind::Track)?;
    let enhanced = ctx.pbool("enhanced", false)?;
    let file_id = current_id(ctx, IdKind::Track, file_id).await?;
    let track = ctx
        .store
        .get_track(&file_id)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Song not found"))?;
    let lyrics = ctx
        .store
        .get_lyrics(&file_id)
        .await
        .map_err(Ctx::store_err)?;
    let mut values = Vec::new();
    if let Some(lyrics) = lyrics {
        let layers = if enhanced {
            lyrics.layers.as_slice()
        } else {
            &[]
        };
        for lyrics_track in std::iter::once(&lyrics.main).chain(layers) {
            values.push(SStructuredLyrics {
                displayArtist: (!track.artist_name.is_empty()).then(|| track.artist_name.clone()),
                displayTitle: (!track.title.is_empty()).then(|| track.title.clone()),
                ..structured_lyrics(lyrics_track, enhanced)
            });
        }
    }
    Outcome::keyed("lyricsList", Wrap("structuredLyrics", values))
}

/// One lyrics track as a `structuredLyrics` entry. Under `enhanced`: its
/// kind, each line's end when it has a start, and its cue lines when it
/// is synced, with the agents they name. OpenSubsonic requires a start on
/// every line of a synced set (Music Assistant 2.10.13 drops its whole
/// track sync on one without), so a synced set with a line that has none
/// goes out unsynced, with no times and no cue lines.
fn structured_lyrics(lyrics: &LyricsTrack, enhanced: bool) -> SStructuredLyrics {
    let all_timed = lyrics.lines().iter().all(|line| line.start_ms().is_some());
    let timed = !lyrics.synced() || all_timed;
    let synced = lyrics.synced() && all_timed;
    let line = lyrics
        .lines()
        .iter()
        .map(|line| SLyricsLine {
            value: line.text().to_owned(),
            start: line.start_ms().filter(|_| timed),
            end: line
                .start_ms()
                .and(line.end_ms())
                .filter(|_| enhanced && timed),
        })
        .collect();
    let mut cue_lines = Vec::new();
    if enhanced && synced {
        for (index, line) in lyrics.lines().iter().enumerate() {
            for cue_line in line.cue_lines() {
                let (start, end) = cue_line.span(line.end_ms());
                let value = cue_line.text();
                cue_lines.push(SCueLine {
                    index,
                    agentId: cue_line
                        .agent()
                        .and_then(|agent| lyrics.agents().get(agent))
                        .map(|agent| agent.id().to_owned()),
                    start,
                    end,
                    value: value.to_owned(),
                    cue: cue_line
                        .cues()
                        .iter()
                        .map(|cue| SCue {
                            start: cue.start_ms(),
                            end: cue.end_ms(),
                            value: value
                                .get(cue.byte_start()..=cue.byte_end())
                                .unwrap_or_default()
                                .to_owned(),
                            byteStart: cue.byte_start(),
                            byteEnd: cue.byte_end(),
                        })
                        .collect(),
                });
            }
        }
    }
    let agents = if cue_lines.is_empty() {
        Vec::new()
    } else {
        lyrics
            .agents()
            .iter()
            .map(|agent| SAgent {
                id: agent.id().to_owned(),
                role: agent_role(agent.role()),
                name: agent.name().map(str::to_owned),
            })
            .collect()
    };
    SStructuredLyrics {
        kind: enhanced.then(|| lyrics_kind(lyrics.kind())),
        lang: lyrics.lang().unwrap_or("und").to_owned(),
        synced,
        line,
        agents,
        cueLine: cue_lines,
        displayArtist: None,
        displayTitle: None,
    }
}

/// A lyrics track's kind as songLyrics:2 spells it.
fn lyrics_kind(kind: LyricsKind) -> &'static str {
    match kind {
        LyricsKind::Main => "main",
        LyricsKind::Translation => "translation",
        LyricsKind::Pronunciation => "pronunciation",
    }
}

/// An agent's role as songLyrics:2 spells it.
fn agent_role(role: AgentRole) -> &'static str {
    match role {
        AgentRole::Main => "main",
        AgentRole::Voice => "voice",
        AgentRole::Bg => "bg",
        AgentRole::Group => "group",
    }
}

/// Legacy flat lyrics: exact title (+artist) match, deterministic by
/// file id; a miss renders an empty value (not an error).
pub async fn lyrics(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let artist = ctx.p("artist")?;
    let title = ctx.p("title")?.unwrap_or_default();
    if title.is_empty() {
        return Err(SubsonicError::missing("title"));
    }
    let tracks = ctx
        .store
        .get_tracks_by_title(&title)
        .await
        .map_err(Ctx::store_err)?;
    let mut candidates: Vec<_> = tracks
        .into_iter()
        .filter(|track| track.title.to_lowercase() == title.to_lowercase())
        .collect();
    if let Some(artist) = artist.as_deref() {
        candidates.retain(|track| track.artist_name.to_lowercase() == artist.to_lowercase());
    }
    if candidates.is_empty() {
        return Outcome::keyed(
            "lyrics",
            SLyrics {
                artist: artist.unwrap_or_default(),
                title,
                value: String::new(),
            },
        );
    }
    candidates.sort_by(|a, b| a.file_id.cmp(&b.file_id));
    let track = &candidates[0];
    let lyrics = ctx
        .store
        .get_lyrics(&track.file_id)
        .await
        .map_err(Ctx::store_err)?;
    let value = lyrics
        .map(|lyrics| {
            lyrics
                .main
                .lines()
                .iter()
                .map(|line| line.text())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    Outcome::keyed(
        "lyrics",
        SLyrics {
            artist: track.artist_name.clone(),
            title: track.title.clone(),
            value,
        },
    )
}

/// An empty list under `key`, its items named `item`: podcasts and
/// internet radio, which the server does not keep. Music Assistant syncs
/// both and logs a failed step on the unknown-method 404.
pub async fn nothing_kept(key: &'static str, item: &'static str) -> Result<Outcome, SubsonicError> {
    Outcome::keyed(key, Wrap(item, Vec::<super::models::SChild>::new()))
}

/// Genre list.
pub async fn genres(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let genres = ctx.store.get_genres().await.map_err(Ctx::store_err)?;
    Outcome::keyed(
        "genres",
        Wrap(
            "genre",
            genres
                .iter()
                .map(super::views::to_genre)
                .collect::<Vec<_>>(),
        ),
    )
}

/// Songs of a genre page.
pub async fn songs_by_genre(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    validate_music_folder(&ctx.params)?;
    let genre = ctx.p("genre")?.unwrap_or_default();
    if genre.is_empty() {
        return Err(SubsonicError::missing("genre"));
    }
    let count = ctx
        .pint("count", Some(10), Some(1), Some(500))?
        .unwrap_or(10)
        .max(1) as usize;
    let offset = ctx
        .pint("offset", Some(0), Some(0), Some(2_147_483_647))?
        .unwrap_or(0)
        .max(0) as usize;
    let tracks = ctx
        .store
        .get_songs_by_genre(&genre, count, offset)
        .await
        .map_err(Ctx::store_err)?;
    Outcome::keyed(
        "songsByGenre",
        Wrap(
            "song",
            tracks
                .iter()
                .map(|track| ctx.child(track))
                .collect::<Vec<_>>(),
        ),
    )
}

/// Caller user object; the `username` param is required but ignored.
pub async fn user(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    if ctx.p("username")?.unwrap_or_default().is_empty() {
        return Err(SubsonicError::missing("username"));
    }
    let caller = ctx.user()?;
    Outcome::keyed(
        "user",
        SUser::caller(
            effective_username(caller),
            caller.is_admin(),
            ctx.settings.download_access.admits(caller.role()),
            super::share::caller_may_share(ctx.settings, caller.role()),
            ctx.settings.transcode_max_bitrate_kbps,
        ),
    )
}

/// Scan status. Before the first finished scan the three keys about the
/// last one are left out: Navidrome 0.62.0 leaves `scanType` and
/// `elapsedTime` out then (`omitempty` in `responses.ScanStatus`) and
/// sends a zero date for `lastScan`, which would not be true here.
pub async fn scan_status(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let status = ctx.store.scan_status().await.map_err(Ctx::store_err)?;
    let last = status.last.as_ref();
    Outcome::keyed(
        "scanStatus",
        SScanStatus {
            scanning: status.scanning,
            count: Some(status.count),
            folderCount: Some(status.folder_count),
            lastScan: last.and_then(|last| iso(Some(last.finished_at))),
            scanType: last.map(|last| last.kind.clone()),
            elapsedTime: last.and_then(|last| last.elapsed_nanos),
        },
    )
}

/// Start a scan (admin-only -> 50).
pub async fn start_scan(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    if !ctx.user()?.is_admin() {
        return Err(SubsonicError::new(
            NOT_AUTHORIZED,
            "Administrator role is required to start a scan",
        ));
    }
    ctx.store.start_scan().await.map_err(Ctx::store_err)?;
    Outcome::keyed(
        "scanStatus",
        SScanStatus {
            scanning: true,
            count: Some(0),
            ..SScanStatus::default()
        },
    )
}

/// Top songs: the artist name must match exactly (case-insensitive),
/// else 70.
pub async fn top_songs(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let artist = ctx.p("artist")?.unwrap_or_default();
    if artist.is_empty() {
        return Err(SubsonicError::missing("artist"));
    }
    let count = ctx
        .pint("count", Some(50), Some(1), Some(500))?
        .unwrap_or(50)
        .max(1) as usize;
    let artists = ctx
        .store
        .get_artists(10, 0, Some(&artist))
        .await
        .map_err(Ctx::store_err)?;
    if !artists
        .iter()
        .any(|item| item.name.to_lowercase() == artist.to_lowercase())
    {
        return Err(SubsonicError::new(NOT_FOUND, "Artist not found"));
    }
    let user_id = ctx.user()?.user_id().to_owned();
    let tracks = ctx
        .store
        .get_top_songs(&artist, &user_id, count)
        .await
        .map_err(Ctx::store_err)?;
    Outcome::keyed(
        "topSongs",
        Wrap(
            "song",
            tracks
                .iter()
                .map(|track| ctx.child(track))
                .collect::<Vec<_>>(),
        ),
    )
}

/// Similar songs for an artist, album or song id (shared by both
/// spellings). While the sound engine answers apps, the library's tracks
/// that sound like the song, the album's tracks or some of the artist's,
/// in a station's walking order. Otherwise, or when nothing sounds near
/// enough, an album or song stands for its album artist (a song without
/// one, for its own artist) and the artist's tracks answer; Music
/// Assistant sends a song id for track radio.
pub async fn similar_songs_query(
    ctx: &Ctx<'_>,
) -> Result<Vec<super::views::ViewTrack>, SubsonicError> {
    let (kind, internal) = super::ids::decode(&ctx.p("id")?.unwrap_or_default())?;
    let internal = current_id(ctx, kind, internal).await?;
    let mbid = similar_seed_artist(ctx, kind, &internal).await?;
    let count = ctx
        .pint("count", Some(50), Some(1), Some(500))?
        .unwrap_or(50)
        .max(1) as usize;
    if ctx
        .store
        .get_artist_with_albums(&mbid)
        .await
        .map_err(Ctx::store_err)?
        .is_none()
    {
        return Err(SubsonicError::new(NOT_FOUND, "Artist not found"));
    }
    let user_id = ctx.user()?.user_id().to_owned();
    let seed = match kind {
        IdKind::Track => Some(SoundSeed::Track(&internal)),
        IdKind::Album => Some(SoundSeed::Album(&internal)),
        IdKind::Artist => Some(SoundSeed::Artist(&internal)),
        IdKind::Playlist | IdKind::Genre => None,
    };
    if let Some(seed) = seed {
        let found = ctx
            .store
            .sound_similar(&user_id, seed, count)
            .await
            .map_err(Ctx::store_err)?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    ctx.store
        .get_similar_songs(&mbid, &user_id, count)
        .await
        .map_err(Ctx::store_err)
}

/// The artist a getSimilarSongs id stands for; 70 for any other kind of
/// id, or one that names nothing.
async fn similar_seed_artist(
    ctx: &Ctx<'_>,
    kind: IdKind,
    internal: &str,
) -> Result<String, SubsonicError> {
    let not_found = || SubsonicError::new(NOT_FOUND, "Artist not found");
    match kind {
        IdKind::Artist => Ok(internal.to_owned()),
        IdKind::Album => ctx
            .store
            .get_album(internal)
            .await
            .map_err(Ctx::store_err)?
            .and_then(|album| album.artist_mbid)
            .ok_or_else(not_found),
        IdKind::Track => ctx
            .store
            .get_track(internal)
            .await
            .map_err(Ctx::store_err)?
            .and_then(|track| track.album_artist_mbid.or(track.artist_mbid))
            .ok_or_else(not_found),
        IdKind::Playlist | IdKind::Genre => Err(SubsonicError::new(
            NOT_FOUND,
            "Expected an artist, album or song id",
        )),
    }
}

/// The song a sonicSimilarity parameter names, as it is now; 10 when it
/// is missing, 70 for another kind of id or a song the library does not
/// hold.
async fn sonic_song(ctx: &Ctx<'_>, key: &str) -> Result<String, SubsonicError> {
    let raw = ctx
        .p(key)?
        .ok_or_else(|| SubsonicError::code_only(super::error::PARAM_MISSING))?;
    let internal = decode_expect(&raw, IdKind::Track)?;
    let internal = current_id(ctx, IdKind::Track, internal).await?;
    if ctx
        .store
        .get_track(&internal)
        .await
        .map_err(Ctx::store_err)?
        .is_none()
    {
        return Err(SubsonicError::new(NOT_FOUND, "Song not found"));
    }
    Ok(internal)
}

/// `matches` as `sonicMatch` entries, in order.
async fn sonic_matches(
    ctx: &Ctx<'_>,
    matches: Vec<crate::sound::Match>,
) -> Result<Outcome, SubsonicError> {
    let ids: Vec<String> = matches.iter().map(|found| found.track_id.clone()).collect();
    let tracks: std::collections::HashMap<String, ViewTrack> = ctx
        .store
        .get_tracks_in_order(&ids)
        .await
        .map_err(Ctx::store_err)?
        .into_iter()
        .map(|track| (track.file_id.clone(), track))
        .collect();
    let entries: Vec<SSonicMatch> = matches
        .iter()
        .filter_map(|found| {
            Some(SSonicMatch {
                entry: ctx.child(tracks.get(&found.track_id)?),
                similarity: found.similarity,
            })
        })
        .collect();
    Outcome::keyed("sonicMatch", entries)
}

/// OpenSubsonic `getSonicSimilarTracks` (extension `sonicSimilarity` 1):
/// up to `count` (10) library songs that sound like `id`, nearest first.
/// Served only while the sound engine answers apps; otherwise a plain 404
/// as for an unknown method. A song with no sound yet answers none.
pub async fn sonic_similar_tracks(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    if !ctx.store.sound().serves().await {
        return Ok(Outcome::NotServed);
    }
    let song = sonic_song(ctx, "id").await?;
    let count = ctx
        .pint("count", Some(10), Some(1), Some(500))?
        .unwrap_or(10) as usize;
    let user_id = ctx.user()?.user_id().to_owned();
    let matches = ctx
        .store
        .sound()
        .nearest(&user_id, &song, count)
        .await
        .map_err(Ctx::store_err)?
        .unwrap_or_default();
    sonic_matches(ctx, matches).await
}

/// The most songs one `findSonicPath` answers, whatever `count` asks: each
/// step scans every sound.
const PATH_MOST: i64 = 100;

/// OpenSubsonic `findSonicPath` (extension `sonicSimilarity` 1): up to
/// `count` (25, at most [`PATH_MOST`]) library songs leading from `startSongId` to `endSongId` by
/// how they sound, the start first and the end last, each with how alike
/// it sounds to the start. Served only while the sound engine answers
/// apps. Either end with no sound yet answers the two ends alone.
pub async fn find_sonic_path(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    if !ctx.store.sound().serves().await {
        return Ok(Outcome::NotServed);
    }
    let start = sonic_song(ctx, "startSongId").await?;
    let end = sonic_song(ctx, "endSongId").await?;
    let count = ctx
        .pint("count", Some(25), Some(2), Some(500))?
        .unwrap_or(25)
        .min(PATH_MOST) as usize;
    let user_id = ctx.user()?.user_id().to_owned();
    let matches = match ctx
        .store
        .sound()
        .path(&user_id, &start, &end, count)
        .await
        .map_err(Ctx::store_err)?
    {
        Some(matches) => matches,
        None => {
            let mut ends = vec![start.clone()];
            if end != start {
                ends.push(end.clone());
            }
            ends.into_iter()
                .map(|track_id| crate::sound::Match {
                    similarity: if track_id == start { 1.0 } else { 0.0 },
                    track_id,
                })
                .collect()
        }
    };
    sonic_matches(ctx, matches).await
}

/// Similar songs (ID3 key).
pub async fn similar_songs2(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let tracks = similar_songs_query(ctx).await?;
    Outcome::keyed(
        "similarSongs2",
        Wrap(
            "song",
            tracks
                .iter()
                .map(|track| ctx.child(track))
                .collect::<Vec<_>>(),
        ),
    )
}

/// Similar songs (file key).
pub async fn similar_songs(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let tracks = similar_songs_query(ctx).await?;
    Outcome::keyed(
        "similarSongs",
        Wrap(
            "song",
            tracks
                .iter()
                .map(|track| ctx.child(track))
                .collect::<Vec<_>>(),
        ),
    )
}
