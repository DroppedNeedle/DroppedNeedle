//! Hardened iterative RSS 2.0 and Atom 1.0 parser over `quick-xml`.
//!
//! Never fetches remote resources, ignores DTD declarations, expands only XML
//! predefined entities and numeric character references, enforces strict depth
//! (`32`) and node (`20_000`) budgets, strips all HTML tags from text fields,
//! validates links (`http`/`https`) and images (`https` only), and caps output
//! to 50 items.

use quick_xml::Reader;
use quick_xml::escape::{resolve_predefined_entity, unescape};
use quick_xml::events::{BytesStart, Event};
use reqwest::Url;
use time::OffsetDateTime;
use time::format_description::well_known::{Rfc2822, Rfc3339};

use super::models::CardFeedRssItem;

/// Deepest XML element nesting accepted.
pub const MAX_XML_DEPTH: usize = 32;
/// Maximum XML elements plus attributes accepted in one feed.
pub const MAX_XML_NODES: usize = 20_000;
/// Maximum RSS/Atom items returned per feed.
pub const MAX_FEED_ITEMS: usize = 50;
/// Maximum length of a plain-text title.
const MAX_TITLE_CHARS: usize = 240;
/// Maximum length of a plain-text summary.
const MAX_SUMMARY_CHARS: usize = 500;
/// Longest XML reference considered while escaping stray ampersands.
const REFERENCE_WINDOW: usize = 12;

/// Parsed, sanitized RSS 2.0 or Atom 1.0 feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRssFeed {
    pub feed_title: String,
    pub items: Vec<CardFeedRssItem>,
}

/// Safe parse error (never contains secrets or raw untrusted markup).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct RssParseError(pub String);

#[derive(Debug)]
enum Node {
    Text(String),
    Element(Element),
}

#[derive(Debug)]
struct Element {
    tag: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
}

impl Element {
    fn local_tag(&self) -> &str {
        local_name(&self.tag)
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| local_name(k).eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn child_elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|node| match node {
            Node::Element(el) => Some(el),
            Node::Text(_) => None,
        })
    }

    fn child(&self, name: &str) -> Option<&Element> {
        self.child_elements()
            .find(|child| child.local_tag().eq_ignore_ascii_case(name))
    }

    fn child_exact(&self, full: &str) -> Option<&Element> {
        self.child_elements()
            .find(|child| child.tag.eq_ignore_ascii_case(full))
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> {
        self.child_elements()
            .filter(move |child| child.local_tag().eq_ignore_ascii_case(name))
    }

    fn push_text(&mut self, text: &str) {
        if let Some(Node::Text(existing)) = self.children.last_mut() {
            existing.push_str(text);
        } else {
            self.children.push(Node::Text(text.to_owned()));
        }
    }

    fn push_char(&mut self, ch: char) {
        if let Some(Node::Text(existing)) = self.children.last_mut() {
            existing.push(ch);
        } else {
            let mut s = String::new();
            s.push(ch);
            self.children.push(Node::Text(s));
        }
    }

    /// Direct text of this element (concatenated, trimmed).
    fn direct_text(&self) -> String {
        let mut out = String::new();
        for node in &self.children {
            if let Node::Text(text) = node {
                out.push_str(text);
            }
        }
        out.trim().to_owned()
    }

    /// Concatenate all text in document order (including XHTML children in
    /// Atom `<summary type="xhtml">` or `<content type="xhtml">`), iteratively.
    fn collect_text(&self) -> String {
        let mut out = String::new();
        let mut stack: Vec<&Node> = self.children.iter().rev().collect();
        while let Some(node) = stack.pop() {
            match node {
                Node::Text(text) => out.push_str(text),
                Node::Element(el) => {
                    if !out.is_empty() && !out.ends_with(char::is_whitespace) {
                        out.push(' ');
                    }
                    for child in el.children.iter().rev() {
                        stack.push(child);
                    }
                }
            }
        }
        out
    }
}

fn local_name(tag: &str) -> &str {
    let tag = tag.rsplit('}').next().unwrap_or(tag);
    tag.rsplit(':').next().unwrap_or(tag)
}

/// Parse RSS 2.0 or Atom 1.0 XML bytes into plain-text sanitized JSON items.
pub fn parse_feed(bytes: &[u8]) -> Result<ParsedRssFeed, RssParseError> {
    let raw = std::str::from_utf8(bytes)
        .map_err(|_| RssParseError("Feed response is not valid UTF-8 XML.".to_owned()))?;
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err(RssParseError("Feed XML is empty.".to_owned()));
    }
    let cleaned = escape_bare_amps(&strip_illegal(trimmed));
    let root = parse_xml(&cleaned)?;

    match root.local_tag().to_ascii_lowercase().as_str() {
        "rss" => parse_rss(&root),
        "rdf" => parse_rdf(&root),
        "feed" => parse_atom(&root),
        _ => Err(RssParseError(
            "Feed XML is neither an RSS 2.0 nor an Atom 1.0 document.".to_owned(),
        )),
    }
}

fn strip_illegal(text: &str) -> String {
    text.chars()
        .filter(|ch| {
            let value = u32::from(*ch);
            !matches!(
                value,
                0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0x7F..=0x9F | 0xFFFE | 0xFFFF
            )
        })
        .collect()
}

fn escape_bare_amps(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<![CDATA[") {
        let end = rest[start..]
            .find("]]>")
            .map_or(rest.len(), |at| start + at + "]]>".len());
        escape_amps_into(&rest[..start], &mut out);
        out.push_str(&rest[start..end]);
        rest = &rest[end..];
    }
    escape_amps_into(rest, &mut out);
    out
}

fn escape_amps_into(text: &str, out: &mut String) {
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let resolves = rest
            .bytes()
            .take(REFERENCE_WINDOW)
            .position(|byte| byte == b';')
            .is_some_and(|end| unescape(&rest[..=end]).is_ok());
        out.push_str(if resolves { "&" } else { "&amp;" });
        rest = &rest[1..];
    }
    out.push_str(rest);
}

fn parse_xml(text: &str) -> Result<Element, RssParseError> {
    let mut reader = Reader::from_str(text);
    let mut open: Vec<Element> = Vec::new();
    let mut nodes = 0usize;

    loop {
        let event = reader
            .read_event()
            .map_err(|_| RssParseError("Feed XML is malformed.".to_owned()))?;
        let closed = match event {
            Event::Start(start) => {
                let element = element_from(&start, open.len(), &mut nodes)?;
                open.push(element);
                continue;
            }
            Event::Empty(start) => element_from(&start, open.len(), &mut nodes)?,
            Event::End(_) => open
                .pop()
                .ok_or_else(|| RssParseError("Feed XML has mismatched closing tags.".to_owned()))?,
            Event::Text(chunk) => {
                match open.last_mut() {
                    Some(element) => element.push_text(&chunk),
                    None if chunk.trim().is_empty() => {}
                    None => {
                        return Err(RssParseError(
                            "Feed XML contains unexpected text outside the root element."
                                .to_owned(),
                        ));
                    }
                }
                continue;
            }
            Event::CData(chunk) => {
                let element = open.last_mut().ok_or_else(|| {
                    RssParseError("Feed XML contains CDATA outside an element.".to_owned())
                })?;
                element.push_text(&chunk);
                continue;
            }
            Event::GeneralRef(reference) => {
                let element = open.last_mut().ok_or_else(|| {
                    RssParseError("Feed XML contains an entity outside an element.".to_owned())
                })?;
                match reference.resolve_char_ref() {
                    Ok(Some(ch)) => element.push_char(ch),
                    Ok(None) => match resolve_predefined_entity(&reference) {
                        Some(val) => element.push_text(val),
                        None => {
                            if let Some(html_ch) = resolve_common_html_entity(&reference) {
                                element.push_text(html_ch);
                            }
                        }
                    },
                    Err(_) => {
                        return Err(RssParseError(
                            "Feed XML contains an invalid character reference.".to_owned(),
                        ));
                    }
                }
                continue;
            }
            Event::Eof if open.is_empty() => {
                return Err(RssParseError("Feed XML has no root element.".to_owned()));
            }
            Event::Eof => {
                return Err(RssParseError(
                    "Feed XML ended with unclosed elements.".to_owned(),
                ));
            }
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => continue,
        };
        match open.last_mut() {
            Some(parent) => parent.children.push(Node::Element(closed)),
            None => return Ok(closed),
        }
    }
}

fn element_from(
    start: &BytesStart<'_>,
    depth: usize,
    nodes: &mut usize,
) -> Result<Element, RssParseError> {
    if depth >= MAX_XML_DEPTH {
        return Err(RssParseError(
            "Feed XML nesting exceeds the maximum depth.".to_owned(),
        ));
    }
    *nodes += 1;
    if *nodes > MAX_XML_NODES {
        return Err(RssParseError(
            "Feed XML exceeds the maximum element count.".to_owned(),
        ));
    }
    let mut attributes = start.attributes();
    attributes.with_checks(false);
    let mut attrs = Vec::new();
    for attribute in attributes {
        let attribute = attribute
            .map_err(|_| RssParseError("Feed XML contains a malformed attribute.".to_owned()))?;
        *nodes += 1;
        if *nodes > MAX_XML_NODES {
            return Err(RssParseError(
                "Feed XML exceeds the maximum node count.".to_owned(),
            ));
        }
        let value = unescape(&attribute.value)
            .map(|cow| cow.into_owned())
            .unwrap_or_else(|_| attribute.value.into_owned());
        attrs.push((attribute.key.0.to_owned(), value));
    }
    Ok(Element {
        tag: start.name().0.to_owned(),
        attrs,
        children: Vec::new(),
    })
}

fn parse_rss(root: &Element) -> Result<ParsedRssFeed, RssParseError> {
    let channel = root
        .child("channel")
        .ok_or_else(|| RssParseError("RSS feed is missing its <channel> element.".to_owned()))?;
    let feed_title = channel
        .child("title")
        .map(|el| sanitize_plain_text(&el.collect_text(), MAX_TITLE_CHARS))
        .unwrap_or_default();
    let items = channel
        .children_named("item")
        .take(MAX_FEED_ITEMS)
        .map(extract_rss_item)
        .collect();
    Ok(ParsedRssFeed { feed_title, items })
}

fn parse_rdf(root: &Element) -> Result<ParsedRssFeed, RssParseError> {
    let feed_title = root
        .child("channel")
        .and_then(|channel| channel.child("title"))
        .map(|el| sanitize_plain_text(&el.collect_text(), MAX_TITLE_CHARS))
        .unwrap_or_default();
    let items = root
        .children_named("item")
        .take(MAX_FEED_ITEMS)
        .map(extract_rss_item)
        .collect();
    Ok(ParsedRssFeed { feed_title, items })
}

fn extract_rss_item(item: &Element) -> CardFeedRssItem {
    let title = item
        .child("title")
        .map(|el| sanitize_plain_text(&el.collect_text(), MAX_TITLE_CHARS))
        .unwrap_or_default();
    let link = item
        .child("link")
        .and_then(|el| sanitize_http_link(&el.direct_text()))
        .or_else(|| {
            item.child("guid").and_then(|el| {
                let is_permalink = el.attr("isPermaLink").unwrap_or("true");
                if is_permalink.eq_ignore_ascii_case("false") {
                    None
                } else {
                    sanitize_http_link(&el.direct_text())
                }
            })
        });
    let published = item
        .child("pubDate")
        .or_else(|| item.child("date"))
        .and_then(|el| parse_feed_date(&el.direct_text()));
    let raw_summary = item
        .child("description")
        .or_else(|| item.child_exact("content:encoded"))
        .or_else(|| item.child("encoded"))
        .map(|el| el.collect_text())
        .unwrap_or_default();
    let summary = sanitize_plain_text(&raw_summary, MAX_SUMMARY_CHARS);
    let image = extract_item_image(item);
    CardFeedRssItem {
        title,
        link,
        published,
        summary,
        image,
    }
}

fn parse_atom(root: &Element) -> Result<ParsedRssFeed, RssParseError> {
    let feed_title = root
        .child("title")
        .map(|el| sanitize_plain_text(&el.collect_text(), MAX_TITLE_CHARS))
        .unwrap_or_default();
    let items = root
        .children_named("entry")
        .take(MAX_FEED_ITEMS)
        .map(extract_atom_entry)
        .collect();
    Ok(ParsedRssFeed { feed_title, items })
}

fn extract_atom_entry(entry: &Element) -> CardFeedRssItem {
    let title = entry
        .child("title")
        .map(|el| sanitize_plain_text(&el.collect_text(), MAX_TITLE_CHARS))
        .unwrap_or_default();
    let link = extract_atom_link(entry);
    let published = entry
        .child("published")
        .or_else(|| entry.child("updated"))
        .and_then(|el| parse_feed_date(&el.direct_text()));
    let raw_summary = entry
        .child("summary")
        .or_else(|| entry.child("content"))
        .map(|el| el.collect_text())
        .unwrap_or_default();
    let summary = sanitize_plain_text(&raw_summary, MAX_SUMMARY_CHARS);
    let image = extract_item_image(entry);
    CardFeedRssItem {
        title,
        link,
        published,
        summary,
        image,
    }
}

fn extract_atom_link(entry: &Element) -> Option<String> {
    let mut fallback: Option<String> = None;
    for link in entry.children_named("link") {
        let Some(href) = link.attr("href").and_then(sanitize_http_link) else {
            continue;
        };
        let rel = link.attr("rel").unwrap_or("alternate");
        if rel.eq_ignore_ascii_case("alternate") {
            return Some(href);
        }
        if fallback.is_none()
            && !rel.eq_ignore_ascii_case("enclosure")
            && !rel.eq_ignore_ascii_case("self")
        {
            fallback = Some(href);
        }
    }
    fallback
}

fn extract_item_image(el: &Element) -> Option<String> {
    for enc in el.children_named("enclosure") {
        let is_image = enc
            .attr("type")
            .is_some_and(|mime| mime.to_ascii_lowercase().starts_with("image/"));
        if is_image && let Some(url) = enc.attr("url").and_then(sanitize_https_image) {
            return Some(url);
        }
    }
    for child in el.child_elements() {
        let tag = child.tag.to_ascii_lowercase();
        let local = child.local_tag().to_ascii_lowercase();
        if (tag == "media:thumbnail" || local == "thumbnail")
            && let Some(url) = child.attr("url").and_then(sanitize_https_image)
        {
            return Some(url);
        }
        if tag == "media:content" {
            let looks_image = child
                .attr("medium")
                .is_some_and(|m| m.eq_ignore_ascii_case("image"))
                || child
                    .attr("type")
                    .is_some_and(|t| t.to_ascii_lowercase().starts_with("image/"));
            if looks_image && let Some(url) = child.attr("url").and_then(sanitize_https_image) {
                return Some(url);
            }
        }
        if tag == "itunes:image"
            && let Some(url) = child.attr("href").and_then(sanitize_https_image)
        {
            return Some(url);
        }
    }
    for link in el.children_named("link") {
        let is_enclosure = link
            .attr("rel")
            .is_some_and(|rel| rel.eq_ignore_ascii_case("enclosure"));
        let is_image = link
            .attr("type")
            .is_some_and(|mime| mime.to_ascii_lowercase().starts_with("image/"));
        if is_enclosure
            && is_image
            && let Some(url) = link.attr("href").and_then(sanitize_https_image)
        {
            return Some(url);
        }
    }
    None
}

fn sanitize_http_link(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str().is_none_or(str::is_empty)
    {
        return None;
    }
    Some(parsed.to_string())
}

fn sanitize_https_image(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.host_str().is_none_or(str::is_empty)
    {
        return None;
    }
    Some(parsed.to_string())
}

fn parse_feed_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = OffsetDateTime::parse(trimmed, &Rfc3339) {
        return dt.format(&Rfc3339).ok();
    }
    if let Ok(dt) = OffsetDateTime::parse(trimmed, &Rfc2822) {
        return dt.format(&Rfc3339).ok();
    }
    if let Some(prefix) = trimmed.strip_suffix(" UTC") {
        let normalized = format!("{prefix} +0000");
        if let Ok(dt) = OffsetDateTime::parse(&normalized, &Rfc2822) {
            return dt.format(&Rfc3339).ok();
        }
    }
    None
}

/// Maximum entity-decode / control-strip passes before reaching a fixed point.
const MAX_DECODE_PASSES: usize = 8;

/// Decode HTML entities and strip control and bidi/format override characters
/// to a fixed point (capped at 8 passes) BEFORE stripping HTML tags, so
/// interleaved control/bidi characters like `&lt;&#x202E;script&gt;` or
/// `<![CDATA[&lt;&#1;img src=x onerror=1&gt;]]>` cannot split `<` from the
/// tag name during stripping and re-glue afterward. `<` only starts a tag when
/// followed by an ASCII letter, `!`, `/`, or `?`, preserving text like
/// `"I <3 vinyl"`. Finally collapses whitespace and clamps to `max_chars`.
pub fn sanitize_plain_text(raw: &str, max_chars: usize) -> String {
    let mut current = raw.to_owned();
    for _ in 0..MAX_DECODE_PASSES {
        let cleaned = strip_control_and_bidi(&current);
        let next = decode_html_entities(&cleaned);
        if next == current {
            break;
        }
        current = next;
    }
    let clean_before_strip = strip_control_and_bidi(&current);
    let stripped = strip_html_tags(&clean_before_strip);
    let mut collapsed = String::with_capacity(stripped.len().min(max_chars));
    let mut prev_space = true;
    let mut count = 0usize;
    for ch in stripped.chars() {
        if ch.is_whitespace() {
            if !prev_space && count < max_chars {
                collapsed.push(' ');
                count += 1;
                prev_space = true;
            }
        } else {
            if count >= max_chars {
                break;
            }
            collapsed.push(ch);
            count += 1;
            prev_space = false;
        }
    }
    collapsed.trim().to_owned()
}

fn strip_control_and_bidi(input: &str) -> String {
    input
        .chars()
        .filter(|&ch| !(ch.is_control() && !ch.is_whitespace()) && !is_bidi_format(ch))
        .collect()
}

fn is_bidi_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn strip_html_tags(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        if bytes[i] != b'<' {
            let start = i;
            while i < len && bytes[i] != b'<' {
                i += 1;
            }
            out.push_str(&input[start..i]);
            continue;
        }
        // Only treat `<` as a tag start when followed by an ASCII letter, `!`,
        // `/`, or `?`, so plain text like `"I <3 vinyl"` or `"x < 5"` stays intact.
        let starts_tag = bytes
            .get(i + 1)
            .is_some_and(|b| b.is_ascii_alphabetic() || matches!(b, b'!' | b'/' | b'?'));
        if !starts_tag {
            out.push('<');
            i += 1;
            continue;
        }
        if input[i..].starts_with("<!--") {
            match input[i + 4..].find("-->") {
                Some(end) => i = i + 4 + end + 3,
                None => break,
            }
            out.push(' ');
            continue;
        }
        if let Some(skip_tag) = hidden_block_tag(&input[i..]) {
            if let Some(gt) = input[i..].find('>') {
                let after_open = i + gt + 1;
                let close_needle = format!("</{skip_tag}");
                if let Some(close_at) =
                    find_ascii_case_insensitive(&input[after_open..], &close_needle)
                {
                    let close_start = after_open + close_at;
                    i = match input[close_start..].find('>') {
                        Some(end) => close_start + end + 1,
                        None => len,
                    };
                } else {
                    break;
                }
                out.push(' ');
                continue;
            }
            break;
        }
        let mut j = i + 1;
        let mut quote: Option<u8> = None;
        while j < len {
            let b = bytes[j];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
            } else if b == b'"' || b == b'\'' {
                quote = Some(b);
            } else if b == b'>' {
                j += 1;
                break;
            }
            j += 1;
        }
        if j >= len && (j == i + 1 || bytes[j - 1] != b'>') {
            break;
        }
        out.push(' ');
        i = j;
    }
    out
}

fn hidden_block_tag(slice: &str) -> Option<&'static str> {
    for tag in ["script", "style", "iframe"] {
        let rest = slice.strip_prefix('<')?;
        if rest.len() >= tag.len() && rest[..tag.len()].eq_ignore_ascii_case(tag) {
            let next = rest.as_bytes().get(tag.len()).copied();
            if matches!(
                next,
                None | Some(b'>' | b'/' | b' ' | b'\t' | b'\n' | b'\r')
            ) {
                return Some(tag);
            }
        }
    }
    None
}

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let decoded = rest
            .bytes()
            .take(REFERENCE_WINDOW)
            .position(|b| b == b';')
            .and_then(|semi| {
                let entity = &rest[1..semi];
                resolve_entity(entity).map(|val| (semi, val))
            });
        if let Some((semi, val)) = decoded {
            out.push_str(&val);
            rest = &rest[semi + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

fn resolve_entity(entity: &str) -> Option<String> {
    if let Some(hex) = entity
        .strip_prefix("#x")
        .or_else(|| entity.strip_prefix("#X"))
    {
        let code = u32::from_str_radix(hex, 16).ok()?;
        let ch = char::from_u32(code)?;
        return Some(ch.to_string());
    }
    if let Some(dec) = entity.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        let ch = char::from_u32(code)?;
        return Some(ch.to_string());
    }
    resolve_predefined_entity(entity)
        .or_else(|| resolve_common_html_entity(entity))
        .map(str::to_owned)
}

fn resolve_common_html_entity(entity: &str) -> Option<&'static str> {
    match entity {
        "nbsp" => Some(" "),
        "ndash" => Some("-"),
        "mdash" => Some("-"),
        "hellip" => Some("..."),
        "lsquo" | "rsquo" => Some("'"),
        "ldquo" | "rdquo" => Some("\""),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rss_strips_scripts_and_enforces_url_schemes() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/">
          <channel>
            <title><b>Vinyl</b> &amp; News</title>
            <item>
              <title>First &lt;script&gt;alert(1)&lt;/script&gt; Pressing</title>
              <link>https://example.com/posts/1</link>
              <pubDate>Tue, 15 Nov 2024 12:00:00 GMT</pubDate>
              <description><![CDATA[<p>Hello <b>world</b><script>evil()</script><iframe src="https://bad.test">nope</iframe>!</p>]]></description>
              <enclosure url="https://cdn.example.com/cover.jpg" type="image/jpeg" />
            </item>
            <item>
              <title>Bad links dropped</title>
              <link>javascript:alert(1)</link>
              <description>Plain &nbsp; summary</description>
              <enclosure url="http://insecure.example.com/cover.jpg" type="image/jpeg" />
            </item>
          </channel>
        </rss>"#;

        let feed = parse_feed(xml).unwrap();
        assert_eq!(feed.feed_title, "Vinyl & News");
        assert_eq!(feed.items.len(), 2);

        assert_eq!(feed.items[0].title, "First Pressing");
        assert_eq!(
            feed.items[0].link.as_deref(),
            Some("https://example.com/posts/1")
        );
        assert_eq!(
            feed.items[0].published.as_deref(),
            Some("2024-11-15T12:00:00Z")
        );
        assert_eq!(feed.items[0].summary, "Hello world !");
        assert!(!feed.items[0].summary.contains("evil"));
        assert!(!feed.items[0].summary.contains("iframe"));
        assert_eq!(
            feed.items[0].image.as_deref(),
            Some("https://cdn.example.com/cover.jpg")
        );

        assert_eq!(feed.items[1].link, None);
        assert_eq!(feed.items[1].image, None);
        assert_eq!(feed.items[1].summary, "Plain summary");
    }

    #[test]
    fn parses_atom_and_caps_at_50_items() {
        let mut entries = String::new();
        for i in 0..60 {
            entries.push_str(&format!(
                "<entry><title>Item {i}</title><link rel=\"alternate\" href=\"https://atom.example/{i}\"/><updated>2025-01-02T03:04:05Z</updated><summary>Summary &lt;b&gt;{i}&lt;/b&gt;</summary><link rel=\"enclosure\" type=\"image/png\" href=\"https://atom.example/{i}.png\"/></entry>"
            ));
        }
        let xml = format!(
            "<?xml version=\"1.0\"?><feed xmlns=\"http://www.w3.org/2005/Atom\"><title>Atom Feed</title>{entries}</feed>"
        );
        let feed = parse_feed(xml.as_bytes()).unwrap();
        assert_eq!(feed.feed_title, "Atom Feed");
        assert_eq!(feed.items.len(), MAX_FEED_ITEMS);
        assert_eq!(feed.items[0].title, "Item 0");
        assert_eq!(
            feed.items[0].link.as_deref(),
            Some("https://atom.example/0")
        );
        assert_eq!(
            feed.items[0].published.as_deref(),
            Some("2025-01-02T03:04:05Z")
        );
        assert_eq!(feed.items[0].summary, "Summary 0");
        assert_eq!(
            feed.items[0].image.as_deref(),
            Some("https://atom.example/0.png")
        );
    }

    #[test]
    fn rejects_excessive_nesting_depth() {
        let open: String = (0..40).map(|_| "<a>").collect();
        let close: String = (0..40).map(|_| "</a>").collect();
        let xml = format!("<rss><channel>{open}x{close}</channel></rss>");
        assert!(parse_feed(xml.as_bytes()).is_err());
    }

    #[test]
    fn strips_double_encoded_and_cdata_entity_tags_while_preserving_plain_lt_and_dropping_bidi() {
        let xml = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<rss version="2.0"><channel><title>I &lt;3 vinyl</title>"#,
                r#"<item>"#,
                r#"<title>Clean &amp;lt;script&amp;gt;evil()&amp;lt;/script&amp;gt; Title</title>"#,
                r#"<description><![CDATA[Before &lt;img src=x onerror=1&gt; After {}bidi{}]]></description>"#,
                r#"</item>"#,
                r#"<item>"#,
                r#"<title>I &lt;&#x202E;script&gt;x</title>"#,
                r#"<description><![CDATA[Safe &lt;&#1;img src=x onerror=1&gt; end]]></description>"#,
                r#"</item></channel></rss>"#
            ),
            '\u{202E}', '\u{2066}'
        );

        let feed = parse_feed(xml.as_bytes()).unwrap();
        assert_eq!(feed.feed_title, "I <3 vinyl");
        assert_eq!(feed.items.len(), 2);
        assert_eq!(feed.items[0].title, "Clean Title");
        assert!(!feed.items[0].title.contains("evil"));
        assert!(!contains_tag_like_lt(&feed.items[0].title));

        assert_eq!(feed.items[0].summary, "Before After bidi");
        assert!(!contains_tag_like_lt(&feed.items[0].summary));
        assert!(!feed.items[0].summary.contains('\u{202E}'));
        assert!(!feed.items[0].summary.contains('\u{2066}'));

        // Control and bidi overrides decoded from entities must be stripped
        // BEFORE HTML tag stripping so they can never re-glue `<` onto a tag.
        assert_eq!(feed.items[1].title, "I");
        assert!(!contains_tag_like_lt(&feed.items[1].title));
        assert_eq!(feed.items[1].summary, "Safe end");
        assert!(!contains_tag_like_lt(&feed.items[1].summary));
    }

    fn contains_tag_like_lt(s: &str) -> bool {
        let bytes = s.as_bytes();
        bytes.windows(2).any(|w| {
            w[0] == b'<' && (w[1].is_ascii_alphabetic() || matches!(w[1], b'!' | b'/' | b'?'))
        })
    }
}
