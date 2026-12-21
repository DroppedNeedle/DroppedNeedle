//! Playlist handlers: the caller's readable and editable playlists, plus the
//! song helpers shared with Jams and saved smart playlists.

use super::error::{NOT_FOUND, SubsonicError};
use super::ids::{IdKind, decode_expect, encode};
use super::library::current_tracks;
use super::models::{SPlaylist, Wrap};
use super::params::SubsonicParameters;
use super::records::{PlaylistDetail, PlaylistEntry, PlaylistRecord};
use super::views::ViewTrack;
use super::{Ctx, Outcome, jam, smart};
use crate::library::CompatError;
use crate::subsonic::store::Kept;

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
        .get_tracks_by_file_ids(Kept::Any, &file_ids)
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
    with_songs(ctx, playlist_head(record, owner, can_edit), tracks)
}

/// A playlist without its songs, their count and their length.
fn playlist_head(record: &PlaylistRecord, owner: String, can_edit: bool) -> SPlaylist {
    SPlaylist {
        id: encode(IdKind::Playlist, &record.id),
        name: record.name.clone(),
        owner: Some(owner),
        public: Some(record.is_public),
        readonly: !can_edit,
        created: record.created_at.clone(),
        changed: record.changed_at.clone(),
        coverArt: Some(encode(IdKind::Playlist, &record.id)),
        ..SPlaylist::default()
    }
}

/// `playlist` with the songs it serves, which its count and length go by.
pub(super) fn with_songs(ctx: &Ctx<'_>, playlist: SPlaylist, tracks: &[ViewTrack]) -> SPlaylist {
    let seconds = tracks
        .iter()
        .map(|track| track.duration_seconds.round() as i64);
    SPlaylist {
        songCount: tracks.len() as i64,
        duration: Some(seconds.sum()),
        entry: Some(tracks.iter().map(|track| ctx.child(track)).collect()),
        ..playlist
    }
}

/// The playlists the caller may read, with streamable-only counts (#181),
/// their saved smart playlists read-only, and the Jam they are in.
pub async fn playlists(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let (views, smart_rows) = ctx
        .store
        .get_all_playlists()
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
        out.push(SPlaylist {
            songCount: view.song_count,
            duration: Some(view.duration),
            ..playlist_head(record, owner, view.can_edit)
        });
    }
    out.extend(smart::listed(ctx, smart_rows)?);
    out.extend(jam::listed(ctx).await?);
    Outcome::keyed("playlists", Wrap("playlist", out))
}

/// Playlist detail.
pub async fn playlist(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let sid = ctx.p("id")?.unwrap_or_default();
    if let Some(smart_id) = smart::id(&sid) {
        return smart::detail(ctx, smart_id).await;
    }
    if let Some(jam_id) = jam::id(&sid) {
        return jam::detail(ctx, jam_id).await;
    }
    let pid = decode_expect(&sid, IdKind::Playlist)?;
    let user_id = ctx.user()?.user_id().to_owned();
    let detail = ctx
        .store
        .get_playlist_with_tracks(&pid, &user_id)
        .await
        .map_err(Ctx::store_err)?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Playlist not found"))?;
    Outcome::keyed("playlist", playlist_detail(ctx, &detail).await?)
}

/// The library tracks a repeated song parameter names.
pub(super) fn song_ids(ctx: &Ctx<'_>, key: &str) -> Result<Vec<String>, SubsonicError> {
    ctx.plist(key)?
        .iter()
        .map(|sid| decode_expect(sid, IdKind::Track))
        .collect()
}

/// The tracks of `file_ids` the library holds, in their order and each as
/// often as it is named.
pub(super) async fn served_tracks(
    ctx: &Ctx<'_>,
    file_ids: &[String],
) -> Result<Vec<ViewTrack>, SubsonicError> {
    let by_id = ctx
        .store
        .get_tracks_by_file_ids(Kept::Any, file_ids)
        .await
        .map_err(Ctx::store_err)?;
    Ok(file_ids
        .iter()
        .filter_map(|id| by_id.get(id).cloned())
        .collect())
}

/// Create a playlist, or rewrite the songs it serves when `playlistId` is
/// given: songs the app is not shown stay where they are. Every read comes
/// first and the change is one write with nothing read
/// back, so a busy answer means nothing was written and asking again is
/// safe. The answer lists the songs as read before the write.
pub async fn create_playlist(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let user_id = ctx.user()?.user_id().to_owned();
    let song_file_ids = song_ids(ctx, "songId")?;
    let playlist_id = ctx.p("playlistId")?;
    if let Some(smart_id) = playlist_id.as_deref().and_then(smart::id) {
        return smart::refuse(ctx, smart_id, "Edit smart playlists in DroppedNeedle").await;
    }
    if let Some(jam_id) = playlist_id.as_deref().and_then(jam::id) {
        return jam::refuse(ctx, jam_id, "Change the Jam's songs in DroppedNeedle").await;
    }
    let song_file_ids = current_tracks(ctx, song_file_ids).await?;
    let tracks = served_tracks(ctx, &song_file_ids).await?;
    let mut other_owner = None;
    let record = match playlist_id {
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
    let sid = ctx.p("playlistId")?.unwrap_or_default();
    if let Some(smart_id) = smart::id(&sid) {
        return smart::update(ctx, smart_id).await;
    }
    if let Some(jam_id) = jam::id(&sid) {
        return jam::update(ctx, jam_id).await;
    }
    let pid = decode_expect(&sid, IdKind::Playlist)?;
    let user_id = ctx.user()?.user_id().to_owned();
    let add_file_ids = current_tracks(ctx, song_ids(ctx, "songIdToAdd")?).await?;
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
    let sid = ctx.p("id")?.unwrap_or_default();
    if let Some(smart_id) = smart::id(&sid) {
        return smart::refuse(ctx, smart_id, "Edit smart playlists in DroppedNeedle").await;
    }
    if let Some(jam_id) = jam::id(&sid) {
        return jam::refuse(ctx, jam_id, "Leave or end the Jam in DroppedNeedle").await;
    }
    let pid = decode_expect(&sid, IdKind::Playlist)?;
    let user_id = ctx.user()?.user_id().to_owned();
    ctx.store
        .delete_playlist(&pid, &user_id)
        .await
        .map_err(Ctx::store_err)?;
    Ok(Outcome::ok())
}
