//! ID3 as a [`TagFormat`]: items no field owns, field reads, and the
//! post-save verify. Edits and their save are in `id3_edit`.

use std::collections::BTreeMap;
use std::path::Path;

use lofty::file::TaggedFile;

use super::document::{FieldDocument, FieldRead, collect_reads, values_or_absent};
use super::id3_bytes::{
    DeepId3, FrameStatus, Id3FrameTruth, Id3TextTruth, comment_description, comment_owned,
    decode_lang_text, decode_uslt, norm_text_key, parse_id3_deep, people_pairs, people_sources,
    performer_pair, performer_text, role_owns,
};
use super::id3_edit::{self, Id3Edit};
use super::id3_upgrade::{
    as_saved, as_saved_for_edits, frames_kept_once, is_mixed_v23, read_field_for_list,
    unmovable_frames_for_edits, upgrade_notes_for_edits, upgrade_to_v24,
};
use super::kept::{LeftAlone, PicturesPlan, TagsKept};
use super::{PictureSpec, Refusal, TagEdit, TagFormat, mismatch};
use crate::tags::fields::{Id3Target, Role, Slot, TagField};
use crate::tags::{AudioFormat, TagsError};

/// The ID3v2 tag of an MP3.
pub(super) struct Id3;

impl TagFormat for Id3 {
    type Truth = DeepId3;
    type Edit = Id3Edit;

    fn parse(_format: AudioFormat, bytes: &[u8]) -> Result<Option<DeepId3>, Refusal> {
        parse_id3_deep(bytes)
    }

    fn list(mut tag: DeepId3, document: &mut FieldDocument) -> Result<(), Refusal> {
        dedup_identical_frames(&mut tag);
        if is_mixed_v23(&tag) {
            if let Ok(upgraded) = upgrade_to_v24(&tag) {
                document.native = id3_native(&upgraded.tag);
                let reads = TagField::ALL
                    .into_iter()
                    .map(|field| (field, id3_read(&upgraded.tag, field)))
                    .collect();
                collect_reads(document, reads);
                return Ok(());
            }
            document.native = id3_native(&tag);
            let reads = TagField::ALL
                .into_iter()
                .map(|field| (field, read_field_for_list(&tag, field)))
                .collect();
            collect_reads(document, reads);
            return Ok(());
        }
        document.native = id3_native(&tag);
        let reads = TagField::ALL
            .into_iter()
            .map(|field| (field, id3_read(&tag, field)))
            .collect();
        collect_reads(document, reads);
        Ok(())
    }

    /// A v2.3 tag that is mixed or receives multi-valued text/`TXXX` edits
    /// becomes the ID3v2.4 tag it is saved as: edits resolve to v2.4 homes,
    /// and the verify expects version 2.4.
    /// Duplicate text frames with equal values and status (`TXXX` descriptions
    /// compared case-insensitively) and exact byte-identical raw frames,
    /// pictures included, are deduplicated losslessly before upgrade so
    /// upgrade, apply, and verify all see the single surviving frame.
    fn prepare(tag: DeepId3) -> Result<DeepId3, Refusal> {
        Self::prepare_for_edits(tag, &[])
    }

    fn prepare_for_edits(mut tag: DeepId3, edits: &[TagEdit]) -> Result<DeepId3, Refusal> {
        dedup_identical_frames(&mut tag);
        as_saved_for_edits(tag, edits)
    }

    fn check_edits(
        truth: Option<&DeepId3>,
        edits: &[Id3Edit],
        pictures_edited: bool,
    ) -> Result<(), Refusal> {
        let Some(tag) = truth else {
            return Ok(());
        };
        let pictures = if pictures_edited {
            PicturesPlan::Written
        } else {
            PicturesPlan::Untouched
        };
        if let Some(detail) = frames_kept_once(tag, pictures) {
            return Err(Refusal::NoByteInventory { detail });
        }
        let edited_keys: Vec<String> = edits.iter().map(Id3Edit::key).collect();
        for key in &tag.conflicting_text_keys {
            let covered = edited_keys.iter().any(|edited| same_key(edited, key));
            if !covered {
                return Err(Refusal::NoByteInventory {
                    detail: format!("duplicate conflicting {key} frames cannot be preserved"),
                });
            }
        }
        Ok(())
    }

    /// A tag the save cannot keep whole is refused; otherwise raw frames
    /// over [`MAX_RAW_NATIVE_BYTES`] are left as they are.
    fn kept(tag: DeepId3, pictures: PicturesPlan) -> Result<TagsKept, Refusal> {
        Self::kept_for_edits(tag, pictures, &[])
    }

    /// Pictures that differ only in text encoding read as equal. The
    /// writer gives every frame one encoding and then keeps one of them,
    /// so neither the write nor its undo could land both.
    fn pictures_refusal(held: &[PictureSpec]) -> Option<String> {
        let repeated = held
            .iter()
            .enumerate()
            .any(|(index, picture)| held[..index].contains(picture));
        repeated.then(|| {
            "The file's ID3 tag holds the same picture twice in frames the tag writer would merge, so saving its art would lose one."
                .to_owned()
        })
    }

    fn resolve_fields(tag: Option<&DeepId3>, edits: &[TagEdit]) -> Result<Vec<Id3Edit>, Refusal> {
        id3_edit::resolve_fields(tag, edits)
    }

    fn resolve_native(
        tag: Option<&DeepId3>,
        key: &str,
        values: &[String],
        resolved: &[Id3Edit],
    ) -> Result<Id3Edit, Refusal> {
        id3_edit::resolve_native(tag, key, values, resolved)
    }

    fn same_target(a: &Id3Edit, b: &Id3Edit) -> bool {
        same_key(&a.key(), &b.key())
    }

    /// A text, user text, `UFID` or lyrics edit whose frame already holds
    /// its values (or that removes a frame the tag lacks) changes nothing;
    /// dropping it keeps the frame's status flags, and lyrics their
    /// language.
    fn unchanged(tag: &DeepId3, edit: &Id3Edit) -> bool {
        match edit {
            Id3Edit::Text { id, values } => {
                let held: Vec<&Id3FrameTruth> =
                    tag.frames.iter().filter(|frame| frame.id == *id).collect();
                match held[..] {
                    [] => values.is_empty(),
                    [frame] => frame
                        .text
                        .as_ref()
                        .is_some_and(|text| text.desc.is_none() && text.values == *values),
                    _ => false,
                }
            }
            Id3Edit::User { desc, values } => {
                let held: Vec<(&String, &Vec<String>)> = tag
                    .frames
                    .iter()
                    .filter_map(|frame| {
                        let text = frame.text.as_ref()?;
                        let held = text.desc.as_ref()?;
                        held.eq_ignore_ascii_case(desc)
                            .then_some((held, &text.values))
                    })
                    .collect();
                match held[..] {
                    [] => values.is_empty(),
                    [(held, held_values)] => held == desc && held_values == values,
                    _ => false,
                }
            }
            Id3Edit::Ufid { owner, value } => {
                let key = format!("UFID:{owner}");
                let held: Vec<&Id3FrameTruth> = tag
                    .frames
                    .iter()
                    .filter(|frame| frame_key(frame) == key)
                    .collect();
                match (&held[..], value) {
                    ([], None) => true,
                    ([frame], Some(value)) => {
                        let mut payload = owner.as_bytes().to_vec();
                        payload.push(0);
                        payload.extend_from_slice(value.as_bytes());
                        frame.payload == payload
                    }
                    _ => false,
                }
            }
            Id3Edit::Lyrics { frame } => match (id3_read(tag, TagField::Lyrics), frame) {
                (FieldRead::Absent, None) => true,
                (FieldRead::Values(held), Some((_, _, text))) => held == [text.as_str()],
                _ => false,
            },
            Id3Edit::Raw { .. } => false,
        }
    }

    fn apply(
        tag: Option<&DeepId3>,
        tagged: &TaggedFile,
        edits: &[Id3Edit],
        pictures: Option<&[PictureSpec]>,
        temp: &Path,
    ) -> Result<(), TagsError> {
        id3_edit::apply(tag, tagged, edits, pictures, temp)
    }

    fn verify(
        before: Option<&DeepId3>,
        after: Option<&DeepId3>,
        edits: &[Id3Edit],
        pictures_edited: bool,
    ) -> Result<(), Refusal> {
        verify_id3(before.is_some(), before, after, edits, pictures_edited)
    }

    fn version(tag: &DeepId3) -> Option<String> {
        Some(format!("2.{}", tag.major))
    }
}

impl Id3 {
    /// What a save applying `edits` and `pictures` can keep of `tag`.
    pub(super) fn kept_for_edits(
        mut tag: DeepId3,
        pictures: PicturesPlan,
        edits: &[TagEdit],
    ) -> Result<TagsKept, Refusal> {
        dedup_identical_frames(&mut tag);
        if let Some(reason) = unmovable_frames_for_edits(&tag, edits) {
            return Ok(TagsKept::refused(reason));
        }
        let upgrade_notes = upgrade_notes_for_edits(&tag, edits)?;
        let tag = as_saved_for_edits(tag, edits)?;
        if let Some(reason) = frames_kept_once(&tag, pictures) {
            return Ok(TagsKept::refused(reason));
        }
        let left_alone = tag
            .frames
            .iter()
            .filter(|frame| frame.text.is_none() && is_raw_native_id(&frame.id))
            .filter(|frame| frame.id != "COMM" || !comment_owned(&frame.payload))
            .filter(|frame| frame.payload.len() > MAX_RAW_NATIVE_BYTES)
            .map(|frame| {
                let key = if frame.id == "COMM" {
                    match comment_description(&frame.payload) {
                        Some(desc) => format!("id3:COMM:{desc}"),
                        None => "id3:COMM".to_owned(),
                    }
                } else {
                    format!("id3:{}", frame.id)
                };
                (key, LeftAlone::OverSizeLimit)
            })
            .collect();
        Ok(TagsKept {
            refusal: None,
            left_alone,
            upgrade_notes,
        })
    }
}

/// Deduplicate non-conflicting text frames with matching status (the `TXXX`
/// dedup key folds the description to ASCII lower case, so equal-value case
/// variants merge, preferring a canonical `TagField` `TXXX` spelling when
/// present and the first occurrence in file order otherwise) and exact
/// byte-identical raw frames (matching status), pictures included, keeping
/// the last copy of each duplicate raw frame so surviving frame order
/// matches lofty's `FrameList::insert` (for example, interleaved `[A, B, A]`
/// pictures keep `[B, A]`). `verify_id3` then proves zero information loss.
/// Two pictures that differ only in text encoding are not byte-identical and
/// stay two.
fn dedup_identical_frames(tag: &mut DeepId3) {
    let mut keep = vec![false; tag.frames.len()];
    {
        let mut seen_raw: std::collections::HashSet<(&str, &[u8], FrameStatus)> =
            std::collections::HashSet::new();
        for (index, frame) in tag.frames.iter().enumerate().rev() {
            if frame.text.is_none() {
                keep[index] =
                    seen_raw.insert((frame.id.as_str(), frame.payload.as_slice(), frame.status));
            }
        }
        let is_canonical = |frame: &Id3FrameTruth| {
            frame
                .text
                .as_ref()
                .and_then(|text| text.desc.as_deref())
                .is_some_and(|desc| {
                    TagField::ALL.into_iter().any(|field| {
                        [false, true].into_iter().any(|v23| {
                            matches!(field.id3(v23), Id3Target::User(canonical) if canonical == desc)
                        })
                    })
                })
        };
        let mut winners: std::collections::HashMap<(String, FrameStatus), (usize, bool)> =
            std::collections::HashMap::new();
        for (index, frame) in tag.frames.iter().enumerate() {
            if frame.text.is_none() {
                continue;
            }
            let key = frame_key(frame);
            if tag.is_conflicting_key(&key) {
                keep[index] = true;
                continue;
            }
            let dedup_key = (norm_text_key(frame), frame.status);
            let canonical = is_canonical(frame);
            match winners.get_mut(&dedup_key) {
                None => {
                    winners.insert(dedup_key, (index, canonical));
                    keep[index] = true;
                }
                Some((winner, winner_canonical)) if canonical && !*winner_canonical => {
                    keep[*winner] = false;
                    *winner = index;
                    *winner_canonical = true;
                    keep[index] = true;
                }
                Some(_) => {}
            }
        }
    }
    let mut index = 0;
    tag.frames.retain(|_| {
        let kept = keep[index];
        index += 1;
        kept
    });
}

/// The date the tag editor reads from an ID3v2.3 tag that also holds the
/// v2.4 `TDRC` frame (`tag_bytes` from the start of the file). `None` for
/// any other tag, or one the editor cannot read.
pub(crate) fn mixed_v23_date(tag_bytes: &[u8]) -> Option<String> {
    let mut tag = parse_id3_deep(tag_bytes).ok()??;
    if tag.major != 3 || id3_text(&tag, "TDRC").is_none() {
        return None;
    }
    dedup_identical_frames(&mut tag);
    let read = match as_saved(tag.clone()) {
        Ok(upgraded) => id3_read(&upgraded, TagField::Date),
        Err(_) => read_field_for_list(&tag, TagField::Date),
    };
    match read {
        FieldRead::Values(values) => values.into_iter().next(),
        FieldRead::Absent | FieldRead::Opaque => None,
    }
}

/// Legacy ID3v2.3 text/`TXXX` frame keys whose values moved to a different
/// ID3v2.4 home for `field`. Empty for fields whose v2.3 and v2.4 keys match
/// (or non-text frames such as `IPLS`/`TIPL`).
pub(super) fn field_legacy_id3_keys(field: TagField) -> &'static [&'static str] {
    match field {
        TagField::Date => &["TYER", "TDAT", "TIME"],
        TagField::OriginalDate => &["TORY"],
        TagField::TitleSort => &["TXXX:TITLESORT"],
        TagField::ArtistSort => &["TXXX:ARTISTSORT"],
        TagField::AlbumSort => &["TXXX:ALBUMSORT"],
        TagField::DiscSubtitle => &["TXXX:DISCSUBTITLE"],
        _ => &[],
    }
}

/// True when `key` is a text/`TXXX` frame key owned by `field` in ID3v2.4 or
/// as a legacy ID3v2.3 alias.
pub(super) fn field_owns_id3_text_key(field: TagField, key: &str) -> bool {
    let v24_owned = match field.id3(false) {
        Id3Target::Text(id) => same_key(id, key),
        Id3Target::User(desc) => same_key(&format!("TXXX:{desc}"), key),
        _ => false,
    };
    v24_owned
        || field_legacy_id3_keys(field)
            .iter()
            .any(|legacy| same_key(legacy, key))
}

/// ID3 text frames no writable field owns, in either tag version.
fn id3_native(tag: &DeepId3) -> BTreeMap<String, Vec<String>> {
    let mut owned: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for field in TagField::ALL {
        for v23 in [true, false] {
            match field.id3(v23) {
                Id3Target::Text(id) | Id3Target::Pair(id, _) => {
                    owned.insert(id.to_owned());
                }
                Id3Target::User(desc) => {
                    owned.insert(format!("TXXX:{}", desc.to_ascii_uppercase()));
                }
                Id3Target::SplitDate => {
                    owned.extend(["TYER", "TDAT", "TIME"].map(str::to_owned));
                }
                // Key-value frames are never listed; owned comments are
                // left out of the `COMM` listing below.
                Id3Target::Ufid(_)
                | Id3Target::Lyrics
                | Id3Target::People(..)
                | Id3Target::Comment => {}
            }
        }
    }
    let mut out = BTreeMap::new();
    for frame in &tag.frames {
        let Some(text) = &frame.text else {
            continue;
        };
        let key = match &text.desc {
            Some(desc) => format!("TXXX:{desc}"),
            None => frame.id.clone(),
        };
        let upper = match &text.desc {
            Some(desc) => format!("TXXX:{}", desc.to_ascii_uppercase()),
            None => frame.id.clone(),
        };
        if owned.contains(&upper) || text.values.iter().all(String::is_empty) {
            continue;
        }
        out.insert(format!("id3:{key}"), text.values.clone());
    }
    // Comment, link, private and object frames, as the scrub sees them:
    // each value is one frame's raw payload (base64), so a restore writes
    // the same bytes back. Frames left out of the list are never touched
    // (see `raw_listing`).
    let mut ids: Vec<&str> = tag
        .frames
        .iter()
        .filter(|frame| frame.text.is_none() && is_raw_native_id(&frame.id))
        .map(|frame| frame.id.as_str())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    for id in ids {
        if id == "COMM" {
            let mut described: BTreeMap<String, Vec<&[u8]>> = BTreeMap::new();
            let mut undecodable: Vec<&[u8]> = Vec::new();
            for payload in native_pool(&tag.frames, id) {
                match comment_description(payload) {
                    Some(desc) => described.entry(desc).or_default().push(payload),
                    None => undecodable.push(payload),
                }
            }
            for (desc, payloads) in described {
                let (listed, _) = raw_listing(&payloads);
                if listed.is_empty() {
                    continue;
                }
                out.insert(
                    format!("id3:COMM:{desc}"),
                    listed
                        .into_iter()
                        .map(|payload| {
                            base64::Engine::encode(
                                &base64::engine::general_purpose::STANDARD,
                                payload,
                            )
                        })
                        .collect(),
                );
            }
            let (listed, _) = raw_listing(&undecodable);
            if !listed.is_empty() {
                out.insert(
                    "id3:COMM".to_owned(),
                    listed
                        .into_iter()
                        .map(|payload| {
                            base64::Engine::encode(
                                &base64::engine::general_purpose::STANDARD,
                                payload,
                            )
                        })
                        .collect(),
                );
            }
            continue;
        }
        let (listed, _) = raw_listing(&native_pool(&tag.frames, id));
        if listed.is_empty() {
            continue;
        }
        out.insert(
            format!("id3:{id}"),
            listed
                .into_iter()
                .map(|payload| {
                    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, payload)
                })
                .collect(),
        );
    }
    out
}

/// Largest frame listed as a native item (a bigger object stays as it
/// is: never scrubbed, never copied into a tag document).
const MAX_RAW_NATIVE_BYTES: usize = 1 << 20;

/// Raw payloads split into the ones listed as a native item and the ones
/// left alone. Frames over [`MAX_RAW_NATIVE_BYTES`] are left alone, and
/// so is every frame of a set that holds exact duplicates (the writer
/// cannot keep two identical frames apart). An edit of the id rewrites
/// the listed frames only and writes the others back unchanged.
fn raw_listing<'a>(all: &[&'a [u8]]) -> (Vec<&'a [u8]>, Vec<&'a [u8]>) {
    let duplicated = all
        .iter()
        .enumerate()
        .any(|(index, payload)| all[..index].contains(payload));
    if duplicated {
        return (Vec::new(), all.to_vec());
    }
    all.iter()
        .copied()
        .partition(|payload| payload.len() <= MAX_RAW_NATIVE_BYTES)
}

/// The raw frames of one id a native item covers: all of them, except
/// the `COMM` frames the comment field owns.
fn native_pool<'a>(frames: &'a [Id3FrameTruth], id: &str) -> Vec<&'a [u8]> {
    frames
        .iter()
        .filter(|frame| frame.text.is_none() && frame.id == id)
        .map(|frame| frame.payload.as_slice())
        .filter(|payload| id != "COMM" || !comment_owned(payload))
        .collect()
}

/// Every `COMM` frame after a description-scoped `id3:COMM:<desc>` edit:
/// replaces only `COMM` frames matching `desc` (exact case-sensitive match,
/// matching the key emitted by `id3_native`), leaving owned empty-description
/// comments, other described `COMM` frames, and undecodable `COMM` frames
/// untouched.
pub(super) fn raw_after_comm_desc(
    current: &[Vec<u8>],
    desc: &str,
    payloads: &[Vec<u8>],
) -> Vec<Vec<u8>> {
    let mut matching: Vec<&[u8]> = Vec::new();
    let mut kept: Vec<Vec<u8>> = Vec::new();
    for frame in current {
        if comment_description(frame)
            .as_deref()
            .is_some_and(|held| held == desc)
        {
            matching.push(frame.as_slice());
        } else {
            kept.push(frame.clone());
        }
    }
    let (_, left) = raw_listing(&matching);
    kept.extend(left.into_iter().map(<[u8]>::to_vec));
    kept.extend(payloads.iter().cloned());
    kept
}

/// Every frame of a raw id after a native edit of it, starting from
/// `current`: the listed frames give way to `payloads`, the rest stay.
/// A `COMM` edit leaves the comment field's frames alone unless it
/// carries one itself: a native item recorded before the comment was a
/// field listed those frames too, and replaying it puts them back.
/// For undecodable `COMM` payloads (emitted under `"id3:COMM"`), only the
/// undecodable pool is replaced when described `COMM` frames exist alongside
/// them (both during scrubbing and when restoring undecodable frames), while
/// legacy `"id3:COMM"` snapshots carrying described frames still replay cleanly.
pub(super) fn raw_after(current: &[Vec<u8>], id: &str, payloads: &[Vec<u8>]) -> Vec<Vec<u8>> {
    if id == "COMM" {
        let replaces_owned = payloads.iter().any(|payload| comment_owned(payload));
        let carries_described = payloads
            .iter()
            .any(|payload| comment_description(payload).is_some());
        let has_undecodable = current
            .iter()
            .any(|payload| !comment_owned(payload) && comment_description(payload).is_none());
        let carries_undecodable = payloads
            .iter()
            .any(|payload| !comment_owned(payload) && comment_description(payload).is_none());
        if !replaces_owned && !carries_described && (has_undecodable || carries_undecodable) {
            let mut pool: Vec<&[u8]> = Vec::new();
            let mut kept: Vec<Vec<u8>> = Vec::new();
            for frame in current {
                if !comment_owned(frame) && comment_description(frame).is_none() {
                    pool.push(frame.as_slice());
                } else {
                    kept.push(frame.clone());
                }
            }
            let (_, left) = raw_listing(&pool);
            kept.extend(left.into_iter().map(<[u8]>::to_vec));
            kept.extend(payloads.iter().cloned());
            return kept;
        }
    }
    let replaces_owned = id == "COMM" && payloads.iter().any(|payload| comment_owned(payload));
    let (pool, mut kept): (Vec<&[u8]>, Vec<Vec<u8>>) = if id == "COMM" && !replaces_owned {
        let (owned, rest): (Vec<&Vec<u8>>, Vec<&Vec<u8>>) =
            current.iter().partition(|payload| comment_owned(payload));
        (
            rest.into_iter().map(Vec::as_slice).collect(),
            owned.into_iter().cloned().collect(),
        )
    } else {
        (current.iter().map(Vec::as_slice).collect(), Vec::new())
    };
    let (_, left) = raw_listing(&pool);
    kept.extend(left.into_iter().map(<[u8]>::to_vec));
    kept.extend(payloads.iter().cloned());
    kept
}

/// ID3 frames listed whole as native items: comments, URL links,
/// private and encapsulated-object frames.
pub(super) fn is_raw_native_id(id: &str) -> bool {
    matches!(id, "COMM" | "PRIV" | "GEOB")
        || (id.len() == 4 && id.starts_with('W') && id.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// A date's parts: year, then month and day, then hour and minute.
type DateParts<'a> = (
    &'a str,
    Option<(&'a str, &'a str)>,
    Option<(&'a str, &'a str)>,
);

/// Split `YYYY`, `YYYY-MM`, `YYYY-MM-DD`, or `YYYY-MM-DDTHH:MM[:SS]`;
/// anything else is not a date this code reshapes.
pub(super) fn date_parts(value: &str) -> Option<DateParts<'_>> {
    let digits = |part: &str, width: usize| {
        part.len() == width && part.bytes().all(|byte| byte.is_ascii_digit())
    };
    let (date, time) = match value.trim().split_once('T') {
        Some((date, time)) => (date, Some(time)),
        None => (value.trim(), None),
    };
    let mut parts = date.split('-');
    let year = parts.next().filter(|year| digits(year, 4))?;
    let month = parts.next();
    let day = parts.next();
    if parts.next().is_some() || month.is_some_and(|month| !digits(month, 2)) {
        return None;
    }
    if day.is_some_and(|day| !digits(day, 2)) {
        return None;
    }
    let month_day = match (month, day) {
        (Some(month), Some(day)) => Some((month, day)),
        (Some(_), None) if time.is_none() => None,
        (None, None) if time.is_none() => None,
        _ => return None,
    };
    let clock = match time {
        None => None,
        Some(time) => {
            let mut clock = time.split(':');
            let hour = clock.next().filter(|hour| digits(hour, 2))?;
            let minute = clock.next().filter(|minute| digits(minute, 2))?;
            Some((hour, minute))
        }
    };
    Some((year, month_day, clock))
}

/// The year of a date, or the value as it is when it is not a date.
pub(super) fn year_of(value: &str) -> String {
    match date_parts(value) {
        Some((year, _, _)) => year.to_owned(),
        None => value.to_owned(),
    }
}

/// v2.3 date frames for one date: `TYER`, `TDAT` (`DDMM`), `TIME`
/// (`HHMM`). A value that is not a date goes to `TYER` as it is.
pub(super) fn split_v23_date(value: Option<&str>) -> (Vec<String>, Vec<String>, Vec<String>) {
    let Some(value) = value else {
        return (Vec::new(), Vec::new(), Vec::new());
    };
    match date_parts(value) {
        None => (vec![value.to_owned()], Vec::new(), Vec::new()),
        Some((year, month_day, clock)) => (
            vec![year.to_owned()],
            month_day
                .map(|(month, day)| vec![format!("{day}{month}")])
                .unwrap_or_default(),
            match (month_day, clock) {
                (Some(_), Some((hour, minute))) => vec![format!("{hour}{minute}")],
                _ => Vec::new(),
            },
        ),
    }
}

pub(super) fn existing_txxx(tag: &DeepId3, desc: &str) -> Option<String> {
    tag.frames.iter().find_map(|frame| {
        let existing = frame.text.as_ref()?.desc.as_ref()?;
        existing
            .eq_ignore_ascii_case(desc)
            .then(|| existing.clone())
    })
}

pub(super) fn id3_text<'a>(tag: &'a DeepId3, id: &str) -> Option<&'a Vec<String>> {
    tag.frames
        .iter()
        .find(|frame| frame.id == id)
        .and_then(|frame| frame.text.as_ref())
        .map(|text| &text.values)
}

/// The `n/m` halves of an ID3 pair frame, exactly as written.
pub(super) fn id3_pair(tag: &DeepId3, id: &str) -> (Option<String>, Option<String>) {
    let Some(text) = id3_text(tag, id).and_then(|values| values.first()) else {
        return (None, None);
    };
    let (number, total) = match text.split_once('/') {
        Some((number, total)) => (number, Some(total)),
        None => (text.as_str(), None),
    };
    let present = |part: &str| (!part.is_empty()).then(|| part.to_owned());
    (present(number), total.and_then(present))
}

/// A field's values as the file's ID3 tag holds them.
pub(super) fn id3_read(tag: &DeepId3, field: TagField) -> FieldRead {
    id3_read_as(tag, field, tag.major == 3)
}

/// A field's values read from its v2.3 home (`v23`) or its v2.4 one,
/// whatever the tag's own version.
pub(super) fn id3_read_as(tag: &DeepId3, field: TagField, v23: bool) -> FieldRead {
    match field.id3(v23) {
        // ID3v2.3 has one text value per frame, so several ISRCs are
        // written joined with '/'; no ISRC holds one, so split it back.
        Id3Target::Text(id) if v23 && field == TagField::Isrc => values_or_absent(
            id3_text(tag, id)
                .cloned()
                .unwrap_or_default()
                .iter()
                .flat_map(|value| value.split('/'))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect(),
        ),
        Id3Target::Text(id) => values_or_absent(id3_text(tag, id).cloned().unwrap_or_default()),
        Id3Target::User(desc) => values_or_absent(
            tag.frames
                .iter()
                .find_map(|frame| {
                    let text = frame.text.as_ref()?;
                    text.desc
                        .as_ref()?
                        .eq_ignore_ascii_case(desc)
                        .then(|| text.values.clone())
                })
                .unwrap_or_default(),
        ),
        Id3Target::Ufid(owner) => tag
            .frames
            .iter()
            .filter(|frame| frame.id == "UFID")
            .find_map(|frame| {
                let (frame_owner, identifier) = split_ufid(&frame.payload);
                (frame_owner == owner).then(|| match std::str::from_utf8(identifier) {
                    Ok(text) => FieldRead::Values(vec![text.to_owned()]),
                    Err(_) => FieldRead::Opaque,
                })
            })
            .unwrap_or(FieldRead::Absent),
        Id3Target::Lyrics => {
            let frames: Vec<&Id3FrameTruth> = tag
                .frames
                .iter()
                .filter(|frame| frame.id == "USLT")
                .collect();
            match frames.as_slice() {
                [] => FieldRead::Absent,
                [one] => match decode_uslt(&one.payload) {
                    Ok(text) if !text.is_empty() => FieldRead::Values(vec![text]),
                    Ok(_) => FieldRead::Absent,
                    Err(_) => FieldRead::Opaque,
                },
                // Several lyrics frames (languages, descriptions) cannot
                // be written back as one value.
                _ => FieldRead::Opaque,
            }
        }
        Id3Target::Pair(id, slot) => {
            let (number, total) = id3_pair(tag, id);
            match slot {
                Slot::Number => number,
                Slot::Total => total,
            }
            .map_or(FieldRead::Absent, |value| FieldRead::Values(vec![value]))
        }
        Id3Target::SplitDate => {
            let first = |id: &str| id3_text(tag, id).and_then(|values| values.first()).cloned();
            let four_digits =
                |value: &str| value.len() == 4 && value.bytes().all(|byte| byte.is_ascii_digit());
            match (first("TYER"), first("TDAT"), first("TIME")) {
                (None, None, None) => FieldRead::Absent,
                (Some(year), None, None) => FieldRead::Values(vec![year]),
                (Some(year), Some(day), time)
                    if four_digits(&year)
                        && four_digits(&day)
                        && time.as_deref().is_none_or(four_digits) =>
                {
                    let mut date = format!("{year}-{}-{}", &day[2..], &day[..2]);
                    if let Some(time) = time {
                        date.push_str(&format!("T{}:{}", &time[..2], &time[2..]));
                    }
                    FieldRead::Values(vec![date])
                }
                _ => FieldRead::Opaque,
            }
        }
        Id3Target::People(id, role) => read_people_field(tag, id, role, None),
        Id3Target::Comment => {
            let owned: Vec<String> = tag
                .frames
                .iter()
                .filter(|frame| frame.id == "COMM")
                .filter_map(|frame| decode_lang_text(&frame.payload).ok())
                .filter(|(_, description, _)| description.is_empty())
                .map(|(_, _, text)| text)
                .collect();
            match owned.as_slice() {
                [] => FieldRead::Absent,
                [text] if !text.is_empty() && !text.contains('\0') => FieldRead::Values(owned),
                // Several comments, an empty one, or one holding a NUL
                // cannot be written back as one value.
                _ => FieldRead::Opaque,
            }
        }
    }
}

/// Read a credits field from its people frames, optionally substituting
/// pre-merged `TIPL` pairs (used when inspecting mixed ID3v2.3 tags).
pub(super) fn read_people_field(
    tag: &DeepId3,
    id: &'static str,
    role: Role,
    tipl_override: Option<&[(String, String)]>,
) -> FieldRead {
    let mut owned: Vec<(String, String)> = Vec::new();
    for (index, source) in people_sources(id, role).into_iter().enumerate() {
        let pairs = if source == "TIPL"
            && let Some(merged) = tipl_override
        {
            Ok(merged.to_vec())
        } else {
            people_pairs(tag, source)
        };
        match pairs {
            Ok(pairs) => owned.extend(
                pairs
                    .into_iter()
                    .filter(|(pair_role, _)| role_owns(source, role, pair_role)),
            ),
            // Only the primary frame being read poisons this field as
            // opaque; a malformed secondary fallback (e.g. odd-count
            // TIPL when reading TMCL performers) is left untouched.
            Err(_) if index == 0 => return FieldRead::Opaque,
            Err(_) => {}
        }
    }
    let values: Vec<String> = owned
        .iter()
        .map(|(instrument, name)| match role {
            Role::Named(_) => name.clone(),
            Role::Performer => performer_text(instrument, name),
        })
        .collect();
    // A pair that would not come back from its text (no name, a
    // name ending in parentheses) cannot be written back.
    let faithful = owned.iter().zip(&values).all(|(pair, value)| {
        !pair.1.is_empty()
            && match role {
                Role::Named(_) => true,
                Role::Performer => performer_pair(value) == *pair,
            }
    });
    if faithful {
        values_or_absent(values)
    } else {
        FieldRead::Opaque
    }
}

/// UFID payload: owner, NUL, identifier bytes.
fn split_ufid(payload: &[u8]) -> (&str, &[u8]) {
    match payload.iter().position(|byte| *byte == 0) {
        Some(end) => (
            std::str::from_utf8(&payload[..end]).unwrap_or(""),
            &payload[end + 1..],
        ),
        None => ("", payload),
    }
}

// ---------------------------------------------------------------------------
// Verify: untouched stays byte-identical, edits land exactly.
// ---------------------------------------------------------------------------

/// Whether an edit keyed `edited` rewrites the frames keyed `held`: the
/// same key, with `TXXX` descriptions matched case-insensitively.
pub(super) fn same_key(edited: &str, held: &str) -> bool {
    match (edited.strip_prefix("TXXX:"), held.strip_prefix("TXXX:")) {
        (Some(edited), Some(held)) => edited.eq_ignore_ascii_case(held),
        _ => edited == held,
    }
}

/// A frame's identity for comparison: `TXXX:<description>`,
/// `UFID:<owner>`, or the frame id.
pub(super) fn frame_key(frame: &Id3FrameTruth) -> String {
    if let Some(Id3TextTruth {
        desc: Some(desc), ..
    }) = &frame.text
    {
        return format!("TXXX:{desc}");
    }
    if frame.id == "UFID" {
        return format!("UFID:{}", split_ufid(&frame.payload).0);
    }
    frame.id.clone()
}

fn verify_id3(
    had_tag: bool,
    before: Option<&DeepId3>,
    after: Option<&DeepId3>,
    edits: &[Id3Edit],
    pictures_edited: bool,
) -> Result<(), Refusal> {
    let mut edited: Vec<String> = edits.iter().map(Id3Edit::key).collect();
    // Picture bytes are checked on their own.
    if pictures_edited {
        edited.push("APIC".to_owned());
    }
    let removal_only = !pictures_edited
        && edits.iter().all(|edit| match edit {
            Id3Edit::Text { values, .. } | Id3Edit::User { values, .. } => values.is_empty(),
            Id3Edit::Ufid { value, .. } => value.is_none(),
            Id3Edit::Lyrics { frame } => frame.is_none(),
            Id3Edit::Raw { payloads, .. } => payloads.is_empty(),
        });
    match (had_tag, before, after) {
        (false, _, None) if removal_only => return Ok(()),
        (false, _, after) => {
            // A brand-new tag: every frame present must be an edited one
            // carrying its requested values.
            let after = after.ok_or_else(|| Refusal::VerifyMismatch {
                detail: "edited tag missing after save".to_owned(),
            })?;
            for frame in &after.frames {
                let key = frame_key(frame);
                if !edited.contains(&key) {
                    return mismatch(format!("unexpected new frame {key}"));
                }
            }
        }
        (true, Some(before), Some(after)) => {
            if before.major != after.major {
                return mismatch(format!(
                    "ID3 version moved 2.{} -> 2.{}",
                    before.major, after.major
                ));
            }
            let strip = |mut map: BTreeMap<String, Vec<Vec<u8>>>| {
                map.retain(|key, _| !is_edited_key(key, &edited));
                map
            };
            let mut before_ids = key_multiset(&before.frames);
            let mut after_ids = key_multiset(&after.frames);
            before_ids.retain(|key, _| !is_edited_key(key, &edited));
            after_ids.retain(|key, _| !is_edited_key(key, &edited));
            if before_ids != after_ids {
                return mismatch(format!("frames changed outside {edited:?}"));
            }
            let mut before_text = text_map(&before.frames);
            let mut after_text = text_map(&after.frames);
            before_text.retain(|key, _| !is_edited_key(key, &edited));
            after_text.retain(|key, _| !is_edited_key(key, &edited));
            if before_text != after_text {
                return mismatch("untouched text changed".to_owned());
            }
            // Every other payload byte-identical.
            let (before_raw, after_raw) = (
                strip(raw_map(&before.frames)),
                strip(raw_map(&after.frames)),
            );
            if before_raw != after_raw {
                let changed: Vec<&String> = before_raw
                    .iter()
                    .filter(|(key, payloads)| after_raw.get(*key) != Some(*payloads))
                    .map(|(key, _)| key)
                    .collect();
                return mismatch(format!("untouched frame payload changed: {changed:?}"));
            }
            let (before_status, after_status) = (
                strip_status(status_map(&before.frames), &edited),
                strip_status(status_map(&after.frames), &edited),
            );
            if before_status != after_status {
                let changed: Vec<&String> = before_status
                    .iter()
                    .filter(|(key, flags)| after_status.get(*key) != Some(*flags))
                    .map(|(key, _)| key)
                    .collect();
                return mismatch(format!("untouched frame status flags changed: {changed:?}"));
            }
        }
        (true, _, None) if removal_only => return Ok(()),
        (true, _, _) => {
            return mismatch("tag appeared or vanished under the save".to_owned());
        }
    }
    let frames: &[Id3FrameTruth] = after.map_or(&[], |after| after.frames.as_slice());
    for edit in edits {
        let key = edit.key();
        let landed: Vec<&Id3FrameTruth> = frames
            .iter()
            .filter(|frame| frame_key(frame) == key)
            .collect();
        let ok = match edit {
            Id3Edit::Text { values, .. } | Id3Edit::User { values, .. } => {
                if values.is_empty() {
                    landed.is_empty()
                } else {
                    let seen: Vec<&Vec<String>> = landed
                        .iter()
                        .filter_map(|frame| frame.text.as_ref().map(|text| &text.values))
                        .collect();
                    seen.as_slice() == [values]
                }
            }
            Id3Edit::Ufid { owner, value } => match value {
                None => landed.is_empty(),
                Some(value) => {
                    let mut payload = owner.as_bytes().to_vec();
                    payload.push(0);
                    payload.extend_from_slice(value.as_bytes());
                    landed.len() == 1 && landed[0].payload == payload
                }
            },
            Id3Edit::Lyrics { frame } => match frame {
                None => landed.is_empty(),
                Some(frame) => {
                    landed.len() == 1
                        && decode_lang_text(&landed[0].payload).ok().as_ref() == Some(frame)
                }
            },
            Id3Edit::Raw { id, payloads } => {
                // Every frame of the id, byte for byte, the ones the edit
                // left alone included, each with its status flags.
                let mut want: Vec<(&[u8], FrameStatus)> = payloads
                    .iter()
                    .map(Vec::as_slice)
                    .zip(id3_edit::raw_statuses(before, id, payloads))
                    .collect();
                let mut got: Vec<(&[u8], FrameStatus)> = landed
                    .iter()
                    .map(|frame| (frame.payload.as_slice(), frame.status))
                    .collect();
                want.sort();
                got.sort();
                want == got
            }
        };
        if !ok {
            return mismatch(format!("edited frame '{key}' did not land"));
        }
    }
    Ok(())
}

pub(super) fn text_map(frames: &[Id3FrameTruth]) -> BTreeMap<String, Vec<String>> {
    // Untouched duplicate text keys are either deduplicated in `prepare`
    // (exact duplicates) or refused before save (conflicting duplicates);
    // edited keys are stripped before comparing maps in `verify_id3`.
    frames
        .iter()
        .filter_map(|frame| {
            let text = frame.text.as_ref()?;
            Some((frame_key(frame), text.values.clone()))
        })
        .collect()
}

pub(super) fn raw_map(frames: &[Id3FrameTruth]) -> BTreeMap<String, Vec<Vec<u8>>> {
    let mut map: BTreeMap<String, Vec<Vec<u8>>> = BTreeMap::new();
    for frame in frames {
        if frame.text.is_some() {
            continue;
        }
        map.entry(frame_key(frame))
            .or_default()
            .push(frame.payload.clone());
    }
    for payloads in map.values_mut() {
        payloads.sort();
    }
    map
}

/// Each frame key's status flags, paired with the payload for raw frames
/// (a key may hold several) and alone for text frames (one per key, and
/// its bytes are rebuilt).
fn status_map(frames: &[Id3FrameTruth]) -> BTreeMap<String, Vec<(Vec<u8>, FrameStatus)>> {
    let mut map: BTreeMap<String, Vec<(Vec<u8>, FrameStatus)>> = BTreeMap::new();
    for frame in frames {
        let payload = if frame.text.is_some() {
            Vec::new()
        } else {
            frame.payload.clone()
        };
        map.entry(frame_key(frame))
            .or_default()
            .push((payload, frame.status));
    }
    for flags in map.values_mut() {
        flags.sort();
    }
    map
}

/// Matches `id3_edit::apply` and `Id3::check_edits`: `TXXX:` edits replace
/// every `TXXX` frame whose description matches ASCII-case-insensitively.
fn is_edited_key(candidate: &str, edited: &[String]) -> bool {
    edited.iter().any(|key| {
        key == candidate
            || (candidate.starts_with("TXXX:")
                && key.starts_with("TXXX:")
                && key[5..].eq_ignore_ascii_case(&candidate[5..]))
    })
}

fn strip_status(
    mut map: BTreeMap<String, Vec<(Vec<u8>, FrameStatus)>>,
    edited: &[String],
) -> BTreeMap<String, Vec<(Vec<u8>, FrameStatus)>> {
    map.retain(|key, _| !is_edited_key(key, edited));
    map
}

pub(super) fn key_multiset(frames: &[Id3FrameTruth]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for frame in frames {
        *counts.entry(frame_key(frame)).or_insert(0) += 1;
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::field_legacy_id3_keys;
    use crate::tags::fields::{Id3Target, TagField};

    #[test]
    fn field_legacy_id3_keys_matches_tag_field_matrix() {
        for field in TagField::ALL {
            let v23 = field.id3(true);
            let v24 = field.id3(false);
            let expected: Vec<String> = if v23 == v24 {
                Vec::new()
            } else {
                match v23 {
                    Id3Target::Text(id) => vec![id.to_owned()],
                    Id3Target::User(desc) => vec![format!("TXXX:{desc}")],
                    Id3Target::SplitDate => {
                        vec!["TYER".to_owned(), "TDAT".to_owned(), "TIME".to_owned()]
                    }
                    Id3Target::People(..)
                    | Id3Target::Pair(..)
                    | Id3Target::Ufid(_)
                    | Id3Target::Lyrics
                    | Id3Target::Comment => Vec::new(),
                }
            };
            let actual: Vec<String> = field_legacy_id3_keys(field)
                .iter()
                .map(|key| (*key).to_owned())
                .collect();
            assert_eq!(actual, expected, "legacy ID3 keys mismatch for {field:?}");
        }
    }
}
