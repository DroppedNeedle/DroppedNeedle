//! The Jam someone is in, as one of their playlists in a Subsonic app.
//!
//! Its id is `pl-jam:<jam id>`: the playlist id kind with a marker a
//! playlist's own id never starts with. Everyone in the Jam may add songs,
//! which follow its approval switch, and take out their own; only the host
//! renames or ends it, from DroppedNeedle. Subsonic apps can't be told about
//! a change as it happens, so this is how they reach a shared queue.

use super::error::{NOT_AUTHORIZED, SubsonicError};
use super::ids::{IdKind, encode};
use super::models::SPlaylist;
use super::views::{ViewTrack, iso};
use super::{Ctx, Outcome};
use crate::library::CompatError;
use droppedneedle_media::playback::jam::{JamError, JamSongState, JamView};

/// A playlist id after `pl-` that names the Jam of this id rather than a
/// playlist.
const JAM_PLAYLIST: &str = "jam:";

/// The Jam `user_id` is in, as a playlist without its songs.
pub(super) async fn listed(
    ctx: &Ctx<'_>,
    user_id: &str,
) -> Result<Option<SPlaylist>, SubsonicError> {
    let Some(jam) = ctx.store.jams().mine(user_id).await.map_err(jam_err)?.jam else {
        return Ok(None);
    };
    let songs = songs(ctx, &jam).await?;
    playlist(ctx, &jam, &songs, false).map(Some)
}

/// Jam `jam_id`, which `user_id` is in, as a playlist with its songs.
pub(super) async fn detail(
    ctx: &Ctx<'_>,
    user_id: &str,
    jam_id: &str,
) -> Result<Outcome, SubsonicError> {
    let jam = ctx
        .store
        .jams()
        .get(user_id, jam_id)
        .await
        .map_err(jam_err)?;
    let songs = songs(ctx, &jam).await?;
    Outcome::keyed("playlist", playlist(ctx, &jam, &songs, true)?)
}

/// A Jam's error as an app hears it.
fn jam_err(error: JamError) -> SubsonicError {
    Ctx::store_err(error.into())
}

/// The Jam a `pl-` id names, when it names one.
pub(super) fn id(pid: &str) -> Option<&str> {
    pid.strip_prefix(JAM_PLAYLIST)
}

/// A Jam's queued songs an app is served, in order, with their place in the
/// Jam: those whose library track the caller gets.
async fn songs(ctx: &Ctx<'_>, jam: &JamView) -> Result<Vec<(i64, ViewTrack)>, SubsonicError> {
    let queued: Vec<_> = jam
        .songs
        .iter()
        .filter(|song| song.state == JamSongState::Queued)
        .collect();
    let file_ids: Vec<String> = queued.iter().map(|song| song.track_id.clone()).collect();
    let by_id = ctx
        .store
        .get_tracks_by_file_ids(&file_ids)
        .await
        .map_err(Ctx::store_err)?;
    Ok(queued
        .iter()
        .filter_map(|song| Some((song.item_id, by_id.get(&song.track_id)?.clone())))
        .collect())
}

/// The Jam as a playlist everyone in it may add to, with its songs when
/// `entries`.
fn playlist(
    ctx: &Ctx<'_>,
    jam: &JamView,
    songs: &[(i64, ViewTrack)],
    entries: bool,
) -> Result<SPlaylist, SubsonicError> {
    let owner = if jam.you_host {
        ctx.user()?.username().to_owned()
    } else {
        jam.host.display_name.clone()
    };
    Ok(SPlaylist {
        id: encode(IdKind::Playlist, &format!("{JAM_PLAYLIST}{}", jam.id)),
        name: jam.name.clone(),
        comment: None,
        owner: Some(owner),
        public: Some(false),
        readonly: false,
        songCount: songs.len() as i64,
        duration: Some(
            songs
                .iter()
                .map(|(_, track)| track.duration_seconds.round() as i64)
                .sum(),
        ),
        created: iso(Some(jam.created_at / 1000)),
        changed: iso(Some(jam.changed_at / 1000)),
        coverArt: None,
        entry: entries.then(|| songs.iter().map(|(_, track)| ctx.child(track)).collect()),
    })
}

/// What a member's app may change of the Jam it reads as a playlist: add
/// songs, which wait for the host's OK while the host approves songs, and
/// take out its own. A name or visibility that is not the Jam's own is
/// refused, as only the host changes those.
pub(super) async fn update(
    ctx: &Ctx<'_>,
    jam_id: &str,
    add_file_ids: Vec<String>,
    remove_indices: Vec<i64>,
    public: Option<bool>,
) -> Result<Outcome, SubsonicError> {
    let user_id = ctx.user()?.user_id().to_owned();
    let jams = ctx.store.jams();
    let jam = jams.get(&user_id, jam_id).await.map_err(jam_err)?;
    let renamed = ctx.p("name")?.is_some_and(|name| name != jam.name);
    if renamed || public == Some(true) {
        return Err(SubsonicError::new(
            NOT_AUTHORIZED,
            "Only the host changes a Jam's name",
        ));
    }
    let songs = songs(ctx, &jam).await?;
    let remove: Vec<i64> = remove_indices
        .into_iter()
        .filter_map(|index| songs.get(index as usize).map(|(item_id, _)| *item_id))
        .collect();
    let mut wrote = false;
    for item_id in remove {
        let done = jams.remove_song(&user_id, jam_id, item_id).await;
        done.map_err(|error| {
            let error = CompatError::from(error);
            Ctx::store_err(if wrote { error.after_write() } else { error })
        })?;
        wrote = true;
    }
    if !add_file_ids.is_empty() {
        let done = jams.add(&user_id, jam_id, add_file_ids, false).await;
        done.map_err(|error| {
            let error = CompatError::from(error);
            Ctx::store_err(if wrote { error.after_write() } else { error })
        })?;
    }
    Ok(Outcome::ok())
}
