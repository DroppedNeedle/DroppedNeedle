//! The page a share link opens, and the fonts it uses.
//!
//! The page shows what was shared: one song in its sleeve, an album with
//! its track list, or a playlist with its songs. It works without its
//! script: each song keeps the browser's own player. The script, allowed by
//! its hash as the stylesheet is, turns the list into one player with a
//! queue that lives in the page only. It plays every song through one audio
//! element of its own, from the rows' song addresses (the rows' players are
//! never loaded), and fetches nothing, so `connect-src` stays `'none'`.
//!
//! Its head carries Open Graph tags for a chat app's link preview, whose
//! cover address is built only from the stated `https` public address,
//! never the request's host, and left out without one. The fonts answer,
//! as every other `/share/` address does, only while share links are on.
//!
//! With the admin's "Save to a music service" on, an album or playlist
//! share has a "Save to" row: plain form buttons that post back to the
//! page, which answers with a Soundiiz import link ([`super::share::save`]),
//! so the policy lets a form go to the page and on to Soundiiz.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt::Write as _;
use std::sync::LazyLock;

use base64::Engine as _;
use sha2::{Digest as _, Sha256};

use super::share::PREFIX;
use super::stream::placeholder_pick;
use super::value::Rendered;
use super::views::ViewTrack;
use crate::shares::{ShareKind, ShareRow};
use droppedneedle_providers::soundiiz::{self, Destination, MAX_SONGS};

/// The page's whole stylesheet (shared tokens/fonts/header plus share rules).
const STYLE: &str = concat!(
    include_str!("share_base.css"),
    include_str!("share_page.css")
);

/// The page's whole script.
const SCRIPT: &str = include_str!("share_page.js");

/// The Jam guest page's stylesheet (added to `share_base.css` with
/// `../fonts/` paths, since it sits one folder deeper under `/share/jam/`).
const JAM_STYLE: &str = include_str!("jam_page.css");

/// The Jam guest page's script.
const JAM_SCRIPT: &str = include_str!("jam_page.js");

/// The fonts the page uses, served under `/share/fonts/` so a link works
/// where only `/share/` is published: the Latin subsets of the web app's
/// own (SIL OFL 1.1). Their licences sit beside them in
/// `frontend/static/fonts` and join the server's notices (`Dockerfile`).
const FONTS: [(&str, &[u8]); 4] = [
    (
        "anton.woff2",
        include_bytes!("../../../../frontend/static/fonts/anton-latin.woff2"),
    ),
    (
        "inter.woff2",
        include_bytes!("../../../../frontend/static/fonts/inter-latin.woff2"),
    ),
    (
        "plex-mono-400.woff2",
        include_bytes!("../../../../frontend/static/fonts/ibmplexmono-400-latin.woff2"),
    ),
    (
        "plex-mono-600.woff2",
        include_bytes!("../../../../frontend/static/fonts/ibmplexmono-600-latin.woff2"),
    ),
];

/// The page shows a long playlist's "Find a song" box from this many songs.
const FIND_FROM: usize = 20;

/// The services a song's "Open in" links search, as (name, address the
/// query ends): a search for the song's artist and title, for a friend who
/// listens there.
const OPEN_IN: [(&str, &str); 4] = [
    ("Spotify", "https://open.spotify.com/search/"),
    ("Apple Music", "https://music.apple.com/search?term="),
    ("YouTube Music", "https://music.youtube.com/search?q="),
    ("Deezer", "https://www.deezer.com/search/"),
];

const LOGO: &str = "<svg width=\"22\" height=\"22\" viewBox=\"0 0 24 24\" aria-hidden=\"true\">\
<circle cx=\"12\" cy=\"12\" r=\"11\" fill=\"#0b0e0c\" stroke=\"currentColor\" stroke-width=\"1.5\"/>\
<circle cx=\"12\" cy=\"12\" r=\"4\" fill=\"#b8ef64\"/>\
<path d=\"M21 3 13.5 10.5\" stroke=\"currentColor\" stroke-width=\"1.8\" stroke-linecap=\"round\"/></svg>";
const PLAY: &str = "<svg class=i-play width=\"20\" height=\"20\" viewBox=\"0 0 24 24\" fill=\"currentColor\" aria-hidden=\"true\"><path d=\"M8 4.8v14.4a1 1 0 0 0 1.5.86l11.3-7.2a1 1 0 0 0 0-1.72L9.5 3.94A1 1 0 0 0 8 4.8z\"/></svg>";
const PAUSE: &str = "<svg class=i-pause width=\"20\" height=\"20\" viewBox=\"0 0 24 24\" fill=\"currentColor\" aria-hidden=\"true\"><rect x=\"6\" y=\"4.5\" width=\"4\" height=\"15\" rx=\"1\"/><rect x=\"14\" y=\"4.5\" width=\"4\" height=\"15\" rx=\"1\"/></svg>";
const SHUFFLE: &str = "<svg width=\"18\" height=\"18\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><path d=\"M16 3h5v5M4 20 21 3M21 16v5h-5M15 15l6 6M4 4l5 5\"/></svg>";
const REPEAT: &str = "<svg width=\"18\" height=\"18\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><path d=\"m17 2 4 4-4 4M3 11v-1a4 4 0 0 1 4-4h14M7 22l-4-4 4-4M21 13v1a4 4 0 0 1-4 4H3\"/><path class=one d=\"M11 10h1v4\"/></svg>";
const PREVIOUS: &str = "<svg width=\"20\" height=\"20\" viewBox=\"0 0 24 24\" fill=\"currentColor\" aria-hidden=\"true\"><path d=\"M7 5h2v14H7zM19 5.5v13a.8.8 0 0 1-1.2.7L9.5 12.7a.8.8 0 0 1 0-1.4l8.3-6.5a.8.8 0 0 1 1.2.7z\"/></svg>";
const NEXT: &str = "<svg width=\"20\" height=\"20\" viewBox=\"0 0 24 24\" fill=\"currentColor\" aria-hidden=\"true\"><path d=\"M15 5h2v14h-2zM5 5.5v13a.8.8 0 0 0 1.2.7l8.3-6.5a.8.8 0 0 0 0-1.4L6.2 4.8A.8.8 0 0 0 5 5.5z\"/></svg>";
const QUEUE: &str = "<svg width=\"20\" height=\"20\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" aria-hidden=\"true\"><path d=\"M4 6h16M4 12h10M4 18h10M18 14v6M15 17h6\"/></svg>";
const MORE: &str = "<svg width=\"18\" height=\"18\" viewBox=\"0 0 24 24\" fill=\"currentColor\" aria-hidden=\"true\"><circle cx=\"5\" cy=\"12\" r=\"1.8\"/><circle cx=\"12\" cy=\"12\" r=\"1.8\"/><circle cx=\"19\" cy=\"12\" r=\"1.8\"/></svg>";
const CLOSE: &str = "<svg width=\"20\" height=\"20\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" aria-hidden=\"true\"><path d=\"M6 6l12 12M18 6 6 18\"/></svg>";
const SEARCH: &str = "<svg width=\"18\" height=\"18\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\"><circle cx=\"11\" cy=\"11\" r=\"8\"/><path d=\"m21 21-4.3-4.3\"/></svg>";
const PLUS: &str = "<svg width=\"16\" height=\"16\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"2\" stroke-linecap=\"round\" aria-hidden=\"true\"><path d=\"M12 5v14M5 12h14\"/></svg>";

/// A font the page uses, by its name under `/share/fonts/`.
pub fn font(name: &str) -> Option<&'static [u8]> {
    FONTS
        .iter()
        .find(|(file, _)| *file == name)
        .map(|(_, bytes)| *bytes)
}

/// The page's content-security policy when no Save form is rendered. Its
/// one stylesheet and one script are allowed by their hashes; nothing may
/// be fetched or submitted, and the script writes no HTML, so Trusted Types
/// stay required.
static POLICY: LazyLock<String> = LazyLock::new(|| {
    policy(
        STYLE,
        SCRIPT,
        "img-src 'self'; media-src 'self'; form-action 'none'",
    )
});

/// The page's content-security policy when the "Save to" form is rendered:
/// allows posting back to the share page and following the 303 redirect to
/// Soundiiz.
static POLICY_WITH_SAVE: LazyLock<String> = LazyLock::new(|| {
    let soundiiz = droppedneedle_providers::executor::Url::parse(soundiiz::IMPORT_URL)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_default();
    policy(
        STYLE,
        SCRIPT,
        &format!("img-src 'self'; media-src 'self'; form-action 'self' {soundiiz}"),
    )
});

/// The fixed Jam guest page (CSP header and UTF-8 HTML body), built once.
/// Its font paths step up one folder (`../fonts/`), and its script may ask
/// only its own server (`connect-src 'self'`). It names neither the Jam
/// nor the host.
static JAM_PAGE: LazyLock<(String, Vec<u8>)> = LazyLock::new(|| {
    let style = format!(
        "{}{}",
        include_str!("share_base.css").replace("url(fonts/", "url(../fonts/"),
        JAM_STYLE,
    );
    let csp = policy(&style, JAM_SCRIPT, "connect-src 'self'; form-action 'none'");
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\"><title>Join a Jam</title>\
         <style>{style}</style></head><body>\
         <header class=top><span class=brand>{LOGO}DroppedNeedle</span>\
         <p id=who class=\"cap who\" hidden></p></header>\
         <main><noscript><p class=\"say big\">This page needs JavaScript.</p></noscript>\
         <h1 id=title hidden>Join a Jam</h1>\
         <p id=banner class=banner role=status hidden></p>\
         <p id=loading class=\"say big\" role=status hidden>Loading</p>\
         <p id=door class=\"say big\" role=status hidden></p>\
         <form id=join novalidate hidden>\
         <label class=field>Your name<input name=name autocomplete=name maxlength=40></label>\
         <label class=field>Code from the host\
         <input name=code class=code inputmode=numeric autocomplete=one-time-code></label>\
         <p id=form-err class=oops role=alert hidden></p>\
         <button class=play type=submit>Join</button></form>\
         <div id=in hidden>\
         <p id=now-cap class=\"cap gap\">Playing now</p><div id=now></div>\
         <p class=\"cap gap\">Suggest a song</p>\
         <p id=cap-msg class=say role=status tabindex=-1 hidden></p>\
         <div id=search-wrap><label class=find>{SEARCH}\
         <input id=q type=search placeholder=\"Search library\" aria-label=\"Suggest a song\"></label></div>\
         <p id=notice class=muted role=status hidden></p><div id=hits></div>\
         <section id=wait-sec hidden><p class=\"cap gap\">Waiting for the host<b id=wait-n></b></p>\
         <div id=wait-list></div></section>\
         <section id=next-sec><p class=\"cap gap\">Up next<b id=next-n></b></p>\
         <div id=next-list></div><p id=next-more class=muted hidden></p></section></div>\
         <template id=row-tpl><div class=song><div><p class=tt></p><p class=ta></p></div>\
         <button type=button class=small hidden></button></div></template>\
         <template id=plus-tpl>{PLUS}</template>\
         </main><script>{JAM_SCRIPT}</script></body></html>"
    );
    (csp, html.into_bytes())
});

/// The fixed Jam guest page's content-security policy and HTML bytes.
pub(crate) fn jam_page() -> (&'static str, &'static [u8]) {
    (&JAM_PAGE.0, &JAM_PAGE.1)
}

/// Build a strict content-security policy for a public `/share/` page whose
/// one inline stylesheet and one inline script are allowed by hash.
fn policy(style: &str, script: &str, allow: &str) -> String {
    format!(
        "default-src 'none'; style-src {}; script-src {}; {allow}; \
         font-src 'self'; base-uri 'none'; frame-ancestors 'none'; \
         require-trusted-types-for 'script'",
        hash(style),
        hash(script),
    )
}

/// `'sha256-<base64>'` of an inline block, for the page's content-security policy.
fn hash(block: &str) -> String {
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(block.as_bytes()))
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
    let mut links = String::from("<p class=o><span>Open in</span>");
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

/// A length as minutes and seconds, `None` when unknown.
fn clock(seconds: f64) -> Option<String> {
    let total = if seconds.is_finite() {
        seconds.round()
    } else {
        0.0
    } as u64;
    (total > 0).then(|| format!("{}:{:02}", total / 60, total % 60))
}

/// "24 songs" and "1 h 32 min" (empty when no length is known).
fn count_and_length(tracks: &[(usize, &ViewTrack)]) -> (String, String) {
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
    (count, length)
}

/// The tile drawn where a cover is missing: the colour pair the web app's
/// `CoverPlaceholder` picks for `seed`, as classes, since the page's policy
/// allows no `style` attribute.
fn placeholder(seed: &str) -> String {
    placeholder_pick(seed).map_or_else(
        || "<span class=ph></span>".to_owned(),
        |(from, to, angle)| {
            format!(
                "<span class=\"ph f{} t{} a{angle}\"></span>",
                from + 1,
                to + 1
            )
        },
    )
}

/// The album's artist, else the song's.
fn album_artist(track: &ViewTrack) -> &str {
    track
        .album_artist_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&track.artist_name)
}

/// The genre most of the songs are tagged with first, folding case and
/// skipping blank tags while keeping the first-seen display casing; the
/// earlier song's wins a tie, and empty when none has a genre.
fn genre<'a>(tracks: &[(usize, &'a ViewTrack)]) -> &'a str {
    let mut counts: Vec<(String, &'a str, usize)> = Vec::new();
    for raw in tracks.iter().filter_map(|(_, track)| track.genres.first()) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key = trimmed.to_lowercase();
        match counts.iter_mut().find(|(seen, _, _)| *seen == key) {
            Some((_, _, count)) => *count += 1,
            None => counts.push((key, trimmed, 1)),
        }
    }
    counts
        .iter()
        .rev()
        .max_by_key(|(_, _, count)| *count)
        .map_or("", |(_, name, _)| name)
}

/// The non-empty parts joined with a middle dot.
fn joined(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.trim().is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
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
    let (count, length) = count_and_length(tracks);
    let year = first
        .and_then(|track| track.year)
        .map(|year| year.to_string())
        .unwrap_or_default();
    let (kind, line) = match row.kind {
        Some(ShareKind::Track) => (
            "music.song",
            joined(&[
                "Song",
                first.map_or("", |track| track.artist_name.as_str()),
                genre(tracks),
                &first
                    .and_then(|track| clock(track.duration_seconds))
                    .unwrap_or_default(),
            ]),
        ),
        Some(ShareKind::Album) => (
            "music.album",
            joined(&[
                "Album",
                first.map_or("", album_artist),
                &year,
                genre(tracks),
            ]),
        ),
        Some(ShareKind::Playlist) => ("music.playlist", joined(&["Playlist", &count, &length])),
        None => ("website", joined(&[&count, &length])),
    };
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

fn headers(with_save: bool) -> Vec<(String, String)> {
    let csp = if with_save {
        &*POLICY_WITH_SAVE
    } else {
        &*POLICY
    };
    vec![
        ("Content-Security-Policy".to_owned(), csp.clone()),
        ("X-Content-Type-Options".to_owned(), "nosniff".to_owned()),
        ("Referrer-Policy".to_owned(), "no-referrer".to_owned()),
        ("Cache-Control".to_owned(), "no-store".to_owned()),
        ("X-Robots-Tag".to_owned(), "noindex".to_owned()),
    ]
}

/// The share's name: its description, given when it is made, else its
/// first song.
pub(super) fn title(row: &ShareRow, first: Option<&ViewTrack>) -> String {
    if !row.description.trim().is_empty() {
        return row.description.clone();
    }
    first
        .filter(|track| !track.title.trim().is_empty())
        .map(|track| {
            if track.artist_name.trim().is_empty() {
                track.title.clone()
            } else {
                format!("{} - {}", track.artist_name, track.title)
            }
        })
        .unwrap_or_else(|| "Shared music".to_owned())
}

/// The services a "Save to" button opens on, as (form value, name); the
/// last lets the visitor pick on Soundiiz's page.
const SAVE_TO: [(&str, &str); 4] = [
    (Destination::Spotify.corename(), "Spotify"),
    (Destination::AppleMusic.corename(), "Apple Music"),
    (Destination::YouTubeMusic.corename(), "YouTube Music"),
    ("other", "Other services"),
];

/// The share's page for its songs still in the library, each at its
/// position in the share. `saves` shows an album or playlist share's "Save
/// to" row, with `notice` above its buttons.
pub(super) fn render(
    row: &ShareRow,
    tracks: &[(usize, &ViewTrack)],
    base: Option<&str>,
    sig: &str,
    saves: bool,
    notice: Option<&str>,
) -> Rendered {
    let first = tracks.first().map(|(_, track)| *track);
    let album = first
        .and_then(|track| track.album_title.as_deref())
        .filter(|album| !album.trim().is_empty());
    let title = title(row, first);
    let preview = preview_tags(row, tracks, &title, base, sig);
    let sig = escape(sig);
    let cover = |index: usize| format!("{}/{index}/cover?sig={sig}", row.id);
    // Each album's cover is asked for at its first song, so songs from one
    // album share one picture address and the browser fetches it once.
    let mut first_of: HashMap<&str, usize> = HashMap::new();
    let mut albums: Vec<usize> = Vec::new();
    for (index, track) in tracks {
        if let Some(album) = track.rg_mbid.as_deref()
            && let Entry::Vacant(slot) = first_of.entry(album)
        {
            slot.insert(*index);
            albums.push(*index);
        }
    }
    let cover_of = |track: &ViewTrack| {
        track
            .rg_mbid
            .as_deref()
            .and_then(|album| first_of.get(album))
            .map(|index| cover(*index))
    };
    let (count, length) = count_and_length(tracks);
    let year = first
        .and_then(|track| track.year)
        .map(|year| year.to_string())
        .unwrap_or_default();
    let (class, cap) = match row.kind {
        Some(ShareKind::Track) => (
            "song",
            joined(&[
                "Song",
                genre(tracks),
                &first
                    .and_then(|track| clock(track.duration_seconds))
                    .unwrap_or_default(),
            ]),
        ),
        Some(ShareKind::Album) => (
            "album",
            joined(&["Album", &year, genre(tracks), &count, &length]),
        ),
        Some(ShareKind::Playlist) => ("playlist", joined(&["Playlist", &count, &length])),
        None => ("songs", joined(&[&count, &length])),
    };
    let single = matches!(row.kind, Some(ShareKind::Track | ShareKind::Album));

    // A song or an album sits in its sleeve, with the record behind it; a
    // playlist shows its first four albums' covers, or its first cover.
    let art = if single {
        let named = album.unwrap_or(&title);
        let picture = albums.first().map_or_else(
            || placeholder(named),
            |index| {
                format!(
                    "<img src=\"{}\" alt=\"Cover of {}\">",
                    cover(*index),
                    escape(named)
                )
            },
        );
        format!(
            "<div class=art><span class=rec aria-hidden=true></span><span class=sleeve>{picture}</span></div>"
        )
    } else {
        let shown = if albums.len() >= 4 {
            4
        } else {
            albums.len().min(1)
        };
        let mut pictures = String::new();
        for index in &albums[..shown] {
            let _ = write!(pictures, "<img src=\"{}\" alt=\"\">", cover(*index));
        }
        if pictures.is_empty() {
            pictures = placeholder(&title);
        }
        format!("<div class=\"art grid\" aria-hidden=true>{pictures}</div>")
    };
    let by = match row.kind {
        Some(ShareKind::Track) => first.map(|track| track.artist_name.as_str()),
        Some(ShareKind::Album) => first.map(album_artist),
        _ => None,
    }
    .filter(|name| !name.trim().is_empty())
    .map_or(String::new(), |name| {
        format!("<p class=by>{}</p>", escape(name))
    });
    let on = match (row.kind, first) {
        (Some(ShareKind::Track), Some(track)) => {
            let line = joined(&[track.album_title.as_deref().unwrap_or_default(), &year]);
            if line.is_empty() {
                String::new()
            } else {
                format!("<p class=on>{}</p>", escape(&line))
            }
        }
        _ => String::new(),
    };
    // One song has no list with the script on, so its links sit under Play.
    let beside_play = match (row.kind, first) {
        (Some(ShareKind::Track), Some(track)) => open_in(track),
        _ if tracks.len() > 1 => {
            format!("<button type=button data-act=shuffle-all>{SHUFFLE}Shuffle</button>")
        }
        _ => String::new(),
    };
    let show_save = saves
        && !tracks.is_empty()
        && matches!(row.kind, Some(ShareKind::Album | ShareKind::Playlist));
    let save = if show_save {
        let mut row_html = format!(
            "<form class=\"o save\" method=post action=\"{id}?sig={sig}\"><span>Save to</span>",
            id = row.id
        );
        if let Some(notice) = notice {
            let _ = write!(row_html, "<p class=oops role=alert>{}</p>", escape(notice));
        }
        for (value, name) in SAVE_TO {
            let _ = write!(
                row_html,
                "<button type=submit name=to value={value}>{name}</button>"
            );
        }
        let first_only = if tracks.len() > MAX_SONGS {
            format!(" Only the first {MAX_SONGS} songs go.")
        } else {
            String::new()
        };
        let _ = write!(
            row_html,
            "<p>Opens Soundiiz, a separate service, with these songs.{first_only} \
             If signing in there doesn't open, open this page in your browser.</p></form>"
        );
        row_html
    } else {
        String::new()
    };
    let find = if tracks.len() >= FIND_FROM {
        "<input class=find type=search data-js hidden placeholder=\"Find a song\" \
         aria-label=\"Find a song\">"
    } else {
        ""
    };

    let mut html = String::new();
    let _ = write!(
        html,
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\"><title>{title}</title>{preview}\
         <style>{STYLE}</style></head><body class=k-{class}>\
         <header class=top><span class=brand>{LOGO}DroppedNeedle</span></header>\
         <main><section class=hero>{art}<div><p class=cap>{cap}</p><h1>{title}</h1>{by}{on}\
         <div class=go data-js hidden><button type=button class=play data-act=play-all>\
         {PLAY}Play</button>{beside_play}</div>{save}</div></section>{find}<ol class=songs>",
        title = escape(&title),
        cap = escape(&cap),
    );
    // An album on more than one disc is listed disc by disc, as the web app
    // lists it.
    let disc_of = |track: &ViewTrack| track.disc_number.max(1);
    let by_disc = row.kind == Some(ShareKind::Album)
        && tracks
            .iter()
            .any(|(_, track)| Some(disc_of(track)) != first.map(disc_of));
    let (mut disc, mut disc_start) = (0, 0);
    for (position, (index, track)) in tracks.iter().enumerate() {
        if by_disc && disc_of(track) != disc {
            disc = disc_of(track);
            disc_start = position;
            let _ = write!(html, "<li class=disc>Disc {disc}</li>");
        }
        let name = escape(&track.title);
        let artist = escape(&track.artist_name);
        let lead = if row.kind == Some(ShareKind::Album) {
            let number = match track.track_number {
                1.. => track.track_number.to_string(),
                _ => (position - disc_start + 1).to_string(),
            };
            format!("<span class=n>{number}</span>")
        } else if let Some(src) = cover_of(track) {
            format!("<img class=c src=\"{src}\" alt=\"\" loading=\"lazy\">")
        } else {
            placeholder(
                track
                    .album_title
                    .as_deref()
                    .filter(|album| !album.trim().is_empty())
                    .unwrap_or(&track.title),
            )
        };
        // On an album the album's artist is said once, above.
        let second = if row.kind == Some(ShareKind::Album) {
            (first.map(album_artist) != Some(track.artist_name.as_str())).then(|| artist.clone())
        } else {
            Some(escape(&joined(&[
                &track.artist_name,
                track.album_title.as_deref().unwrap_or_default(),
            ])))
        }
        .filter(|line| !line.is_empty())
        .map_or(String::new(), |line| {
            format!("<span class=ta>{line}</span>")
        });
        let length = clock(track.duration_seconds).unwrap_or_default();
        let more = if row.kind == Some(ShareKind::Track) {
            open_in(track)
        } else {
            format!(
                "<details class=m><summary aria-label=\"More for {name}\">{MORE}</summary>\
                 <div class=menu><button type=button data-act=next-up data-js hidden>Play next</button>\
                 <button type=button data-act=queue data-js hidden>Add to queue</button>{open}</div></details>",
                open = open_in(track),
            )
        };
        let data_cover =
            cover_of(track).map_or(String::new(), |src| format!(" data-cover=\"{src}\""));
        let _ = write!(
            html,
            "<li data-artist=\"{artist}\" data-album=\"{album}\"{data_cover}>{lead}\
             <button type=button class=t data-act=row disabled><span class=tt>{name}</span>{second}</button>\
             <span class=d>{length}</span>{more}\
             <audio controls preload=\"none\" controlslist=\"nodownload\" \
             aria-label=\"{name}\" src=\"{id}/{index}?sig={sig}\"></audio></li>",
            id = row.id,
            album = escape(track.album_title.as_deref().unwrap_or_default()),
        );
    }
    let _ = write!(
        html,
        "</ol><p class=foot>Shared from DroppedNeedle &middot; the original file, streamed, \
         with no download</p></main>\
         <div class=bar data-js hidden role=region aria-label=\"Now playing\">\
         <div class=sk><span class=bp>0:00</span>\
         <input class=seek type=range min=0 max=0 step=any value=0 aria-label=\"Seek\">\
         <span class=bl>0:00</span></div>\
         <div class=row><img class=bc alt=\"\" hidden><div class=bt><p class=bn></p>\
         <p class=ba></p></div>\
         <button type=button class=ic data-act=shuffle aria-pressed=false aria-label=Shuffle>{SHUFFLE}</button>\
         <button type=button class=ic data-act=prev aria-label=\"Previous song\">{PREVIOUS}</button>\
         <button type=button class=pp data-act=toggle aria-label=Play>{PLAY}{PAUSE}</button>\
         <button type=button class=ic data-act=next aria-label=\"Next song\">{NEXT}</button>\
         <button type=button class=ic data-act=repeat aria-label=\"Repeat: off\">{REPEAT}</button>\
         <button type=button class=ic data-act=open-queue aria-label=Queue>{QUEUE}<span class=qn></span></button>\
         </div></div>\
         <dialog class=q aria-labelledby=qh><div class=qhead><h2 id=qh>Queue</h2>\
         <button type=button class=ic data-act=shuffle aria-pressed=false aria-label=Shuffle>{SHUFFLE}</button>\
         <button type=button class=ic data-act=repeat aria-label=\"Repeat: off\">{REPEAT}</button>\
         <button type=button class=ic data-act=close-queue aria-label=\"Close the queue\">{CLOSE}</button></div>\
         <p class=cap>Now playing</p><ol class=qnow></ol>\
         <div class=qup hidden><div class=qrow><p class=cap>Up next</p>\
         <button type=button class=clear data-act=clear>Clear</button></div><ol class=qlist></ol></div>\
         <p class=cap>{then}</p><ol class=qthen></ol></dialog>\
         <p class=toast role=status></p><script>{SCRIPT}</script></body></html>",
        then = match row.kind {
            Some(ShareKind::Album) => "Then from the album",
            Some(ShareKind::Playlist) => "Then from the playlist",
            _ => "Then",
        },
    );
    Rendered {
        status: 200,
        content_type: "text/html; charset=utf-8".to_owned(),
        headers: headers(show_save),
        body: html.into_bytes(),
        stream: None,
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
    fn genre_folds_case_skips_blanks_and_keeps_first_seen_casing() {
        let make = |genres: &[&str]| ViewTrack {
            genres: genres.iter().map(|g| (*g).to_owned()).collect(),
            ..ViewTrack::default()
        };
        let t0 = make(&["   "]);
        let t1 = make(&[""]);
        let t2 = make(&[" Post-Punk "]);
        let t3 = make(&["Rock"]);
        let t4 = make(&["post-punk"]);
        let tracks = [(0, &t0), (1, &t1), (2, &t2), (3, &t3), (4, &t4)];
        assert_eq!(genre(&tracks), "Post-Punk");

        let tie_a = make(&["Jazz"]);
        let tie_b = make(&["Dub"]);
        assert_eq!(genre(&[(0, &tie_a), (1, &tie_b)]), "Jazz");
        assert_eq!(genre(&[(0, &t0), (1, &t1)]), "");
    }

    #[test]
    fn genre_is_html_escaped_in_album_preview_and_caption() {
        let raw_genre = "Alt <Rock> & \"Roll\"";
        let track = ViewTrack {
            title: "Song".to_owned(),
            artist_name: "Artist".to_owned(),
            album_title: Some("Album".to_owned()),
            year: Some(2025),
            genres: vec![raw_genre.to_owned()],
            duration_seconds: 180.0,
            ..ViewTrack::default()
        };
        let row = ShareRow {
            id: 1,
            user_id: "u1".to_owned(),
            description: String::new(),
            created_at: 1,
            expires_at: 2,
            last_visited_at: None,
            visit_count: 0,
            owner_role: "trusted".to_owned(),
            kind: Some(ShareKind::Album),
        };
        let rendered = render(&row, &[(0, &track)], None, "sig", false, None);
        let html = String::from_utf8(rendered.body).expect("utf-8 html");
        let escaped = "Alt &lt;Rock&gt; &amp; &quot;Roll&quot;";
        assert!(
            html.contains(&format!(
                "<meta property=\"og:description\" content=\"Album \u{b7} Artist \u{b7} 2025 \u{b7} {escaped}\">"
            )),
            "{html}"
        );
        assert!(
            html.contains(&format!(
                "<p class=cap>Album \u{b7} 2025 \u{b7} {escaped} \u{b7} 1 song \u{b7} 3 min</p>"
            )),
            "{html}"
        );
        assert!(!html.contains(raw_genre), "{html}");
    }
}
