//! Newznab wire shapes, read by the client in `newznab.rs`.
//!
//! Newznab answers XML only, so these are read off the element tree
//! `xml.rs` builds rather than decoded by serde. Unknown elements and
//! attributes are ignored. Caps fall back to permissive defaults, so a
//! caps answer that reads badly never disables an indexer. A feed item
//! without an NZB enclosure is skipped; a torrent enclosure means a
//! Torznab indexer was added as Newznab, and the whole feed is dropped.
//!
//! Verified against DrunkenSlug's caps and search answers (owner's
//! account, 2026-07-01) and the recorded feeds the in-repo mock serves.
//! The `apilimits` attributes beyond `apiCurrent` and `grabCurrent`
//! (which DrunkenSlug sends) follow NZBHydra2's reader
//! (`NewznabXmlApilimits`, read 2026-10-30): `apiMax`, `grabMax`,
//! `apiOldestTime` and `grabOldestTime`, each in camel or lower case, the
//! times as RFC 2822 dates.

use std::collections::HashMap;

use time::PrimitiveDateTime;
use time::format_description::BorrowedFormatItem;
use time::macros::format_description;

use crate::executor::Url;

use super::xml::{self, Element};

/// One NZB release from a Newznab indexer. Debug is hand-written: the
/// enclosure URL embeds the indexer key.
#[derive(Clone)]
pub struct UsenetRelease {
    /// Owning indexer id.
    pub indexer_id: String,
    /// Owning indexer name.
    pub indexer_name: String,
    /// Per-indexer guid (never the dedup key).
    pub guid: String,
    /// Release title.
    pub title: String,
    /// NZB enclosure URL (self-authenticating; never logged).
    pub nzb_url: String,
    /// Size bytes (`size` attr, enclosure `length` fallback).
    pub size_bytes: u64,
    /// Category ids.
    pub category_ids: Vec<i32>,
    /// Grab count bonus signal, never relied on.
    pub grabs: Option<i64>,
    /// File count bonus signal, never relied on.
    pub files: Option<i64>,
    /// Usenet post date as unix time (`usenetdate` attr, then `pubDate`).
    pub usenet_date: Option<f64>,
    /// Newznab `password` attr: positive = protected, 0/absent = none.
    /// Aggregators use negative for unknown: never rejected as protected.
    pub password: i32,
}

impl std::fmt::Debug for UsenetRelease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UsenetRelease")
            .field("indexer_id", &self.indexer_id)
            .field("indexer_name", &self.indexer_name)
            .field("guid", &self.guid)
            .field("title", &self.title)
            .field("nzb_url", &"<redacted>")
            .field("size_bytes", &self.size_bytes)
            .field("category_ids", &self.category_ids)
            .field("grabs", &self.grabs)
            .field("files", &self.files)
            .field("usenet_date", &self.usenet_date)
            .field("password", &self.password)
            .finish()
    }
}

/// One Newznab subcategory.
#[derive(Debug, Clone)]
pub struct NewznabSubcategory {
    /// Category id.
    pub id: i32,
    /// Display name.
    pub name: String,
}

/// One Newznab category with its subcategories.
#[derive(Debug, Clone)]
pub struct NewznabCategory {
    /// Category id.
    pub id: i32,
    /// Display name.
    pub name: String,
    /// Subcategories.
    pub subcats: Vec<NewznabSubcategory>,
}

/// Parsed `t=caps`. Drives the query strategy; permissive defaults so a
/// caps failure doesn't disable the indexer (Lidarr/Prowlarr precedent).
#[derive(Debug, Clone)]
pub struct NewznabCaps {
    /// Server title.
    pub server_title: Option<String>,
    /// Server version.
    pub server_version: Option<String>,
    /// Default page limit.
    pub limit_default: u32,
    /// Maximum page limit.
    pub limit_max: u32,
    /// Text search available.
    pub supports_text_search: bool,
    /// Advertised text-search params.
    pub text_search_params: Vec<String>,
    /// Structured audio search available.
    pub supports_audio_search: bool,
    /// Advertised audio-search params.
    pub audio_search_params: Vec<String>,
    /// Category tree.
    pub categories: Vec<NewznabCategory>,
}

impl Default for NewznabCaps {
    fn default() -> Self {
        NewznabCaps {
            server_title: None,
            server_version: None,
            limit_default: 100,
            limit_max: 100,
            supports_text_search: true,
            text_search_params: Vec::new(),
            supports_audio_search: false,
            audio_search_params: Vec::new(),
            categories: Vec::new(),
        }
    }
}

/// `<newznab:apilimits>`: the indexer's daily API and grab counters. Any
/// of them may be absent; an indexer that names no maximum has no cap
/// DroppedNeedle can hold it to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewznabApiLimits {
    /// API hits used.
    pub api_current: Option<i64>,
    /// API hit budget.
    pub api_max: Option<i64>,
    /// Grabs used.
    pub grab_current: Option<i64>,
    /// Grab budget.
    pub grab_max: Option<i64>,
    /// When the oldest counted API hit was made, as unix seconds.
    pub api_oldest: Option<i64>,
    /// When the oldest counted grab was made, as unix seconds.
    pub grab_oldest: Option<i64>,
}

/// Parse XML, hardening on failure (as Prowlarr's `XmlCleaner` does): strip
/// illegal control chars, then escape bare ampersands and unknown entities
/// and retry. The error text is the parser's, never the body's.
pub(crate) fn safe_parse(raw: &[u8]) -> Result<Element, String> {
    let text = String::from_utf8_lossy(raw);
    let cleaned = xml::strip_illegal(&text);
    if let Ok(root) = xml::parse(&cleaned) {
        return Ok(root);
    }
    let hardened = xml::escape_bare_amps(&cleaned);
    xml::parse(&hardened).map_err(|error| error.to_string())
}

/// What an `<error code= description=>` answer says. HTTP may still be
/// 200.
pub(crate) enum ErrorAnswer {
    /// Code 100-199, or a description naming the key: the key is refused.
    Key,
    /// "Request limit reached" and its kin.
    Limit,
    /// Anything else, such as 202 for a function the indexer lacks.
    Other {
        /// Newznab error code, 0 when absent.
        code: i32,
        /// The description, or `newznab error <code>`.
        message: String,
    },
}

/// The error a document carries, when its root is `<error>`.
pub(crate) fn error_answer(root: &Element) -> Option<ErrorAnswer> {
    if xml::local(&root.tag) != "error" {
        return None;
    }
    let code = root
        .attr("code")
        .and_then(|raw| raw.trim().parse::<i32>().ok())
        .unwrap_or(0);
    let description = root.attr("description").unwrap_or("").to_owned();
    let low = description.to_ascii_lowercase();
    if (100..=199).contains(&code) || low.contains("apikey") || low.contains("api key") {
        return Some(ErrorAnswer::Key);
    }
    if low.contains("limit reached") {
        return Some(ErrorAnswer::Limit);
    }
    Some(ErrorAnswer::Other {
        code,
        message: if description.is_empty() {
            format!("newznab error {code}")
        } else {
            description
        },
    })
}

/// Newznab's code for a release the indexer no longer has.
const NO_SUCH_ITEM: i32 = 300;

/// The most an error answer may weigh before it is no longer read as one.
const GONE_BODY_BYTES: usize = 16 * 1024;

/// Parse `body` as a Newznab `<error>` answer when small enough to be one.
fn parse_error_answer(body: &[u8]) -> Option<ErrorAnswer> {
    if body.len() > GONE_BODY_BYTES {
        return None;
    }
    error_answer(&safe_parse(body).ok()?)
}

/// Whether `body` is an indexer's `<error code="300">` answer: the release
/// is no longer there. Read as XML like every other `<error>`; a refused
/// key or a reached limit is not this, whatever code it carries.
#[must_use]
pub fn release_gone(body: &[u8]) -> bool {
    matches!(
        parse_error_answer(body),
        Some(ErrorAnswer::Other {
            code: NO_SUCH_ITEM,
            ..
        })
    )
}

/// Whether `body` is an indexer's `<error>` answer that says something
/// other than "no such item": a refused key, a limit, any other code. Under
/// a 404 or 410 such an answer is the indexer speaking about the request,
/// not about the release, so the release is not gone.
#[must_use]
pub fn other_error_answer(body: &[u8]) -> bool {
    match parse_error_answer(body) {
        None
        | Some(ErrorAnswer::Other {
            code: NO_SUCH_ITEM, ..
        }) => false,
        Some(_) => true,
    }
}

pub(crate) fn parse_caps(root: &Element) -> NewznabCaps {
    let server = root.child("server");
    let limits = root.child("limits");
    let searching = root.child("searching");
    let text_el = searching.and_then(|el| el.child("search"));
    // `<audio-search>` first, `<music-search>` fallback: Prowlarr-as-server
    // emits both, real indexers vary.
    let audio_el = searching.and_then(|el| {
        el.child("audio-search")
            .or_else(|| el.child("music-search"))
    });
    let mut categories = Vec::new();
    if let Some(cats_el) = root.child("categories") {
        for cat in cats_el.children_named("category") {
            let Some(id) = cat
                .attr("id")
                .and_then(|raw| raw.trim().parse::<i32>().ok())
            else {
                continue;
            };
            let subcats = cat
                .children_named("subcat")
                .filter_map(|sub| {
                    sub.attr("id")
                        .and_then(|raw| raw.trim().parse::<i32>().ok())
                        .map(|sid| NewznabSubcategory {
                            id: sid,
                            name: sub.attr("name").unwrap_or("").to_owned(),
                        })
                })
                .collect();
            categories.push(NewznabCategory {
                id,
                name: cat.attr("name").unwrap_or("").to_owned(),
                subcats,
            });
        }
    }
    NewznabCaps {
        server_title: server.and_then(|el| el.attr("title")).map(str::to_owned),
        server_version: server.and_then(|el| el.attr("version")).map(str::to_owned),
        limit_default: limits
            .and_then(|el| el.attr("default"))
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .unwrap_or(100),
        limit_max: limits
            .and_then(|el| el.attr("max"))
            .and_then(|raw| raw.trim().parse::<u32>().ok())
            .unwrap_or(100),
        supports_text_search: available(text_el),
        text_search_params: params_of(text_el),
        supports_audio_search: available(audio_el),
        audio_search_params: params_of(audio_el),
        categories,
    }
}

fn available(element: Option<&Element>) -> bool {
    element.is_some_and(|el| {
        el.attr("available")
            .unwrap_or("")
            .eq_ignore_ascii_case("yes")
    })
}

fn params_of(element: Option<&Element>) -> Vec<String> {
    element
        .and_then(|el| el.attr("supportedParams"))
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The releases of a search feed. `request_url` is what relative
/// enclosure URLs are read against.
pub(crate) fn parse_items(
    root: &Element,
    indexer_id: &str,
    indexer_name: &str,
    request_url: &Url,
) -> Vec<UsenetRelease> {
    let mut releases = Vec::new();
    for item in root.descendants("item") {
        match parse_item(item, indexer_id, indexer_name, request_url) {
            Ok(Some(release)) => releases.push(release),
            Ok(None) => {}
            Err(ItemFault::Torznab) => {
                // Torrent/magnet enclosures: a Torznab indexer added as
                // Generic Newznab. Bail the whole feed.
                tracing::warn!(
                    indexer = indexer_name,
                    "newznab indexer returned torrent enclosures; is a Torznab indexer added as Generic Newznab?"
                );
                return Vec::new();
            }
        }
    }
    releases
}

/// Why a feed item stops the parse: only a Torznab enclosure does; a bad
/// item is skipped as `Ok(None)` so it cannot sink the feed.
enum ItemFault {
    Torznab,
}

fn parse_item(
    item: &Element,
    indexer_id: &str,
    indexer_name: &str,
    request_url: &Url,
) -> Result<Option<UsenetRelease>, ItemFault> {
    let mut nzb_url: Option<String> = None;
    let mut enclosure_size: u64 = 0;
    for enclosure in item.children_named("enclosure") {
        let kind = enclosure.attr("type").unwrap_or("").to_ascii_lowercase();
        let url = enclosure.attr("url").unwrap_or("").to_owned();
        if kind.contains("torrent") || url.starts_with("magnet:") {
            return Err(ItemFault::Torznab);
        }
        // The NZB enclosure is MIME-enforced; a no-type enclosure is accepted.
        if kind.contains("x-nzb") || kind.is_empty() {
            nzb_url = Some(url);
            enclosure_size = enclosure
                .attr("length")
                .and_then(|raw| raw.trim().parse::<u64>().ok())
                .unwrap_or(0);
            if kind.contains("x-nzb") {
                break;
            }
        }
    }
    // Not an NZB item, or an enclosure that is no address; `<link>` is
    // intentionally ignored.
    let Some(nzb_url) = nzb_url.and_then(|url| enclosure_address(request_url, &url)) else {
        return Ok(None);
    };
    let attrs = attr_map(item);
    let size = first_of(attrs.get("size"))
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(enclosure_size);
    let category_ids: Vec<i32> = attrs
        .get("category")
        .map(|values| {
            values
                .iter()
                .filter_map(|raw| raw.trim().parse::<i32>().ok())
                .collect()
        })
        .unwrap_or_default();
    let date_text = first_of(attrs.get("usenetdate"))
        .map(str::to_owned)
        .or_else(|| item.child_text("pubDate").map(str::to_owned));
    let usenet_date = date_text.as_deref().and_then(parse_rfc2822_date);
    let title = item
        .child_text("title")
        .unwrap_or("Unknown")
        .trim()
        .to_owned();
    Ok(Some(UsenetRelease {
        indexer_id: indexer_id.to_owned(),
        indexer_name: indexer_name.to_owned(),
        guid: item.child_text("guid").unwrap_or("").to_owned(),
        title,
        nzb_url,
        size_bytes: size,
        category_ids,
        grabs: first_of(attrs.get("grabs")).and_then(|raw| raw.trim().parse::<i64>().ok()),
        files: first_of(attrs.get("files")).and_then(|raw| raw.trim().parse::<i64>().ok()),
        usenet_date,
        password: first_of(attrs.get("password"))
            .and_then(|raw| raw.trim().parse::<i32>().ok())
            .unwrap_or(0),
    }))
}

/// An enclosure as an http or https address. An absolute one is kept as
/// the indexer wrote it (some put the query after `.nzb&` with no `?`);
/// a relative one is read against the request.
fn enclosure_address(request_url: &Url, raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let absolute = Url::parse(raw).is_ok();
    let parsed = request_url.join(raw).ok()?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    Some(if absolute {
        raw.to_owned()
    } else {
        parsed.to_string()
    })
}

/// `{name.lower(): [values]}` from the item's `<newznab:attr>` elements
/// (`category` repeats). Attr-name match is case-insensitive.
fn attr_map(item: &Element) -> HashMap<String, Vec<String>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    for attr in item.children_named("attr") {
        let name = attr.attr("name").unwrap_or("").to_ascii_lowercase();
        if let (false, Some(value)) = (name.is_empty(), attr.attr("value")) {
            out.entry(name).or_default().push(value.to_owned());
        }
    }
    out
}

fn first_of(values: Option<&Vec<String>>) -> Option<&str> {
    values.and_then(|values| values.first().map(String::as_str))
}

/// The counters a caps or search answer carries, anywhere under its root.
pub(crate) fn parse_apilimits(root: &Element) -> Option<NewznabApiLimits> {
    let element = if xml::local(&root.tag) == "apilimits" {
        root
    } else {
        root.descendants("apilimits").into_iter().next()?
    };
    let number =
        |name: &str| attr_any_case(element, name).and_then(|raw| raw.trim().parse::<i64>().ok());
    let time = |name: &str| attr_any_case(element, name).and_then(rfc2822_seconds);
    Some(NewznabApiLimits {
        api_current: number("apiCurrent"),
        api_max: number("apiMax"),
        grab_current: number("grabCurrent"),
        grab_max: number("grabMax"),
        api_oldest: time("apiOldestTime"),
        grab_oldest: time("grabOldestTime"),
    })
}

fn attr_any_case<'a>(element: &'a Element, name: &str) -> Option<&'a str> {
    element
        .attrs
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// The date and clock of an RFC 2822 time, seconds optional.
const RFC2822_STAMP: &[BorrowedFormatItem<'_>] = format_description!(
    version = 2,
    "[day padding:none] [month repr:short case_sensitive:false] [year] \
     [hour padding:none]:[minute][optional [:[second]]]"
);

/// RFC 2822 (`pubDate`, `usenetdate`) to unix time, as the release
/// dates are kept.
#[must_use]
pub fn parse_rfc2822_date(value: &str) -> Option<f64> {
    rfc2822_seconds(value).map(|seconds| seconds as f64)
}

/// RFC 2822 to unix seconds; `None` on garbage. Goes easier than the RFC on
/// what indexers send: the weekday is not checked, months and zones take any
/// case, the hour may be one digit, and a missing zone means UTC. The zone is
/// read here because `time`'s RFC 2822 parser loses the sign of `-0030`.
fn rfc2822_seconds(value: &str) -> Option<i64> {
    let text = value.trim();
    let dated = text.split_once(',').map_or(text, |(_, rest)| rest);
    let words: Vec<&str> = dated.split_whitespace().collect();
    let (stamp, zone) = match words.split_last() {
        Some((last, rest)) if !last.contains(':') => (rest, *last),
        _ => (words.as_slice(), "GMT"),
    };
    let local = PrimitiveDateTime::parse(&stamp.join(" "), RFC2822_STAMP).ok()?;
    Some(local.assume_utc().unix_timestamp() - zone_offset_seconds(zone)?)
}

fn zone_offset_seconds(zone: &str) -> Option<i64> {
    if ["gmt", "ut", "utc", "z"]
        .iter()
        .any(|name| zone.eq_ignore_ascii_case(name))
    {
        return Some(0);
    }
    if zone.len() == 1 && zone.chars().all(|ch| ch.is_ascii_alphabetic()) {
        // Single military letter: Z already handled; A-I = +1..+9,
        // K-M = +10..+12, N-Y = -1..-12 (J/local is unknown).
        let letter = zone.to_ascii_uppercase().chars().next()?;
        if letter == 'J' {
            return None;
        }
        let position = i64::from(letter as u8 - b'A');
        return Some(if letter < 'J' {
            (position + 1) * 3_600
        } else if letter < 'N' {
            position * 3_600
        } else {
            -(position - 12) * 3_600
        });
    }
    if zone.len() == 5 && (zone.starts_with('+') || zone.starts_with('-')) {
        let hours: i64 = zone.get(1..3)?.parse().ok()?;
        let minutes: i64 = zone.get(3..5)?.parse().ok()?;
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        return Some(sign * (hours * 3_600 + minutes * 60));
    }
    None
}

/// Days from 1970-01-01 to a Gregorian date; `None` for a date that does
/// not exist. The Prowlarr ISO-8601 parser's date step.
#[must_use]
pub fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    let month = time::Month::try_from(u8::try_from(month).ok()?).ok()?;
    let date =
        time::Date::from_calendar_date(i32::try_from(year).ok()?, month, u8::try_from(day).ok()?)
            .ok()?;
    Some(
        date.midnight()
            .assume_utc()
            .unix_timestamp()
            .div_euclid(86_400),
    )
}

#[cfg(test)]
mod date_tests {
    use super::{days_from_civil, rfc2822_seconds};

    #[test]
    fn indexer_dates_read_as_they_are_sent() {
        const AT: i64 = 1_771_526_735; // 2026-02-19T18:45:35Z
        for (text, expected) in [
            ("Thu, 19 Feb 2026 18:45:35 +0000", Some(AT)),
            ("Mon, 19 Feb 2026 18:45:35 GMT", Some(AT)),
            ("19 feb 2026 18:45:35 UTC", Some(AT)),
            ("19 Feb 2026 18:45:35 utc", Some(AT)),
            ("19 Feb 2026 18:45:35", Some(AT)),
            ("19  Feb 2026 19:45:35 +0100", Some(AT)),
            ("19 Feb 2026 17:15:35 -0130", Some(AT)),
            ("19 Feb 2026 18:15:35 -0030", Some(AT)),
            ("19 Feb 2026 8:45:35 -1000", Some(AT)),
            ("19 Feb 2026 19:45:35 A", Some(AT)),
            ("19 Feb 2026 17:45:35 N", Some(AT)),
            ("19 Feb 2026 18:45 GMT", Some(AT - 35)),
            ("not a date", None),
            ("19 Feb 2026 18:45:35 J", None),
            ("", None),
        ] {
            assert_eq!(rfc2822_seconds(text), expected, "{text:?}");
        }
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        assert_eq!(days_from_civil(2026, 2, 19), Some(AT.div_euclid(86_400)));
        assert_eq!(days_from_civil(1969, 12, 31), Some(-1));
        assert_eq!(days_from_civil(2026, 2, 30), None);
    }
}
