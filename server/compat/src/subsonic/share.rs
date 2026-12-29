//! Share links: `createShare`, `getShares`, `updateShare`, `deleteShare`,
//! and the page anyone with a link opens, `/share/<id>?sig=<signature>`.
//!
//! A link names one share by its id and carries a signature made with the
//! data key under a purpose of its own, as an open picture link does
//! ([`super::picture`]): nothing else the key signs is ever a valid share
//! signature, an id nobody was given cannot be opened, and nothing secret
//! is stored, so `getShares` can hand the link back. A link stops working
//! when it expires, when its share is deleted, while an admin has shares
//! off, and when the data key is replaced. The page, its covers and its
//! songs stay open while the Subsonic API is off: only making and changing
//! shares from an app needs it.
//!
//! Shares are off until an admin turns them on. Only admins and trusted
//! users make or change them, every one expires (at most after the admin's
//! longest time), and each holds the songs it was made with, so its page
//! and stream serve those songs and nothing else on the server.
//!
//! The page ([`super::share_page`]) shows the songs with their covers and
//! plays them. Its audio is the original file, streamed with ranges and
//! never offered as a download. Every refusal is the same empty 404, which
//! is not a failed sign-in.
//!
//! A "Save to" press ([`save`]) is the one share address that calls out:
//! only for an album or playlist share while the admin's "Save to a music
//! service" is on, and through a Soundiiz client that keeps each link it
//! made, so a share costs at most one call per service a day however many
//! open it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::error::{GENERIC, NOT_AUTHORIZED, NOT_FOUND, SubsonicError};
use super::ids::{IdKind, decode};
use super::library::effective_username;
use super::media::{library_picture, serve_outcome};
use super::models::{SShare, Wrap};
use super::picture::PictureKind;
use super::stream::{StreamParams, serve};
use super::value::Rendered;
use super::views::{ViewTrack, iso};
use super::{Ctx, Outcome, Settings};
use crate::library::CompatError;
use crate::setup::CompatAudio;
use crate::shares::{MAX_SHARE_TRACKS, ShareKind, ShareRow};
use crate::subsonic::store::{Kept, SubsonicStore};
use droppedneedle_auth::session::tokens::secret_eq;
use droppedneedle_kernel::runtime_config::Crypto;
use droppedneedle_providers::RequestPriority;
use droppedneedle_providers::executor::Url;
use droppedneedle_providers::soundiiz::{Destination, ImportSong, MAX_SONGS, SoundiizClient};
use sha2::{Digest as _, Sha256};

/// Where share pages live. Only this prefix needs to be reachable from
/// outside for links to work.
pub const PREFIX: &str = "/share";

/// Whether `path` is under [`PREFIX`], in any case.
pub fn is_share_path(path: &str) -> bool {
    path.as_bytes()
        .get(..7)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"/share/"))
}

/// Keeps share signatures apart from anything else the data key signs.
pub const PURPOSE: &str = "subsonic-share-link";

/// Longest description, in characters.
const MAX_DESCRIPTION: usize = 1024;

const DAY_MS: i64 = 86_400_000;

/// Lowercase hex of the first `bytes` of the data key's MAC of `message`
/// under `purpose`.
pub(crate) fn sign_mac(crypto: &Crypto, purpose: &str, message: &[u8], bytes: usize) -> String {
    hex::encode(&crypto.mac(purpose, message)[..bytes.min(32)])
}

/// Whether `sig` matches [`sign_mac`] in constant time.
pub(crate) fn verify_mac(
    crypto: &Crypto,
    purpose: &str,
    message: &[u8],
    bytes: usize,
    sig: &str,
) -> bool {
    secret_eq(&sign_mac(crypto, purpose, message, bytes), sig)
}

/// Signs and checks share links with the data key.
#[derive(Clone)]
pub struct ShareSigner {
    crypto: Arc<Crypto>,
}

impl std::fmt::Debug for ShareSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ShareSigner")
    }
}

impl ShareSigner {
    /// A signer over the data key.
    pub fn new(crypto: Arc<Crypto>) -> Self {
        Self { crypto }
    }

    /// The lowercase hex signature of share `id`.
    pub fn sign(&self, id: i64) -> String {
        sign_mac(&self.crypto, PURPOSE, id.to_string().as_bytes(), 32)
    }

    /// The share a link names, when its signature is whole and right
    /// (compared in constant time).
    pub fn open(&self, id: &str, sig: &str) -> Option<i64> {
        let id = id.parse::<i64>().ok().filter(|id| *id > 0)?;
        verify_mac(&self.crypto, PURPOSE, id.to_string().as_bytes(), 32, sig).then_some(id)
    }

    /// The link to share `id` under `base`. The signature is a query value,
    /// so the server log, which records paths, never holds it, and the
    /// compat access log masks it as it does a picture link's.
    pub fn link(&self, base: &str, id: i64) -> String {
        format!("{base}{PREFIX}/{id}?sig={}", self.sign(id))
    }
}

/// Whether someone with `role` may share: an admin or trusted user whom
/// the admin's download setting also lets download, since a link hands
/// out the original files.
pub(crate) fn role_may_share(settings: &Settings, role: &str) -> bool {
    matches!(role, "admin" | "trusted") && settings.download_access.admits(role)
}

/// Whether someone with `role` may make or keep open a share link or a
/// Jam's guest link: share links are on, and they are an admin or trusted
/// user whom the download setting admits. The OpenSubsonic API's switch
/// plays no part.
pub(crate) fn may_share(settings: &Settings, role: &str) -> bool {
    settings.shares_enabled && role_may_share(settings, role)
}

/// Whether a Subsonic caller with `role` may make share links now, as
/// `getUser`'s `shareRole` reports it.
pub(crate) fn caller_may_share(settings: &Settings, role: &str) -> bool {
    settings.enabled && may_share(settings, role)
}

/// Refuses a caller who may not make or change shares: shares are off, or
/// the caller is not an admin or trusted user allowed to download.
fn require_share(ctx: &Ctx<'_>) -> Result<(), SubsonicError> {
    if !ctx.settings.shares_enabled {
        return Err(SubsonicError::new(
            NOT_AUTHORIZED,
            "Sharing is turned off on this server",
        ));
    }
    if !role_may_share(ctx.settings, ctx.user()?.role()) {
        return Err(SubsonicError::new(
            NOT_AUTHORIZED,
            "Only admins and trusted users who may download can share",
        ));
    }
    Ok(())
}

/// The expiry asked for (`expires`, unix milliseconds), or the longest the
/// admin allows when none is asked, `0` is asked (apps send it for "no
/// expiry") or more is asked. One in the past is refused.
fn expiry(ctx: &Ctx<'_>, now_ms: i64, asked: Option<i64>) -> Result<i64, SubsonicError> {
    clamp_expiry(ctx.settings, now_ms, asked)
        .ok_or_else(|| SubsonicError::new(GENERIC, "The expiry must be in the future"))
}

/// The expiry asked for, cut to the longest the admin allows, or that
/// longest when none or `0` is asked; none for one in the past.
pub(crate) fn clamp_expiry(settings: &Settings, now_ms: i64, asked: Option<i64>) -> Option<i64> {
    let longest = now_ms.saturating_add(settings.share_max_days.saturating_mul(DAY_MS));
    match asked {
        None | Some(0) => Some(longest),
        Some(at) if at <= now_ms => None,
        Some(at) => Some(at.min(longest)),
    }
}

fn now_ms(ctx: &Ctx<'_>) -> i64 {
    (ctx.now_unix * 1000.0) as i64
}

fn description(ctx: &Ctx<'_>) -> Result<Option<String>, SubsonicError> {
    ctx.params.string_max("description", None, MAX_DESCRIPTION)
}

/// Why a share cannot be made of what was named.
pub(crate) enum Unshareable {
    /// Nothing named is in the library, or an album or playlist is not.
    NotFound(&'static str),
    /// More than [`MAX_SHARE_TRACKS`] songs.
    TooMany,
    /// The store failed.
    Store(CompatError),
}

/// What a share is made of: its songs, and the name of the one song, album
/// or playlist it was made from.
pub(crate) struct Shared {
    /// Song ids in order, each once.
    pub songs: Vec<String>,
    /// The song's title, the album's or the playlist's name, when one thing
    /// was shared and it has one.
    pub name: Option<String>,
    /// The one song, album or playlist shared; `None` for several things.
    pub kind: Option<ShareKind>,
}

/// The songs `items` name, in order and each once: a song, every song of an
/// album, or every song of a playlist `user_id` may see, as they are in the
/// library now.
pub(crate) async fn songs_for(
    store: &SubsonicStore,
    user_id: &str,
    items: Vec<(IdKind, String)>,
) -> Result<Shared, Unshareable> {
    let kind = match items.as_slice() {
        [(IdKind::Track, _)] => Some(ShareKind::Track),
        [(IdKind::Album, _)] => Some(ShareKind::Album),
        [(IdKind::Playlist, _)] => Some(ShareKind::Playlist),
        _ => None,
    };
    let mut name = None;
    let current = |kind: IdKind, id: String| async move {
        Ok::<_, Unshareable>(
            store
                .current_id(kind, &id)
                .await
                .map_err(Unshareable::Store)?
                .unwrap_or(id),
        )
    };
    let mut songs = Vec::new();
    for (kind, internal) in items {
        match kind {
            IdKind::Track => songs.push(internal),
            IdKind::Album => {
                let album = current(IdKind::Album, internal).await?;
                let tracks = store
                    .get_album_tracks(&album)
                    .await
                    .map_err(Unshareable::Store)?;
                if tracks.is_empty() {
                    return Err(Unshareable::NotFound("Album not found"));
                }
                name = tracks.first().and_then(|track| track.album_title.clone());
                songs.extend(tracks.into_iter().map(|track| track.file_id));
            }
            IdKind::Playlist => {
                let detail = store
                    .get_playlist_with_tracks(&internal, user_id)
                    .await
                    .map_err(Unshareable::Store)?
                    .ok_or(Unshareable::NotFound("Playlist not found"))?;
                name = Some(detail.record.name.clone());
                songs.extend(
                    detail
                        .tracks
                        .into_iter()
                        .filter_map(|entry| entry.library_file_id),
                );
            }
            _ => return Err(Unshareable::NotFound("Nothing to share")),
        }
        if songs.len() > MAX_SHARE_TRACKS {
            return Err(Unshareable::TooMany);
        }
    }
    let mut now = Vec::with_capacity(songs.len());
    for song in songs {
        now.push(current(IdKind::Track, song).await?);
    }
    let found = store
        .get_tracks_by_file_ids(Kept::Any, &now)
        .await
        .map_err(Unshareable::Store)?;
    let mut seen = HashSet::new();
    let songs: Vec<String> = now
        .into_iter()
        .filter(|fid| found.contains_key(fid) && seen.insert(fid.clone()))
        .collect();
    if songs.is_empty() {
        return Err(Unshareable::NotFound("Nothing to share"));
    }
    if songs.len() > MAX_SHARE_TRACKS {
        return Err(Unshareable::TooMany);
    }
    if name.is_none() {
        name = songs
            .first()
            .and_then(|fid| found.get(fid))
            .map(|track| track.title.clone());
    }
    Ok(Shared {
        name: name.filter(|name| kind.is_some() && !name.is_empty()),
        kind,
        songs,
    })
}

/// The songs `ids` name, as [`songs_for`] reads them. Anything else is 70.
async fn songs_of(ctx: &Ctx<'_>, ids: &[String]) -> Result<Shared, SubsonicError> {
    let items = ids
        .iter()
        .map(|sid| decode(sid))
        .collect::<Result<Vec<_>, _>>()?;
    super::smart::refuse_share(ctx, &items).await?;
    songs_for(ctx.store, ctx.user()?.user_id(), items)
        .await
        .map_err(|why| match why {
            Unshareable::NotFound(message) => SubsonicError::new(NOT_FOUND, message),
            Unshareable::TooMany => too_many(),
            Unshareable::Store(error) => Ctx::store_err(error),
        })
}

fn too_many() -> SubsonicError {
    SubsonicError::new(
        GENERIC,
        format!("A share holds at most {MAX_SHARE_TRACKS} songs"),
    )
}

/// One share as the API writes it, with the songs still in the library.
async fn view(ctx: &Ctx<'_>, row: &ShareRow) -> Result<SShare, SubsonicError> {
    let base = ctx
        .share_base
        .as_deref()
        .ok_or_else(|| SubsonicError::new(GENERIC, "The server's address is unknown"))?;
    let songs = ctx
        .store
        .shares()
        .tracks(row.id)
        .await
        .map_err(|error| Ctx::store_err(error.into()))?;
    let found = ctx
        .store
        .get_tracks_by_file_ids(Kept::Any, &songs)
        .await
        .map_err(Ctx::store_err)?;
    Ok(SShare {
        id: row.id.to_string(),
        url: ctx.store.share_links().link(base, row.id),
        description: (!row.description.is_empty()).then(|| row.description.clone()),
        username: effective_username(ctx.user()?),
        created: iso(Some(row.created_at / 1000)).unwrap_or_default(),
        expires: iso(Some(row.expires_at / 1000)),
        last_visited: row.last_visited_at.and_then(|at| iso(Some(at / 1000))),
        visit_count: row.visit_count,
        entry: songs
            .iter()
            .filter_map(|fid| found.get(fid))
            .map(|track| ctx.child(track))
            .collect(),
    })
}

fn share_id(ctx: &Ctx<'_>) -> Result<i64, SubsonicError> {
    ctx.p("id")?
        .ok_or_else(|| SubsonicError::missing("id"))?
        .parse::<i64>()
        .map_err(|_| SubsonicError::new(NOT_FOUND, "Share not found"))
}

/// Make a share of the songs, albums or playlists named by `id` (repeated)
/// and answer it with its link.
pub async fn create_share(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    require_share(ctx)?;
    let ids = ctx.plist("id")?;
    if ids.is_empty() {
        return Err(SubsonicError::missing("id"));
    }
    let shared = songs_of(ctx, &ids).await?;
    let now = now_ms(ctx);
    let expires = expiry(ctx, now, ctx.pint("expires", None, None, None)?)?;
    let user_id = ctx.user()?.user_id().to_owned();
    // With no description, a share is named after the one thing it holds,
    // as one made in the web app is.
    let name = description(ctx)?
        .filter(|text| !text.trim().is_empty())
        .or(shared.name)
        .unwrap_or_default();
    let id = ctx
        .store
        .shares()
        .create(&user_id, &name, shared.kind, &shared.songs, now, expires)
        .await
        .map_err(|error| Ctx::store_err(error.into()))?;
    let row = ctx
        .store
        .shares()
        .get(id)
        .await
        .map_err(|error| Ctx::store_err(error.into()))?
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Share not found"))?;
    Outcome::keyed("shares", Wrap("share", vec![view(ctx, &row).await?]))
}

/// The caller's shares, newest first.
pub async fn get_shares(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let user_id = ctx.user()?.user_id().to_owned();
    let rows = ctx
        .store
        .shares()
        .list(&user_id)
        .await
        .map_err(|error| Ctx::store_err(error.into()))?;
    let mut shares = Vec::with_capacity(rows.len());
    for row in &rows {
        shares.push(view(ctx, row).await?);
    }
    Outcome::keyed("shares", Wrap("share", shares))
}

/// Change a share's description or expiry. Its owner may, or an admin.
pub async fn update_share(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    require_share(ctx)?;
    let id = share_id(ctx)?;
    let user = ctx.user()?;
    let current = ctx
        .store
        .shares()
        .get(id)
        .await
        .map_err(|error| Ctx::store_err(error.into()))?
        .filter(|row| row.user_id == user.user_id() || user.is_admin())
        .ok_or_else(|| SubsonicError::new(NOT_FOUND, "Share not found"))?;
    let description = description(ctx)?.unwrap_or(current.description);
    let expires = match ctx.pint("expires", None, None, None)? {
        Some(asked) => expiry(ctx, now_ms(ctx), Some(asked))?,
        None => current.expires_at,
    };
    let changed = ctx
        .store
        .shares()
        .update(id, user.user_id(), user.is_admin(), &description, expires)
        .await
        .map_err(|error| Ctx::store_err(error.into()))?;
    if !changed {
        return Err(SubsonicError::new(NOT_FOUND, "Share not found"));
    }
    Ok(Outcome::ok())
}

/// Delete a share; its link stops working at once. Its owner may, or an
/// admin, whether or not shares are on.
pub async fn delete_share(ctx: &Ctx<'_>) -> Result<Outcome, SubsonicError> {
    let id = share_id(ctx)?;
    let user = ctx.user()?;
    let deleted = ctx
        .store
        .shares()
        .delete(id, user.user_id(), user.is_admin())
        .await
        .map_err(|error| Ctx::store_err(error.into()))?;
    if !deleted {
        return Err(SubsonicError::new(NOT_FOUND, "Share not found"));
    }
    Ok(Outcome::ok())
}

// --- the public page ---------------------------------------------------------

/// What a share address answers.
pub enum Opened {
    /// A full answer: status, content type, headers and body.
    Page(Rendered),
    /// An empty 404: off, a bad or expired link, or nothing there.
    Closed,
    /// The store failed (logged).
    Failed,
}

/// The signature a share address carries as its one `sig` query value.
pub fn sig_of(raw_query: Option<&str>) -> Option<String> {
    let pairs = super::params::decode_pairs(raw_query.unwrap_or("").as_bytes()).ok()?;
    let mut sigs = pairs
        .into_iter()
        .filter(|(name, _)| name == "sig")
        .map(|(_, value)| value);
    match (sigs.next(), sigs.next()) {
        (Some(sig), None) => Some(sig),
        _ => None,
    }
}

/// The cover bucket a share's cover address asks for: 500 px for a link
/// preview, else the 250 px its page shows.
pub fn cover_size(raw_query: Option<&str>) -> &'static str {
    let asked = super::params::decode_pairs(raw_query.unwrap_or("").as_bytes())
        .ok()
        .and_then(|pairs| pairs.into_iter().find(|(name, _)| name == "size"));
    if asked.is_some_and(|(_, size)| size == "500") {
        "500"
    } else {
        "250"
    }
}

/// Whether a share opens at `now_ms`: it has not expired, nor passed the
/// admin's longest time counted from when it was made (so lowering that
/// shortens links already out), and its owner may still share.
fn still_open(row: &ShareRow, settings: &Settings, now_ms: i64) -> bool {
    let longest = row
        .created_at
        .saturating_add(settings.share_max_days.saturating_mul(DAY_MS));
    now_ms < row.expires_at.min(longest) && may_share(settings, &row.owner_role)
}

/// The share address `id` with signature `sig` opens now, or `None`. The
/// signature is checked before anything is read.
async fn opened(
    store: &SubsonicStore,
    settings: &Settings,
    id: &str,
    sig: &str,
) -> Result<Option<ShareRow>, ()> {
    if !settings.shares_enabled {
        return Ok(None);
    }
    let Some(id) = store.share_links().open(id, sig) else {
        tracing::debug!("share link refused: signature does not match");
        return Ok(None);
    };
    match store.shares().get(id).await {
        Ok(Some(row)) if still_open(&row, settings, store.clock().now_ms()) => Ok(Some(row)),
        Ok(_) => Ok(None),
        Err(error) => {
            tracing::error!(cause = %error, "share read failed");
            Err(())
        }
    }
}

/// The song at `index` of the share the address opens, when it is still in
/// the library. Only that one song is read.
async fn song_at(
    store: &SubsonicStore,
    settings: &Settings,
    id: &str,
    sig: &str,
    index: usize,
) -> Result<Option<ViewTrack>, ()> {
    let Some(row) = opened(store, settings, id, sig).await? else {
        return Ok(None);
    };
    let Ok(position) = i64::try_from(index) else {
        return Ok(None);
    };
    let file_id = match store.shares().track_at(row.id, position).await {
        Ok(Some(file_id)) => file_id,
        Ok(None) => return Ok(None),
        Err(error) => {
            tracing::error!(cause = %error, "share read failed");
            return Err(());
        }
    };
    store.get_track(&file_id).await.map_err(|error| {
        tracing::error!(cause = %error, "share read failed");
    })
}

/// A visit is counted at most once a minute, so a page opened again and
/// again does not write each time.
const VISIT_EVERY_MS: i64 = 60_000;

/// A share's songs in its order and those of them still in the library.
type ShareSongs = (Vec<String>, HashMap<String, ViewTrack>);

/// The songs of share `row`, as [`ShareSongs`].
async fn share_songs(store: &SubsonicStore, row: &ShareRow) -> Result<ShareSongs, ()> {
    let read = async {
        let songs = store
            .shares()
            .tracks(row.id)
            .await
            .map_err(|error| error.to_string())?;
        let found = store
            .get_tracks_by_file_ids(Kept::Any, &songs)
            .await
            .map_err(|error| error.to_string())?;
        Ok::<_, String>((songs, found))
    };
    read.await.map_err(|error| {
        tracing::error!(cause = %error, "share read failed");
    })
}

/// The songs still in the library, each with its position in the share, so
/// a song that left the library leaves a gap and the others' addresses stay
/// the same.
fn at_positions<'a>(
    songs: &[String],
    found: &'a HashMap<String, ViewTrack>,
) -> Vec<(usize, &'a ViewTrack)> {
    songs
        .iter()
        .enumerate()
        .filter_map(|(index, fid)| found.get(fid).map(|track| (index, track)))
        .collect()
}

/// The share's page. A GET counts as a visit.
pub async fn page(
    store: &SubsonicStore,
    settings: &Settings,
    id: &str,
    sig: &str,
    head_only: bool,
    share_base: Option<&str>,
) -> Opened {
    let row = match opened(store, settings, id, sig).await {
        Ok(Some(row)) => row,
        Ok(None) => return Opened::Closed,
        Err(()) => return Opened::Failed,
    };
    let Ok((songs, found)) = share_songs(store, &row).await else {
        return Opened::Failed;
    };
    let now_ms = store.clock().now_ms();
    let due = row
        .last_visited_at
        .is_none_or(|at| now_ms.saturating_sub(at) >= VISIT_EVERY_MS);
    if !head_only
        && due
        && let Err(error) = store.shares().visit(row.id, now_ms, VISIT_EVERY_MS).await
    {
        tracing::warn!(cause = %error, "share visit not counted");
    }
    let tracks = at_positions(&songs, &found);
    Opened::Page(super::share_page::render(
        &row,
        &tracks,
        share_base,
        sig,
        settings.share_saves_enabled,
        None,
    ))
}

/// The service a "Save to" press names in its one `to` field: a
/// destination, or `other` for the visitor to pick on Soundiiz's page.
/// Anything else is `None`.
pub fn save_to(body: &[u8]) -> Option<Option<Destination>> {
    let pairs = super::params::decode_pairs(body).ok()?;
    match pairs.as_slice() {
        [(name, value)] if name == "to" => match value.as_str() {
            "other" => Some(None),
            corename => Destination::from_corename(corename).map(Some),
        },
        _ => None,
    }
}

/// What the page says when Soundiiz could not make a link.
const SAVE_FAILED: &str = "Soundiiz didn't answer. Try again in a minute.";

/// Fixed-size cache key for one share's live title, live track ids (up to
/// [`MAX_SONGS`]) and destination, including `row.created_at` so a recreated
/// share never reuses a deleted share's cached link and `updateShare` or
/// removed tracks bust the cache cleanly.
fn save_cache_key(
    row: &ShareRow,
    to: Option<Destination>,
    title: &str,
    sent: &[&ViewTrack],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update((title.len() as u64).to_le_bytes());
    hasher.update(title.as_bytes());
    for track in sent {
        hasher.update((track.file_id.len() as u64).to_le_bytes());
        hasher.update(track.file_id.as_bytes());
    }
    let digest = hex::encode(&hasher.finalize()[..16]);
    format!(
        "{}:{}:{}:{digest}",
        row.id,
        row.created_at,
        to.map_or("other", Destination::corename),
    )
}

/// The 303 redirect to a validated Soundiiz import link.
fn redirect_to_soundiiz(link: &Url) -> Opened {
    Opened::Page(Rendered {
        status: 303,
        content_type: "text/plain; charset=utf-8".to_owned(),
        headers: [
            ("Location".to_owned(), link.to_string()),
            ("Cache-Control".to_owned(), "no-store".to_owned()),
            ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
        ]
        .into_iter()
        .chain(media_headers())
        .collect(),
        body: Vec::new(),
        stream: None,
    })
}

/// A "Save to" press on an album or playlist share's page, while the admin
/// has saves on: a 303 to a Soundiiz import link for its first
/// [`MAX_SONGS`] songs, opening on `to`. When Soundiiz fails, the page
/// again with a short note. Not a visit.
pub async fn save(
    store: &SubsonicStore,
    soundiiz: &SoundiizClient,
    settings: &Settings,
    id: &str,
    sig: &str,
    to: Option<Destination>,
    share_base: Option<&str>,
) -> Opened {
    if !settings.share_saves_enabled {
        return Opened::Closed;
    }
    let row = match opened(store, settings, id, sig).await {
        Ok(Some(row)) if matches!(row.kind, Some(ShareKind::Album | ShareKind::Playlist)) => row,
        Ok(_) => return Opened::Closed,
        Err(()) => return Opened::Failed,
    };
    let Ok((songs, found)) = share_songs(store, &row).await else {
        return Opened::Failed;
    };
    let tracks = at_positions(&songs, &found);
    let sent: Vec<&ViewTrack> = tracks
        .iter()
        .take(MAX_SONGS)
        .map(|(_, track)| *track)
        .collect();
    if sent.is_empty() {
        return Opened::Closed;
    }
    let title = super::share_page::title(&row, sent.first().copied());
    let key = save_cache_key(&row, to, &title, &sent);
    let now_unix = store.clock().now_unix();
    if let Some(link) = soundiiz.cached_link(&key, now_unix) {
        return redirect_to_soundiiz(&link);
    }
    let ids: Vec<String> = sent.iter().map(|track| track.file_id.clone()).collect();
    let isrcs = match store.track_isrcs(&ids).await {
        Ok(isrcs) => isrcs,
        Err(error) => {
            tracing::error!(cause = %error, "share read failed");
            return Opened::Failed;
        }
    };
    let list: Vec<ImportSong<'_>> = sent
        .iter()
        .map(|track| ImportSong {
            title: &track.title,
            artists: &track.artist_name,
            album: track
                .album_title
                .as_deref()
                .filter(|album| !album.trim().is_empty()),
            isrc: isrcs.get(&track.file_id).map(String::as_str),
        })
        .collect();
    let made = soundiiz
        .import_link(
            &key,
            now_unix,
            &title,
            to,
            &list,
            RequestPriority::UserInitiated,
        )
        .await;
    match made {
        Ok(link) => redirect_to_soundiiz(&link),
        Err(error) => {
            tracing::warn!(%error, "soundiiz import link failed");
            Opened::Page(super::share_page::render(
                &row,
                &tracks,
                share_base,
                sig,
                true,
                Some(SAVE_FAILED),
            ))
        }
    }
}

/// One request for a share's song.
pub struct SongRequest<'a> {
    pub id: &'a str,
    pub sig: &'a str,
    pub index: usize,
    pub range: Option<&'a str>,
    pub head_only: bool,
}

/// The share's song at `index`: the original file, with ranges and HEAD.
pub async fn song(
    store: &SubsonicStore,
    audio: &CompatAudio,
    settings: &Settings,
    request: SongRequest<'_>,
) -> Opened {
    let track = match song_at(store, settings, request.id, request.sig, request.index).await {
        Ok(Some(track)) => track,
        Ok(None) => return Opened::Closed,
        Err(()) => return Opened::Failed,
    };
    let served = serve_outcome(
        serve(
            audio,
            &track.file_id,
            &StreamParams::original(),
            request.range,
            request.head_only,
            None,
        )
        .await,
    );
    match served {
        Ok(outcome) => rendered(outcome).map_or(Opened::Closed, Opened::Page),
        Err(err) if err.is_server_fault() => Opened::Failed,
        Err(_) => Opened::Closed,
    }
}

/// A binary outcome as an answer, with the media headers added.
fn rendered(outcome: Outcome) -> Option<Rendered> {
    let (status, content_type, mut headers, body, stream) = match outcome {
        Outcome::Binary {
            status,
            content_type,
            headers,
            body,
        } => (status, content_type, headers, body, None),
        Outcome::Stream {
            status,
            content_type,
            headers,
            body,
        } => (status, content_type, headers, Vec::new(), Some(body)),
        _ => return None,
    };
    headers.extend(media_headers());
    Some(Rendered {
        status,
        content_type,
        headers,
        body,
        stream,
    })
}

/// The policy of every share answer that is not the page: songs, covers
/// and fonts run nothing.
pub(crate) const MEDIA_POLICY: &str = "sandbox; default-src 'none'";

fn media_headers() -> Vec<(String, String)> {
    vec![
        ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        (
            "Content-Security-Policy".to_owned(),
            MEDIA_POLICY.to_owned(),
        ),
    ]
}

/// The cover of the album of the share's song at `index`.
pub async fn cover(
    store: &SubsonicStore,
    settings: &Settings,
    id: &str,
    sig: &str,
    index: usize,
    bucket: &'static str,
) -> Opened {
    let track = match song_at(store, settings, id, sig, index).await {
        Ok(Some(track)) => track,
        Ok(None) => return Opened::Closed,
        Err(()) => return Opened::Failed,
    };
    let Some(album) = track.rg_mbid else {
        return Opened::Closed;
    };
    match library_picture(store, PictureKind::Album, &album, bucket).await {
        Ok(Some(outcome @ Outcome::Binary { .. })) => match rendered(outcome) {
            Some(picture) if picture.content_type.starts_with("image/") => Opened::Page(picture),
            _ => Opened::Closed,
        },
        Ok(_) => Opened::Closed,
        Err(error) => {
            tracing::error!(cause = %error, "share cover read failed");
            Opened::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_opens_only_with_its_whole_signature() {
        let signer = ShareSigner::new(Arc::new(Crypto::from_key_bytes(&[7; 32]).unwrap()));
        let link = signer.link("https://music.example", 12);
        let sig = link.split_once("?sig=").unwrap().1;
        assert!(link.starts_with("https://music.example/share/12?sig="));
        assert_eq!(signer.open("12", sig), Some(12));
        assert_eq!(signer.open("13", sig), None);
        assert_eq!(signer.open("12", &sig[..sig.len() - 1]), None);
        assert_eq!(signer.open("12", ""), None);
        assert_eq!(signer.open("-12", sig), None);
        let other = ShareSigner::new(Arc::new(Crypto::from_key_bytes(&[8; 32]).unwrap()));
        assert_eq!(
            other.open("12", sig),
            None,
            "a new data key closes old links"
        );
    }
}
