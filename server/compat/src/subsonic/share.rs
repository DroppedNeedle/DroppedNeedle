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
//! The page is plain HTML with no script: the songs, their covers and a
//! player each. Its head carries Open Graph tags for a chat app's link
//! preview, whose cover address is built only from the stated `https`
//! public address, never the request's host, and left out without one. Its
//! audio is the original file, streamed with ranges and never offered as a
//! download. Every refusal is the same empty 404, which is not a failed
//! sign-in.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::sync::Arc;

use base64::Engine as _;
use sha2::{Digest as _, Sha256};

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
use crate::subsonic::store::SubsonicStore;
use droppedneedle_auth::session::tokens::secret_eq;
use droppedneedle_kernel::runtime_config::Crypto;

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
        self.crypto
            .mac(PURPOSE, id.to_string().as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// The share a link names, when its signature is whole and right
    /// (compared in constant time).
    pub fn open(&self, id: &str, sig: &str) -> Option<i64> {
        let id = id.parse::<i64>().ok().filter(|id| *id > 0)?;
        secret_eq(&self.sign(id), sig).then_some(id)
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

/// Whether a Subsonic caller with `role` may make share links now, as
/// `getUser`'s `shareRole` reports it.
pub(crate) fn caller_may_share(settings: &Settings, role: &str) -> bool {
    settings.enabled && settings.shares_enabled && role_may_share(settings, role)
}

/// Refuses a caller who may not make or change shares: shares are off, or
/// the caller is not an admin or trusted user allowed to download.
fn may_share(ctx: &Ctx<'_>) -> Result<(), SubsonicError> {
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
        .get_tracks_by_file_ids(&now)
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
        .get_tracks_by_file_ids(&songs)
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
    may_share(ctx)?;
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
    may_share(ctx)?;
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

/// The page's whole stylesheet (mirrors `theme.css`); the page allows only this one, by its hash.
const STYLE: &str = ":root{color-scheme:light dark}\
body{margin:0;padding:2rem 1rem;background:#090e0b;color:#f3f5ef;font:16px/1.4 system-ui,sans-serif}\
main{max-width:40rem;margin:0 auto}\
h1{font-size:1.75rem;line-height:1.1;margin:0;color:#b8ef64}\
.cap{font:600 .75rem/1.4 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.08em;text-transform:uppercase;color:#bac9b8;margin:.25rem 0 1rem}\
ol{list-style:none;margin:0;padding:0}\
li{display:grid;grid-template-columns:4rem minmax(0,1fr);column-gap:1rem;row-gap:.25rem;align-items:start;padding:1rem 0;margin:0;border-top:1px solid #4d604d}\
img{width:4rem;height:4rem;object-fit:cover;border-radius:.25rem;grid-row:1/span 4;align-self:start;background:#192219}\
h1,h2,span{overflow-wrap:anywhere}\
h2{grid-column:2;font-size:1rem;line-height:1.3;margin:.125rem 0 0}\
span{grid-column:2;color:#bac9b8;font-size:.9rem}\
.d{font-family:ui-monospace,monospace;font-variant-numeric:tabular-nums}\
audio{width:100%;grid-column:2;margin-top:.5rem}\
a:focus-visible,audio:focus-visible{outline:2px solid #d9f69a;outline-offset:2px}\
.o{grid-column:2;display:flex;flex-wrap:wrap;align-items:center;gap:.5rem;margin:.5rem 0 0;font-size:.8125rem;color:#bac9b8}\
.o a{display:inline-flex;align-items:center;min-height:2.25rem;padding:0 .75rem;border:1px solid #4d604d;border-radius:.5rem;color:#f3f5ef;text-decoration:none;white-space:nowrap}\
.o a:hover{border-color:#b8ef64}\
@media (pointer:coarse){.o a{min-height:2.75rem}}\
@media (prefers-color-scheme:light){body{background:#f6f3e8;color:#0e2e1d}h1{color:#07331e}.cap,span,.o{color:#3f5649}img{background:#e6e2d4}li,.o a{border-color:#9fb49c}.o a{color:#0e2e1d}.o a:hover{border-color:#1e6a38}a:focus-visible,audio:focus-visible{outline-color:#1e6a38}}\
@media (max-width:30rem){audio,.o{grid-column:1/-1}}";

/// The services a song's "Open in" links search, as (name, address the
/// query ends): a search for the song's artist and title, for a friend who
/// listens there.
const OPEN_IN: [(&str, &str); 4] = [
    ("Spotify", "https://open.spotify.com/search/"),
    ("Apple Music", "https://music.apple.com/search?term="),
    ("YouTube Music", "https://music.youtube.com/search?q="),
    ("Deezer", "https://www.deezer.com/search/"),
];

/// `text` percent-encoded for a URL's path segment or query value: every
/// byte but RFC 3986's unreserved characters is escaped.
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A song's "Open in" links: each service's search for its artist and title.
/// `/`, `?`, `#` and `\` become spaces first, so "AC/DC" searches as words
/// rather than putting an escaped slash in a service's search path.
fn open_in(track: &ViewTrack) -> String {
    let words =
        format!("{} {}", track.artist_name, track.title).replace(['/', '?', '#', '\\'], " ");
    let query = percent_encode(&words);
    let escaped_title = escape(&track.title);
    let mut links = String::from("<p class=o>Open in ");
    for (name, search) in OPEN_IN {
        let _ = write!(
            links,
            "<a href=\"{search}{query}\" rel=\"noopener noreferrer\" target=\"_blank\" \
             aria-label=\"{name}: search for {escaped_title}\">{name}</a>"
        );
    }
    links.push_str("</p>");
    links
}

/// `'sha256-<base64>'` of [`STYLE`], for the page's content-security policy.
fn style_hash() -> String {
    let digest = Sha256::digest(STYLE.as_bytes());
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(digest)
    )
}

/// HTML-escape text from the library or the share's owner.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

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

/// A length as minutes and seconds, `None` when unknown.
fn clock(seconds: f64) -> Option<String> {
    let total = if seconds.is_finite() {
        seconds.round()
    } else {
        0.0
    } as u64;
    (total > 0).then(|| format!("{}:{:02}", total / 60, total % 60))
}

/// Open Graph tags, so a chat app shows what was shared before anyone opens
/// it: a line saying what it is, and its cover. The cover needs a full
/// address, so it is left out when the server states no public one.
fn preview_tags(
    row: &ShareRow,
    tracks: &[(usize, &ViewTrack)],
    title: &str,
    base: Option<&str>,
    sig: &str,
) -> String {
    let first = tracks.first().map(|(_, track)| *track);
    let count = match tracks.len() {
        1 => "1 song".to_owned(),
        songs => format!("{songs} songs"),
    };
    let minutes = (tracks
        .iter()
        .map(|(_, track)| track.duration_seconds)
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .sum::<f64>()
        / 60.0)
        .round() as u64;
    let length = match minutes {
        0 => String::new(),
        1..60 => format!("{minutes} min"),
        _ => format!("{} h {} min", minutes / 60, minutes % 60),
    };
    let (kind, parts) = match row.kind {
        Some(ShareKind::Track) => (
            "music.song",
            vec![
                "Song".to_owned(),
                first
                    .map(|track| track.artist_name.clone())
                    .unwrap_or_default(),
                first
                    .and_then(|track| clock(track.duration_seconds))
                    .unwrap_or_default(),
            ],
        ),
        Some(ShareKind::Album) => (
            "music.album",
            vec![
                "Album".to_owned(),
                first
                    .map(|track| {
                        track
                            .album_artist_name
                            .clone()
                            .filter(|name| !name.trim().is_empty())
                            .unwrap_or_else(|| track.artist_name.clone())
                    })
                    .unwrap_or_default(),
                first
                    .and_then(|track| track.year)
                    .map(|year| year.to_string())
                    .unwrap_or_default(),
            ],
        ),
        Some(ShareKind::Playlist) => ("music.playlist", vec!["Playlist".to_owned(), count, length]),
        None => ("website", vec![count, length]),
    };
    let line = parts
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" \u{b7} ");
    let image = base
        .zip(tracks.iter().find(|(_, track)| track.rg_mbid.is_some()))
        .map(|(base, (index, _))| {
            format!(
                "<meta property=\"og:image\" content=\"{}\">",
                escape(&format!(
                    "{base}{PREFIX}/{}/{index}/cover?sig={sig}&size=500",
                    row.id
                ))
            )
        });
    format!(
        "<meta property=\"og:title\" content=\"{title}\">\
         <meta property=\"og:description\" content=\"{line}\">\
         <meta property=\"og:type\" content=\"{kind}\">\
         <meta property=\"og:site_name\" content=\"DroppedNeedle\">{image}\
         <meta name=\"twitter:card\" content=\"{card}\">",
        title = escape(title),
        line = escape(&line),
        card = if image.is_some() {
            "summary_large_image"
        } else {
            "summary"
        },
        image = image.as_deref().unwrap_or_default(),
    )
}

/// Whether a share opens at `now_ms`: it has not expired, nor passed the
/// admin's longest time counted from when it was made (so lowering that
/// shortens links already out), and its owner may still share.
fn still_open(row: &ShareRow, settings: &Settings, now_ms: i64) -> bool {
    let longest = row
        .created_at
        .saturating_add(settings.share_max_days.saturating_mul(DAY_MS));
    now_ms < row.expires_at.min(longest) && role_may_share(settings, &row.owner_role)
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

fn headers(policy: String) -> Vec<(String, String)> {
    vec![
        ("Content-Security-Policy".to_owned(), policy),
        ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
        ("X-Robots-Tag".to_owned(), "noindex".to_owned()),
    ]
}

/// A visit is counted at most once a minute, so a page opened again and
/// again does not write each time.
const VISIT_EVERY_MS: i64 = 60_000;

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
    let read = async {
        let songs = store
            .shares()
            .tracks(row.id)
            .await
            .map_err(|error| error.to_string())?;
        let found = store
            .get_tracks_by_file_ids(&songs)
            .await
            .map_err(|error| error.to_string())?;
        Ok::<_, String>((songs, found))
    };
    let (songs, found) = match read.await {
        Ok(read) => read,
        Err(error) => {
            tracing::error!(cause = %error, "share read failed");
            return Opened::Failed;
        }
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
    // Each song keeps its position, so a song that left the library leaves
    // a gap and the others' addresses stay the same.
    let tracks: Vec<(usize, &ViewTrack)> = songs
        .iter()
        .enumerate()
        .filter_map(|(index, fid)| found.get(fid).map(|track| (index, track)))
        .collect();
    let title = if !row.description.trim().is_empty() {
        row.description.clone()
    } else {
        tracks
            .first()
            .filter(|(_, track)| !track.title.trim().is_empty())
            .map(|(_, track)| {
                if track.artist_name.trim().is_empty() {
                    track.title.clone()
                } else {
                    format!("{} - {}", track.artist_name, track.title)
                }
            })
            .unwrap_or_else(|| "Shared music".to_owned())
    };
    let song_word = if tracks.len() == 1 { "song" } else { "songs" };
    let preview = preview_tags(&row, &tracks, &title, share_base, sig);
    let mut html = String::new();
    let _ = write!(
        html,
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\"><title>{title}</title>{preview}\
         <style>{STYLE}</style></head><body><main><h1>{title}</h1>\
         <p class=cap>Shared from DroppedNeedle &middot; {count} {song_word}</p><ol>",
        title = escape(&title),
        count = tracks.len(),
    );
    let sig = escape(sig);
    for (index, track) in tracks {
        // A song with no release group has no cover to serve, so it gets
        // no picture rather than a broken one.
        let cover = if track.rg_mbid.is_some() {
            format!(
                "<img src=\"{}/{index}/cover?sig={sig}\" alt=\"\" loading=\"lazy\">",
                row.id
            )
        } else {
            String::new()
        };
        let title = escape(&track.title);
        let artist = escape(&track.artist_name);
        let duration = clock(track.duration_seconds)
            .map(|length| {
                let sep = if artist.is_empty() { "" } else { " &middot; " };
                format!("{sep}<span class=d>{length}</span>")
            })
            .unwrap_or_default();
        let _ = write!(
            html,
            "<li>{cover}<h2>{title}</h2><span>{artist}{duration}</span>\
             <audio controls preload=\"none\" controlslist=\"nodownload\" \
             aria-label=\"{title}\" src=\"{id}/{index}?sig={sig}\"></audio>{open}</li>",
            id = row.id,
            open = open_in(track),
        );
    }
    html.push_str("</ol></main></body></html>");
    let policy = format!(
        "default-src 'none'; style-src {}; img-src 'self'; media-src 'self'; \
         base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        style_hash()
    );
    Opened::Page(Rendered {
        status: 200,
        content_type: "text/html; charset=utf-8".to_owned(),
        headers: headers(policy),
        body: html.into_bytes(),
        stream: None,
    })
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

fn media_headers() -> Vec<(String, String)> {
    vec![
        ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        (
            "Content-Security-Policy".to_owned(),
            "sandbox; default-src 'none'".to_owned(),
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
    fn a_search_query_is_percent_encoded_so_it_cannot_leave_the_link() {
        assert_eq!(
            percent_encode("AC/DC & \"Me\" <ü>"),
            "AC%2FDC%20%26%20%22Me%22%20%3C%C3%BC%3E"
        );
        assert_eq!(percent_encode("a-b_c.d~e"), "a-b_c.d~e");
    }

    #[test]
    fn a_search_query_takes_a_slash_as_a_space() {
        let track = ViewTrack {
            artist_name: "AC/DC".to_owned(),
            title: "T.N.T.".to_owned(),
            ..ViewTrack::default()
        };
        let links = open_in(&track);
        assert!(links.starts_with("<p class=o>"), "{links}");
        assert!(!links.contains("<nav"), "{links}");
        assert!(
            links.contains("href=\"https://open.spotify.com/search/AC%20DC%20T.N.T.\""),
            "{links}"
        );
        assert!(
            links.contains("aria-label=\"Spotify: search for T.N.T.\""),
            "{links}"
        );
        assert!(!links.contains("%2F"), "{links}");
    }

    #[test]
    fn escape_keeps_markup_out_of_the_page() {
        assert_eq!(
            escape("<script>\"a\" & 'b'</script>"),
            "&lt;script&gt;&quot;a&quot; &amp; &#39;b&#39;&lt;/script&gt;"
        );
    }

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
