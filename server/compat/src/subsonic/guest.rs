//! A Jam's guest link: the page someone opens with the link and its code to
//! see what the Jam plays and suggest songs, with no account.
//!
//! A guest link is a share that names a Jam ([`crate::shares`]). Its address
//! is signed as every share's is ([`super::share`]), and it opens only while
//! shares are on, its maker may share, it has not expired and it has taken
//! fewer than [`MAX_MISSED_CODES`] wrong codes. The page asks for a name and
//! the link's 6-digit code, which the QR code carries after `#`, so it never
//! reaches the server or its logs. The right code sets a cookie for that
//! link's pages alone, of which only the hash is kept. With it the guest sees
//! the Jam's songs, searches the library and suggests songs, which follow the
//! Jam's approval switch, and takes out their own. Guests never listen: the
//! link serves no audio. Every refusal is the same empty 404.
//!
//! The page is plain HTML forms. Its one script, allowed by its hash, fills
//! in the code from the address and reloads the page now and then, so the
//! guest sees the Jam move on.

use std::fmt::Write as _;
use std::net::SocketAddr;

use axum::http::HeaderMap;

use super::share::Opened;
use super::share_page::{escape, hash, headers, percent_encode};
use super::value::Rendered;
use crate::settings::LiveSettings;
use crate::shared::address::ListenerConfig;
use crate::shares::{Guest, Joined, MAX_MISSED_CODES, ShareRow};
use crate::subsonic::store::SubsonicStore;
use droppedneedle_auth::session::cookies::{GUEST_COOKIE, secure_for_sign_in};
use droppedneedle_auth::session::tokens::{hash_token, mint_token};
use droppedneedle_media::playback::jam::{GuestJam, JamError, JamSongState, MAX_GUEST_SONGS};

/// Longest guest name, in characters.
const MAX_NAME: usize = 40;
/// Longest search, in characters.
const MAX_QUERY: usize = 100;
/// Most library songs a search shows.
const SEARCH_LIMIT: usize = 20;
/// Longest form a guest page posts, in bytes.
pub const MAX_FORM_BYTES: usize = 4096;

/// The page's whole stylesheet; the page allows only this one, by its hash.
const STYLE: &str = ":root{color-scheme:light dark}\
body{margin:0;padding:2rem 1rem;background:#090e0b;color:#f3f5ef;font:16px/1.4 system-ui,sans-serif}\
main{max-width:40rem;margin:0 auto}\
h1{font-size:1.75rem;line-height:1.1;margin:0;color:#b8ef64;overflow-wrap:anywhere}\
h2{font:600 .75rem/1.4 ui-monospace,SFMono-Regular,Menlo,monospace;letter-spacing:.08em;text-transform:uppercase;color:#bac9b8;margin:1.5rem 0 .5rem}\
.cap{color:#bac9b8;margin:.25rem 0 1rem}\
ol{list-style:none;margin:0;padding:0}\
li{display:flex;align-items:center;gap:1rem;padding:.75rem 0;border-top:1px solid #4d604d}\
li div{flex:1;min-width:0;overflow-wrap:anywhere}\
li span{display:block;color:#bac9b8;font-size:.9rem}\
form{margin:0}\
label{display:block;margin:1rem 0 .25rem;color:#bac9b8}\
input{box-sizing:border-box;width:100%;min-height:2.75rem;padding:0 .75rem;border:1px solid #4d604d;border-radius:.5rem;background:transparent;color:inherit;font:inherit}\
.s{display:flex;gap:.5rem}\
button{min-height:2.75rem;padding:0 1rem;border:1px solid #b8ef64;border-radius:.5rem;background:#b8ef64;color:#090e0b;font:inherit;font-weight:600;cursor:pointer}\
li button{background:transparent;color:#f3f5ef;border-color:#4d604d}\
.j{margin-top:1rem}\
.w{color:#ffb4a6}\
input:focus-visible,button:focus-visible{outline:2px solid #d9f69a;outline-offset:2px}\
@media (prefers-color-scheme:light){body{background:#f6f3e8;color:#0e2e1d}h1{color:#07331e}h2,.cap,label,li span{color:#3f5649}li,input,li button{border-color:#9fb49c}button{background:#1e6a38;border-color:#1e6a38;color:#f6f3e8}li button{color:#0e2e1d}.w{color:#9b2a17}input:focus-visible,button:focus-visible{outline-color:#1e6a38}}";

/// The page's one script, allowed by its hash: it puts the code the QR
/// code carries after `#` into the form and takes it out of the address,
/// and, while the search box is empty and not in use, reloads the page
/// every 15 seconds.
const SCRIPT: &str = "var m=location.hash.match(/code=([0-9]{6})/),c=document.getElementById('code');\
if(m&&c){c.value=m[1];history.replaceState(null,'',location.pathname+location.search);\
var n=document.getElementById('name');if(n)n.focus()}\
var q=document.getElementById('q');\
if(q)setInterval(function(){if(!q.value&&document.activeElement!==q)location.reload()},15000);";

/// What a guest request reads.
pub struct GuestCtx<'a> {
    pub store: &'a SubsonicStore,
    pub settings: &'a LiveSettings,
    pub listener: &'a ListenerConfig,
}

/// How the request reached the server, for the guest cookie's `Secure`.
pub struct Arrival<'a> {
    pub scheme: &'a str,
    pub headers: &'a HeaderMap,
    pub peer: Option<SocketAddr>,
}

/// Whether `row` is a guest link that still takes guests. Too many wrong
/// codes stop new guests only: those already in keep their place, so the
/// link alone, without its code, can't shut them out.
pub fn is_open_guest_link(row: &ShareRow) -> bool {
    row.jam_id.is_some() && row.missed_codes < MAX_MISSED_CODES
}

/// The guest the request's cookie names on link `row`.
async fn guest_of(
    ctx: &GuestCtx<'_>,
    row: &ShareRow,
    headers: &HeaderMap,
) -> Result<Option<Guest>, ()> {
    let Some(token) = GUEST_COOKIE.read(headers) else {
        return Ok(None);
    };
    ctx.store
        .shares()
        .guest(row.id, &hash_token(&token))
        .await
        .map_err(|error| tracing::error!(cause = %error, "guest read failed"))
}

/// The query's values by name, the first of each.
fn query_value(pairs: &[(String, String)], name: &str) -> Option<String> {
    pairs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

/// The link's page: who and what the Jam plays, with the guest's songs and
/// a search when the request carries a guest's cookie, else the form to
/// join. `query` is the raw query, whose `q` is a search.
pub async fn page(
    ctx: &GuestCtx<'_>,
    row: &ShareRow,
    sig: &str,
    query: Option<&str>,
    headers: &HeaderMap,
) -> Opened {
    let Some(jam_id) = row.jam_id.as_deref() else {
        return Opened::Closed;
    };
    let pairs = super::params::decode_pairs(query.unwrap_or("").as_bytes()).unwrap_or_default();
    let base = format!("{}/share/{}", ctx.listener.base_path, row.id);
    let sig = escape(sig);
    let guest = match guest_of(ctx, row, headers).await {
        Ok(guest) => guest,
        Err(()) => return Opened::Failed,
    };
    let full = query_value(&pairs, "full").is_some();
    let Some(guest) = guest else {
        if !is_open_guest_link(row) {
            return Opened::Closed;
        }
        let wrong = query_value(&pairs, "wrong").is_some();
        return rendered(join_page(&base, &sig, wrong, full));
    };
    let jam = match ctx.store.jams().guest_view(jam_id).await {
        Ok(jam) => jam,
        Err(JamError::NotFound) => return Opened::Closed,
        Err(error) => {
            tracing::error!(cause = %error, "guest Jam read failed");
            return Opened::Failed;
        }
    };
    let search = query_value(&pairs, "q")
        .map(|q| q.trim().chars().take(MAX_QUERY).collect::<String>())
        .filter(|q| !q.is_empty());
    let found = match &search {
        Some(q) => match ctx
            .store
            .for_caller(&row.user_id)
            .get_tracks_page(SEARCH_LIMIT, 0, Some(q))
            .await
        {
            Ok(found) => found
                .into_iter()
                .map(|track| (track.file_id, track.title, track.artist_name))
                .collect(),
            Err(error) => {
                tracing::error!(cause = %error, "guest search failed");
                return Opened::Failed;
            }
        },
        None => Vec::new(),
    };
    rendered(jam_page(
        &base,
        &sig,
        &guest,
        &jam,
        search.as_deref(),
        &found,
        full,
    ))
}

/// A whole page, under the guest page's policy.
fn rendered(html: String) -> Opened {
    let policy = format!(
        "default-src 'none'; style-src {}; script-src {}; base-uri 'none'; \
         form-action 'self'; frame-ancestors 'none'",
        hash(STYLE),
        hash(SCRIPT)
    );
    Opened::Page(Rendered {
        status: 200,
        content_type: "text/html; charset=utf-8".to_owned(),
        headers: headers(policy),
        body: html.into_bytes(),
        stream: None,
    })
}

/// The start of a page titled `title`.
fn head(title: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\"><title>{title}</title>\
         <style>{STYLE}</style></head><body><main>"
    )
}

/// The end of a page, with its script.
fn foot() -> String {
    format!("</main><script>{SCRIPT}</script></body></html>")
}

/// The form to join: a name and the code. It names neither the Jam nor its
/// host, so the link alone tells nobody whose it is.
fn join_page(base: &str, sig: &str, wrong: bool, full: bool) -> String {
    let mut html = head("Join a Jam");
    html.push_str("<h1>Join a Jam</h1><p class=cap>Suggest songs for the host to play.</p>");
    if wrong {
        html.push_str(
            "<p class=w role=alert>That code or name didn't work. \
             Check the code with the host.</p>",
        );
    }
    if full {
        html.push_str("<p class=w role=alert>This Jam has all the guests it takes.</p>");
    }
    let _ = write!(
        html,
        "<form method=post action=\"{base}/join?sig={sig}\">\
         <label for=name>Your name</label>\
         <input id=name name=name maxlength={MAX_NAME} required autocomplete=nickname>\
         <label for=code>Code from the host</label>\
         <input id=code name=code inputmode=numeric pattern=\"[0-9]{{6}}\" maxlength=6 \
         required autocomplete=one-time-code>\
         <button class=j>Join</button></form>"
    );
    html.push_str(&foot());
    html
}

/// One song row: its title and artist, and a button when `action` is given.
fn song_row(html: &mut String, title: &str, artist: Option<&str>, action: Option<String>) {
    let artist = artist
        .filter(|artist| !artist.trim().is_empty())
        .map(|artist| format!("<span>{}</span>", escape(artist)))
        .unwrap_or_default();
    let _ = write!(
        html,
        "<li><div>{}{artist}</div>{}</li>",
        escape(title),
        action.unwrap_or_default()
    );
}

/// A button that posts `field=value` to `url`.
fn button(url: &str, fields: &[(&str, &str)], label: &str, about: &str) -> String {
    let mut form = format!("<form method=post action=\"{url}\">");
    for (name, value) in fields {
        let _ = write!(
            form,
            "<input type=hidden name={name} value=\"{}\">",
            escape(value)
        );
    }
    let _ = write!(
        form,
        "<button aria-label=\"{label} {}\">{label}</button></form>",
        escape(about)
    );
    form
}

/// The Jam as a guest sees it: what plays, what's next, their songs waiting
/// for the host, and the search.
fn jam_page(
    base: &str,
    sig: &str,
    guest: &Guest,
    jam: &GuestJam,
    search: Option<&str>,
    found: &[(String, String, String)],
    full: bool,
) -> String {
    let mut html = head(&escape(&jam.name));
    let _ = write!(
        html,
        "<h1>{}</h1><p class=cap>You're {}</p>",
        escape(&jam.name),
        escape(&guest.name)
    );
    let remove = |item_id: i64, title: &str| {
        Some(button(
            &format!("{base}/remove?sig={sig}"),
            &[("item", &item_id.to_string())],
            "Take out",
            title,
        ))
    };
    let queued: Vec<_> = jam
        .songs
        .iter()
        .filter(|song| song.state == JamSongState::Queued)
        .collect();
    let playing = queued
        .iter()
        .position(|song| Some(song.item_id) == jam.playing_item_id);
    html.push_str("<h2>Playing now</h2><ol>");
    match playing.map(|at| queued[at]) {
        Some(song) => song_row(&mut html, &song.title, song.artist.as_deref(), None),
        None => html.push_str("<li><div>Nothing yet</div></li>"),
    }
    html.push_str("</ol><h2>Up next</h2><ol>");
    let next = &queued[playing.map_or(0, |at| at + 1)..];
    if next.is_empty() {
        html.push_str("<li><div>Nothing queued</div></li>");
    }
    for song in next {
        let mine = song.guest_id == Some(guest.id);
        let action = mine.then(|| remove(song.item_id, &song.title)).flatten();
        song_row(&mut html, &song.title, song.artist.as_deref(), action);
    }
    html.push_str("</ol>");
    let waiting: Vec<_> = jam
        .songs
        .iter()
        .filter(|song| song.state == JamSongState::Suggested && song.guest_id == Some(guest.id))
        .collect();
    if !waiting.is_empty() {
        html.push_str("<h2>Waiting for the host</h2><ol>");
        for song in waiting {
            let action = remove(song.item_id, &song.title);
            song_row(&mut html, &song.title, song.artist.as_deref(), action);
        }
        html.push_str("</ol>");
    }
    if full {
        let _ = write!(
            html,
            "<p class=w role=alert>You have {MAX_GUEST_SONGS} songs still to play. \
             Suggest more once some have played.</p>"
        );
    }
    let _ = write!(
        html,
        "<h2>Suggest a song</h2><form method=get action=\"{base}\" class=s role=search>\
         <input type=hidden name=sig value=\"{sig}\">\
         <input id=q name=q type=search maxlength={MAX_QUERY} value=\"{}\" \
         aria-label=\"Search the library\" placeholder=\"Song or artist\">\
         <button>Search</button></form>",
        escape(search.unwrap_or_default())
    );
    if let Some(search) = search {
        html.push_str("<ol>");
        if found.is_empty() {
            html.push_str("<li><div>No songs found</div></li>");
        }
        for (track_id, title, artist) in found {
            let action = button(
                &format!("{base}/suggest?sig={sig}"),
                &[("track", track_id), ("q", search)],
                "Suggest",
                title,
            );
            song_row(&mut html, title, Some(artist), Some(action));
        }
        html.push_str("</ol>");
    }
    html.push_str(&foot());
    html
}

/// A 303 to the link's page, with `extra` after its signature and any
/// `Set-Cookie` lines.
fn back(
    ctx: &GuestCtx<'_>,
    row: &ShareRow,
    sig: &str,
    extra: &str,
    cookies: Vec<String>,
) -> Opened {
    let mut headers = vec![
        (
            "Location".to_owned(),
            format!(
                "{}/share/{}?sig={sig}{extra}",
                ctx.listener.base_path, row.id
            ),
        ),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
        ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
    ];
    headers.extend(
        cookies
            .into_iter()
            .map(|line| ("Set-Cookie".to_owned(), line)),
    );
    Opened::Page(Rendered {
        status: 303,
        content_type: "text/plain".to_owned(),
        headers,
        body: Vec::new(),
        stream: None,
    })
}

/// A guest name as given: trimmed, 1 to [`MAX_NAME`] characters, with no
/// control characters and no invisible formatting ones (direction
/// overrides, zero-width spaces), which would let a name pass for another.
fn valid_name(name: &str) -> Option<String> {
    let name = name.trim();
    let fits = !name.is_empty()
        && name.chars().count() <= MAX_NAME
        && !name.chars().any(|c| c.is_control() || is_format(c));
    fits.then(|| name.to_owned())
}

/// Whether `c` is one of Unicode's invisible formatting characters
/// (general category Cf).
fn is_format(c: char) -> bool {
    matches!(
        u32::from(c),
        0xAD | 0x600..=0x605
            | 0x61C
            | 0x6DD
            | 0x70F
            | 0x890..=0x891
            | 0x8E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// Someone gives the link's code and a name. The right code makes them a
/// guest and sets their cookie; a wrong one is counted, and the page says
/// so.
pub async fn join(
    ctx: &GuestCtx<'_>,
    row: &ShareRow,
    sig: &str,
    form: &[(String, String)],
    arrival: &Arrival<'_>,
) -> Opened {
    if !is_open_guest_link(row) {
        return Opened::Closed;
    }
    let Some(name) = query_value(form, "name").and_then(|name| valid_name(&name)) else {
        return back(ctx, row, sig, "&wrong=1", Vec::new());
    };
    let code = query_value(form, "code").unwrap_or_default();
    let Ok(token) = mint_token() else {
        tracing::error!("guest token could not be made: no random source");
        return Opened::Failed;
    };
    let now_ms = ctx.store.clock().now_ms();
    let joined = ctx
        .store
        .shares()
        .join(row.id, code.trim(), &name, &hash_token(&token), now_ms)
        .await;
    match joined {
        Ok(Joined::Guest(_)) => {
            let mark = secure_for_sign_in(
                arrival.scheme,
                arrival.headers,
                ctx.listener.trusted_proxies.is_trusted(arrival.peer),
                &ctx.settings.stated(),
            );
            let path = format!("{}/share/{}", ctx.listener.base_path, row.id);
            let max_age = ((row.expires_at - now_ms) / 1000).max(1);
            let cookies = GUEST_COOKIE.set(&token, &path, max_age, mark);
            back(ctx, row, sig, "", cookies)
        }
        Ok(Joined::WrongCode) => back(ctx, row, sig, "&wrong=1", Vec::new()),
        Ok(Joined::Full) => back(ctx, row, sig, "&full=1", Vec::new()),
        Ok(Joined::Closed) => Opened::Closed,
        Err(error) => {
            tracing::error!(cause = %error, "guest join failed");
            Opened::Failed
        }
    }
}

/// The guest suggests a library song, or takes one of their own out:
/// `form`'s `track` or `item`. Answers a 303 back to the page.
pub async fn change(
    ctx: &GuestCtx<'_>,
    row: &ShareRow,
    sig: &str,
    form: &[(String, String)],
    headers: &HeaderMap,
    suggest: bool,
) -> Opened {
    let Some(jam_id) = row.jam_id.as_deref() else {
        return Opened::Closed;
    };
    let guest = match guest_of(ctx, row, headers).await {
        Ok(Some(guest)) => guest,
        Ok(None) => return Opened::Closed,
        Err(()) => return Opened::Failed,
    };
    let jams = ctx.store.jams();
    let done = if suggest {
        let Some(track_id) = query_value(form, "track") else {
            return Opened::Closed;
        };
        // Only a song the link's maker sees in the library.
        match ctx
            .store
            .for_caller(&row.user_id)
            .get_track(&track_id)
            .await
        {
            Ok(Some(_)) => {}
            Ok(None) => return Opened::Closed,
            Err(error) => {
                tracing::error!(cause = %error, "guest song read failed");
                return Opened::Failed;
            }
        }
        jams.guest_add(jam_id, guest.id, &guest.name, &track_id)
            .await
    } else {
        let Some(item_id) = query_value(form, "item").and_then(|item| item.parse().ok()) else {
            return Opened::Closed;
        };
        jams.guest_remove(jam_id, guest.id, item_id).await
    };
    let search = query_value(form, "q")
        .map(|q| q.trim().chars().take(MAX_QUERY).collect::<String>())
        .filter(|q| !q.is_empty())
        .map(|q| format!("&q={}", percent_encode(&q)))
        .unwrap_or_default();
    match done {
        Ok(()) => back(ctx, row, sig, &search, Vec::new()),
        Err(JamError::NotAllowed(_)) => {
            back(ctx, row, sig, &format!("{search}&full=1"), Vec::new())
        }
        Err(JamError::NotFound | JamError::Invalid(_)) => Opened::Closed,
        Err(error) => {
            tracing::error!(cause = %error, "guest change failed");
            Opened::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_trimmed_and_held_to_its_length() {
        assert_eq!(valid_name("  Sam "), Some("Sam".to_owned()));
        assert_eq!(valid_name("Zoë"), Some("Zoë".to_owned()));
        assert_eq!(valid_name("   "), None);
        assert_eq!(valid_name("a\u{7}b"), None);
        assert_eq!(valid_name("Ho\u{202E}tsoh"), None, "a direction override");
        assert_eq!(valid_name("Ho\u{200B}st"), None, "a zero-width space");
        assert_eq!(valid_name(&"x".repeat(MAX_NAME + 1)), None);
    }
}
