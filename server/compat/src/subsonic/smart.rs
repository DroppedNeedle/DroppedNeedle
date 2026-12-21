//! Saved smart playlists as read-only playlists in a Subsonic app.
//!
//! Listing follows the Connect Apps switch; opening by id works either way.
//! Every write, delete and share is refused with code 50 once the playlist is
//! the caller's own, so nothing reveals that someone else's exists.

use droppedneedle_catalog::collections::smart_playlists::app::{
    AppSmartPlaylist, AppSmartPlaylistMeta,
};

use super::error::{NOT_AUTHORIZED, NOT_FOUND, SubsonicError};
use super::ids::{IdKind, encode};
use super::models::SPlaylist;
use super::playlists::{served_tracks, song_ids, with_songs};
use super::views::iso;
use super::{Ctx, Outcome};

const EDIT_REFUSAL: &str = "Edit smart playlists in DroppedNeedle";
const SHARE_REFUSAL: &str = "Smart playlists can't be shared";

/// The saved smart playlist an app's id names, when it names one.
pub(super) fn id(sid: &str) -> Option<&str> {
    sid.strip_prefix(IdKind::SmartPlaylist.prefix())
}

/// The caller's saved smart playlists as rows of `getPlaylists`.
pub(super) fn listed(
    ctx: &Ctx<'_>,
    rows: Vec<AppSmartPlaylist>,
) -> Result<Vec<SPlaylist>, SubsonicError> {
    let owner = ctx.user()?.username().to_owned();
    Ok(rows
        .into_iter()
        .map(|playlist| playlist_row(&owner, playlist))
        .collect())
}

/// `getPlaylist`: the served songs and their count and length.
pub(super) async fn detail(ctx: &Ctx<'_>, smart_id: &str) -> Result<Outcome, SubsonicError> {
    let view = ctx.user()?.profile.view();
    let Some((playlist, ids)) = ctx
        .store
        .smart()
        .track_ids(&view, smart_id, 0, u64::MAX)
        .await
        .map_err(|error| Ctx::store_err(error.into()))?
    else {
        return Err(SubsonicError::new(NOT_FOUND, "Playlist not found"));
    };
    let tracks = served_tracks(ctx, &ids).await?;
    let owner = ctx.user()?.username().to_owned();
    let row = with_songs(ctx, playlist_row(&owner, playlist), &tracks);
    Outcome::keyed("playlist", row)
}

/// `updatePlaylist`: an app sending the values it already holds answers
/// `ok`; any edit is refused with code 50 once ownership is checked.
pub(super) async fn update(ctx: &Ctx<'_>, smart_id: &str) -> Result<Outcome, SubsonicError> {
    let playlist = owned(ctx, smart_id).await?;
    let add = song_ids(ctx, "songIdToAdd")?;
    if ctx.p("name")?.is_some_and(|name| name != playlist.name) {
        return Err(refusal(EDIT_REFUSAL));
    }
    if ctx.pbool("public", false)? {
        return Err(refusal(EDIT_REFUSAL));
    }
    if !ctx.plist("songIndexToRemove")?.is_empty() || !add.is_empty() {
        return Err(refusal(EDIT_REFUSAL));
    }
    Ok(Outcome::ok())
}

/// Refuse a write or delete of a saved smart playlist: 70 when it is not
/// the caller's, else 50 with `why`.
pub(super) async fn refuse(
    ctx: &Ctx<'_>,
    smart_id: &str,
    why: &'static str,
) -> Result<Outcome, SubsonicError> {
    owned(ctx, smart_id).await?;
    Err(refusal(why))
}

/// `createShare` cannot share a smart playlist: check ownership, then 50.
pub(super) async fn refuse_share(
    ctx: &Ctx<'_>,
    items: &[(IdKind, String)],
) -> Result<(), SubsonicError> {
    for (kind, internal) in items {
        if *kind == IdKind::SmartPlaylist {
            owned(ctx, internal).await?;
            return Err(refusal(SHARE_REFUSAL));
        }
    }
    Ok(())
}

/// `getCoverArt`: the same tiled picture as an ordinary playlist, or the
/// neutral placeholder when it has no covered album.
pub(super) async fn cover(ctx: &Ctx<'_>, smart_id: &str) -> Result<Outcome, SubsonicError> {
    let view = ctx.user()?.profile.view();
    let art = ctx
        .store
        .smart_cover(&view, smart_id)
        .await
        .map_err(Ctx::store_err)?;
    super::media::playlist_cover_outcome(ctx, art)
}

async fn owned(ctx: &Ctx<'_>, smart_id: &str) -> Result<AppSmartPlaylistMeta, SubsonicError> {
    let view = ctx.user()?.profile.view();
    ctx.store
        .smart()
        .metadata(&view, smart_id)
        .await
        .map_err(|error| Ctx::store_err(error.into()))?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Playlist not found"))
}

fn playlist_row(owner: &str, playlist: AppSmartPlaylist) -> SPlaylist {
    let id = encode(IdKind::SmartPlaylist, &playlist.id);
    SPlaylist {
        id: id.clone(),
        name: playlist.name,
        owner: Some(owner.to_owned()),
        public: Some(false),
        readonly: true,
        songCount: i64::try_from(playlist.track_count).unwrap_or(i64::MAX),
        duration: Some(i64::try_from(playlist.seconds).unwrap_or(i64::MAX)),
        created: iso(Some(playlist.created_ms / 1000)),
        changed: iso(Some(playlist.changed_ms / 1000)),
        coverArt: Some(id),
        ..SPlaylist::default()
    }
}

fn refusal(why: &'static str) -> SubsonicError {
    SubsonicError::new(NOT_AUTHORIZED, why)
}
