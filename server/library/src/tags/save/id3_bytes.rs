//! ID3 byte inventory: version, frame ids, text truth, raw payloads, and
//! the frame codecs the writer builds its own frames with.

use super::Refusal;
use super::id3_upgrade::V24_ONLY_IDS;
use crate::tags::fields::{INVOLVED_ROLES, Role};

/// What the byte walker saw. Public so the mixed-v2.3 detector stays
/// unit-testable on synthetic headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Id3ByteReport {
    pub version_major: u8,
    pub version_minor: u8,
    pub frame_ids: Vec<String>,
    pub unsynchronised: bool,
    pub extended_header: bool,
    /// The tag could not be walked to the end (v2.2, truncation, garbage).
    pub truncated: bool,
}

/// Walk the ID3v2 tag at the start of `data`. `None` when no tag is there.
#[must_use]
pub fn inspect_id3_bytes(data: &[u8]) -> Option<Id3ByteReport> {
    if data.len() < 10 || &data[..3] != b"ID3" {
        return None;
    }
    match parse_id3_deep(data) {
        Ok(Some(tag)) => Some(Id3ByteReport {
            version_major: tag.major,
            version_minor: tag.minor,
            frame_ids: tag.frames.iter().map(|frame| frame.id.clone()).collect(),
            unsynchronised: tag.unsynchronised,
            extended_header: false,
            truncated: false,
        }),
        Ok(None) => None,
        Err(_) => Some(Id3ByteReport {
            version_major: data[3],
            version_minor: data[4],
            frame_ids: Vec::new(),
            unsynchronised: data[5] & 0x80 != 0,
            extended_header: data[5] & 0x40 != 0,
            truncated: true,
        }),
    }
}

/// The mixed-v2.3 detector: v2.4-only frame ids inside a v2.3 tag.
#[must_use]
pub fn mixed_v23_detail(report: &Id3ByteReport) -> Option<String> {
    if report.version_major != 3 {
        return None;
    }
    let mixed: Vec<&str> = report
        .frame_ids
        .iter()
        .filter(|id| V24_ONLY_IDS.contains(&id.as_str()))
        .map(String::as_str)
        .collect();
    if mixed.is_empty() {
        None
    } else {
        Some(format!(
            "v2.4-only frames in v2.3 tag: {}",
            mixed.join(", ")
        ))
    }
}

pub(super) fn syncsafe_u32(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0u32, |acc, byte| (acc << 7) | u32::from(byte & 0x7F))
}

/// One frame's truth: raw payload bytes plus decoded text when the frame
/// is a text kind this wrapper rebuilds, and its status flags.
#[derive(Clone)]
pub(super) struct Id3FrameTruth {
    pub(super) id: String,
    pub(super) payload: Vec<u8>,
    pub(super) text: Option<Id3TextTruth>,
    pub(super) status: FrameStatus,
}

/// A frame's status flags: how a tagger should treat the frame, not how
/// its payload is stored. The same three in ID3v2.3 and v2.4, one bit
/// apart. A frame written back unchanged keeps them; an edited one goes
/// out with none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct FrameStatus {
    pub(super) tag_alter_preservation: bool,
    pub(super) file_alter_preservation: bool,
    pub(super) read_only: bool,
}

impl FrameStatus {
    /// The status bits of a frame's first flag byte (`%0abc0000` in
    /// v2.4, `%abc00000` in v2.3).
    fn mask(major: u8) -> u8 {
        if major == 4 { 0x70 } else { 0xE0 }
    }

    fn parse(major: u8, byte: u8) -> Self {
        let byte = if major == 4 { byte << 1 } else { byte };
        Self {
            tag_alter_preservation: byte & 0x80 != 0,
            file_alter_preservation: byte & 0x40 != 0,
            read_only: byte & 0x20 != 0,
        }
    }

    /// The flags lofty writes these as, in either version.
    pub(super) fn lofty(self) -> lofty::id3::v2::FrameFlags {
        lofty::id3::v2::FrameFlags {
            tag_alter_preservation: self.tag_alter_preservation,
            file_alter_preservation: self.file_alter_preservation,
            read_only: self.read_only,
            ..lofty::id3::v2::FrameFlags::default()
        }
    }
}

#[derive(Clone)]
pub(super) struct Id3TextTruth {
    /// Description for `TXXX`, `None` for plain text frames.
    pub(super) desc: Option<String>,
    pub(super) values: Vec<String>,
}

#[derive(Clone)]
pub(super) struct DeepId3 {
    pub(super) major: u8,
    pub(super) minor: u8,
    pub(super) frames: Vec<Id3FrameTruth>,
    /// Text/`TXXX` frame keys that appeared multiple times with conflicting
    /// decoded values or differing frame status flags; a case-colliding
    /// `TXXX` description conflicts only when its values or status differ
    /// (allowed only when the key itself is replaced by an edit). Exact frame
    /// spellings are kept here for readable refusal messages.
    pub(super) conflicting_text_keys: std::collections::HashSet<String>,
    /// The tag, or one of its frames, was unsynchronised. The frames above
    /// hold the restored bytes; a save writes them without it.
    pub(super) unsynchronised: bool,
}

impl DeepId3 {
    /// Whether `key` (or a case-variant `TXXX` spelling of it) appeared with
    /// conflicting values or frame status flags.
    pub(super) fn is_conflicting_key(&self, key: &str) -> bool {
        self.conflicting_text_keys
            .iter()
            .any(|held| super::id3::same_key(held, key))
    }
}

/// Normalized dedup/conflict key for a text/`TXXX` frame: `TXXX` descriptions
/// fold to ASCII lower case so case variants share one key; plain text frames
/// keep their id.
pub(super) fn norm_text_key(frame: &Id3FrameTruth) -> String {
    match frame.text.as_ref().and_then(|text| text.desc.as_deref()) {
        Some(desc) => format!("TXXX:{}", desc.to_ascii_lowercase()),
        None => frame.id.clone(),
    }
}

/// Key-value list ids, which are not text despite the `T` prefix.
pub(super) fn is_key_value_id(id: &str) -> bool {
    matches!(id, "TIPL" | "TMCL")
}

/// Text frames: the `T` family minus the key-value lists, plus iTunes'
/// movement frames (`MVNM`, `MVIN`).
fn is_text_id(id: &str) -> bool {
    (id.starts_with('T') && !is_key_value_id(id)) || matches!(id, "MVNM" | "MVIN")
}

/// Where the ID3v2 tag at the start of `data` ends, its footer included
/// (lofty honours the footer flag on v2.3 and v2.4 alike; ID3v2.2 has no
/// footer and uses bit 4 of flags for other purposes); 0 when no tag is there.
pub(super) fn id3v2_end(data: &[u8]) -> Result<usize, Refusal> {
    if data.len() < 10 || &data[..3] != b"ID3" {
        return Ok(0);
    }
    let end = frames_end(data)?;
    if data[3] < 3 || data[5] & 0x10 == 0 {
        return Ok(end);
    }
    if data.len() < end + 10 || &data[end..end + 3] != b"3DI" {
        return Err(Refusal::NoByteInventory {
            detail: "tag footer missing".to_owned(),
        });
    }
    Ok(end + 10)
}

/// Where the frames of the ID3v2 tag at the start of `data` end, from
/// its header's size.
fn frames_end(data: &[u8]) -> Result<usize, Refusal> {
    let end = 10usize.saturating_add(syncsafe_u32(&data[6..10]) as usize);
    if end > data.len() {
        return Err(Refusal::NoByteInventory {
            detail: "tag overruns the file".to_owned(),
        });
    }
    Ok(end)
}

pub(super) fn parse_id3_deep(data: &[u8]) -> Result<Option<DeepId3>, Refusal> {
    if data.len() < 10 || &data[..3] != b"ID3" {
        return Ok(None);
    }
    let major = data[3];
    let minor = data[4];
    let flags = data[5];
    let no_inventory = |detail: String| Refusal::NoByteInventory { detail };
    if major == 2 || major > 4 {
        return Err(no_inventory(format!(
            "ID3v2.{major} upgrades on read and would not round-trip"
        )));
    }
    if flags & 0x40 != 0 {
        return Err(no_inventory(
            "extended header cannot be inventoried".to_owned(),
        ));
    }
    let tag_end = frames_end(data)?;
    // Unsynchronisation only escapes bytes that look like an MPEG sync
    // inside the tag, so the frames are read with it undone, as lofty
    // does, and a save writes them without it. ID3v2.3 applies it to the
    // whole tag after the header, frame headers included; ID3v2.4 to each
    // frame's data, and its header flag says every frame has it.
    let unsynchronised_tag = flags & 0x80 != 0;
    let body: std::borrow::Cow<'_, [u8]> = if unsynchronised_tag && major == 3 {
        resynchronise(&data[10..tag_end])
    } else {
        std::borrow::Cow::Borrowed(&data[10..tag_end])
    };
    let body: &[u8] = &body;
    let mut unsynchronised = unsynchronised_tag;
    let mut frames = Vec::new();
    let mut offset = 0usize;
    while offset + 10 <= body.len() {
        if body[offset] == 0 {
            break; // Padding.
        }
        let id = &body[offset..offset + 4];
        if !id.iter().all(|byte| byte.is_ascii_alphanumeric()) {
            break; // Padding or garbage; stop rather than guess.
        }
        let frame_size = if major == 4 {
            syncsafe_u32(&body[offset + 4..offset + 8]) as usize
        } else {
            u32::from_be_bytes([
                body[offset + 4],
                body[offset + 5],
                body[offset + 6],
                body[offset + 7],
            ]) as usize
        };
        // The first flag byte holds the status flags, which the save keeps.
        // A reserved bit there, or a bit of the second byte (a format
        // flag) other than ID3v2.4's unsynchronisation and data length
        // indicator, means the frame would not be rebuilt faithfully
        // (grouping, compression, encryption, or a reserved bit); refuse
        // rather than clear or misread bits.
        let flag0 = body[offset + 8];
        let flag1 = body[offset + 9];
        if flag0 & !FrameStatus::mask(major) != 0 {
            return Err(no_inventory(format!(
                "frame {} sets a reserved status bit this wrapper cannot preserve",
                String::from_utf8_lossy(id)
            )));
        }
        let readable = if major == 4 {
            FRAME_UNSYNCHRONISED | FRAME_DATA_LENGTH
        } else {
            0
        };
        if flag1 & !readable != 0 {
            return Err(no_inventory(format!(
                "frame {} carries format or reserved flags this wrapper cannot preserve",
                String::from_utf8_lossy(id)
            )));
        }
        let status = FrameStatus::parse(major, flag0);
        let payload_end = offset.saturating_add(10).saturating_add(frame_size);
        if payload_end > body.len() {
            return Err(no_inventory("tag bytes end mid-frame".to_owned()));
        }
        let id = String::from_utf8_lossy(id).into_owned();
        let mut frame_data = &body[offset + 10..payload_end];
        // The data length indicator comes first and is the length of the
        // data once unsynchronisation is undone.
        let data_length = if flag1 & FRAME_DATA_LENGTH != 0 {
            let Some((length, rest)) = frame_data.split_first_chunk::<4>() else {
                return Err(no_inventory(format!(
                    "frame {id} ends inside its data length indicator"
                )));
            };
            if length.iter().any(|&byte| byte >= 0x80) {
                return Err(no_inventory(format!(
                    "frame {id} has a non-synchsafe data length indicator"
                )));
            }
            frame_data = rest;
            if frame_data.is_empty() {
                return Err(no_inventory(format!(
                    "frame {id} has no data after its data length indicator"
                )));
            }
            Some(syncsafe_u32(length) as usize)
        } else {
            None
        };
        let payload = if major == 4 && (unsynchronised_tag || flag1 & FRAME_UNSYNCHRONISED != 0) {
            unsynchronised = true;
            resynchronise(frame_data).into_owned()
        } else {
            frame_data.to_vec()
        };
        if data_length.is_some_and(|length| length != payload.len()) {
            return Err(no_inventory(format!(
                "frame {id} data length indicator does not match its data"
            )));
        }
        let text = if id == "TXXX" {
            Some(decode_txxx(&payload).map_err(no_inventory)?)
        } else if is_text_id(&id) {
            Some(Id3TextTruth {
                desc: None,
                values: decode_id3_strings(&payload).map_err(no_inventory)?,
            })
        } else {
            None
        };
        frames.push(Id3FrameTruth {
            id,
            payload,
            text,
            status,
        });
        offset = payload_end;
    }
    if unsynchronised && body[offset..].iter().any(|&byte| byte != 0) {
        return Err(no_inventory(
            "unsynchronised tag has trailing non-padding bytes".to_owned(),
        ));
    }
    // A sized tag that yields zero frames is corrupt, not empty (an
    // emptied tag is all padding); refuse rather than verify against air.
    if frames.is_empty() && !body.iter().all(|byte| *byte == 0) {
        return Err(no_inventory(
            "tag has size but no parseable frames".to_owned(),
        ));
    }
    // Classify duplicate text ids and TXXX descriptions (matching TXXX
    // descriptions ASCII-case-insensitively, matching lofty and `id3_edit`):
    // duplicates with equal values and frame status can be deduplicated
    // losslessly before upgrade/verify, while conflicting duplicates are
    // allowed only when the key itself is replaced by an edit and refused
    // otherwise. A case-colliding TXXX description conflicts only when its
    // values or status differ.
    let mut seen_text: std::collections::HashMap<String, (String, Vec<String>, FrameStatus)> =
        std::collections::HashMap::new();
    let mut conflicting_text_keys = std::collections::HashSet::new();
    for frame in &frames {
        if let Some(text) = &frame.text {
            let exact_key = match &text.desc {
                Some(desc) => format!("TXXX:{desc}"),
                None => frame.id.clone(),
            };
            let norm_key = norm_text_key(frame);
            match seen_text.get(&norm_key) {
                None => {
                    seen_text.insert(norm_key, (exact_key, text.values.clone(), frame.status));
                }
                Some((_, prev_values, prev_status))
                    if prev_values == &text.values && prev_status == &frame.status => {}
                Some((prev_exact, _, _)) => {
                    conflicting_text_keys.insert(prev_exact.clone());
                    conflicting_text_keys.insert(exact_key);
                }
            }
        }
    }
    Ok(Some(DeepId3 {
        major,
        minor,
        frames,
        conflicting_text_keys,
        unsynchronised,
    }))
}

/// ID3v2.4 frame format flags (the second flag byte) the parser reads
/// through.
const FRAME_UNSYNCHRONISED: u8 = 0x02;
const FRAME_DATA_LENGTH: u8 = 0x01;

/// `bytes` with unsynchronisation undone: each `0xFF 0x00` back to `0xFF`.
fn resynchronise(bytes: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if !bytes.windows(2).any(|pair| pair == [0xFF, 0x00]) {
        return std::borrow::Cow::Borrowed(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut after_ff = false;
    for &byte in bytes {
        if !(after_ff && byte == 0) {
            out.push(byte);
        }
        after_ff = byte == 0xFF;
    }
    std::borrow::Cow::Owned(out)
}

/// Decode a text-frame payload: encoding byte plus NUL-separated strings.
fn decode_id3_strings(payload: &[u8]) -> Result<Vec<String>, String> {
    let Some((encoding, body)) = payload.split_first() else {
        return Ok(Vec::new());
    };
    let parts: Vec<&[u8]> = match encoding {
        0 | 3 => body.split(|byte| *byte == 0).collect(),
        1 | 2 => split_utf16_units(body),
        _ => return Err(format!("unknown text encoding {encoding}")),
    };
    let mut values = Vec::new();
    let mut swap = false;
    for part in parts {
        // A trailing terminator yields a trailing empty part; drop those,
        // keep interior empties (they are real values).
        values.push(decode_id3_part_after(*encoding, part, &mut swap)?);
    }
    while values.last().is_some_and(String::is_empty) {
        values.pop();
    }
    Ok(values)
}

fn decode_txxx(payload: &[u8]) -> Result<Id3TextTruth, String> {
    let mut values = decode_id3_strings(payload)?;
    if values.is_empty() {
        return Ok(Id3TextTruth {
            desc: Some(String::new()),
            values: Vec::new(),
        });
    }
    let desc = values.remove(0);
    Ok(Id3TextTruth {
        desc: Some(desc),
        values,
    })
}

/// Split UTF-16 payloads on aligned double-NUL terminators.
fn split_utf16_units(body: &[u8]) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut index = 0;
    while index + 1 < body.len() {
        if body[index] == 0 && body[index + 1] == 0 {
            parts.push(&body[start..index]);
            index += 2;
            start = index;
        } else {
            index += 2;
        }
    }
    parts.push(&body[start..]);
    parts
}

/// The text of a `USLT` frame.
pub(super) fn decode_uslt(payload: &[u8]) -> Result<String, String> {
    decode_lang_text(payload).map(|(_, _, text)| text)
}

/// A `USLT` or `COMM` payload: encoding, three-byte language, a
/// terminated description, then the text.
pub(super) fn decode_lang_text(payload: &[u8]) -> Result<([u8; 3], String, String), String> {
    let (&encoding, rest) = payload
        .split_first()
        .ok_or_else(|| "empty frame".to_owned())?;
    let language: [u8; 3] = rest
        .get(..3)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| "short frame".to_owned())?;
    let body = &rest[3..];
    let (desc_end, text_start) = if matches!(encoding, 1 | 2) {
        body.as_chunks::<2>()
            .0
            .iter()
            .position(|pair| *pair == [0, 0])
            .map(|index| (index * 2, index * 2 + 2))
    } else {
        body.iter()
            .position(|byte| *byte == 0)
            .map(|index| (index, index + 1))
    }
    .ok_or_else(|| "description not terminated".to_owned())?;
    let mut swap = false;
    let description = decode_id3_part_after(encoding, &body[..desc_end], &mut swap)?;
    let text = decode_id3_part_after(encoding, &body[text_start..], &mut swap)?;
    Ok((
        language,
        description,
        text.trim_end_matches('\0').to_owned(),
    ))
}

/// A `COMM` frame the comment field owns: one with an empty description.
pub(super) fn comment_owned(payload: &[u8]) -> bool {
    decode_lang_text(payload).is_ok_and(|(_, description, _)| description.is_empty())
}

/// Non-empty description of a decodable `COMM` frame (`None` for empty-description
/// owned comments and for undecodable payloads).
pub(super) fn comment_description(payload: &[u8]) -> Option<String> {
    decode_lang_text(payload)
        .ok()
        .map(|(_, description, _)| description)
        .filter(|description| !description.is_empty())
}

/// Strings for a frame this wrapper builds, each terminated: UTF-8 in
/// v2.4, UTF-16 with a byte-order mark in v2.3 (which has no UTF-8).
/// Returns the encoding byte and the body.
pub(super) fn encode_id3_strings(v23: bool, parts: &[&str]) -> (u8, Vec<u8>) {
    let mut body = Vec::new();
    for part in parts {
        if v23 {
            body.extend_from_slice(&[0xFE, 0xFF]);
            for unit in part.encode_utf16() {
                body.extend_from_slice(&unit.to_be_bytes());
            }
            body.extend_from_slice(&[0, 0]);
        } else {
            body.extend_from_slice(part.as_bytes());
            body.push(0);
        }
    }
    (if v23 { 1 } else { 3 }, body)
}

/// A `COMM` payload with an empty description.
pub(super) fn comment_payload(v23: bool, language: [u8; 3], text: &str) -> Vec<u8> {
    let (encoding, body) = encode_id3_strings(v23, &["", text]);
    let mut payload = vec![encoding];
    payload.extend_from_slice(&language);
    payload.extend_from_slice(&body);
    payload
}

/// The role and name pairs of a people frame, in order.
pub(super) type People = Vec<(String, String)>;

/// The role and name pairs of a people frame.
pub(super) fn decode_people(payload: &[u8]) -> Result<Vec<(String, String)>, String> {
    let values = decode_id3_strings(payload)?;
    if values.len() % 2 != 0 {
        return Err("a role without a name".to_owned());
    }
    Ok(values
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[role, name]| (role.clone(), name.clone()))
        .collect())
}

pub(super) fn people_payload(v23: bool, pairs: &[(String, String)]) -> Vec<u8> {
    let parts: Vec<&str> = pairs
        .iter()
        .flat_map(|(role, name)| [role.as_str(), name.as_str()])
        .collect();
    let (encoding, body) = encode_id3_strings(v23, &parts);
    let mut payload = vec![encoding];
    payload.extend_from_slice(&body);
    payload
}

/// The pairs of the one people frame `id`, none when it is absent. More
/// than one such frame, or one that does not decode, is an error.
pub(super) fn people_pairs(tag: &DeepId3, id: &str) -> Result<Vec<(String, String)>, String> {
    let frames: Vec<&Id3FrameTruth> = tag.frames.iter().filter(|frame| frame.id == id).collect();
    match frames.as_slice() {
        [] => Ok(Vec::new()),
        [one] => decode_people(&one.payload),
        _ => Err(format!("several {id} frames")),
    }
}

/// The frames a role's pairs are read from. Performers on v2.4 are the
/// `TMCL` pairs, then the `TIPL` pairs outside [`INVOLVED_ROLES`]: an
/// ID3v2.3 tag upgraded to v2.4 (mutagen's `update_to_v24`) holds its
/// musician credits there, and Picard reads them the same way. A write
/// moves them to `TMCL`.
pub(super) fn people_sources(id: &'static str, role: Role) -> Vec<&'static str> {
    if id == "TMCL" && role == Role::Performer {
        vec!["TMCL", "TIPL"]
    } else {
        vec![id]
    }
}

/// Whether `role` owns a pair whose role is `pair_role` in frame `id`.
pub(super) fn role_owns(id: &str, role: Role, pair_role: &str) -> bool {
    match role {
        Role::Named(name) => pair_role == name,
        Role::Performer => id == "TMCL" || !INVOLVED_ROLES.contains(&pair_role),
    }
}

/// A musician credit as shown: `name (instrument)`, or the name alone.
pub(super) fn performer_text(instrument: &str, name: &str) -> String {
    if instrument.is_empty() {
        name.to_owned()
    } else {
        format!("{name} ({instrument})")
    }
}

/// A musician credit split back into instrument and name. The instrument
/// is the balanced bracket group that ends the value, after a space, so
/// `A (drums (drum set))` keeps its inner brackets and `Sunn O)))` stays
/// a name. A name with no instrument that itself ends in a bracket group
/// is split too; MusicBrainz keeps disambiguation out of names.
pub(super) fn performer_pair(value: &str) -> (String, String) {
    if value.ends_with(')') {
        let mut depth = 0usize;
        for (index, c) in value.char_indices().rev() {
            match c {
                ')' => depth += 1,
                '(' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        if let Some(name) = value[..index].strip_suffix(' ')
                            && !name.is_empty()
                        {
                            let instrument = &value[index + 1..value.len() - 1];
                            return (instrument.to_owned(), name.to_owned());
                        }
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    (String::new(), value.to_owned())
}

/// `pairs` with the ones `role` owns replaced by `values`: the new pairs
/// take the owned pairs' places in order, any extra ones follow the last
/// owned place (the end when there was none), and owned places left over
/// go. Every other pair keeps its place, so a write of the same number
/// of values (an undo) puts interleaved pairs back where they were.
pub(super) fn replace_people(
    id: &str,
    role: Role,
    pairs: &[(String, String)],
    values: &[String],
) -> Vec<(String, String)> {
    let mut new = values.iter().map(|value| match role {
        Role::Named(name) => (name.to_owned(), value.clone()),
        Role::Performer => performer_pair(value),
    });
    let owned = pairs
        .iter()
        .filter(|pair| role_owns(id, role, &pair.0))
        .count();
    let mut seen = 0;
    let mut out = Vec::new();
    for pair in pairs {
        if role_owns(id, role, &pair.0) {
            seen += 1;
            out.extend(new.next());
            if seen == owned {
                out.extend(new.by_ref());
            }
        } else {
            out.push(pair.clone());
        }
    }
    out.extend(new);
    out
}

/// One string of a frame. `swap` carries the byte order from the string
/// before: a UTF-16 string with no byte-order mark takes it. lofty writes
/// a v2.3 multi-string frame with one mark at the very start.
fn decode_id3_part_after(encoding: u8, part: &[u8], swap: &mut bool) -> Result<String, String> {
    match encoding {
        0 => Ok(part.iter().map(|byte| *byte as char).collect()),
        3 => std::str::from_utf8(part)
            .map(str::to_owned)
            .map_err(|_| "invalid UTF-8 in text frame".to_owned()),
        1 | 2 => {
            if !part.len().is_multiple_of(2) {
                return Err("odd-length UTF-16 in text frame".to_owned());
            }
            let units: Vec<u16> = part
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_be_bytes(pair))
                .collect();
            let units = if encoding == 1 {
                match units.first() {
                    Some(0xFEFF) => {
                        *swap = false;
                        &units[1..]
                    }
                    Some(0xFFFE) => {
                        *swap = true;
                        &units[1..]
                    }
                    // No mark: the order of the string before, big-endian
                    // for the first.
                    _ => units.as_slice(),
                }
            } else {
                *swap = false;
                units.as_slice()
            };
            let swap = *swap;
            char::decode_utf16(units.iter().map(
                |unit| {
                    if swap { unit.swap_bytes() } else { *unit }
                },
            ))
            .map(|decoded| decoded.map_err(|_| "invalid UTF-16 in text frame".to_owned()))
            .collect()
        }
        _ => Err(format!("unknown text encoding {encoding}")),
    }
}

#[cfg(test)]
mod tests {
    use super::id3v2_end;

    #[test]
    fn id3v22_with_footer_flag_bit_does_not_expect_3di_footer() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"ID3\x02\x00\x10\x00\x00\x00\x04");
        bytes.extend_from_slice(&[0u8; 4]);
        bytes.extend_from_slice(b"\xFF\xFB\x90\x00AUDIO");
        assert_eq!(
            id3v2_end(&bytes).expect("ID3v2.2 ignores bit 4 footer flag"),
            14
        );
    }

    #[test]
    fn id3v23_and_v24_with_footer_flag_require_valid_3di_footer() {
        for major in [3u8, 4u8] {
            let mut with_footer = Vec::new();
            with_footer.extend_from_slice(&[b'I', b'D', b'3', major, 0, 0x10, 0, 0, 0, 0]);
            with_footer.extend_from_slice(&[b'3', b'D', b'I', major, 0, 0x10, 0, 0, 0, 0]);
            with_footer.extend_from_slice(b"\xFF\xFB\x90\x00AUDIO");
            assert_eq!(
                id3v2_end(&with_footer).expect("valid 3DI footer"),
                20,
                "ID3v2.{major} with valid 3DI footer"
            );

            let mut missing_footer = Vec::new();
            missing_footer.extend_from_slice(&[b'I', b'D', b'3', major, 0, 0x10, 0, 0, 0, 0]);
            missing_footer.extend_from_slice(b"\xFF\xFB\x90\x00AUDIO");
            assert!(
                id3v2_end(&missing_footer).is_err(),
                "ID3v2.{major} with 0x10 flag and no 3DI footer must fail"
            );
        }
    }
}
