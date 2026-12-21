//! The Jam someone is in, as one of their playlists in a Subsonic app.
//!
//! An app may read it and add to it, and that is all. What an app holds of
//! the list can be old, and in a live queue "take out number 5" is by then
//! somebody else's song. So a call that asks for anything else is refused
//! whole and says where to do it instead. Who may see a Jam, where an added
//! song goes and what can play is the Jam service's.

use droppedneedle_catalog::jam::{JamPlaylist, Who};

use super::error::{NOT_AUTHORIZED, NOT_FOUND, SubsonicError};
use super::ids::{IdKind, encode};
use super::models::SPlaylist;
use super::playlists::{served_tracks, song_ids, with_songs};
use super::views::iso;
use super::{Ctx, Outcome};

/// The Jam an app's playlist id names, when it names one.
pub(super) fn id(sid: &str) -> Option<&str> {
    sid.strip_prefix(IdKind::Jam.prefix())
}

/// The Jam the caller is in, as a row of `getPlaylists`.
pub(super) async fn listed(ctx: &Ctx<'_>) -> Result<Option<SPlaylist>, SubsonicError> {
    let jam = mine(ctx).await?;
    jam.map(|jam| row(ctx, jam)).transpose()
}

/// `getPlaylist`: the song playing and those after it.
pub(super) async fn detail(ctx: &Ctx<'_>, jam_id: &str) -> Result<Outcome, SubsonicError> {
    let jam = named(ctx, jam_id).await?;
    let user_id = ctx.user()?.user_id();
    let client = ctx.p("c")?.unwrap_or_default();
    let to_come = ctx.store.jams().to_come(user_id, &client).await;
    let to_come = to_come.map_err(|error| Ctx::store_err(error.into()))?;
    let tracks = served_tracks(ctx, &to_come).await?;
    Outcome::keyed("playlist", with_songs(ctx, row(ctx, jam)?, &tracks))
}

/// `updatePlaylist`: add songs. Apps send the name and the visibility they
/// hold along with them, so those ask for a change only when they differ.
pub(super) async fn update(ctx: &Ctx<'_>, jam_id: &str) -> Result<Outcome, SubsonicError> {
    let add = song_ids(ctx, "songIdToAdd")?;
    let jam = named(ctx, jam_id).await?;
    if ctx.p("name")?.is_some_and(|name| name != jam.name) {
        return Err(refusal("The host can rename the Jam in DroppedNeedle"));
    }
    if ctx.pbool("public", false)? {
        return Err(refusal("The host can invite people in DroppedNeedle"));
    }
    if !ctx.plist("songIndexToRemove")?.is_empty() {
        return Err(refusal("Take songs out of the Jam in DroppedNeedle"));
    }
    if !add.is_empty() {
        let added =
            ctx.store
                .jams()
                .add(Who::Account(ctx.user()?.user_id().to_owned()), &add, false);
        added.await.map_err(|error| Ctx::store_err(error.into()))?;
    }
    Ok(Outcome::ok())
}

/// A call that no app may make of a Jam: `why` to someone who is in it.
pub(super) async fn refuse(
    ctx: &Ctx<'_>,
    jam_id: &str,
    why: &'static str,
) -> Result<Outcome, SubsonicError> {
    named(ctx, jam_id).await?;
    Err(refusal(why))
}

fn refusal(why: &'static str) -> SubsonicError {
    SubsonicError::new(NOT_AUTHORIZED, why)
}

async fn mine(ctx: &Ctx<'_>) -> Result<Option<JamPlaylist>, SubsonicError> {
    let user_id = ctx.user()?.user_id();
    let jam = ctx.store.jams().as_playlist(user_id).await;
    jam.map_err(|error| Ctx::store_err(error.into()))
}

/// The Jam the caller is in, when it is the one `jam_id` names. Any other
/// answers as a playlist that is not there, whether there is such a Jam or
/// not.
async fn named(ctx: &Ctx<'_>, jam_id: &str) -> Result<JamPlaylist, SubsonicError> {
    let jam = mine(ctx).await?.filter(|jam| jam.id == jam_id);
    jam.ok_or_else(|| SubsonicError::new(NOT_FOUND, "Playlist not found"))
}

/// The Jam without its songs. Everyone in it may add, so it is never
/// read-only. The host is its owner by the name they sign in with, which
/// their app knows them by.
fn row(ctx: &Ctx<'_>, jam: JamPlaylist) -> Result<SPlaylist, SubsonicError> {
    let owner = match jam.host_name {
        Some(host_name) => host_name,
        None => ctx.user()?.username().to_owned(),
    };
    Ok(SPlaylist {
        id: encode(IdKind::Jam, &jam.id),
        name: jam.name,
        owner: Some(owner),
        public: Some(false),
        songCount: jam.songs,
        duration: Some(jam.seconds),
        created: iso(Some(jam.created_at / 1000)),
        changed: iso(Some(jam.changed_at / 1000)),
        ..SPlaylist::default()
    })
}
