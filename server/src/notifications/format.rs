//! Strict target parsers, coalescing summaries, per-channel formatters
//! (ntfy, Discord, generic JSON webhook), markdown escaping, and HMAC-SHA256 signing.

use std::collections::BTreeMap;
use std::fmt;

use droppedneedle_kernel::http_client::{
    check_web_url, is_metabrainz_host, url_is_always_blocked_literal, url_is_non_public_literal,
};
use hmac::{Hmac, KeyInit as _, Mac as _};
use reqwest::Url;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::Sha256;

use super::{NotificationEventKind, NotificationPayload};

/// Fixed Discord webhook base URL (production always posts here).
pub const DISCORD_WEBHOOK_BASE: &str = "https://discord.com/api/webhooks/";
/// Maximum items included in one generic webhook JSON `items` array.
pub const MAX_WEBHOOK_ITEMS: usize = 25;
/// Maximum titles listed in a human-readable digest before `"and N more"`.
const MAX_DIGEST_TITLES: usize = 4;
/// Longest webhook URL accepted, in bytes.
const MAX_WEBHOOK_URL_BYTES: usize = 2_048;

const DISCORD_HOSTS: &[&str] = &[
    "discord.com",
    "discordapp.com",
    "ptb.discord.com",
    "canary.discord.com",
    "ptb.discordapp.com",
    "canary.discordapp.com",
];

/// Validate an ntfy topic (`^[A-Za-z0-9_-]{1,64}$`).
pub fn validate_ntfy_topic(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err("Topic must be between 1 and 64 characters.");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Topic may only contain letters, digits, hyphens, and underscores.");
    }
    Ok(trimmed.to_owned())
}

/// Strictly parsed Discord webhook credential (`{id}/{token}` + optional `?thread_id=`).
/// Never prints the token in `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct DiscordWebhook {
    id: String,
    token: String,
    thread_id: Option<String>,
}

impl fmt::Debug for DiscordWebhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DiscordWebhook(<redacted>)")
    }
}

impl DiscordWebhook {
    /// Parse a user-entered Discord webhook URL.
    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_WEBHOOK_URL_BYTES {
            return Err("Enter a valid Discord webhook URL.");
        }
        if trimmed.chars().any(char::is_control) {
            return Err("Discord webhook URL cannot contain control characters.");
        }
        let url = Url::parse(trimmed).map_err(|_| "Enter a valid Discord webhook URL.")?;
        if url.scheme() != "https" {
            return Err("Discord webhook URL must use https://.");
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err("Discord webhook URL cannot include credentials.");
        }
        if url.port().is_some() {
            return Err("Discord webhook URL cannot specify a custom port.");
        }
        if url.fragment().is_some() {
            return Err("Discord webhook URL cannot include a fragment.");
        }
        let host = url
            .host_str()
            .ok_or("Enter a valid Discord webhook URL.")?
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if !DISCORD_HOSTS.contains(&host.as_str()) {
            return Err("Webhook URL must point to discord.com.");
        }
        let segments: Vec<&str> = url
            .path_segments()
            .ok_or("Enter a valid Discord webhook URL.")?
            .collect();
        if segments.len() != 4 || segments[0] != "api" || segments[1] != "webhooks" {
            return Err(
                "Discord webhook URL must match https://discord.com/api/webhooks/{id}/{token}.",
            );
        }
        let id = segments[2];
        let token = segments[3];
        if !(17..=22).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err("Discord webhook ID is not valid.");
        }
        if !(16..=128).contains(&token.len())
            || !token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err("Discord webhook token is not valid.");
        }
        let mut thread_id = None;
        for (key, value) in url.query_pairs() {
            if key != "thread_id" {
                return Err("Only the thread_id query parameter is supported on Discord webhooks.");
            }
            if thread_id.is_some()
                || !(17..=20).contains(&value.len())
                || !value.bytes().all(|b| b.is_ascii_digit())
            {
                return Err("Discord thread_id must be a 17 to 20 digit ID.");
            }
            thread_id = Some(value.into_owned());
        }
        Ok(Self {
            id: id.to_owned(),
            token: token.to_owned(),
            thread_id,
        })
    }

    /// Reconstruct from the sealed `{id}/{token}[?thread_id={digits}]` credential string.
    pub fn from_stored(stored: &str) -> Result<Self, &'static str> {
        let full = format!("{DISCORD_WEBHOOK_BASE}{stored}");
        Self::parse(&full)
    }

    /// Compact credential form sealed in `url_sealed` (`{id}/{token}` + optional `?thread_id=`).
    #[must_use]
    pub fn to_stored(&self) -> String {
        match &self.thread_id {
            Some(tid) => format!("{}/{}?thread_id={tid}", self.id, self.token),
            None => format!("{}/{}", self.id, self.token),
        }
    }

    /// Safe masked display hint shown in UI (`discord.com/api/webhooks/…1234`).
    #[must_use]
    pub fn display_hint(&self) -> String {
        let tail = &self.id[self.id.len().saturating_sub(4)..];
        format!("discord.com/api/webhooks/...{tail}")
    }

    /// Build the outbound POST URL onto `base` (fixed [`DISCORD_WEBHOOK_BASE`] in production).
    pub fn build_url(&self, base: &str) -> Result<Url, &'static str> {
        let mut url = Url::parse(base).map_err(|_| "Invalid Discord webhook base URL.")?;
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|_| "Invalid Discord webhook base URL.")?;
            segs.pop_if_empty();
            segs.push(&self.id);
            segs.push(&self.token);
        }
        if let Some(tid) = &self.thread_id {
            url.query_pairs_mut().append_pair("thread_id", tid);
        }
        Ok(url)
    }
}

/// Validate an admin generic webhook URL and return `(normalized_url, safe_display)`.
pub fn validate_webhook_url(raw: &str, allow_lan: bool) -> Result<(String, String), &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_WEBHOOK_URL_BYTES {
        return Err("Enter a valid webhook URL.");
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Webhook URL cannot contain control characters.");
    }
    let parsed = Url::parse(trimmed).map_err(|_| "Enter a valid webhook URL.")?;
    match parsed.scheme() {
        "https" => {}
        "http" if allow_lan => {}
        "http" => {
            return Err(
                "Public webhooks must use https://. Turn on local network addresses to use http:// on your LAN.",
            );
        }
        _ => {
            return Err(
                "Webhook URL must use https:// (or http:// when local network addresses are allowed).",
            );
        }
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Webhook URL cannot include a username or password.");
    }
    if parsed.fragment().is_some() {
        return Err("Webhook URL cannot include a fragment.");
    }
    let Some(url) = check_web_url(&parsed) else {
        return Err("Webhook URL targets a blocked address.");
    };
    if url_is_always_blocked_literal(&url) {
        return Err("Webhook URL targets a blocked address.");
    }
    if !allow_lan && url_is_non_public_literal(&url) {
        return Err("Private or loopback webhook URLs require turning on local network addresses.");
    }
    let Some(host) = url.host_str() else {
        return Err("Webhook URL must include a host.");
    };
    if is_metabrainz_host(host) {
        return Err("Official MusicBrainz and ListenBrainz hosts cannot be used.");
    }
    let display = webhook_display_hint(&url);
    Ok((url.to_string(), display))
}

fn webhook_display_hint(url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    let suffix = if url.path() != "/" || url.query().is_some() {
        "/..."
    } else {
        ""
    };
    format!("{}://{host}{port}{suffix}", url.scheme())
}

/// Escape Discord markdown syntax, including line-start `#`, `-`, and `>` both
/// at index 0 and immediately after any newline.
#[must_use]
pub fn escape_discord_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    let mut at_line_start = true;
    for ch in input.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            out.push('\n');
            at_line_start = true;
            continue;
        }
        let escape_inline = matches!(
            ch,
            '\\' | '*' | '_' | '~' | '`' | '|' | '[' | ']' | '(' | ')'
        );
        let escape_line = at_line_start && matches!(ch, '#' | '-' | '>');
        if escape_inline || escape_line {
            out.push('\\');
        }
        out.push(ch);
        if !ch.is_whitespace() || escape_line {
            at_line_start = false;
        }
    }
    out
}

/// Sanitize a string for a single-line ASCII ntfy HTTP header (`Title`, `Tags`).
#[must_use]
pub fn sanitize_ascii_header(input: &str, max_len: usize) -> String {
    let cleaned: String = input
        .chars()
        .map(|c| {
            if c.is_ascii() && !c.is_ascii_control() {
                c
            } else if c.is_whitespace() {
                ' '
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.len() <= max_len {
        trimmed.to_owned()
    } else {
        trimmed[..max_len].trim_end().to_owned()
    }
}

/// Compute `X-DroppedNeedle-Signature: sha256=<hex>` over exact UTF-8 JSON body bytes.
pub fn sign_webhook_body(secret: &str, body: &[u8]) -> Result<String, &'static str> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|_| "Webhook signing key is not valid.")?;
    mac.update(body);
    let digest = mac.finalize().into_bytes();
    Ok(format!("sha256={}", hex::encode(digest)))
}

/// One decoded outbox event ready for formatting.
#[derive(Debug, Clone)]
pub struct DecodedOutboxItem {
    pub kind: NotificationEventKind,
    pub payload: NotificationPayload,
}

/// Formatted ntfy message (headers + UTF-8 body).
#[derive(Debug, Clone)]
pub struct NtfyMessage {
    pub title: String,
    pub tags: &'static str,
    pub priority: &'static str,
    pub body: String,
}

/// Formatted Discord message JSON body (`SUPPRESS_EMBEDS` + no mentions).
#[derive(Debug, Clone, Serialize)]
pub struct DiscordMessage {
    pub content: String,
    pub flags: u32,
    pub allowed_mentions: DiscordAllowedMentions,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscordAllowedMentions {
    pub parse: Vec<String>,
}

/// Format a batch of outbox items into a concise `(title, body, primary_kind)` summary.
pub fn summarize_batch(items: &[DecodedOutboxItem]) -> (String, String, NotificationEventKind) {
    let Some(first) = items.first() else {
        return (
            "DroppedNeedle".to_owned(),
            String::new(),
            NotificationEventKind::RequestReady,
        );
    };
    if items.len() == 1 {
        return format_single(first);
    }

    // Group by event kind in deterministic order, summing library_add chunk counts.
    let mut grouped: BTreeMap<&'static str, Vec<&DecodedOutboxItem>> = BTreeMap::new();
    for item in items {
        grouped.entry(item.kind.as_str()).or_default().push(item);
    }

    if grouped.len() == 1 {
        return format_kind_group(first.kind, items);
    }

    let mut lines = Vec::new();
    for group in grouped.values() {
        let Some(head) = group.first() else { continue };
        let owned: Vec<DecodedOutboxItem> = group.iter().map(|i| (*i).clone()).collect();
        let (title, body, _) = format_kind_group(head.kind, &owned);
        lines.push(format!("{title}: {body}"));
    }
    let total = total_logical_count(items);
    (
        format!("DroppedNeedle ({total} updates)"),
        lines.join("\n"),
        first.kind,
    )
}

fn total_logical_count(items: &[DecodedOutboxItem]) -> u32 {
    items
        .iter()
        .map(|item| {
            if item.payload.subject.as_deref() == Some("library_add") {
                item.payload
                    .count
                    .or(item.payload.rejected)
                    .or(item.payload.approved)
                    .unwrap_or(1)
            } else {
                1
            }
        })
        .fold(0_u32, u32::saturating_add)
}

fn item_label(p: &NotificationPayload) -> String {
    match (&p.track_title, &p.title, &p.artist) {
        (Some(track), _, Some(artist)) if !track.is_empty() && !artist.is_empty() => {
            format!("{track} by {artist}")
        }
        (_, Some(album), Some(artist)) if !album.is_empty() && !artist.is_empty() => {
            format!("{album} by {artist}")
        }
        (_, Some(album), _) if !album.is_empty() => album.clone(),
        _ => p.batch_name.clone().unwrap_or_else(|| "an item".to_owned()),
    }
}

fn plural_word(n: u32, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn format_single(item: &DecodedOutboxItem) -> (String, String, NotificationEventKind) {
    let p = &item.payload;
    let label = item_label(p);
    let (title, body) = match item.kind {
        NotificationEventKind::RequestReady => {
            if p.subject.as_deref() == Some("library_add") {
                let count = p.count.unwrap_or(1);
                let body = if count == 1 {
                    match &p.title {
                        Some(t) if !t.is_empty() => format!("{t} was added to your library."),
                        _ => "1 album was added to your library.".to_owned(),
                    }
                } else {
                    format!(
                        "{} were added to your library.",
                        plural_word(count, "album", "albums")
                    )
                };
                ("Added to your library".to_owned(), body)
            } else {
                (
                    "Ready to play".to_owned(),
                    format!("{label} is in your library."),
                )
            }
        }
        NotificationEventKind::RequestFailed => {
            let suffix = p
                .reason
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default();
            (
                "Request failed".to_owned(),
                format!("{label} could not be downloaded{suffix}."),
            )
        }
        NotificationEventKind::RequestDecided => {
            if let Some(batch) = &p.batch_name {
                let approved = p.approved.unwrap_or(0);
                let rejected = p.rejected.unwrap_or(0);
                let kind_noun = if p.request_kind.as_deref() == Some("track") {
                    ("song", "songs")
                } else {
                    ("album", "albums")
                };
                let body = match (approved, rejected) {
                    (a, 0) => format!(
                        "{batch}: {} approved.",
                        plural_word(a, kind_noun.0, kind_noun.1)
                    ),
                    (0, r) => format!(
                        "{batch}: {} declined.",
                        plural_word(r, kind_noun.0, kind_noun.1)
                    ),
                    (a, r) => format!("{batch}: {a} approved, {r} declined."),
                };
                ("Request decision".to_owned(), body)
            } else if p.subject.as_deref() == Some("library_add") {
                let declined = p.rejected.unwrap_or(1);
                let body = if declined == 1 {
                    match &p.title {
                        Some(t) if !t.is_empty() => format!("Library add for {t} was declined."),
                        _ => "1 library add request was declined.".to_owned(),
                    }
                } else {
                    format!("{} library add requests were declined.", declined)
                };
                ("Request decision".to_owned(), body)
            } else if p.approved.unwrap_or(0) > 0 {
                (
                    "Request approved".to_owned(),
                    format!("{label} was approved."),
                )
            } else {
                (
                    "Request declined".to_owned(),
                    format!("{label} was declined."),
                )
            }
        }
        NotificationEventKind::WantedArrived => (
            "Wanted album arrived".to_owned(),
            format!("{label} is now available in your library."),
        ),
        NotificationEventKind::FollowReleaseQueued => (
            "Followed artist release queued".to_owned(),
            format!("New release {label} started downloading."),
        ),
        NotificationEventKind::FollowReleaseOut => (
            "New release from an artist you follow".to_owned(),
            match p.detail.as_deref().filter(|kind| !kind.is_empty()) {
                Some(kind) => format!("A new {kind}, {label}, is out today."),
                None => format!("{label} is out today."),
            },
        ),
        NotificationEventKind::ApprovalWaiting => {
            let who = p.requester_name.as_deref().unwrap_or("Someone");
            if p.subject.as_deref() == Some("library_add") {
                let n = p.count.unwrap_or(1);
                let (one, many) = if p.request_kind.as_deref() == Some("track") {
                    ("song", "songs")
                } else {
                    ("album", "albums")
                };
                (
                    "Approval waiting".to_owned(),
                    format!(
                        "{who} asked to add {} to their library.",
                        plural_word(n, one, many)
                    ),
                )
            } else if let Some(batch) = &p.batch_name {
                let n = p.count.unwrap_or(1);
                let noun = if p.request_kind.as_deref() == Some("track") {
                    ("song", "songs")
                } else {
                    ("album", "albums")
                };
                (
                    "Approval waiting".to_owned(),
                    format!(
                        "{who} requested {} from {batch}.",
                        plural_word(n, noun.0, noun.1)
                    ),
                )
            } else if p.count.unwrap_or(1) > 1 {
                let n = p.count.unwrap_or(1);
                (
                    "Approval waiting".to_owned(),
                    format!(
                        "{who} submitted {} waiting for approval.",
                        plural_word(n, "request", "requests")
                    ),
                )
            } else {
                (
                    "Approval waiting".to_owned(),
                    format!("{who} requested {label}."),
                )
            }
        }
        NotificationEventKind::ImportHeld => {
            let n = p.count.unwrap_or(1);
            let what = if p.title.is_some() || p.artist.is_some() {
                format!("{label} ({})", plural_word(n, "file", "files"))
            } else {
                plural_word(n, "file", "files")
            };
            let reason_label = match p.reason.as_deref() {
                Some("suspect_transcode") => Some("suspect lossy transcode"),
                Some("lower_dynamic_range") => Some("lower dynamic range"),
                Some("corrupt") => Some("corrupt audio / MD5 mismatch"),
                Some("fingerprint_mismatch") => Some("fingerprint mismatch"),
                Some("fingerprint_unconfirmed") => Some("fingerprint unconfirmed"),
                Some("no_better_than_yours") => Some("no better than existing copy"),
                Some("version_lower_quality") => Some("lower quality than existing copy"),
                Some("tag_mismatch") => Some("tag mismatch"),
                Some("weak_match") => Some("weak album match"),
                _ => None,
            };
            let detail = p.detail.as_deref().map(str::trim).filter(|d| !d.is_empty());
            let body = match (reason_label, detail) {
                (Some(reason), Some(detail)) => {
                    format!("{what} held in Downloads ({reason}: {detail}).")
                }
                (Some(reason), None) => format!("{what} held in Downloads ({reason})."),
                (None, Some(detail)) => format!("{what} held in Downloads ({detail})."),
                (None, None) => format!("{what} held in Downloads."),
            };
            ("Import held for review".to_owned(), body)
        }
        NotificationEventKind::AlbumUpgraded => {
            let quality = p
                .quality_format
                .as_deref()
                .filter(|q| !q.is_empty())
                .map(|q| format!(" to {q}"))
                .unwrap_or_default();
            (
                "Album upgraded".to_owned(),
                format!("{label} was upgraded{quality}."),
            )
        }
    };
    (title, body, item.kind)
}

fn format_kind_group(
    kind: NotificationEventKind,
    items: &[DecodedOutboxItem],
) -> (String, String, NotificationEventKind) {
    // Sum chunked `decide_library_adds` items into one clean count rather than repeating chunks.
    let all_library_adds = !items.is_empty()
        && items
            .iter()
            .all(|i| i.payload.subject.as_deref() == Some("library_add"));
    if all_library_adds {
        if kind == NotificationEventKind::RequestReady {
            let sum: u32 = items
                .iter()
                .map(|i| i.payload.count.unwrap_or(1))
                .fold(0, u32::saturating_add);
            return (
                "Added to your library".to_owned(),
                format!(
                    "{} were added to your library.",
                    plural_word(sum, "album", "albums")
                ),
                kind,
            );
        }
        if kind == NotificationEventKind::RequestDecided {
            let sum: u32 = items
                .iter()
                .map(|i| i.payload.rejected.unwrap_or(1))
                .fold(0, u32::saturating_add);
            return (
                "Request decision".to_owned(),
                format!("{} library add requests were declined.", sum),
                kind,
            );
        }
    }

    let total = items.len();
    let mut titles: Vec<String> = items
        .iter()
        .take(MAX_DIGEST_TITLES)
        .map(|i| item_label(&i.payload))
        .collect();
    let remainder = total.saturating_sub(titles.len());
    if remainder > 0 {
        titles.push(format!("and {remainder} more"));
    }
    let joined = titles.join(", ");
    let title = match kind {
        NotificationEventKind::RequestReady => format!("{total} requests ready to play"),
        NotificationEventKind::RequestFailed => format!("{total} requests failed"),
        NotificationEventKind::RequestDecided => format!("{total} request decisions"),
        NotificationEventKind::WantedArrived => format!("{total} wanted albums arrived"),
        NotificationEventKind::FollowReleaseQueued => format!("{total} followed releases queued"),
        NotificationEventKind::FollowReleaseOut => {
            format!("{total} new releases from artists you follow")
        }
        NotificationEventKind::ApprovalWaiting => format!("{total} approvals waiting"),
        NotificationEventKind::ImportHeld => format!("{total} imports held for review"),
        NotificationEventKind::AlbumUpgraded => format!("{total} albums upgraded"),
    };
    (title, joined, kind)
}

fn ntfy_tags(kind: NotificationEventKind) -> &'static str {
    match kind {
        NotificationEventKind::RequestReady | NotificationEventKind::WantedArrived => {
            "musical_note"
        }
        NotificationEventKind::RequestFailed => "warning",
        NotificationEventKind::RequestDecided => "ballot_box_with_check",
        NotificationEventKind::FollowReleaseQueued | NotificationEventKind::FollowReleaseOut => {
            "cd"
        }
        NotificationEventKind::ApprovalWaiting => "inbox_tray",
        NotificationEventKind::ImportHeld => "package",
        NotificationEventKind::AlbumUpgraded => "arrow_up",
    }
}

/// Format an outbox batch for ntfy.
pub fn format_ntfy(items: &[DecodedOutboxItem]) -> NtfyMessage {
    let (title, body, kind) = summarize_batch(items);
    NtfyMessage {
        title: sanitize_ascii_header(&title, 120),
        tags: ntfy_tags(kind),
        priority: "default",
        body,
    }
}

/// Format an outbox batch for Discord (`SUPPRESS_EMBEDS` + no mentions + newline-safe escaping).
pub fn format_discord(items: &[DecodedOutboxItem]) -> DiscordMessage {
    let (title, body, _) = summarize_batch(items);
    let safe_title = escape_discord_markdown(&title);
    let safe_body = escape_discord_markdown(&body);
    let content = format!("**{safe_title}**\n{safe_body}");
    DiscordMessage {
        content: content.chars().take(1_950).collect(),
        flags: 4,
        allowed_mentions: DiscordAllowedMentions { parse: Vec::new() },
    }
}

/// Format an outbox batch into generic JSON webhook payload (`schema_version: 1`, `items` <= 25).
pub fn format_webhook(items: &[DecodedOutboxItem], sent_at_secs: i64) -> Value {
    let (title, summary, kind) = summarize_batch(items);
    let total_count = total_logical_count(items);
    let event_name = if items.iter().all(|i| i.kind == kind) {
        kind.as_str()
    } else {
        "digest"
    };
    let capped: Vec<Value> = items
        .iter()
        .take(MAX_WEBHOOK_ITEMS)
        .map(|item| {
            json!({
                "event": item.kind.as_str(),
                "payload": item.payload,
            })
        })
        .collect();
    json!({
        "schema_version": 1,
        "event": event_name,
        "sent_at": sent_at_secs,
        "total_count": total_count,
        "title": title,
        "summary": summary,
        "items": capped,
    })
}

/// Format a live test message for ntfy.
pub fn format_test_ntfy() -> NtfyMessage {
    NtfyMessage {
        title: "DroppedNeedle test".to_owned(),
        tags: "white_check_mark",
        priority: "default",
        body: "Outbound notifications from DroppedNeedle are working.".to_owned(),
    }
}

/// Format a live test message for Discord.
pub fn format_test_discord() -> DiscordMessage {
    DiscordMessage {
        content: "**DroppedNeedle test**\nOutbound notifications from DroppedNeedle are working."
            .to_owned(),
        flags: 4,
        allowed_mentions: DiscordAllowedMentions { parse: Vec::new() },
    }
}

/// Format a live test payload for a generic JSON webhook.
pub fn format_test_webhook(sent_at_secs: i64) -> Value {
    json!({
        "schema_version": 1,
        "event": "test",
        "sent_at": sent_at_secs,
        "total_count": 1,
        "title": "DroppedNeedle test",
        "summary": "Outbound notifications from DroppedNeedle are working.",
        "items": [],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_webhook_strict_parser_redaction_and_thread_id() {
        let parsed = DiscordWebhook::parse(
            "https://ptb.discordapp.com/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrStUvWxYz_012345?thread_id=987654321098765432",
        )
        .unwrap();
        assert_eq!(format!("{parsed:?}"), "DiscordWebhook(<redacted>)");
        assert!(!format!("{parsed:?}").contains("AbCdEf"));
        assert_eq!(parsed.display_hint(), "discord.com/api/webhooks/...5678");
        assert_eq!(
            parsed.to_stored(),
            "123456789012345678/AbCdEfGhIjKlMnOpQrStUvWxYz_012345?thread_id=987654321098765432"
        );
        let built = parsed.build_url(DISCORD_WEBHOOK_BASE).unwrap();
        assert_eq!(
            built.as_str(),
            "https://discord.com/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrStUvWxYz_012345?thread_id=987654321098765432"
        );
        let roundtrip = DiscordWebhook::from_stored(&parsed.to_stored()).unwrap();
        assert_eq!(roundtrip, parsed);

        for bad in [
            "http://discord.com/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrSt",
            "https://evil.example/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrSt",
            "https://discord.com/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrSt?wait=true",
            "https://discord.com/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrSt?thread_id=abc",
            "https://user:pass@discord.com/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrSt",
            "https://discord.com:8443/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrSt",
            "https://discord.com/api/webhooks/notdigits/AbCdEfGhIjKlMnOpQrSt",
        ] {
            assert!(
                DiscordWebhook::parse(bad).is_err(),
                "{bad} must be rejected"
            );
        }
    }

    #[test]
    fn discord_markdown_escapes_inline_and_post_newline_starts() {
        let escaped = escape_discord_markdown("# Heading\n- bullet\n> quote\n*bold* [link](url)");
        assert_eq!(
            escaped,
            "\\# Heading\n\\- bullet\n\\> quote\n\\*bold\\* \\[link\\]\\(url\\)"
        );
        let msg = format_discord(&[DecodedOutboxItem {
            kind: NotificationEventKind::RequestReady,
            payload: NotificationPayload {
                artist: Some("A".to_owned()),
                title: Some("B".to_owned()),
                ..Default::default()
            },
        }]);
        assert_eq!(msg.flags, 4);
        assert!(msg.allowed_mentions.parse.is_empty());
    }

    #[test]
    fn webhook_url_validation_and_hmac_signature() {
        assert!(validate_webhook_url("http://hooks.example/cb", false).is_err());
        assert!(validate_webhook_url("http://192.168.1.5:8123/api/webhook/abc", false).is_err());
        assert!(validate_webhook_url("http://192.168.1.5:8123/api/webhook/abc", true).is_ok());
        assert!(validate_webhook_url("http://169.254.169.254/latest/meta-data", true).is_err());
        assert!(validate_webhook_url("https://musicbrainz.org/ws/2", true).is_err());
        assert_eq!(
            validate_webhook_url("https://hooks.example/cb?token=secret", false)
                .unwrap()
                .1,
            "https://hooks.example/..."
        );
        assert_eq!(
            validate_webhook_url("https://hooks.example/", false)
                .unwrap()
                .1,
            "https://hooks.example"
        );
        assert_eq!(
            validate_webhook_url("https://hooks.example:8443/secret/path", false)
                .unwrap()
                .1,
            "https://hooks.example:8443/..."
        );

        let sig = sign_webhook_body("my-secret", b"{\"hello\":\"world\"}").unwrap();
        assert!(sig.starts_with("sha256="));
        assert_eq!(sig.len(), "sha256=".len() + 64);
    }

    #[test]
    fn library_adds_that_wait_name_songs_or_albums() {
        for (request_kind, count, want) in [
            (None, 2, "Carol asked to add 2 albums to their library."),
            (
                Some("track"),
                1,
                "Carol asked to add 1 song to their library.",
            ),
        ] {
            let (_, body, _) = summarize_batch(&[DecodedOutboxItem {
                kind: NotificationEventKind::ApprovalWaiting,
                payload: NotificationPayload {
                    subject: Some("library_add".to_owned()),
                    requester_name: Some("Carol".to_owned()),
                    request_kind: request_kind.map(str::to_owned),
                    count: Some(count),
                    ..Default::default()
                },
            }]);
            assert_eq!(body, want);
        }
    }

    #[test]
    fn library_add_chunks_sum_cleanly_on_coalesce() {
        let items = vec![
            DecodedOutboxItem {
                kind: NotificationEventKind::RequestReady,
                payload: NotificationPayload {
                    subject: Some("library_add".to_owned()),
                    count: Some(100),
                    ..Default::default()
                },
            },
            DecodedOutboxItem {
                kind: NotificationEventKind::RequestReady,
                payload: NotificationPayload {
                    subject: Some("library_add".to_owned()),
                    count: Some(100),
                    ..Default::default()
                },
            },
            DecodedOutboxItem {
                kind: NotificationEventKind::RequestReady,
                payload: NotificationPayload {
                    subject: Some("library_add".to_owned()),
                    count: Some(50),
                    ..Default::default()
                },
            },
        ];
        let (title, body, _) = summarize_batch(&items);
        assert_eq!(title, "Added to your library");
        assert_eq!(body, "250 albums were added to your library.");
    }
}
