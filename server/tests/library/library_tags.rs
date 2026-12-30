//! Tag briefs: read, probe, fingerprint, save wrapper.
//!
//! Reads, probes, and fingerprints run against the committed real-audio
//! fixtures in `server/tests/fixtures/library/`. Every save test copies
//! its fixture into a scratch dir first; the committed files are never
//! written. Nothing here touches the network.

use droppedneedle_library::publish::TagTarget;
use droppedneedle_library::tags;
use droppedneedle_library::test_support::{save_tags, save_tags_with_pictures};

use crate::common::{ScratchDir, track_file};
use std::path::{Path, PathBuf};

use lofty::file::TaggedFileExt as _;
use lofty::tag::TagType;
use tags::save::{PicturesPlan, Refusal, inspect_id3_bytes, mixed_v23_detail};
use tags::{
    AudioArtistCredit, AudioFormat, AudioInfo, AudioTag, Fingerprint, SaveReport, TagEdit,
    TagField, TagsError, format_for_path,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn fixture(name: &str) -> PathBuf {
    Path::new("tests/fixtures/library").join(name)
}

/// Copy a fixture into a scratch dir removed when the guard drops. Save
/// tests only ever write to these copies.
fn temp_copy(name: &str, test: &str) -> (ScratchDir, PathBuf) {
    let dir = ScratchDir::new(&format!("tags-{test}"));
    let dest = dir.join(name);
    std::fs::copy(fixture(name), &dest).unwrap();
    (dir, dest)
}

fn id3_work(path: &Path) -> Option<String> {
    // WORK is a known description, so the generic tag carries it while
    // the native round-trip would emit the invalid WORK frame (#732).
    let tagged = lofty::read_from_path(path).unwrap();
    tagged
        .tag(TagType::Id3v2)
        .and_then(|tag| tag.get_string(lofty::tag::ItemKey::Work))
        .map(str::to_owned)
}

fn id3_user_text(path: &Path, description: &str) -> Vec<String> {
    let tagged = lofty::read_from_path(path).unwrap();
    let Some(tag) = tagged.tag(TagType::Id3v2).cloned() else {
        return Vec::new();
    };
    let native = lofty::id3::v2::Id3v2Tag::from(tag);
    native
        .iter()
        .filter_map(|frame| match frame {
            lofty::id3::v2::Frame::UserText(text)
                if text.description.eq_ignore_ascii_case(description) =>
            {
                Some(text.content.to_string())
            }
            _ => None,
        })
        .collect()
}

pub(crate) fn vorbis_values(path: &Path, key: &str) -> Vec<String> {
    // Raw pairs, not lofty's view: the generic round-trip drops unknown
    // fields, so only the bytes tell the truth here.
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");
    let mut offset = 4;
    let payload = loop {
        let header = bytes[offset];
        let len = u32::from_be_bytes([0, bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
            as usize;
        if header & 0x7F == 4 {
            break &bytes[offset + 4..offset + 4 + len];
        }
        offset += 4 + len;
        assert_eq!(header & 0x80, 0, "comment block missing");
    };
    let mut cursor = 0;
    let vendor_len = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4 + vendor_len;
    let count = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;
    let mut out = Vec::new();
    for _ in 0..count {
        let len = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 4;
        let pair = std::str::from_utf8(&payload[cursor..cursor + len]).unwrap();
        cursor += len;
        if let Some((pair_key, value)) = pair.split_once('=')
            && pair_key.eq_ignore_ascii_case(key)
        {
            out.push(value.to_owned());
        }
    }
    out
}

fn vorbis_vendor(path: &Path) -> String {
    let tagged = lofty::read_from_path(path).unwrap();
    let tag = tagged.tag(TagType::VorbisComments).cloned().unwrap();
    lofty::ogg::tag::VorbisComments::from(tag)
        .vendor()
        .to_owned()
}

/// MP3 audio tail: bytes from the first MPEG frame sync after the ID3 tag.
pub(crate) fn mp3_audio_tail(bytes: &[u8]) -> &[u8] {
    let mut start = 0;
    if bytes.len() > 10 && &bytes[..3] == b"ID3" {
        let size = bytes[6..10]
            .iter()
            .fold(0usize, |acc, byte| (acc << 7) | usize::from(byte & 0x7F));
        start = 10 + size;
    }
    let mut offset = start;
    while offset + 1 < bytes.len() {
        if bytes[offset] == 0xFF && bytes[offset + 1] & 0xE0 == 0xE0 {
            return &bytes[offset..];
        }
        offset += 1;
    }
    &bytes[start..]
}

/// FLAC audio tail: bytes after the last metadata block.
fn flac_audio_tail(bytes: &[u8]) -> &[u8] {
    assert_eq!(&bytes[..4], b"fLaC");
    let mut offset = 4;
    loop {
        let header = bytes[offset];
        let len = u32::from_be_bytes([0, bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
            as usize;
        offset += 4 + len;
        if header & 0x80 != 0 {
            return &bytes[offset..];
        }
    }
}

/// M4A audio payload: the bytes of the `mdat` box.
fn m4a_mdat(bytes: &[u8]) -> &[u8] {
    let mut offset = 0;
    while offset + 8 <= bytes.len() {
        let mut size = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let kind = &bytes[offset + 4..offset + 8];
        let mut header = 8;
        if size == 1 {
            size = u64::from_be_bytes(bytes[offset + 8..offset + 16].try_into().unwrap()) as usize;
            header = 16;
        }
        if kind == b"mdat" {
            return &bytes[offset + header..offset + size];
        }
        if size == 0 {
            return &bytes[offset + header..];
        }
        offset += size;
    }
    panic!("no mdat box found");
}

/// Splice raw frames into the ID3 tag at the start of `path` (v2.4 tag
/// assumed, like the management fixture). Used to plant unknown frames
/// without going through lofty's save, which cannot write them while the
/// WORK bug is open.
pub(crate) fn id3_inject_frames(path: &Path, frames: &[(&str, &[u8])]) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..3], b"ID3");
    assert_eq!(bytes[3], 4);
    let size = bytes[6..10]
        .iter()
        .fold(0usize, |acc, byte| (acc << 7) | usize::from(byte & 0x7F));
    let mut injected = Vec::new();
    for (id, payload) in frames {
        injected.extend_from_slice(id.as_bytes());
        let len = payload.len();
        injected.extend_from_slice(&[
            ((len >> 21) & 0x7F) as u8,
            ((len >> 14) & 0x7F) as u8,
            ((len >> 7) & 0x7F) as u8,
            (len & 0x7F) as u8,
        ]);
        injected.extend_from_slice(&[0, 0]);
        injected.extend_from_slice(payload);
    }
    let new_size = size + injected.len();
    let mut out = bytes[..6].to_vec();
    out.extend_from_slice(&[
        ((new_size >> 21) & 0x7F) as u8,
        ((new_size >> 14) & 0x7F) as u8,
        ((new_size >> 7) & 0x7F) as u8,
        (new_size & 0x7F) as u8,
    ]);
    out.extend_from_slice(&injected);
    out.extend_from_slice(&bytes[10..]);
    std::fs::write(path, out).unwrap();
}

/// Inject raw pairs into a FLAC's Vorbis comment block.
pub(crate) fn flac_inject_pairs(path: &Path, extra: &[(&str, &str)]) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");
    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut offset = 4;
    loop {
        let header = bytes[offset];
        let len = u32::from_be_bytes([0, bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
            as usize;
        blocks.push((header & 0x7F, bytes[offset + 4..offset + 4 + len].to_vec()));
        offset += 4 + len;
        if header & 0x80 != 0 {
            break;
        }
    }
    let audio = bytes[offset..].to_vec();
    let comments = blocks.iter_mut().find(|(kind, _)| *kind == 4).unwrap();
    let mut pairs = Vec::new();
    let mut cursor = 0;
    let payload = &comments.1;
    let vendor_len = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;
    let vendor = payload[cursor..cursor + vendor_len].to_vec();
    cursor += vendor_len;
    let count = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;
    for _ in 0..count {
        let len = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 4;
        pairs.push(payload[cursor..cursor + len].to_vec());
        cursor += len;
    }
    for (key, value) in extra {
        pairs.push(format!("{key}={value}").into_bytes());
    }
    let mut rebuilt = Vec::new();
    rebuilt.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    rebuilt.extend_from_slice(&vendor);
    rebuilt.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
    for pair in &pairs {
        rebuilt.extend_from_slice(&(pair.len() as u32).to_le_bytes());
        rebuilt.extend_from_slice(pair);
    }
    comments.1 = rebuilt;
    let mut out = b"fLaC".to_vec();
    for (index, (kind, payload)) in blocks.iter().enumerate() {
        let last = index + 1 == blocks.len();
        out.push(kind | if last { 0x80 } else { 0 });
        let len = payload.len() as u32;
        out.extend_from_slice(&len.to_be_bytes()[1..]);
        out.extend_from_slice(payload);
    }
    out.extend_from_slice(&audio);
    std::fs::write(path, out).unwrap();
}

/// Drop the Vorbis comment block from a FLAC entirely (audio and picture
/// blocks stay), leaving a genuinely untagged file.
fn flac_strip_comments(path: &Path) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");
    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut offset = 4;
    loop {
        let header = bytes[offset];
        let len = u32::from_be_bytes([0, bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
            as usize;
        if header & 0x7F != 4 {
            blocks.push((header & 0x7F, bytes[offset + 4..offset + 4 + len].to_vec()));
        }
        offset += 4 + len;
        if header & 0x80 != 0 {
            break;
        }
    }
    let audio = bytes[offset..].to_vec();
    let mut out = b"fLaC".to_vec();
    for (index, (kind, payload)) in blocks.iter().enumerate() {
        let last = index + 1 == blocks.len();
        out.push(kind | if last { 0x80 } else { 0 });
        let len = payload.len() as u32;
        out.extend_from_slice(&len.to_be_bytes()[1..]);
        out.extend_from_slice(payload);
    }
    out.extend_from_slice(&audio);
    std::fs::write(path, out).unwrap();
}

// ---------------------------------------------------------------------------
// Extension routing: WMA unrecognized everywhere
// ---------------------------------------------------------------------------

/// v2's extensions route to their formats except WMA, which every entry
/// point (read, probe, fingerprint, cover, save) refuses as unrecognized.
#[test]
fn extension_routing_refuses_wma() {
    for (name, format) in [
        ("a.flac", AudioFormat::Flac),
        ("a.mp3", AudioFormat::Mp3),
        ("a.ogg", AudioFormat::Ogg),
        ("a.opus", AudioFormat::Opus),
        ("a.m4a", AudioFormat::M4a),
        ("a.aac", AudioFormat::Aac),
        ("a.wav", AudioFormat::Wav),
    ] {
        assert_eq!(format_for_path(Path::new(name)).unwrap(), format, "{name}");
    }
    for name in ["a.WMA", "a.wma", "a.txt"] {
        assert!(format_for_path(Path::new(name)).is_err(), "{name}");
    }

    let path = fixture("management_full.wma");
    let error = tags::read_tags(track_file(&path)).unwrap_err();
    assert!(error.is_unrecognized());
    assert!(matches!(
        tags::probe(track_file(&path)),
        Err(TagsError::UnrecognizedExtension { .. })
    ));
    assert!(matches!(
        tags::generate_fingerprint(track_file(&path)),
        Err(TagsError::UnrecognizedExtension { .. })
    ));
    assert!(matches!(
        tags::read_cover_art(track_file(&path)),
        Err(TagsError::UnrecognizedExtension { .. })
    ));
    assert!(matches!(
        save_tags(&path, &[TagEdit::set_title("x")]),
        Err(TagsError::UnrecognizedExtension { .. })
    ));
}

// ---------------------------------------------------------------------------
// Tag reads
// ---------------------------------------------------------------------------

/// Each fixture reads the values it was tagged with, its MusicBrainz ids
/// included (they feed identity); the tagged ones carry a cover.
#[test]
fn fixtures_read_their_tags() {
    let read = |name: &str| -> AudioTag { tags::read_tags(track_file(&fixture(name))).unwrap().0 };

    let name = "flac_full_01.flac";
    let tag = read(name);
    assert_eq!(tag.title, "Airbag", "{name}");
    assert_eq!(tag.artist, "Radiohead", "{name}");
    assert_eq!(tag.album, "OK Computer", "{name}");
    assert_eq!(tag.album_artist.as_deref(), Some("Radiohead"), "{name}");
    assert_eq!(tag.track_number, 1, "{name}");
    assert_eq!(tag.disc_number, 1, "{name}");
    assert_eq!(tag.year, Some(1997), "{name}");
    assert_eq!(tag.genre.as_deref(), Some("Alternative Rock"), "{name}");
    assert_eq!(
        tag.musicbrainz_release_group_id.as_deref(),
        Some("b1392450-e666-3926-a536-22c65f834433"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_release_id.as_deref(),
        Some("0da3b3e3-1111-4444-8888-aaaaaaaaaaaa"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_recording_id.as_deref(),
        Some("rec-airbag-0001"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_artist_id.as_deref(),
        Some("a74b1b7f-71a5-4011-9441-d0b5e4122711"),
        "{name}"
    );
    assert_eq!(tag.acoustid_id.as_deref(), Some("ac-airbag-0001"), "{name}");
    assert!(!tag.compilation, "{name}");
    // A DATE with no original date is not a release date.
    assert_eq!(tag.edition.release_date, None, "{name}");

    let name = "flac_cjk_01.flac";
    let cjk = read(name);
    assert_eq!(cjk.title, "桃源へ", "{name}");
    assert_eq!(cjk.artist, "ユキ", "{name}");
    assert_eq!(cjk.album, "望厚", "{name}");

    let name = "flac_compilation_01.flac";
    let compilation = read(name);
    assert!(compilation.compilation, "{name}");
    assert_eq!(
        compilation.album_artist.as_deref(),
        Some("Various Artists"),
        "{name}"
    );

    let name = "flac_only_release_mbid.flac";
    let only_release = read(name);
    assert_eq!(
        only_release.musicbrainz_release_id.as_deref(),
        Some("rel-only-0001"),
        "{name}"
    );
    assert_eq!(only_release.musicbrainz_release_group_id, None, "{name}");

    let name = "flac_no_tags.flac";
    let bare = read(name);
    assert_eq!(bare.title, "", "{name}");
    assert_eq!(bare.artist, "", "{name}");
    assert_eq!(bare.album, "", "{name}");
    assert_eq!(bare.track_number, 0, "{name}");
    assert_eq!(bare.disc_number, 1, "{name}");

    let name = "mp3_full_01.mp3";
    let tag = read(name);
    assert_eq!(tag.title, "One", "{name}");
    assert_eq!(tag.artist, "U2", "{name}");
    assert_eq!(tag.album, "Achtung Baby", "{name}");
    assert_eq!(tag.track_number, 3, "{name}");
    assert_eq!(tag.year, Some(1991), "{name}");
    assert_eq!(tag.edition.release_date, None, "{name}");
    assert_eq!(tag.genre.as_deref(), Some("Rock"), "{name}");
    assert_eq!(
        tag.musicbrainz_recording_id.as_deref(),
        Some("rec-one-0003"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_release_group_id.as_deref(),
        Some("rg-achtung-0001"),
        "{name}"
    );

    let name = "m4a_full_01.m4a";
    let tag = read(name);
    assert_eq!(tag.title, "Teardrop", "{name}");
    assert_eq!(tag.artist, "Massive Attack", "{name}");
    assert_eq!(tag.album, "Mezzanine", "{name}");
    assert_eq!(tag.track_number, 4, "{name}");
    assert_eq!(tag.year, Some(1998), "{name}");
    // An MP4 ©day is the release date.
    assert_eq!(tag.edition.release_date.as_deref(), Some("1998"), "{name}");
    assert_eq!(
        tag.musicbrainz_recording_id.as_deref(),
        Some("rec-teardrop-0004"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_release_group_id.as_deref(),
        Some("rg-mezzanine-0001"),
        "{name}"
    );

    let name = "management_full.mp3";
    let tag = read(name);
    assert_eq!(tag.title, "Management Track", "{name}");
    assert_eq!(tag.artist, "Alpha feat. Beta", "{name}");
    assert_eq!(tag.album, "Management Album", "{name}");
    assert_eq!(tag.album_artist.as_deref(), Some("Alpha"), "{name}");
    assert_eq!(tag.track_number, 2, "{name}");
    assert_eq!(tag.disc_number, 1, "{name}");
    assert_eq!(tag.year, Some(2024), "{name}");
    assert!(tag.compilation, "{name}");
    assert_eq!(tag.genres, vec!["Electronic", "Ambient"], "{name}");
    assert_eq!(tag.genre.as_deref(), Some("Electronic; Ambient"), "{name}");
    assert_eq!(
        tag.title_sort.as_deref(),
        Some("Management Track, The"),
        "{name}"
    );
    assert_eq!(tag.artist_sort.as_deref(), Some("Alpha, The"), "{name}");
    assert_eq!(
        tag.disc_subtitle.as_deref(),
        Some("Main Programme"),
        "{name}"
    );
    assert_eq!(tag.original_release_date.as_deref(), Some("2020"), "{name}");
    // Picard's layout: the date beside an earlier original date.
    assert_eq!(
        tag.edition.release_date.as_deref(),
        Some("2024-03-02"),
        "{name}"
    );
    assert_eq!(tag.artists.len(), 2, "{name}");
    let credit: &AudioArtistCredit = &tag.artists[0];
    assert_eq!(credit.name, "Alpha", "{name}");
    assert_eq!(
        credit.musicbrainz_artist_id.as_deref(),
        Some("10000000-0000-4000-8000-000000000005"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_recording_id.as_deref(),
        Some("10000000-0000-4000-8000-000000000003"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_release_track_id.as_deref(),
        Some("10000000-0000-4000-8000-000000000004"),
        "{name}"
    );
    assert_eq!(
        id3_work(&fixture(name)).as_deref(),
        Some("Example Work"),
        "{name}"
    );

    let name = "management_full.flac";
    let tag = read(name);
    assert_eq!(tag.title, "Management Track", "{name}");
    assert_eq!(tag.artists.len(), 2, "{name}");
    assert_eq!(tag.genres, vec!["Electronic", "Ambient"], "{name}");
    assert_eq!(tag.track_number, 2, "{name}");
    assert_eq!(tag.year, Some(2024), "{name}");
    assert!(tag.compilation, "{name}");
    assert_eq!(tag.release_type.as_deref(), Some("Album"), "{name}");
    assert_eq!(
        tag.edition.release_date.as_deref(),
        Some("2024-03-02"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_recording_id.as_deref(),
        Some("10000000-0000-4000-8000-000000000003"),
        "{name}"
    );

    for name in ["management_full.ogg", "management_full.opus"] {
        let tag = read(name);
        assert_eq!(tag.title, "Management Track", "{name}");
        assert_eq!(tag.artists.len(), 2, "{name}");
        assert_eq!(tag.genres, vec!["Electronic", "Ambient"], "{name}");
        assert_eq!(
            tag.edition.release_date.as_deref(),
            Some("2024-03-02"),
            "{name}"
        );
        assert_eq!(
            tag.musicbrainz_recording_id.as_deref(),
            Some("10000000-0000-4000-8000-000000000003"),
            "{name}"
        );
    }

    let name = "management_full.m4a";
    let tag = read(name);
    assert_eq!(tag.title, "Management Track", "{name}");
    assert_eq!(tag.artist, "Alpha feat. Beta", "{name}");
    assert_eq!(tag.track_number, 2, "{name}");
    assert_eq!(tag.disc_number, 1, "{name}");
    assert_eq!(tag.year, Some(2024), "{name}");
    assert!(tag.compilation, "{name}");
    assert_eq!(tag.artists.len(), 2, "{name}");
    assert_eq!(tag.genres, vec!["Electronic", "Ambient"], "{name}");
    assert_eq!(tag.artist_sort.as_deref(), Some("Alpha, The"), "{name}");
    assert_eq!(
        tag.disc_subtitle.as_deref(),
        Some("Main Programme"),
        "{name}"
    );
    assert_eq!(
        tag.edition.release_date.as_deref(),
        Some("2024-03-02"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_recording_id.as_deref(),
        Some("10000000-0000-4000-8000-000000000003"),
        "{name}"
    );
    assert_eq!(
        tag.musicbrainz_release_track_id.as_deref(),
        Some("10000000-0000-4000-8000-000000000004"),
        "{name}"
    );

    let name = "management_full.wav";
    let id3 = read(name);
    assert_eq!(id3.title, "Management Track", "{name}");
    assert_eq!(id3.track_number, 2, "{name}");
    assert_eq!(
        id3.musicbrainz_recording_id.as_deref(),
        Some("10000000-0000-4000-8000-000000000003"),
        "{name}"
    );

    let name = "management_full_riff.wav";
    let riff = read(name);
    assert_eq!(riff.title, "RIFF Management Track", "{name}");
    assert_eq!(riff.artist, "Alpha feat. Beta", "{name}");
    assert_eq!(riff.album, "RIFF Management Album", "{name}");
    assert_eq!(riff.track_number, 2, "{name}");
    assert_eq!(riff.year, Some(2024), "{name}");
    assert_eq!(riff.genre.as_deref(), Some("Electronic"), "{name}");

    // AAC tag reads are best effort: core fields only.
    let name = "management_full.aac";
    let tag = read(name);
    assert_eq!(tag.title, "Management Track", "{name}");
    assert_eq!(tag.artist, "Alpha feat. Beta", "{name}");
    assert_eq!(tag.album, "Management Album", "{name}");
    assert_eq!(tag.track_number, 2, "{name}");
    assert_eq!(tag.disc_number, 1, "{name}");

    for name in [
        "management_full.mp3",
        "management_full.flac",
        "management_full.m4a",
        "management_full.ogg",
        "management_full.opus",
    ] {
        let art = tags::read_cover_art(track_file(&fixture(name))).unwrap();
        assert!(art.is_some(), "{name} should carry cover art");
        assert!(!art.unwrap().is_empty(), "{name}");
    }
    assert_eq!(
        tags::read_cover_art(track_file(&fixture("flac_no_tags.flac"))).unwrap(),
        None,
        "flac_no_tags.flac"
    );

    // Semicolon-joined genre tags split on read into `AudioTag.genres`
    // (trimmed, empties and case-folded duplicates dropped), while
    // `AudioTag.genre` stays built from the raw values unchanged, slashes and
    // commas stay whole, non-genre fields never split, and the tag editor's
    // document reader keeps seeing the raw tag unchanged.
    let (_tight_dir, tight_path) = temp_copy("flac_no_tags.flac", "tags-joined-tight");
    save_tags(
        &tight_path,
        &[TagEdit::new(TagField::Genre, vec!["Rock;Pop".to_owned()])],
    )
    .expect("save tight joined genre");
    let tight = tags::read_tags(track_file(&tight_path))
        .expect("scan read")
        .0;
    assert_eq!(tight.genres, vec!["Rock", "Pop"]);
    assert_eq!(
        tight.genre.as_deref(),
        Some("Rock;Pop"),
        "AudioTag.genre must keep the raw text unchanged"
    );
    let tight_doc = tags::read_document(track_file(&tight_path)).expect("editor read");
    assert_eq!(
        tight_doc.values.get(&TagField::Genre).map(Vec::as_slice),
        Some(&["Rock;Pop".to_owned()][..])
    );

    let (_joined_dir, joined_path) = temp_copy("flac_no_tags.flac", "tags-joined-genres");
    save_tags(
        &joined_path,
        &[
            TagEdit::new(
                TagField::Genre,
                vec![
                    "Rock; Pop".to_owned(),
                    "A;;B; ".to_owned(),
                    "Rock; rock".to_owned(),
                    "Hip-Hop/Rap".to_owned(),
                    "Folk, World, & Country".to_owned(),
                ],
            ),
            TagEdit::new(TagField::Artist, vec!["Alpha; Beta".to_owned()]),
        ],
    )
    .expect("save joined genres");
    let scanned = tags::read_tags(track_file(&joined_path))
        .expect("scan read")
        .0;
    assert_eq!(
        scanned.genres,
        vec![
            "Rock",
            "Pop",
            "A",
            "B",
            "Hip-Hop/Rap",
            "Folk, World, & Country",
        ]
    );
    assert_eq!(
        scanned.artist, "Alpha; Beta",
        "only genres split on semicolon, never artists"
    );
    let doc = tags::read_document(track_file(&joined_path)).expect("editor read");
    assert_eq!(
        doc.values.get(&TagField::Genre).map(Vec::as_slice),
        Some(
            &[
                "Rock; Pop".to_owned(),
                "A;;B; ".to_owned(),
                "Rock; rock".to_owned(),
                "Hip-Hop/Rap".to_owned(),
                "Folk, World, & Country".to_owned(),
            ][..]
        ),
        "tag editor must still see the raw genre values"
    );
}

/// A track path that is a link is never read through: a library folder's
/// writer can point one anywhere, or swap in a FIFO that would hang the
/// read. Every reader a scan, a landing or an analysis uses opens the
/// file without following its last component.
#[test]
fn track_readers_refuse_a_link() {
    let dir = ScratchDir::new("tags-link");
    for name in [
        "management_full.mp3",
        "management_full.flac",
        "management_full.aac",
    ] {
        let real = std::fs::canonicalize(fixture(name)).unwrap();
        let link = dir.join(name);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let format = format_for_path(&link).unwrap();
        assert!(
            tags::read_tags(track_file(&link)).is_err(),
            "{name}: read_tags"
        );
        assert!(
            tags::read::read_scan_metadata(track_file(&link), format).is_err(),
            "{name}: read_scan_metadata"
        );
        assert!(tags::probe(track_file(&link)).is_err(), "{name}: probe");
        assert!(
            tags::read_cover_art(track_file(&link)).is_err(),
            "{name}: read_cover_art"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        assert!(
            tags::loudness::analyse_cached(track_file(&link), deadline).is_err(),
            "{name}: analyse_cached"
        );
        if format == AudioFormat::Mp3 {
            assert!(
                tags::mpeg_length::length_measured(track_file(&link)).is_err(),
                "{name}: length_measured"
            );
        }
    }
}

/// Every reader opens a file beneath its library folder, which may itself
/// be a link, and follows no link below it: a folder on the way swapped for
/// a link to outside is refused, while the same files read through a real
/// folder. The tag editor, a preview, a scan, a publish's re-read, a
/// fingerprint and the lyrics read all go through these.
#[test]
fn track_readers_refuse_a_linked_folder() {
    let dir = ScratchDir::new("tags-linked-folder");
    let (music, outside) = (dir.join("music"), dir.join("outside"));
    std::fs::create_dir_all(outside.join("Album")).unwrap();
    for name in ["management_full.mp3", "management_full.flac"] {
        std::fs::copy(fixture(name), outside.join("Album").join(name)).unwrap();
    }
    std::fs::write(
        outside.join("Album/management_full.lrc"),
        "[00:01.00]Words\n",
    )
    .unwrap();
    std::fs::create_dir_all(music.join("Artist")).unwrap();
    std::os::unix::fs::symlink(&music, dir.join("music-link")).unwrap();

    // Each reader, answering whether it read the file.
    let reads = |file: tags::TrackFile<'_>| -> Vec<(&str, bool)> {
        let format = format_for_path(file.path()).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut reads = vec![
            ("read_tags", tags::read_tags(file).is_ok()),
            (
                "read_scan_metadata",
                tags::read::read_scan_metadata(file, format).is_ok(),
            ),
            ("probe", tags::probe(file).is_ok()),
            ("read_cover_art", tags::read_cover_art(file).is_ok()),
            (
                "analyse_cached",
                tags::loudness::analyse_cached(file, deadline).is_ok(),
            ),
            ("read_document", tags::read_document(file).is_ok()),
            (
                "tags_kept",
                tags::save::tags_kept(file, PicturesPlan::Untouched).is_ok(),
            ),
            (
                "document_from_file",
                droppedneedle_library::publish::staging::document_from_file(file).is_ok(),
            ),
            (
                "generate_fingerprint",
                tags::generate_fingerprint(file).is_ok(),
            ),
        ];
        if format == AudioFormat::Mp3 {
            reads.push((
                "length_measured",
                tags::mpeg_length::length_measured(file).is_ok(),
            ));
            reads.push((
                "id3_lands_as_v23",
                tags::save::id3_lands_as_v23(file).is_ok(),
            ));
        } else {
            reads.push((
                "read_file_lyrics",
                tags::lyrics::read_file_lyrics(file).is_some(),
            ));
        }
        reads
    };

    // A folder below the library folder swapped for a link to outside.
    std::os::unix::fs::symlink(&outside, music.join("Artist/Linked")).unwrap();
    for name in ["management_full.mp3", "management_full.flac"] {
        let path = music.join("Artist/Linked/Album").join(name);
        for (reader, read) in reads(tags::TrackFile::new(&music, &path)) {
            assert!(!read, "{name}: {reader} read through a linked folder");
        }
    }

    // The same files in a real folder read, the library folder itself
    // reached through a link.
    std::fs::remove_file(music.join("Artist/Linked")).unwrap();
    std::fs::rename(&outside, music.join("Artist/Linked")).unwrap();
    let root = dir.join("music-link");
    for name in ["management_full.mp3", "management_full.flac"] {
        let path = root.join("Artist/Linked/Album").join(name);
        for (reader, read) in reads(tags::TrackFile::new(&root, &path)) {
            assert!(read, "{name}: {reader} reads through a real folder");
        }
    }
}

/// The reader says whether a file's artist names came from the list keys
/// (ARTISTS, ALBUMARTISTS), the only names that line up with the
/// MusicBrainz artist ids one for one. An ID3v2.3 file with joined
/// `ARTISTS` and matching distinct UUIDs aligns cleanly, while one without
/// matching UUIDs stays unaligned.
#[test]
fn artist_lists_say_where_their_names_came_from() {
    let uuid = |id: &String| id.len() == 36 && uuid::Uuid::parse_str(id).is_ok();
    for name in [
        "management_full.flac",
        "management_full.mp3",
        "management_full.m4a",
    ] {
        let (tag, _) = tags::read_tags(track_file(&fixture(name))).unwrap();
        assert!(tag.artists_listed, "{name}");
        assert_eq!(tag.artists.len(), 2, "{name}");
        assert_eq!(tag.musicbrainz_artist_ids.len(), 2, "{name}");
        assert!(tag.musicbrainz_artist_ids.iter().all(uuid), "{name}");
        // The fixtures carry ALBUMARTIST but no ALBUMARTISTS list.
        assert!(!tag.album_artists_listed, "{name}");
    }

    let (plain, _) = tags::read_tags(track_file(&fixture("flac_full_01.flac"))).unwrap();
    assert!(!plain.artists_listed);
    assert!(!plain.album_artists_listed);

    // `management_full_v23.mp3` stores Picard-style `; `-joined `Artists` and
    // `MusicBrainz Artist Id` with 2 distinct valid UUIDs, so scan recovers
    // them aligned.
    let (v23, _) = tags::read_tags(track_file(&fixture("management_full_v23.mp3"))).unwrap();
    assert!(v23.artists_listed);
    assert_eq!(v23.artists.len(), 2, "{:?}", v23.artists);
    assert_eq!(
        v23.musicbrainz_artist_ids.len(),
        2,
        "{:?}",
        v23.musicbrainz_artist_ids
    );
    assert!(v23.musicbrainz_artist_ids.iter().all(uuid));
    assert_eq!(
        v23.musicbrainz_artist_id.as_deref(),
        Some(v23.musicbrainz_artist_ids[0].as_str())
    );

    // Without matching UUIDs, or when a name itself holds `/` so segment counts
    // disagree, a pure v2.3 list stays unsplit and unaligned.
    let (_d1, no_mbids) = v23_file(
        "tags-v23-unaligned-no-mbid",
        &[
            ("TIT2", &latin1(&["Song"])),
            ("TXXX", &latin1(&["ARTISTS", "Alpha/Beta"])),
        ],
    );
    let (tag_no_mbids, _) = tags::read_tags(track_file(&no_mbids)).unwrap();
    let aligned_no_mbids = tag_no_mbids.artists_listed
        && tag_no_mbids.artists.len() == tag_no_mbids.musicbrainz_artist_ids.len()
        && !tag_no_mbids.musicbrainz_artist_ids.is_empty()
        && tag_no_mbids.musicbrainz_artist_ids.iter().all(uuid);
    assert!(!aligned_no_mbids);
    assert_eq!(tag_no_mbids.artists.len(), 1);
    assert_eq!(tag_no_mbids.artists[0].name, "Alpha/Beta");

    let (_d2, mismatched) = v23_file(
        "tags-v23-unaligned-slash-name",
        &[
            ("TIT2", &latin1(&["Song"])),
            ("TXXX", &latin1(&["ARTISTS", "AC/DC/Guest"])),
            (
                "TXXX",
                &latin1(&[
                    "MusicBrainz Artist Id",
                    "10000000-0000-4000-8000-000000000001/10000000-0000-4000-8000-000000000002",
                ]),
            ),
        ],
    );
    let (tag_mismatched, _) = tags::read_tags(track_file(&mismatched)).unwrap();
    let aligned_mismatched = tag_mismatched.artists_listed
        && tag_mismatched.artists.len() == tag_mismatched.musicbrainz_artist_ids.len()
        && tag_mismatched.musicbrainz_artist_ids.iter().all(uuid);
    assert!(!aligned_mismatched);
    assert_eq!(tag_mismatched.artists.len(), 1);
    assert_eq!(tag_mismatched.artists[0].name, "AC/DC/Guest");
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// Mutagen-oracle durations for the fixtures (seconds).
const ORACLE_DURATIONS: &[(&str, f64)] = &[
    ("management_full.flac", 0.30),
    ("management_full.mp3", 0.3396),
    ("management_full.ogg", 0.30),
    ("management_full.opus", 0.30),
    ("management_full.m4a", 0.3232),
    ("management_full.wav", 0.30),
    ("flac_full_01.flac", 0.30),
    ("mp3_full_01.mp3", 0.3396),
    ("m4a_full_01.m4a", 0.3232),
];

/// Probe numbers per fixture: durations near the mutagen oracle, sample
/// rates, bit depths (none for lossy containers), bitrates and sizes.
#[test]
fn probe_reads_each_fixture() {
    for (name, oracle) in ORACLE_DURATIONS {
        let info = tags::probe(track_file(&fixture(name))).unwrap();
        let drift = (info.duration_seconds - oracle).abs() / oracle;
        assert!(
            drift < 0.25,
            "{name}: {}s vs oracle {oracle}s",
            info.duration_seconds
        );
        assert_eq!(info.channels, 2, "{name}");
    }

    let flac: AudioInfo = tags::probe(track_file(&fixture("management_full.flac"))).unwrap();
    assert_eq!(flac.sample_rate, 44100, "flac");
    assert_eq!(flac.bit_depth, Some(16), "flac");
    assert_eq!(flac.file_format, "flac", "flac");

    let opus = tags::probe(track_file(&fixture("management_full.opus"))).unwrap();
    assert_eq!(opus.sample_rate, 48000, "opus");
    assert_eq!(opus.bit_depth, None, "opus");

    let wav = tags::probe(track_file(&fixture("management_full.wav"))).unwrap();
    assert_eq!(wav.bit_depth, Some(16), "wav");

    // Lossy containers suppress bit depth, including AAC-backed M4A.
    for name in [
        "management_full.mp3",
        "management_full.m4a",
        "management_full.ogg",
        "management_full.aac",
    ] {
        let info = tags::probe(track_file(&fixture(name))).unwrap();
        assert_eq!(info.bit_depth, None, "{name}");
        assert!(info.bitrate > 0, "{name}");
    }
    let size = std::fs::metadata(fixture("management_full.flac"))
        .unwrap()
        .len();
    assert_eq!(flac.file_size_bytes, size, "flac");

    // ADTS: mutagen cannot even parse this file (length 0); the
    // demux-count fallback must still land in a sane band.
    let info = tags::probe(track_file(&fixture("management_full.aac"))).unwrap();
    assert_eq!(info.sample_rate, 44100, "aac");
    assert_eq!(info.channels, 2, "aac");
    assert!(
        (0.2..0.5).contains(&info.duration_seconds),
        "ADTS duration {}",
        info.duration_seconds
    );

    // An MP4 above 65,535 Hz whose sample entry writes sample rate 0
    // recovers its real rate from the decoder.
    let high_rate = tags::probe(track_file(&fixture("sound/aac_96k_zero_rate.m4a"))).unwrap();
    assert_eq!(high_rate.sample_rate, 96_000, "96k zero-rate m4a");
    assert!(
        high_rate.duration_seconds.is_finite() && (high_rate.duration_seconds - 4.0).abs() < 0.5,
        "96k zero-rate m4a duration {}",
        high_rate.duration_seconds
    );
    assert!(high_rate.bitrate > 0, "96k zero-rate m4a bitrate");
}

// ---------------------------------------------------------------------------
// Fingerprint
// ---------------------------------------------------------------------------

#[test]
fn fingerprint_is_deterministic_and_well_formed() {
    for name in [
        "management_full.flac",
        "management_full.mp3",
        "management_full.m4a",
        "management_full.ogg",
        "management_full.opus",
        "management_full.wav",
        "management_full.aac",
    ] {
        let path = fixture(name);
        let first: Fingerprint = tags::generate_fingerprint(track_file(&path)).unwrap();
        let second = tags::generate_fingerprint(track_file(&path)).unwrap();
        assert_eq!(first, second, "{name} must be deterministic");
        assert!(!first.fingerprint.is_empty(), "{name}");
        // URL-safe base64 without padding: never `+`, `/`, or `=`.
        assert!(
            first.fingerprint.bytes().all(|byte| matches!(
                byte,
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'
            )),
            "{name}: {}",
            first.fingerprint
        );
        // test2 preset: compressed form opens with algorithm byte 1.
        assert!(
            first.fingerprint.starts_with("AQ"),
            "{name}: {}",
            first.fingerprint
        );
        assert!(!first.partial_decode, "{name}");
        let info = tags::probe(track_file(&path)).unwrap();
        assert_eq!(
            first.duration_seconds, info.duration_seconds as u32,
            "{name}"
        );
    }
}

/// Streaming Chromaprint decode skips corrupt packets (preserving `DecodeError`
/// continue semantics), keeps decoding frames after the corrupt window, and
/// reports `partial_decode = true` instead of failing.
#[test]
fn fingerprint_streaming_survives_corrupt_packet_and_marks_partial_decode() {
    // Use `mp3_vbr_no_xing.mp3` (raw MPEG frames with no Xing frame-count cap)
    // repeated 32x so both the prefix before the corrupt window and the tail
    // after it span multiple Chromaprint sub-fingerprint windows.
    let (_dir, base_path) = temp_copy("mp3_vbr_no_xing.mp3", "fp-corrupt-packet");
    let orig = std::fs::read(&base_path).unwrap();
    let tail = mp3_audio_tail(&orig);
    let header_len = orig.len() - tail.len();
    let mut extended = Vec::with_capacity(header_len + tail.len() * 32);
    extended.extend_from_slice(&orig[..header_len]);
    for _ in 0..32 {
        extended.extend_from_slice(tail);
    }
    let mid = header_len + tail.len() * 16;
    let truncated_path = base_path.with_file_name("truncated.mp3");
    std::fs::write(&truncated_path, &extended[..mid]).unwrap();

    let mut corrupt = extended;
    // Keep the 4-byte MPEG frame sync header at `mid` intact so the demuxer
    // hands the packet to the MP3 decoder, and corrupt its side-info / Huffman
    // payload so `decoder.decode` hits `DecodeError`, marks `partial_decode`,
    // and recovers on the following frames.
    let payload_start = (mid + 4).min(corrupt.len());
    let payload_end = (mid + 40).min(corrupt.len());
    for byte in &mut corrupt[payload_start..payload_end] {
        *byte = 0xFF;
    }
    std::fs::write(&base_path, &corrupt).unwrap();

    let fp_truncated = tags::generate_fingerprint(track_file(&truncated_path))
        .expect("truncated prefix must fingerprint");
    let fp_corrupt = tags::generate_fingerprint(track_file(&base_path))
        .expect("corrupt mid-stream MP3 packet must still produce a fingerprint");
    assert!(!fp_corrupt.fingerprint.is_empty());
    assert!(
        fp_corrupt.partial_decode,
        "skipped corrupt packet must set partial_decode = true"
    );
    assert!(
        fp_corrupt.raw_items > fp_truncated.raw_items && fp_truncated.raw_items > 0,
        "streaming decode must continue past the corrupt window (corrupt raw_items={}, truncated raw_items={})",
        fp_corrupt.raw_items,
        fp_truncated.raw_items,
    );
    assert_ne!(
        fp_corrupt.fingerprint, fp_truncated.fingerprint,
        "decoded samples after the corrupt window must contribute to the fingerprint"
    );
}

// ---------------------------------------------------------------------------
// Save wrapper: preservation round-trips
// ---------------------------------------------------------------------------

/// A title save, per format, keeps unknown and custom tags, the vendor,
/// the total spellings, the cover and the audio; an untagged FLAC gains
/// its title.
#[test]
fn title_save_keeps_other_tags_and_audio() {
    // MP3: unknown frames planted by splicing raw frames (lofty's own save
    // cannot plant them while #732 is open).
    let (_scratch, path) = temp_copy("management_full.mp3", "mp3-roundtrip");
    let before = std::fs::read(&path).unwrap();
    let audio_before = mp3_audio_tail(&before).to_vec();
    let mut txxx = vec![3u8];
    txxx.extend_from_slice(b"ZZZ_UNHEARD_OF\0mystery");
    let mut wxxx = vec![3u8];
    wxxx.extend_from_slice(b"ZZZ_LINK\0https://example.invalid/");
    let mut priv_frame = b"com.example\0".to_vec();
    priv_frame.extend_from_slice(b"opaque");
    id3_inject_frames(
        &path,
        &[("TXXX", &txxx), ("PRIV", &priv_frame), ("WXXX", &wxxx)],
    );

    let report: SaveReport = save_tags(&path, &[TagEdit::set_title("WRAP TITLE")]).unwrap();
    assert_eq!(report.id3_version.as_deref(), Some("2.4"), "mp3");

    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(tag.title, "WRAP TITLE", "mp3");
    assert_eq!(tag.artist, "Alpha feat. Beta", "mp3");
    assert_eq!(tag.artists.len(), 2, "mp3");
    assert_eq!(tag.genres, vec!["Electronic", "Ambient"], "mp3");
    assert_eq!(
        tag.musicbrainz_recording_id.as_deref(),
        Some("10000000-0000-4000-8000-000000000003"),
        "mp3"
    );
    // Sentinels: WORK, CUSTOM_KEEP, unknowns, multi-values, desc case.
    assert_eq!(id3_work(&path).as_deref(), Some("Example Work"), "mp3");
    assert_eq!(
        id3_user_text(&path, "CUSTOM_KEEP"),
        vec!["opaque local value".to_owned()],
        "mp3"
    );
    assert_eq!(
        id3_user_text(&path, "ZZZ_UNHEARD_OF"),
        vec!["mystery".to_owned()],
        "mp3"
    );
    // Multi-values and description case on the wire: lofty's native
    // view renames known descriptions and truncates several text
    // frames, so only the bytes tell the truth here.
    let saved = std::fs::read(&path).unwrap();
    for needle in [
        b"Artists\0Alpha\0Beta".as_slice(),
        b"Alpha, The\0Beta, The".as_slice(),
        b"WORK\0Example Work".as_slice(),
        b"CUSTOM_KEEP\0opaque local value".as_slice(),
    ] {
        assert!(
            saved.windows(needle.len()).any(|window| window == needle),
            "mp3: missing {needle:?}"
        );
    }
    let byte_report = inspect_id3_bytes(&saved).unwrap();
    assert!(byte_report.frame_ids.contains(&"PRIV".to_owned()), "mp3");
    assert!(byte_report.frame_ids.contains(&"WXXX".to_owned()), "mp3");
    // Cover and audio untouched.
    let art_before = tags::read_cover_art(track_file(&fixture("management_full.mp3"))).unwrap();
    assert_eq!(
        tags::read_cover_art(track_file(&path)).unwrap(),
        art_before,
        "mp3"
    );
    assert_eq!(
        mp3_audio_tail(&std::fs::read(&path).unwrap()),
        audio_before,
        "mp3"
    );

    // FLAC: an unknown field planted by splicing the raw pair (a lofty
    // save would drop the unknowns it cannot see).
    let (_scratch, path) = temp_copy("management_full.flac", "flac-roundtrip");
    let audio_before = flac_audio_tail(&std::fs::read(&path).unwrap()).to_vec();
    let vendor_before = vorbis_vendor(&path);
    flac_inject_pairs(&path, &[("ZZZ_UNHEARD_OF_FIELD", "mystery")]);

    save_tags(&path, &[TagEdit::set_title("WRAP TITLE")]).unwrap();

    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(tag.title, "WRAP TITLE", "flac");
    assert_eq!(tag.artists.len(), 2, "flac");
    assert_eq!(
        vorbis_values(&path, "CUSTOM_KEEP"),
        vec!["opaque local value"],
        "flac"
    );
    assert_eq!(
        vorbis_values(&path, "ZZZ_UNHEARD_OF_FIELD"),
        vec!["mystery"],
        "flac"
    );
    // TOTALTRACKS/TOTALDISCS spelling, not lofty's TRACKTOTAL/DISCTOTAL.
    assert_eq!(vorbis_values(&path, "TOTALTRACKS"), vec!["9"], "flac");
    assert_eq!(vorbis_values(&path, "TOTALDISCS"), vec!["2"], "flac");
    assert!(vorbis_values(&path, "TRACKTOTAL").is_empty(), "flac");
    assert_eq!(vorbis_vendor(&path), vendor_before, "flac");
    assert_eq!(
        flac_audio_tail(&std::fs::read(&path).unwrap()),
        audio_before,
        "flac"
    );

    for name in [
        "management_full.ogg",
        "management_full.opus",
        "management_full.m4a",
    ] {
        let (_scratch, path) = temp_copy(name, "roundtrip");
        let info_before = tags::probe(track_file(&path)).unwrap();
        save_tags(&path, &[TagEdit::set_title("WRAP TITLE")]).unwrap();
        let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
        assert_eq!(tag.title, "WRAP TITLE", "{name}");
        assert_eq!(tag.artists.len(), 2, "{name}");
        // CUSTOM_KEEP bytes still in the file.
        let bytes = std::fs::read(&path).unwrap();
        let needle = b"opaque local value";
        assert!(
            bytes.windows(needle.len()).any(|window| window == needle),
            "{name} lost CUSTOM_KEEP"
        );
        let info_after = tags::probe(track_file(&path)).unwrap();
        assert_eq!(info_after.sample_rate, info_before.sample_rate, "{name}");
        assert_eq!(info_after.channels, info_before.channels, "{name}");
        assert!(
            (info_after.duration_seconds - info_before.duration_seconds).abs() < 0.01,
            "{name}"
        );
    }

    // A FLAC with no comment block at all gains one holding the title.
    let (_scratch, path) = temp_copy("management_full.flac", "untagged");
    flac_strip_comments(&path);
    save_tags(&path, &[TagEdit::set_title("Fresh Title")]).unwrap();
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(tag.title, "Fresh Title", "untagged flac");
}

// ---------------------------------------------------------------------------
// Save wrapper: an ID3v2.3 tag holding ID3v2.4 frames is saved as v2.4
// ---------------------------------------------------------------------------

const MIXED_V23: &str = "management_full_v23.mp3";

/// A tagless MP3 whose audio holds the bytes of an ID3v2 header within
/// its first kilobyte gains a tag in front of byte 0, and keeps every
/// audio byte: the save never takes that header for a tag and splices
/// away the audio before it.
#[test]
fn tagless_mp3_with_id3_bytes_in_its_audio_keeps_its_audio() {
    let (_scratch, path) = temp_copy("management_full.mp3", "mp3-stray-id3");
    let mut audio = mp3_audio_tail(&std::fs::read(&path).unwrap()).to_vec();
    audio[400..410].copy_from_slice(b"ID3\x04\x00\x00\x00\x00\x00\x00");
    std::fs::write(&path, &audio).unwrap();

    save_tags(&path, &[TagEdit::set_title("STRAY")]).unwrap();

    assert_eq!(after_id3v2(&path), audio);
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(tag.title, "STRAY");
}

/// A tagless MP3 with other bytes before its first frame, as stream rips
/// have, still saves a title and keeps every byte after the new tag.
#[test]
fn tagless_mp3_with_junk_before_its_first_frame_saves() {
    let (_scratch, path) = temp_copy("management_full.mp3", "mp3-junk-start");
    let mut bytes = vec![0u8; 300];
    bytes.extend_from_slice(mp3_audio_tail(&std::fs::read(&path).unwrap()));
    std::fs::write(&path, &bytes).unwrap();

    save_tags(&path, &[TagEdit::set_title("JUNK")]).unwrap();

    assert_eq!(after_id3v2(&path), bytes);
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(tag.title, "JUNK");
}

/// Each OGG stream's packets, by serial, in the order the streams start.
fn ogg_streams(bytes: &[u8]) -> Vec<(u32, Vec<Vec<u8>>)> {
    let mut streams: Vec<(u32, Vec<Vec<u8>>)> = Vec::new();
    let mut assembly = Vec::new();
    let mut offset = 0;
    while offset < bytes.len() {
        assert_eq!(&bytes[offset..offset + 4], b"OggS");
        let serial = u32::from_le_bytes(bytes[offset + 14..offset + 18].try_into().unwrap());
        if streams.last().is_none_or(|(last, _)| *last != serial) {
            streams.push((serial, Vec::new()));
        }
        let segments = bytes[offset + 26] as usize;
        let mut data = offset + 27 + segments;
        for len in &bytes[offset + 27..offset + 27 + segments] {
            let len = *len as usize;
            assembly.extend_from_slice(&bytes[data..data + len]);
            if len < 255 {
                streams
                    .last_mut()
                    .unwrap()
                    .1
                    .push(std::mem::take(&mut assembly));
            }
            data += len;
        }
        offset = data;
    }
    streams
}

/// A chained OGG file (a second stream after the first ends) saves a
/// title on its first stream, and every audio packet of both streams
/// comes through.
#[test]
fn chained_ogg_saves_and_keeps_both_streams() {
    for name in ["management_full.ogg", "management_full.opus"] {
        let (_scratch, path) = temp_copy(name, "ogg-chained");
        let first = std::fs::read(&path).unwrap();
        let mut second = first.clone();
        let mut offset = 0;
        while offset < second.len() {
            let serial = u32::from_le_bytes(second[offset + 14..offset + 18].try_into().unwrap());
            second[offset + 14..offset + 18].copy_from_slice(&(serial ^ 1).to_le_bytes());
            let segments = second[offset + 26] as usize;
            let data: usize = second[offset + 27..offset + 27 + segments]
                .iter()
                .map(|len| *len as usize)
                .sum();
            offset += 27 + segments + data;
        }
        let mut chained = first;
        chained.extend_from_slice(&second);
        std::fs::write(&path, &chained).unwrap();
        let before = ogg_streams(&chained);

        save_tags(&path, &[TagEdit::set_title("CHAINED")]).unwrap();

        let after = ogg_streams(&std::fs::read(&path).unwrap());
        assert_eq!(after.len(), 2, "{name}");
        assert_eq!(after[0].1[0], before[0].1[0], "{name}: first header");
        assert_eq!(after[0].1[2..], before[0].1[2..], "{name}: first stream");
        assert_eq!(after[1], before[1], "{name}: second stream");
        let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
        assert_eq!(tag.title, "CHAINED", "{name}");
    }
}

/// An OGG file with bytes after its last page, which a save would drop,
/// is refused before the save and left as it was.
#[test]
fn ogg_with_bytes_after_its_last_page_is_refused() {
    let (_scratch, path) = temp_copy("management_full.ogg", "ogg-tail");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes.extend_from_slice(&[b'T'; 128]);
    std::fs::write(&path, &bytes).unwrap();

    let refusal = match save_tags(&path, &[TagEdit::set_title("TAIL")]) {
        Err(TagsError::SaveRefused { refusal, .. }) => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    };

    assert!(
        matches!(&refusal, Refusal::NoByteInventory { detail } if detail.contains("after the last OGG page")),
        "{refusal:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

/// One ID3 frame as compared here: user text keyed `TXXX:<description>`
/// and text frames by their values, any other frame by its payload.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum FrameBody {
    Text(Vec<String>),
    Raw(Vec<u8>),
}

/// A file's ID3 version and its frames, sorted, as [`FrameBody`] sees them.
fn id3_view(path: &Path) -> (u8, Vec<(String, FrameBody)>) {
    let (major, frames) = id3_frames(path);
    let mut view: Vec<(String, FrameBody)> = frames
        .into_iter()
        .map(|(id, payload)| {
            if id == "TXXX" {
                let mut strings = id3_strings(&payload);
                let description = strings.remove(0);
                (format!("TXXX:{description}"), FrameBody::Text(strings))
            } else if id.starts_with('T') && id != "TIPL" && id != "TMCL" {
                let values = id3_strings(&payload);
                (id, FrameBody::Text(values))
            } else {
                (id, FrameBody::Raw(payload))
            }
        })
        .collect();
    view.sort();
    (major, view)
}

/// The view without the frames keyed `skip`.
fn view_without(view: &[(String, FrameBody)], skip: &[&str]) -> Vec<(String, FrameBody)> {
    view.iter()
        .filter(|(key, _)| !skip.contains(&key.as_str()))
        .cloned()
        .collect()
}

/// Everything after the ID3v2 tag: the audio and any ID3v1 trailer.
fn after_id3v2(path: &Path) -> Vec<u8> {
    let bytes = std::fs::read(path).unwrap();
    let size = bytes[6..10]
        .iter()
        .fold(0usize, |acc, byte| (acc << 7) | usize::from(byte & 0x7F));
    bytes[10 + size..].to_vec()
}

/// A Latin-1 text payload holding these strings.
fn latin1(parts: &[&str]) -> Vec<u8> {
    let mut payload = vec![0];
    payload.extend_from_slice(parts.join("\0").as_bytes());
    payload
}

/// A copy of the mixed v2.3 fixture with `frames` written into its tag's
/// padding as v2.3 frames (big-endian size, no flags). The tag size and
/// the audio stay as they were.
fn mixed_v23_with(test: &str, frames: &[(&str, &[u8])]) -> (ScratchDir, PathBuf) {
    let (dir, path) = temp_copy(MIXED_V23, test);
    let mut bytes = std::fs::read(&path).unwrap();
    assert_eq!(bytes[3], 3);
    let tag_end = 10
        + bytes[6..10]
            .iter()
            .fold(0usize, |acc, byte| (acc << 7) | usize::from(byte & 0x7F));
    let mut offset = 10;
    while bytes[offset] != 0 {
        let size = u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        offset += 10 + size;
    }
    for (id, payload) in frames {
        let mut frame = id.as_bytes().to_vec();
        frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        frame.extend_from_slice(&[0, 0]);
        frame.extend_from_slice(payload);
        assert!(offset + frame.len() < tag_end, "the padding holds {id}");
        bytes[offset..offset + frame.len()].copy_from_slice(&frame);
        offset += frame.len();
    }
    std::fs::write(&path, bytes).unwrap();
    (dir, path)
}

/// What the mixed v2.3 fixture reads as: its v2.4 frames count.
fn mixed_v23_values() -> Vec<(TagField, Vec<String>)> {
    vec![
        (TagField::Date, texts(&["2024-03-02"])),
        (TagField::OriginalDate, texts(&["2020"])),
        (TagField::AlbumSort, texts(&["Management Album, The"])),
        (TagField::ArtistSort, texts(&["Alpha, The; Beta, The"])),
        (TagField::TitleSort, texts(&["Management Track, The"])),
        (TagField::DiscSubtitle, texts(&["Main Programme"])),
        (TagField::Producer, texts(&["Example Producer"])),
        (TagField::Isrc, texts(&["GBABC2400001"])),
    ]
}

fn assert_mixed_values(fields: &std::collections::BTreeMap<TagField, Vec<String>>) {
    for (field, values) in mixed_v23_values() {
        assert_eq!(fields.get(&field), Some(&values), "{field:?}");
    }
}

/// Mixed ID3v2.3+v2.4 files read by v2.4 rules (file and captured bytes),
/// upgrade cleanly to ID3v2.4 on save while preserving trailers, audio,
/// unmoved raw/text frames, date-conflict notes, merged credits, moved-field
/// edits, and multi-valued genres (#692).
#[test]
fn mixed_v23_reads_upgrades_and_preserves_frames() {
    let upgrade_note = "Its ID3v2.3 tag also holds newer ID3v2.4 tags, so it is saved as ID3v2.4.";
    let notes = |path: &Path| {
        tags::save::tags_kept(track_file(path), PicturesPlan::Untouched)
            .unwrap()
            .upgrade_notes
    };
    let assert_gone = |view: &[(String, FrameBody)], ids: &[&str], case: &str| {
        for gone in ids {
            assert!(
                view.iter().all(|(key, _)| key != gone),
                "{case}: expected {gone} removed"
            );
        }
    };

    // 1. Read from file and from captured ID3 bytes.
    assert_mixed_values(&tags::read_fields(track_file(&fixture(MIXED_V23))).unwrap());
    let bytes = std::fs::read(fixture(MIXED_V23)).unwrap();
    let size = bytes[6..10]
        .iter()
        .fold(0usize, |acc, byte| (acc << 7) | usize::from(byte & 0x7F));
    let captured = tags::CapturedTags::Id3(bytes[..10 + size].to_vec());
    let document = tags::document_from_captured(AudioFormat::Mp3, &captured).unwrap();
    assert_mixed_values(&document.values);

    // 2. Save upgrades to v2.4, keeps ID3v1 trailer and frames, and stays v2.4 on resave.
    {
        let case = "trailer_upgrade_and_resave";
        let (_scratch, path) = temp_copy(MIXED_V23, "mixed-upgrade");
        let mut trailer = b"TAG".to_vec();
        trailer.resize(128, b'v');
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.extend_from_slice(&trailer);
        std::fs::write(&path, &bytes).unwrap();
        let tail = after_id3v2(&path);
        let (_, before) = id3_view(&path);

        let report = save_tags(&path, &[TagEdit::set_title("WRAP TITLE")]).unwrap();
        assert_eq!(report.id3_version.as_deref(), Some("2.4"), "{case}");
        let (major, after) = id3_view(&path);
        assert_eq!(major, 4, "{case}");
        assert_eq!(
            view_without(&after, &["TIT2"]),
            view_without(&before, &["TIT2"]),
            "{case}"
        );
        for id in ["UFID", "APIC", "TIPL"] {
            assert!(after.iter().any(|(key, _)| key == id), "{case}: {id}");
        }
        assert_eq!(
            id3_text_values(&path, "TIT2"),
            texts(&["WRAP TITLE"]),
            "{case}"
        );
        assert_eq!(after_id3v2(&path), tail, "{case}");
        let fields = tags::read_fields(track_file(&path)).unwrap();
        assert_mixed_values(&fields);
        assert_eq!(fields[&TagField::Title], texts(&["WRAP TITLE"]), "{case}");

        let report = save_tags(&path, &[TagEdit::set_title("Again")]).unwrap();
        assert_eq!(report.id3_version.as_deref(), Some("2.4"), "{case} resave");
        let (major, again) = id3_view(&path);
        assert_eq!(major, 4, "{case} resave");
        assert_eq!(
            view_without(&again, &["TIT2"]),
            view_without(&after, &["TIT2"]),
            "{case} resave"
        );
        assert_eq!(
            id3_text_values(&path, "TIT2"),
            texts(&["Again"]),
            "{case} resave"
        );
        assert_eq!(after_id3v2(&path), tail, "{case} resave");
    }

    // 3. v2.3 frames with v2.4 homes move cleanly and split slash-joined ISRC.
    {
        let case = "frames_move_to_v24_homes";
        let (_scratch, path) = v23_file(
            "tags-mixed-moves",
            &[
                ("TIT2", &latin1(&["Moves"])),
                ("TYER", &latin1(&["2019"])),
                ("TDAT", &latin1(&["0103"])),
                ("TORY", &latin1(&["2018"])),
                ("IPLS", &latin1(&["arranger", "X"])),
                ("TXXX", &latin1(&["ARTISTSORT", "S"])),
                ("TSRC", &latin1(&["AA/BB"])),
                ("TSOA", &latin1(&["Z"])),
            ],
        );
        let audio = mp3_audio_tail(&std::fs::read(&path).unwrap()).to_vec();
        let check = |fields: std::collections::BTreeMap<TagField, Vec<String>>| {
            for (field, want) in [
                (TagField::Date, texts(&["2019-03-01"])),
                (TagField::OriginalDate, texts(&["2018"])),
                (TagField::Arranger, texts(&["X"])),
                (TagField::ArtistSort, texts(&["S"])),
                (TagField::Isrc, texts(&["AA", "BB"])),
                (TagField::AlbumSort, texts(&["Z"])),
            ] {
                assert_eq!(fields[&field], want, "{case}: {field:?}");
            }
        };
        check(tags::read_fields(track_file(&path)).unwrap());
        save_tags(&path, &[TagEdit::set_title("Moved")]).unwrap();
        check(tags::read_fields(track_file(&path)).unwrap());
        let (major, view) = id3_view(&path);
        assert_eq!(major, 4, "{case}");
        for (frame, want) in [
            ("TDRC", texts(&["2019-03-01"])),
            ("TDOR", texts(&["2018"])),
            ("TSOP", texts(&["S"])),
            ("TSRC", texts(&["AA", "BB"])),
            ("TSOA", texts(&["Z"])),
        ] {
            assert_eq!(id3_text_values(&path, frame), want, "{case}: {frame}");
        }
        assert_eq!(
            id3_people(&path, "TIPL"),
            vec![pair("arranger", "X")],
            "{case}"
        );
        assert_gone(
            &view,
            &["TYER", "TDAT", "TORY", "IPLS", "TXXX:ARTISTSORT"],
            case,
        );
        assert_eq!(
            mp3_audio_tail(&std::fs::read(&path).unwrap()),
            audio,
            "{case}"
        );
    }

    // 4. Date pairs: agreeing drops v2.3 frame, conflicting keeps it with note, plain v2.4 has no notes.
    {
        let tyer_2024 = latin1(&["2024"]);
        let tory_2020 = latin1(&["2020"]);
        let tyer_2023 = latin1(&["2023"]);
        let conflict_note = "It holds two different recording dates (TDRC 2024-03-02, TYER 2023). It now \
             reads as 2024-03-02; the other value stays in its own frame, which most players \
             ignore.";
        for (case, tag, extra, want_notes, title, gone, kept_frames) in [
            (
                "date_pairs_agree",
                "mixed-agree",
                vec![
                    ("TYER", tyer_2024.as_slice()),
                    ("TORY", tory_2020.as_slice()),
                ],
                vec![upgrade_note.to_owned()],
                "Agreed",
                vec!["TYER", "TORY"],
                vec![("TDRC", "2024-03-02"), ("TDOR", "2020")],
            ),
            (
                "date_pairs_conflict",
                "mixed-conflict",
                vec![("TYER", tyer_2023.as_slice())],
                vec![upgrade_note.to_owned(), conflict_note.to_owned()],
                "Conflict",
                vec![],
                vec![("TDRC", "2024-03-02"), ("TYER", "2023")],
            ),
        ] {
            let (_scratch, path) = mixed_v23_with(tag, &extra);
            assert_eq!(notes(&path), want_notes, "{case}");
            save_tags(&path, &[TagEdit::set_title(title)]).unwrap();
            let (major, view) = id3_view(&path);
            assert_eq!(major, 4, "{case}");
            assert_gone(&view, &gone, case);
            for (frame, val) in kept_frames {
                assert_eq!(
                    id3_text_values(&path, frame),
                    texts(&[val]),
                    "{case}: {frame}"
                );
            }
            assert_eq!(
                tags::read_fields(track_file(&path)).unwrap()[&TagField::Date],
                texts(&["2024-03-02"]),
                "{case}"
            );
        }
        assert!(
            notes(&fixture("management_full.mp3")).is_empty(),
            "plain_v24"
        );
    }

    // 5. Unmoved raw and text frames survive byte-for-byte.
    {
        let case = "keeps_unmoved_frames";
        let rvad: &[u8] = &[0x03, 0x10, 0, 1, 0, 2, 0, 0, 0, 0];
        let poss: &[u8] = &[2, 0, 0, 0, 10];
        let rva2: &[u8] = b"track\0\x01\x00\x10\x00";
        let mut uslt = vec![1];
        uslt.extend_from_slice(b"deu");
        for part in ["d", "Worte"] {
            uslt.extend_from_slice(&[0xFF, 0xFE]);
            for unit in part.encode_utf16() {
                uslt.extend_from_slice(&unit.to_le_bytes());
            }
            uslt.extend_from_slice(&[0, 0]);
        }
        let raw: [(&str, &[u8]); 10] = [
            ("RVAD", rvad),
            ("POSS", poss),
            ("RVA2", rva2),
            ("USLT", &uslt),
            ("PRIV", b"com.example\0opaque"),
            ("GEOB", b"\0text/plain\0a.txt\0obj\0data"),
            ("WXXX", b"\0link\0https://example.invalid/"),
            ("WOAR", b"https://example.invalid/artist"),
            ("POPM", b"a@example.invalid\0\x80\0\0\0\x05"),
            ("COMM", b"\0franote\0bonjour"),
        ];
        let mut planted: Vec<(&str, &[u8])> = raw.to_vec();
        let (size, station, mood) = (latin1(&["123"]), latin1(&["Radio"]), latin1(&["Calm"]));
        planted.extend([
            ("TSIZ", size.as_slice()),
            ("TRSN", station.as_slice()),
            ("TMOO", mood.as_slice()),
        ]);
        let (_scratch, path) = mixed_v23_with("mixed-kept", &planted);
        let (_, before) = id3_view(&path);

        save_tags(&path, &[TagEdit::set_title("Kept")]).unwrap();
        let (major, after) = id3_view(&path);
        assert_eq!(major, 4, "{case}");
        for (id, payload) in raw {
            assert!(
                after.contains(&(id.to_owned(), FrameBody::Raw(payload.to_vec()))),
                "{case}: {id} kept byte for byte"
            );
        }
        for (frame, val) in [("TSIZ", "123"), ("TRSN", "Radio"), ("TMOO", "Calm")] {
            assert_eq!(
                id3_text_values(&path, frame),
                texts(&[val]),
                "{case}: {frame}"
            );
        }
        assert_eq!(
            view_without(&after, &["TIT2"]),
            view_without(&before, &["TIT2"]),
            "{case}"
        );
    }

    // 6. IPLS credits merge into TIPL deduping exact duplicates, and role edits keep other roles.
    {
        let case = "credits_merge_and_edit";
        let frames_owned: [(&str, Vec<u8>); 4] = [
            ("TIT2", latin1(&["Credits"])),
            ("TIPL", latin1(&["producer", "Z"])),
            (
                "IPLS",
                latin1(&[
                    "arranger", "X", "producer", "Z", "guitar", "W", "engineer", "E",
                ]),
            ),
            ("TSOP", latin1(&["S"])),
        ];
        let frames: Vec<(&str, &[u8])> = frames_owned
            .iter()
            .map(|(id, payload)| (*id, payload.as_slice()))
            .collect();
        let check_credits = |path: &Path| {
            let fields = tags::read_fields(track_file(path)).unwrap();
            assert_eq!(
                fields[&TagField::Performer],
                texts(&["W (guitar)"]),
                "{case}"
            );
            assert_eq!(fields[&TagField::Producer], texts(&["Z"]), "{case}");
            assert_eq!(fields[&TagField::Arranger], texts(&["X"]), "{case}");
        };

        let (_scratch, path) = v23_file("tags-mixed-credits", &frames);
        check_credits(&path);
        save_tags(&path, &[TagEdit::set_title("Merged")]).unwrap();
        assert_eq!(id3_frames(&path).0, 4, "{case}");
        assert_eq!(
            id3_people(&path, "TIPL"),
            vec![
                pair("producer", "Z"),
                pair("arranger", "X"),
                pair("guitar", "W"),
                pair("engineer", "E"),
            ],
            "{case}"
        );
        assert!(id3_people(&path, "IPLS").is_empty(), "{case}");
        check_credits(&path);

        let (_scratch, path) = v23_file("tags-mixed-credits-edit", &frames);
        save_tags(&path, &[TagEdit::new(TagField::Producer, texts(&["P2"]))]).unwrap();
        assert_eq!(
            id3_people(&path, "TIPL"),
            vec![
                pair("producer", "P2"),
                pair("arranger", "X"),
                pair("guitar", "W"),
                pair("engineer", "E"),
            ],
            "{case} edit"
        );
    }

    // 7. Editing moved fields writes v2.4 homes only and clears legacy frames.
    {
        let case = "edits_write_v24_homes";
        let (_scratch, path) = temp_copy(MIXED_V23, "mixed-edit");
        save_tags(
            &path,
            &[
                TagEdit::new(TagField::ArtistSort, texts(&["New"])),
                TagEdit::new(TagField::Date, texts(&["2025"])),
            ],
        )
        .unwrap();
        assert_eq!(id3_text_values(&path, "TSOP"), texts(&["New"]), "{case}");
        assert_eq!(id3_text_values(&path, "TDRC"), texts(&["2025"]), "{case}");
        assert!(id3_txxx_values(&path, "ARTISTSORT").is_empty(), "{case}");
        let (_, view) = id3_view(&path);
        assert_gone(&view, &["TYER", "TDAT", "TIME"], case);
    }

    // 8. Multi-valued v2.3 genre upgrades to v2.4 so lofty never collapses it to `(Pop)Rock` (#692).
    {
        let case = "multi_valued_genre_upgrades";
        let (_scratch, path) = v23_file(
            "tags-v23-genres",
            &[
                ("TIT2", &latin1(&["Opener"])),
                ("TCON", &latin1(&["Pop", "Rock"])),
            ],
        );
        let audio = mp3_audio_tail(&std::fs::read(&path).unwrap()).to_vec();
        assert!(
            !tags::save::id3_lands_as_v23(track_file(&path)).unwrap(),
            "{case}"
        );
        assert_eq!(
            notes(&path),
            vec![
                "Its ID3v2.3 genre tag holds several genres, which only ID3v2.4 can keep, so it is \
                 saved as ID3v2.4."
                    .to_owned()
            ],
            "{case}"
        );
        let report = save_tags(&path, &[TagEdit::set_title("Second Song")]).unwrap();
        assert_eq!(report.id3_version.as_deref(), Some("2.4"), "{case}");
        assert_eq!(
            id3_text_values(&path, "TCON"),
            texts(&["Pop", "Rock"]),
            "{case}"
        );
        let fields = tags::read_fields(track_file(&path)).unwrap();
        assert_eq!(fields[&TagField::Genre], texts(&["Pop", "Rock"]), "{case}");
        assert_eq!(fields[&TagField::Title], texts(&["Second Song"]), "{case}");
        assert_eq!(
            mp3_audio_tail(&std::fs::read(&path).unwrap()),
            audio,
            "{case}"
        );
    }
}

#[test]
fn save_pure_v23_stays_v23() {
    // A genuinely pure v2.3 tag (synthetic header over real MP3 audio):
    // the title edit lands, the version stays pinned, TYER survives.
    let audio = mp3_audio_tail(&std::fs::read(fixture("management_full.mp3")).unwrap()).to_vec();
    let mut tag = id3v2_bytes(
        3,
        &[
            ("TIT2", b"Management Track"),
            ("TPE1", b"Alpha feat. Beta"),
            ("TALB", b"Management Album"),
            ("TYER", b"2024"),
            ("TRCK", b"2"),
        ],
    );
    tag.extend_from_slice(&audio);
    let dir = ScratchDir::new("tags-purev23");
    let path = dir.join("pure_v23.mp3");
    std::fs::write(&path, &tag).unwrap();

    let report = save_tags(&path, &[TagEdit::set_title("WRAP TITLE")]).unwrap();
    assert_eq!(report.id3_version.as_deref(), Some("2.3"));
    let (read_tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(read_tag.title, "WRAP TITLE");
    let bytes = std::fs::read(&path).unwrap();
    let byte_report = inspect_id3_bytes(&bytes).unwrap();
    assert_eq!(byte_report.version_major, 3);
    assert!(byte_report.frame_ids.contains(&"TYER".to_owned()));
    assert_eq!(mp3_audio_tail(&bytes), audio);

    // Single-valued Picard edits keep it a clean v2.3 tag: the date split over
    // TYER/TDAT, the original year in TORY, album artist sort in TSO2 and
    // the other sort names in TXXX.
    let single_valued: Vec<TagEdit> = picard_edits()
        .into_iter()
        .map(|mut edit| {
            if edit.values.len() > 1 {
                edit.values.truncate(1);
            }
            edit
        })
        .collect();
    let report = save_tags(&path, &single_valued).unwrap();
    assert_eq!(report.id3_version.as_deref(), Some("2.3"));
    let bytes = std::fs::read(&path).unwrap();
    let byte_report = inspect_id3_bytes(&bytes).unwrap();
    assert_eq!(mixed_v23_detail(&byte_report), None);
    for id in ["TYER", "TDAT", "TORY", "TSO2"] {
        assert!(byte_report.frame_ids.contains(&id.to_owned()), "{id}");
    }
    let fields = tags::read_fields(track_file(&path)).unwrap();
    assert_eq!(fields[&TagField::Date], vec!["2024-05-10".to_owned()]);
    assert_eq!(fields[&TagField::OriginalDate], vec!["2019".to_owned()]);
    assert_eq!(
        fields[&TagField::ArtistSort],
        vec!["Lanterns, The & Guest".to_owned()]
    );
    assert_eq!(fields[&TagField::Artists], vec!["The Lanterns".to_owned()]);
    assert_eq!(fields[&TagField::TrackTotal], vec!["12".to_owned()]);
    // A later single-valued save keeps the clean v2.3 tag writable as v2.3.
    let again = save_tags(&path, &[TagEdit::set_title("Again")]).unwrap();
    assert_eq!(again.id3_version.as_deref(), Some("2.3"));
    assert_eq!(mp3_audio_tail(&bytes), audio);

    // Full `picard_edits()` carries multi-valued `Artists`, `ReleaseType`,
    // `Label`, and `MusicBrainzArtistId`, so it upgrades cleanly to ID3v2.4
    // and keeps every value separate.
    let upgraded_path = dir.join("pure_v23_upgraded.mp3");
    std::fs::write(&upgraded_path, &tag).unwrap();
    let report = save_tags(&upgraded_path, &picard_edits()).unwrap();
    assert_eq!(report.id3_version.as_deref(), Some("2.4"));
    let upgraded_bytes = std::fs::read(&upgraded_path).unwrap();
    assert_eq!(inspect_id3_bytes(&upgraded_bytes).unwrap().version_major, 4);
    let upgraded_fields = tags::read_fields(track_file(&upgraded_path)).unwrap();
    assert_eq!(
        upgraded_fields[&TagField::Artists],
        texts(&["The Lanterns", "Guest"])
    );
    assert_eq!(
        upgraded_fields[&TagField::OriginalDate],
        texts(&["2019-03-08"])
    );
    assert_eq!(
        upgraded_fields[&TagField::ReleaseType],
        texts(&["album", "compilation"])
    );
    assert_eq!(
        upgraded_fields[&TagField::Label],
        texts(&["Harbour Lights", "Night Bus"])
    );
    assert_eq!(mp3_audio_tail(&upgraded_bytes), audio);
}

// ---------------------------------------------------------------------------
// Save wrapper: loud refusals, originals untouched
// ---------------------------------------------------------------------------

fn save_refused(name: &str, test: &str, edits: &[TagEdit]) -> (Refusal, Vec<u8>, Vec<u8>) {
    let (_scratch, path) = temp_copy(name, test);
    let before = std::fs::read(&path).unwrap();
    let refusal = match save_tags(&path, edits) {
        Err(TagsError::SaveRefused { refusal, .. }) => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    };
    let after = std::fs::read(&path).unwrap();
    (refusal, before, after)
}

/// A total the file spells both ways is updated under both spellings, and
/// a file using neither gets Picard's. Where the spellings disagree, each
/// is recorded and a replay of that document puts each back to its own
/// value.
#[test]
fn vorbis_total_spellings_update_and_restore() {
    use droppedneedle_library::publish::staging;

    let (_scratch, path) = temp_copy("management_full.flac", "totals");
    flac_inject_pairs(&path, &[("TRACKTOTAL", "9")]);
    save_tags(
        &path,
        &[
            TagEdit::new(TagField::TrackTotal, vec!["12".to_owned()]),
            TagEdit::new(TagField::DiscTotal, vec!["3".to_owned()]),
        ],
    )
    .unwrap();
    assert_eq!(vorbis_values(&path, "TOTALTRACKS"), vec!["12"], "update");
    assert_eq!(vorbis_values(&path, "TRACKTOTAL"), vec!["12"], "update");
    assert_eq!(vorbis_values(&path, "TOTALDISCS"), vec!["3"], "update");
    assert!(vorbis_values(&path, "DISCTOTAL").is_empty(), "update");

    let (_scratch, path) = temp_copy("management_full.flac", "spellings");
    flac_inject_pairs(&path, &[("TOTALTRACKS", "12"), ("TRACKTOTAL", "9")]);
    let baseline = staging::document_from_file(track_file(&path)).unwrap();
    assert_eq!(
        baseline
            .managed
            .get(&TagTarget::Spelling(TagField::TrackTotal, "TRACKTOTAL")),
        Some(&vec!["9".to_owned()]),
        "restore"
    );
    let totals = vorbis_values(&path, "TOTALTRACKS");
    save_tags(
        &path,
        &[TagEdit::new(TagField::TrackTotal, vec!["15".to_owned()])],
    )
    .unwrap();
    assert_eq!(vorbis_values(&path, "TRACKTOTAL"), vec!["15"], "restore");
    let edits = staging::tag_edits(&baseline.managed);
    save_tags(&path, &edits).unwrap();
    assert_eq!(vorbis_values(&path, "TOTALTRACKS"), totals, "restore");
    assert_eq!(vorbis_values(&path, "TRACKTOTAL"), vec!["9"], "restore");
}

fn vorbis_raw_comment_block(vendor: &[u8], pairs: &[&[u8]], framing_bit: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor);
    out.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
    for pair in pairs {
        out.extend_from_slice(&(pair.len() as u32).to_le_bytes());
        out.extend_from_slice(pair);
    }
    if framing_bit {
        out.push(0x01);
    }
    out
}

fn flac_replace_comment_block(
    path: &Path,
    vendor: &[u8],
    extra_raw_pairs: &[&[u8]],
    drop_keys: &[&str],
) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");
    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
    let mut offset = 4;
    loop {
        let header = bytes[offset];
        let len = u32::from_be_bytes([0, bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
            as usize;
        blocks.push((header & 0x7F, bytes[offset + 4..offset + 4 + len].to_vec()));
        offset += 4 + len;
        if header & 0x80 != 0 {
            break;
        }
    }
    let audio = bytes[offset..].to_vec();
    let comments = blocks.iter_mut().find(|(kind, _)| *kind == 4).unwrap();
    let payload = &comments.1;
    let mut cursor = 0;
    let old_vendor_len =
        u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4 + old_vendor_len;
    let count = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;
    let mut pairs: Vec<Vec<u8>> = Vec::new();
    for _ in 0..count {
        let len = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 4;
        let pair = &payload[cursor..cursor + len];
        cursor += len;
        let keep = pair
            .split(|&b| b == b'=')
            .next()
            .and_then(|k| std::str::from_utf8(k).ok())
            .is_none_or(|k| !drop_keys.iter().any(|d| d.eq_ignore_ascii_case(k)));
        if keep {
            pairs.push(pair.to_vec());
        }
    }
    for pair in extra_raw_pairs {
        pairs.push(pair.to_vec());
    }
    let pair_refs: Vec<&[u8]> = pairs.iter().map(Vec::as_slice).collect();
    comments.1 = vorbis_raw_comment_block(vendor, &pair_refs, false);
    let mut out = b"fLaC".to_vec();
    for (index, (kind, payload)) in blocks.iter().enumerate() {
        let last = index + 1 == blocks.len();
        out.push(kind | if last { 0x80 } else { 0 });
        let len = payload.len() as u32;
        out.extend_from_slice(&len.to_be_bytes()[1..]);
        out.extend_from_slice(payload);
    }
    out.extend_from_slice(&audio);
    std::fs::write(path, out).unwrap();
}

fn test_ogg_crc32(page: &[u8]) -> u32 {
    let mut crc = 0u32;
    for (idx, &byte) in page.iter().enumerate() {
        let b = if (22..26).contains(&idx) { 0 } else { byte };
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn ogg_replace_comment_raw(path: &Path, extra_raw_pairs: &[&[u8]], drop_keys: &[&str]) {
    let bytes = std::fs::read(path).unwrap();
    let packets = ogg_packets(&bytes);
    let is_opus = packets[0].starts_with(b"OpusHead");
    let magic: &[u8] = if is_opus { b"OpusTags" } else { b"\x03vorbis" };
    let payload = &packets[1][magic.len()..];
    let mut cursor = 0;
    let vendor_len = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;
    let vendor = &payload[cursor..cursor + vendor_len];
    cursor += vendor_len;
    let count = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
    cursor += 4;
    let mut pairs: Vec<Vec<u8>> = Vec::new();
    for _ in 0..count {
        let len = u32::from_le_bytes(payload[cursor..cursor + 4].try_into().unwrap()) as usize;
        cursor += 4;
        let pair = &payload[cursor..cursor + len];
        cursor += len;
        let keep = pair
            .split(|&b| b == b'=')
            .next()
            .and_then(|k| std::str::from_utf8(k).ok())
            .is_none_or(|k| !drop_keys.iter().any(|d| d.eq_ignore_ascii_case(k)));
        if keep {
            pairs.push(pair.to_vec());
        }
    }
    for pair in extra_raw_pairs {
        pairs.push(pair.to_vec());
    }
    let pair_refs: Vec<&[u8]> = pairs.iter().map(Vec::as_slice).collect();
    let mut new_comment = magic.to_vec();
    new_comment.extend_from_slice(&vorbis_raw_comment_block(vendor, &pair_refs, !is_opus));
    let header_packets: Vec<&[u8]> = if is_opus {
        vec![&packets[0], &new_comment]
    } else {
        vec![&packets[0], &new_comment, &packets[2]]
    };
    let needed_headers = header_packets.len();
    let serial = u32::from_le_bytes(bytes[14..18].try_into().unwrap());
    // Skip original header pages.
    let mut offset = 0usize;
    let mut completed = 0usize;
    let mut last_hdr_seq = 0u32;
    while completed < needed_headers {
        let segs = bytes[offset + 26] as usize;
        let table = &bytes[offset + 27..offset + 27 + segs];
        last_hdr_seq = u32::from_le_bytes(bytes[offset + 18..offset + 22].try_into().unwrap());
        let body_len: usize = table.iter().map(|&s| usize::from(s)).sum();
        for &l in table {
            if l < 255 {
                completed += 1;
            }
        }
        offset += 27 + segs + body_len;
    }
    let audio_pages = &bytes[offset..];
    let mut out = Vec::new();
    let mut seq = 0u32;
    for (pidx, pkt) in header_packets.iter().enumerate() {
        let mut rem = *pkt;
        let mut lacing = Vec::new();
        while rem.len() >= 255 {
            lacing.push(255u8);
            rem = &rem[255..];
        }
        lacing.push(rem.len() as u8);
        assert!(lacing.len() <= 255);
        let mut page = Vec::new();
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(if pidx == 0 { 0x02 } else { 0x00 });
        page.extend_from_slice(&0u64.to_le_bytes());
        page.extend_from_slice(&serial.to_le_bytes());
        page.extend_from_slice(&seq.to_le_bytes());
        page.extend_from_slice(&[0; 4]);
        page.push(lacing.len() as u8);
        page.extend_from_slice(&lacing);
        page.extend_from_slice(pkt);
        let crc = test_ogg_crc32(&page);
        page[22..26].copy_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&page);
        seq += 1;
    }
    let orig_next = if !audio_pages.is_empty() {
        u32::from_le_bytes(audio_pages[18..22].try_into().unwrap())
    } else {
        last_hdr_seq.wrapping_add(1)
    };
    let delta = seq.wrapping_sub(orig_next);
    let mut cur = 0usize;
    while cur < audio_pages.len() {
        let segs = audio_pages[cur + 26] as usize;
        let body_len: usize = audio_pages[cur + 27..cur + 27 + segs]
            .iter()
            .map(|&s| usize::from(s))
            .sum();
        let end = cur + 27 + segs + body_len;
        let mut page = audio_pages[cur..end].to_vec();
        if delta != 0 {
            let old_seq = u32::from_le_bytes(page[18..22].try_into().unwrap());
            page[18..22].copy_from_slice(&old_seq.wrapping_add(delta).to_le_bytes());
            let crc = test_ogg_crc32(&page);
            page[22..26].copy_from_slice(&crc.to_le_bytes());
        }
        out.extend_from_slice(&page);
        cur = end;
    }
    std::fs::write(path, out).unwrap();
}

/// Non-UTF-8 Vorbis comments can be overwritten cleanly by an edit covering
/// their key (primary, secondary spelling, or duplicate valid+invalid key)
/// while keeping unrelated tags and audio untouched; untouched non-UTF-8
/// comments, mixed-case collisions with non-UTF-8 keys, and non-UTF-8 vendor
/// strings are still refused.
#[test]
fn vorbis_non_utf8_comments_replace_edited_and_refuse_untouched() {
    use droppedneedle_library::tags::save::{PicturesPlan, inspect_file};

    // 1. FLAC primary TITLE non-UTF-8: refuse unrelated edit, allow replacing TITLE.
    let (_scratch, path) = temp_copy("management_full.flac", "non-utf8-primary");
    let orig_audio = audio_bytes(&path);
    flac_replace_comment_block(
        &path,
        b"libFLAC test",
        &[b"TITLE=Coca\xEFne", b"UNRELATED_KEEP=StayPut"],
        &["TITLE"],
    );
    let inspected = inspect_file(track_file(&path), false).unwrap();
    let refused_kept = inspected
        .tags_kept_for_edits(
            PicturesPlan::Untouched,
            &[TagEdit::new(TagField::Artist, vec!["Other".to_owned()])],
        )
        .unwrap();
    assert!(
        refused_kept
            .refusal
            .as_deref()
            .is_some_and(|msg| msg.contains("TITLE")),
        "untouched non-UTF-8 TITLE must refuse in tags_kept_for_edits: {refused_kept:?}"
    );
    let allowed_kept = inspected
        .tags_kept_for_edits(PicturesPlan::Untouched, &[TagEdit::set_title("Cocaïne")])
        .unwrap();
    assert_eq!(allowed_kept.refusal, None, "{allowed_kept:?}");
    let err = save_tags(
        &path,
        &[TagEdit::new(TagField::Artist, vec!["Other".to_owned()])],
    )
    .unwrap_err();
    assert!(
        matches!(err, TagsError::SaveRefused { refusal: Refusal::NoByteInventory { ref detail }, .. } if detail.contains("TITLE")),
        "expected NoByteInventory naming TITLE, got {err:?}"
    );
    save_tags(&path, &[TagEdit::set_title("Cocaïne")]).unwrap();
    assert_eq!(vorbis_values(&path, "TITLE"), vec!["Cocaïne"]);
    assert_eq!(
        vorbis_values(&path, "CUSTOM_KEEP"),
        vec!["opaque local value"]
    );
    assert_eq!(vorbis_values(&path, "UNRELATED_KEEP"), vec!["StayPut"]);
    assert_eq!(audio_bytes(&path), orig_audio);

    // 2. FLAC secondary spelling UNSYNCEDLYRICS non-UTF-8 (no LYRICS): editing Lyrics resolves UNSYNCEDLYRICS.
    let (_scratch, path) = temp_copy("management_full.flac", "non-utf8-secondary");
    let orig_audio = audio_bytes(&path);
    flac_replace_comment_block(
        &path,
        b"libFLAC test",
        &[b"UNSYNCEDLYRICS=Coca\xEFne", b"UNRELATED_KEEP=StayPut"],
        &["LYRICS", "UNSYNCEDLYRICS"],
    );
    let inspected = inspect_file(track_file(&path), false).unwrap();
    assert_eq!(
        inspected
            .tags_kept_for_edits(
                PicturesPlan::Untouched,
                &[TagEdit::new(TagField::Lyrics, vec!["Fixed".to_owned()])],
            )
            .unwrap()
            .refusal,
        None
    );
    save_tags(
        &path,
        &[TagEdit::new(TagField::Lyrics, vec!["Fixed".to_owned()])],
    )
    .unwrap();
    assert_eq!(vorbis_values(&path, "UNSYNCEDLYRICS"), vec!["Fixed"]);
    assert!(vorbis_values(&path, "LYRICS").is_empty());
    assert_eq!(
        vorbis_values(&path, "CUSTOM_KEEP"),
        vec!["opaque local value"]
    );
    assert_eq!(vorbis_values(&path, "UNRELATED_KEEP"), vec!["StayPut"]);
    assert_eq!(audio_bytes(&path), orig_audio);

    // 3. FLAC duplicate valid + non-UTF-8 TITLE: editing to the valid value still rewrites and cleans it.
    let (_scratch, path) = temp_copy("management_full.flac", "non-utf8-dup");
    flac_replace_comment_block(
        &path,
        b"libFLAC test",
        &[b"TITLE=Good", b"TITLE=Coca\xEFne"],
        &["TITLE"],
    );
    save_tags(&path, &[TagEdit::set_title("Good")]).unwrap();
    assert_eq!(vorbis_values(&path, "TITLE"), vec!["Good"]);

    // 4. FLAC mixed-case collision with non-UTF-8 key refuses even when editing TITLE.
    let (_scratch, path) = temp_copy("management_full.flac", "non-utf8-mixed-case");
    flac_replace_comment_block(
        &path,
        b"libFLAC test",
        &[b"title=Good", b"TITLE=Coca\xEFne"],
        &["TITLE"],
    );
    let err = save_tags(&path, &[TagEdit::set_title("Fixed")]).unwrap_err();
    assert!(
        matches!(err, TagsError::SaveRefused { refusal: Refusal::NoByteInventory { ref detail }, .. } if detail.contains("mixed spellings")),
        "expected mixed spellings refusal, got {err:?}"
    );

    // 5. FLAC non-UTF-8 vendor refuses even when editing TITLE.
    let (_scratch, path) = temp_copy("management_full.flac", "non-utf8-vendor");
    flac_replace_comment_block(&path, b"v\xEFndor", &[b"TITLE=Good"], &["TITLE"]);
    let err = save_tags(&path, &[TagEdit::set_title("Fixed")]).unwrap_err();
    assert!(
        matches!(err, TagsError::SaveRefused { refusal: Refusal::NoByteInventory { ref detail }, .. } if detail.contains("vendor")),
        "expected vendor refusal, got {err:?}"
    );

    // 6. Ogg Vorbis and Opus: refuse unrelated edit, allow replacing TITLE.
    for fixture in ["management_full.ogg", "management_full.opus"] {
        let (_scratch, path) = temp_copy(fixture, "non-utf8-ogg");
        let orig_audio = audio_bytes(&path);
        ogg_replace_comment_raw(
            &path,
            &[b"TITLE=Coca\xEFne", b"UNRELATED_KEEP=StayPut"],
            &["TITLE"],
        );
        let err = save_tags(
            &path,
            &[TagEdit::new(TagField::Artist, vec!["Other".to_owned()])],
        )
        .unwrap_err();
        assert!(
            matches!(err, TagsError::SaveRefused { refusal: Refusal::NoByteInventory { ref detail }, .. } if detail.contains("TITLE")),
            "{fixture}: expected NoByteInventory naming TITLE, got {err:?}"
        );
        save_tags(&path, &[TagEdit::set_title("Cocaïne")]).unwrap();
        assert_eq!(vorbis_key_values(&path, "TITLE"), vec!["Cocaïne"]);
        assert_eq!(
            vorbis_key_values(&path, "CUSTOM_KEEP"),
            vec!["opaque local value"]
        );
        assert_eq!(vorbis_key_values(&path, "UNRELATED_KEEP"), vec!["StayPut"]);
        assert_eq!(audio_bytes(&path), orig_audio);
    }

    // 7. Ogg with non-UTF-8 comment + truncated trailing Ogg page preserves
    //    audio_bounds error and does not claim structural healing is possible.
    let (_scratch, path) = temp_copy("management_full.opus", "non-utf8-bad-tail");
    ogg_replace_comment_raw(&path, &[b"TITLE=Coca\xEFne"], &["TITLE"]);
    let mut bad_tail = std::fs::read(&path).unwrap();
    bad_tail.extend_from_slice(
        b"OggS\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x03\x00\x00\x00\x00\x00\x00\x00\x01\x0a123",
    );
    std::fs::write(&path, &bad_tail).unwrap();
    let inspected = inspect_file(track_file(&path), true).unwrap();
    assert!(!inspected.needs_structural_healing());
    let err = inspected
        .check_writable(&[TagEdit::set_title("Cocaïne")], None)
        .unwrap_err();
    assert!(
        format!("{err}").contains("audio unreadable"),
        "truncated trailing Ogg page must preserve audio_bounds error, got {err}"
    );
}

/// A restore removes fields the baseline lacked, except ones the file
/// holds opaquely now; an older-shaped baseline removes nothing.
#[test]
fn restore_updates_spare_opaque_and_older_baselines() {
    use droppedneedle_library::publish::{TagDocument, staging};
    let mut baseline = TagDocument::empty();
    baseline
        .managed
        .insert(TagTarget::Field(TagField::Title), vec!["Kept".to_owned()]);
    let mut current = TagDocument::empty();
    current.opaque.push("date".to_owned());
    let updates = staging::restore_updates(&baseline, &current, "a.flac");
    assert_eq!(
        updates.field(TagField::Title),
        Some(&vec!["Kept".to_owned()])
    );
    assert_eq!(updates.field(TagField::Artist), Some(&Vec::new()));
    assert!(updates.field(TagField::Date).is_none());
    baseline.version = 1;
    let updates = staging::restore_updates(&baseline, &current, "a.flac");
    assert_eq!(updates, baseline.managed);
}

/// A restore from a document older than some fields never removes the
/// tags it did not list. Before the credit fields existed, a version 4
/// document listed only some as native items (never the TIPL and TMCL
/// pairs or the movement frames), and a version 2 document lists none.
/// A version 5 document, recorded before engineer, mixer, DJ-mixer, writer
/// and director were fields, listed their Vorbis, `TXXX` and MP4 tags as
/// native items and their `TIPL` and `IPLS` pairs not at all, whatever
/// spelling the file holds. A native item a later run changed goes back
/// to its value.
#[test]
fn older_baselines_keep_tags_they_never_listed() {
    use droppedneedle_library::publish::{TagDocument, staging};
    // Saves a title (and `later`) over `path`, then restores it from
    // `baseline` as an undo would.
    let restore_from = |path: &Path, baseline: &TagDocument, later: &[TagEdit]| {
        let mut edits = vec![TagEdit::set_title("Later")];
        edits.extend_from_slice(later);
        save_tags(path, &edits).unwrap();
        let current = staging::document_from_file(track_file(path)).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        let updates = staging::restore_updates(baseline, &current, name);
        let edits = staging::tag_edits(&updates);
        save_tags(path, &edits).unwrap();
    };

    // Versions 4 and 2, before the credit fields.
    let (_scratch, path) = temp_copy("management_full.mp3", "old-baseline");
    id3_inject_frames(
        &path,
        &[
            ("TMCL", b"\x03guitar\x00A\x00"),
            ("MVNM", b"\x03Allegro\x00"),
            ("MVIN", b"\x032/4\x00"),
        ],
    );
    let held = |path: &Path| {
        (
            id3_people(path, "TIPL"),
            id3_people(path, "TMCL"),
            id3_text_values(path, "MVNM"),
            id3_text_values(path, "MVIN"),
            id3_text_values(path, "TCOM"),
        )
    };
    let original = held(&path);
    assert_eq!(original.0, vec![pair("producer", "Example Producer")]);
    assert_eq!(original.1, vec![pair("guitar", "A")]);
    assert_eq!((original.2.len(), original.3.len()), (1, 1));
    assert!(!original.4.is_empty());
    // The document as the reader before these fields recorded it.
    let mut old = staging::document_from_file(track_file(&path)).unwrap();
    let new_fields = &TagField::ALL[TagField::ALL
        .iter()
        .position(|field| *field == TagField::AlbumArtists)
        .unwrap()..];
    for field in new_fields {
        let Some(values) = old.managed.remove(&TagTarget::Field(*field)) else {
            continue;
        };
        let key = match field {
            TagField::Composer => "id3:TCOM",
            TagField::Lyricist => "id3:TEXT",
            TagField::Work => "id3:TXXX:WORK",
            TagField::MusicBrainzWorkId => "id3:TXXX:MusicBrainz Work Id",
            TagField::AcoustIdId => "id3:TXXX:Acoustid Id",
            TagField::AcoustIdFingerprint => "id3:TXXX:Acoustid Fingerprint",
            // Key-value and movement frames were never listed.
            _ => continue,
        };
        old.custom.insert(key.to_owned(), values);
    }
    for version in [4, 2] {
        let mut baseline = old.clone();
        baseline.version = version;
        if version < 4 {
            baseline.custom.clear();
        }
        restore_from(&path, &baseline, &[]);
        assert_eq!(held(&path), original, "version {version}");
        assert_eq!(
            id3_text_values(&path, "TIT2"),
            texts(&["Management Track"]),
            "version {version}"
        );
    }

    // Version 5, before the other roles. Restores `path` from its document
    // as the version 5 reader recorded it (`native` names the items it
    // listed), after `later` was saved.
    let other_roles = [
        TagField::Engineer,
        TagField::Mixer,
        TagField::DjMixer,
        TagField::Writer,
        TagField::Director,
    ];
    let restore = |path: &Path, native: &[(TagField, &str)], later: &[TagEdit]| {
        let mut baseline = staging::document_from_file(track_file(path)).unwrap();
        for field in other_roles {
            let values = baseline.managed.remove(&TagTarget::Field(field));
            if let Some((_, key)) = native.iter().find(|(owned, _)| *owned == field) {
                baseline
                    .custom
                    .insert((*key).to_owned(), values.expect("the file holds it"));
            }
        }
        baseline.version = 5;
        restore_from(path, &baseline, later);
    };

    // MP3 v2.4: TIPL engineer and mix pairs, and Picard's TXXX:Writer.
    let (_scratch, mp3) = temp_copy("management_full.mp3", "v5-other-roles");
    let audio = mp3_audio_tail(&std::fs::read(&mp3).unwrap()).to_vec();
    let mut frames: Vec<(String, Vec<u8>)> = id3_frames(&mp3)
        .1
        .into_iter()
        .filter(|(id, _)| id != "TIPL")
        .collect();
    frames.push((
        "TIPL".to_owned(),
        b"\x03producer\x00Example Producer\x00engineer\x00Eve Engineer\x00mix\x00Max Mixer\x00"
            .to_vec(),
    ));
    frames.push(("TXXX".to_owned(), b"\x03Writer\x00Wanda Writer".to_vec()));
    let refs: Vec<(&str, &[u8])> = frames
        .iter()
        .map(|(id, payload)| (id.as_str(), payload.as_slice()))
        .collect();
    let mut bytes = id3v24_raw(&refs);
    bytes.extend_from_slice(&audio);
    std::fs::write(&mp3, &bytes).unwrap();
    let tipl = id3_people(&mp3, "TIPL");
    restore(&mp3, &[(TagField::Writer, "id3:TXXX:Writer")], &[]);
    assert_eq!(id3_people(&mp3, "TIPL"), tipl);
    assert_eq!(id3_txxx_values(&mp3, "Writer"), texts(&["Wanda Writer"]));
    assert_eq!(id3_text_values(&mp3, "TIT2"), texts(&["Management Track"]));

    // Another tagger's TXXX:WRITER.
    let (_scratch, upper) = temp_copy("management_full.mp3", "v5-other-roles-upper");
    id3_inject_frames(&upper, &[("TXXX", b"\x03WRITER\x00Other Writer")]);
    restore(&upper, &[(TagField::Writer, "id3:TXXX:WRITER")], &[]);
    assert_eq!(id3_txxx_values(&upper, "WRITER"), texts(&["Other Writer"]));

    // MP3 v2.3: IPLS engineer pairs beside a musician credit.
    let ipls = latin1(&["engineer", "Eve Engineer", "guitar", "A"]);
    let (_scratch, v23) = v23_file(
        "v5-other-roles-v23",
        &[("TIT2", b"\x00Old Title"), ("IPLS", &ipls)],
    );
    restore(&v23, &[], &[]);
    assert_eq!(
        id3_people(&v23, "IPLS"),
        vec![pair("engineer", "Eve Engineer"), pair("guitar", "A")]
    );

    // FLAC: ENGINEER, which a later run changed, and WRITER.
    let (_scratch, flac) = temp_copy("management_full.flac", "v5-other-roles");
    flac_inject_pairs(
        &flac,
        &[("ENGINEER", "Eve Engineer"), ("WRITER", "Wanda Writer")],
    );
    restore(
        &flac,
        &[
            (TagField::Engineer, "vorbis:ENGINEER"),
            (TagField::Writer, "vorbis:WRITER"),
        ],
        &[TagEdit::new(TagField::Engineer, texts(&["Changed"]))],
    );
    assert_eq!(
        vorbis_key_values(&flac, "ENGINEER"),
        texts(&["Eve Engineer"])
    );
    assert_eq!(vorbis_key_values(&flac, "WRITER"), texts(&["Wanda Writer"]));

    // M4A: ----:ENGINEER and ©dir.
    let (_scratch, m4a) = temp_copy("management_full.m4a", "v5-other-roles");
    save_tags(
        &m4a,
        &[
            TagEdit::new(TagField::Engineer, texts(&["Eve Engineer"])),
            TagEdit::new(TagField::Director, texts(&["Dora Director"])),
        ],
    )
    .unwrap();
    restore(
        &m4a,
        &[
            (TagField::Engineer, "mp4:----:ENGINEER"),
            (TagField::Director, "mp4:\u{a9}dir"),
        ],
        &[],
    );
    assert_eq!(mp4_freeform(&m4a, "ENGINEER"), texts(&["Eve Engineer"]));
    assert_eq!(mp4_text(&m4a, b"\xa9dir"), texts(&["Dora Director"]));
}

/// Values no new edit could carry (a `3/12` track number, a free-text
/// date) are written back exactly when replayed verbatim.
#[test]
fn verbatim_values_round_trip() {
    let (_scratch, path) = temp_copy("management_full.flac", "verbatim");
    let raw = [
        (TagField::TrackNumber, "3/12"),
        (TagField::Date, "circa 1970"),
    ];
    assert!(!tags::save::accepts(&TagEdit::new(
        raw[0].0,
        vec![raw[0].1.to_owned()]
    )));
    let edits: Vec<TagEdit> = raw
        .iter()
        .map(|(field, value)| TagEdit::verbatim(*field, vec![(*value).to_owned()]))
        .collect();
    save_tags(&path, &edits).unwrap();
    let fields = tags::read_fields(track_file(&path)).unwrap();
    for (field, value) in raw {
        assert_eq!(fields[&field], vec![value.to_owned()], "{field:?}");
    }
}

/// Every refused save leaves the file byte for byte as it was: a value
/// its field cannot hold, a read-only container, a credit MP4 has no home
/// for, a NUL that would split a credit or comment, a v2.3 performer
/// playing an involved role, an item lofty cannot parse, and an edit of
/// a Vorbis key spelled two ways.
#[test]
fn save_refusals_leave_the_file_as_it_was() {
    const MP3: &str = "management_full.mp3";
    const M4A: &str = "management_full.m4a";
    // (case, fixture, edit, refused as read-only rather than unencodable)
    let cases = [
        (
            "timestamp",
            MP3,
            TagEdit::new(TagField::Date, vec!["FUZZ".to_owned()]),
            false,
        ),
        (
            "count",
            MP3,
            TagEdit::new(TagField::TrackNumber, vec!["abc".to_owned()]),
            false,
        ),
        (
            "single",
            MP3,
            TagEdit::new(
                TagField::MusicBrainzReleaseId,
                vec!["one".to_owned(), "two".to_owned()],
            ),
            false,
        ),
        (
            "blank",
            MP3,
            TagEdit::new(TagField::Title, vec![String::new()]),
            false,
        ),
        (
            "aac-read-only",
            "management_full.aac",
            TagEdit::set_title("WRAP TITLE"),
            true,
        ),
        (
            "wav-read-only",
            "management_full.wav",
            TagEdit::set_title("WRAP TITLE"),
            true,
        ),
        (
            "m4a-performer",
            M4A,
            TagEdit::new(TagField::Performer, texts(PERFORMERS)),
            false,
        ),
        (
            "m4a-arranger",
            M4A,
            TagEdit::new(TagField::Arranger, texts(&["Arlo Arranger"])),
            false,
        ),
        (
            "nul-producer",
            MP3,
            TagEdit::new(TagField::Producer, texts(&["A\u{0}B"])),
            false,
        ),
        (
            "nul-performer",
            MP3,
            TagEdit::new(TagField::Performer, texts(&["A\u{0}B (guitar)"])),
            false,
        ),
        (
            "nul-comment",
            MP3,
            TagEdit::new(TagField::Comment, texts(&["a\u{0}b"])),
            false,
        ),
    ];
    for (case, name, edit, read_only) in cases {
        let (refusal, before, after) = save_refused(name, case, &[edit]);
        let expected = if read_only {
            matches!(refusal, Refusal::ReadOnlyFormat { .. })
        } else {
            matches!(refusal, Refusal::UnencodableItem { .. })
        };
        assert!(expected, "{case}: {refusal:?}");
        assert_eq!(before, after, "{case}");
    }
    // MP4 has nothing to remove, so clearing its performers is no refusal.
    let (_m4a, m4a) = temp_copy(M4A, "performer-clear");
    save_tags(&m4a, &[TagEdit::new(TagField::Performer, Vec::new())]).unwrap();

    // v2.3 keeps every credit in IPLS, where a producer is not a musician:
    // a performer playing "producer" is refused, not filed as a producer.
    let (_scratch, path) = pure_v23_copy("v23-involved");
    let before = std::fs::read(&path).unwrap();
    let result = save_tags(
        &path,
        &[TagEdit::new(
            TagField::Performer,
            texts(&["Bob (producer)"]),
        )],
    );
    assert!(
        matches!(
            result,
            Err(TagsError::SaveRefused {
                refusal: Refusal::UnencodableItem { .. },
                ..
            })
        ),
        "v2.3 involved role: {result:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before, "v2.3 involved role");

    // A tag item lofty cannot parse (a release date holding a web address)
    // is dropped on read, so the file is still catalogued; a save still
    // refuses it.
    let frames = vec![
        ("TIT2", latin1(&["Probe"])),
        ("TDRL", latin1(&["www.example.com"])),
    ];
    let (_dir, path) = raw_id3_mp3("unparsable-item", 3, &frames);
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(tag.title, "Probe", "unparsable item");
    let before = std::fs::read(&path).unwrap();
    assert!(
        save_tags(&path, &[TagEdit::set_title("New")]).is_err(),
        "unparsable item"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before, "unparsable item");

    // A Vorbis key spelled two ways is never listed, and an edit of one
    // spelling is refused rather than touching the other.
    let (_scratch, path) = temp_copy("management_full.flac", "vorbis-case");
    flac_inject_pairs(&path, &[("Mood", "Calm"), ("MOOD", "Bright")]);
    let native = tags::save::read_document(track_file(&path)).unwrap().native;
    assert!(
        native
            .keys()
            .all(|key| !key.eq_ignore_ascii_case("vorbis:mood")),
        "vorbis case variants: {native:?}"
    );
    let before = std::fs::read(&path).unwrap();
    assert!(
        save_tags(&path, &[TagEdit::native("vorbis:MOOD", Vec::new())]).is_err(),
        "vorbis case variants"
    );
    assert_eq!(
        before,
        std::fs::read(&path).unwrap(),
        "vorbis case variants"
    );
}

/// Picard's tag set as the publisher writes it for one release track.
fn picard_edits() -> Vec<TagEdit> {
    let one = |field: TagField, value: &str| TagEdit::new(field, vec![value.to_owned()]);
    vec![
        one(TagField::Title, "Blue Hour"),
        one(TagField::TitleSort, "Blue Hour, The"),
        one(TagField::AlbumSort, "Night Shift (sorted)"),
        one(TagField::Compilation, "1"),
        one(TagField::DiscSubtitle, "The Late Side"),
        one(TagField::Artist, "The Lanterns & Guest"),
        TagEdit::new(
            TagField::Artists,
            vec!["The Lanterns".to_owned(), "Guest".to_owned()],
        ),
        one(TagField::ArtistSort, "Lanterns, The & Guest"),
        one(TagField::Album, "Night Shift"),
        one(TagField::AlbumArtist, "The Lanterns"),
        one(TagField::AlbumArtistSort, "Lanterns, The"),
        one(TagField::Genre, "Indie"),
        one(TagField::TrackNumber, "3"),
        one(TagField::TrackTotal, "12"),
        one(TagField::DiscNumber, "2"),
        one(TagField::DiscTotal, "2"),
        one(TagField::Date, "2024-05-10"),
        one(TagField::OriginalDate, "2019-03-08"),
        one(TagField::ReleaseStatus, "official"),
        one(TagField::ReleaseCountry, "XW"),
        TagEdit::new(
            TagField::ReleaseType,
            vec!["album".to_owned(), "compilation".to_owned()],
        ),
        one(TagField::Media, "Digital Media"),
        TagEdit::new(
            TagField::Label,
            vec!["Harbour Lights".to_owned(), "Night Bus".to_owned()],
        ),
        one(TagField::CatalogNumber, "LNT001"),
        one(TagField::Barcode, "5051083139822"),
        one(TagField::Isrc, "GBAYE0601498"),
        one(TagField::Asin, "B07NQ6ZJ4X"),
        one(
            TagField::MusicBrainzRecordingId,
            "c0ffee00-0000-4000-8000-00000000d005",
        ),
        one(
            TagField::MusicBrainzReleaseTrackId,
            "c0ffee00-0000-4000-8000-00000000e102",
        ),
        one(
            TagField::MusicBrainzReleaseId,
            "c0ffee00-0000-4000-8000-00000000c002",
        ),
        one(
            TagField::MusicBrainzReleaseGroupId,
            "c0ffee00-0000-4000-8000-00000000b001",
        ),
        TagEdit::new(
            TagField::MusicBrainzArtistId,
            vec![
                "c0ffee00-0000-4000-8000-00000000a001".to_owned(),
                "c0ffee00-0000-4000-8000-00000000a002".to_owned(),
            ],
        ),
        one(
            TagField::MusicBrainzAlbumArtistId,
            "c0ffee00-0000-4000-8000-00000000a001",
        ),
        one(TagField::ReplayGainTrackGain, "-6.52 dB"),
        one(TagField::ReplayGainTrackPeak, "0.988525"),
        one(TagField::ReplayGainAlbumGain, "-7.01 dB"),
        one(TagField::ReplayGainAlbumPeak, "1.000000"),
        one(TagField::Lyrics, "First line\nSecond line"),
        one(TagField::Engineer, "Eve Engineer"),
        one(TagField::Mixer, "Max Mixer"),
        one(TagField::DjMixer, "Dee Jay"),
        one(TagField::Writer, "Wanda Writer"),
        one(TagField::Director, "Dora Director"),
    ]
    .into_iter()
    .chain(credit_edits())
    .collect()
}

/// The full tag set lands in every writable format through the safe
/// save, reads back field for field (and through the scan's reader),
/// and a field with no values is removed.
#[test]
fn picard_tag_set_round_trips_per_format() {
    let edits = picard_edits();
    assert_eq!(edits.len(), TagField::ALL.len());
    for name in [
        "management_full.flac",
        "management_full.mp3",
        "management_full.ogg",
        "management_full.opus",
        "management_full.m4a",
    ] {
        let (_scratch, path) = temp_copy(name, "picard");
        // MP4 has no home for performers or arrangers.
        let edits: Vec<TagEdit> = edits
            .iter()
            .filter(|edit| {
                !name.ends_with(".m4a")
                    || !matches!(edit.field, TagField::Performer | TagField::Arranger)
            })
            .cloned()
            .collect();
        save_tags(&path, &edits).unwrap_or_else(|error| panic!("{name}: {error}"));
        let fields = tags::read_fields(track_file(&path)).unwrap();
        for edit in &edits {
            assert_eq!(
                fields.get(&edit.field),
                Some(&edit.values),
                "{name}: {:?}",
                edit.field
            );
        }
        let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
        assert_eq!((tag.track_number, tag.disc_number), (3, 2), "{name}");
        assert_eq!(tag.album_artist.as_deref(), Some("The Lanterns"), "{name}");
        assert_eq!(
            tag.musicbrainz_recording_id.as_deref(),
            Some("c0ffee00-0000-4000-8000-00000000d005"),
            "{name}"
        );
        assert_eq!(
            tag.musicbrainz_release_id.as_deref(),
            Some("c0ffee00-0000-4000-8000-00000000c002"),
            "{name}"
        );
        assert_eq!(
            tag.musicbrainz_release_track_id.as_deref(),
            Some("c0ffee00-0000-4000-8000-00000000e102"),
            "{name}"
        );

        save_tags(&path, &[TagEdit::new(TagField::Barcode, Vec::new())])
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let fields = tags::read_fields(track_file(&path)).unwrap();
        assert!(!fields.contains_key(&TagField::Barcode), "{name}");
        assert_eq!(fields.len(), edits.len() - 1, "{name}");
    }
    // WAV and AAC stay read-only: nothing there for a publish to write.
    for name in ["management_full.wav", "management_full.aac"] {
        assert!(
            tags::read_fields(track_file(&fixture(name)))
                .unwrap()
                .is_empty(),
            "{name}"
        );
    }
}

/// Native items outside the managed fields are listed, removed and put
/// back verbatim: what a scrub and its undo do. ID3 comment, URL and
/// private frames are native items too, and a scrub of some leaves the
/// rest.
#[test]
fn native_items_scrub_and_restore() {
    use tags::save::read_document;
    for (name, key) in [
        ("management_full.flac", "vorbis:MOOD"),
        ("management_full.mp3", "id3:TBPM"),
        ("management_full.m4a", "mp4:----:MOOD"),
    ] {
        let (_scratch, path) = temp_copy(name, "native");
        let values = vec!["Someone".to_owned()];
        let native = |path: &Path| read_document(track_file(path)).unwrap().native;
        save_tags(&path, &[TagEdit::native(key, values.clone())])
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(native(&path).get(key), Some(&values), "{name}");
        save_tags(&path, &[TagEdit::native(key, Vec::new())])
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert!(!native(&path).contains_key(key), "{name}");
        save_tags(&path, &[TagEdit::native(key, values.clone())])
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(native(&path).get(key), Some(&values), "{name}");
    }

    // ID3 COMM, PRIV and WOAR: a scrub of two keeps the third, and a
    // restore writes the same bytes back.
    let (_scratch, path) = temp_copy("management_full.mp3", "raw-frames");
    let encode =
        |bytes: &[u8]| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
    let comment = encode(b"\x03engnote\x00a note");
    let private = encode(b"owner.example\x00\x01\x02\x03");
    let link = encode(b"https://example.org/artist");
    save_tags(
        &path,
        &[
            TagEdit::native("id3:COMM", vec![comment.clone()]),
            TagEdit::native("id3:PRIV", vec![private.clone()]),
            TagEdit::native("id3:WOAR", vec![link.clone()]),
        ],
    )
    .unwrap();
    let held = read_document(track_file(&path)).unwrap().native;
    assert_eq!(
        held.get("id3:COMM:note"),
        Some(&vec![comment.clone()]),
        "COMM"
    );
    assert!(
        !held.contains_key("id3:COMM"),
        "described COMM uses id3:COMM:<desc>"
    );
    assert_eq!(held.get("id3:PRIV"), Some(&vec![private.clone()]), "PRIV");
    assert_eq!(held.get("id3:WOAR"), Some(&vec![link.clone()]), "WOAR");
    save_tags(
        &path,
        &[
            TagEdit::native("id3:PRIV", Vec::new()),
            TagEdit::native("id3:WOAR", Vec::new()),
        ],
    )
    .unwrap();
    let scrubbed = read_document(track_file(&path)).unwrap().native;
    assert!(!scrubbed.contains_key("id3:PRIV"), "PRIV scrubbed");
    assert!(!scrubbed.contains_key("id3:WOAR"), "WOAR scrubbed");
    assert_eq!(
        scrubbed.get("id3:COMM:note"),
        Some(&vec![comment]),
        "COMM kept"
    );
    save_tags(
        &path,
        &[
            TagEdit::native("id3:PRIV", vec![private.clone()]),
            TagEdit::native("id3:WOAR", vec![link.clone()]),
        ],
    )
    .unwrap();
    let restored = read_document(track_file(&path)).unwrap().native;
    assert_eq!(
        restored.get("id3:PRIV"),
        Some(&vec![private]),
        "PRIV restored"
    );
    assert_eq!(restored.get("id3:WOAR"), Some(&vec![link]), "WOAR restored");
}

/// Embedded pictures are replaced as a set and read back byte for byte,
/// and a restore puts them back; FLAC picture-block facts go back as they
/// were, not recomputed.
#[test]
fn pictures_replace_and_restore() {
    use tags::save::{PictureSpec, read_document};
    let png = {
        let mut bytes = Vec::new();
        image::RgbImage::new(4, 4)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    };
    let front = PictureSpec {
        kind: 3,
        mime: "image/png".to_owned(),
        description: String::new(),
        data: png,
        info: None,
    };
    for name in [
        "management_full.flac",
        "management_full.mp3",
        "management_full.m4a",
    ] {
        let (_scratch, path) = temp_copy(name, "pictures");
        let before = read_document(track_file(&path)).unwrap().pictures;
        save_tags_with_pictures(&path, &[], Some(std::slice::from_ref(&front)))
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let after = read_document(track_file(&path)).unwrap().pictures;
        assert_eq!(after.len(), 1, "{name}");
        assert_eq!(after[0].data, front.data, "{name}");
        // MP4 has no picture types: its first cover reads as the front.
        assert_eq!(after[0].kind, 3, "{name}");
        save_tags_with_pictures(&path, &[], Some(&before))
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let restored = read_document(track_file(&path)).unwrap().pictures;
        if name.ends_with(".m4a") {
            let data = |list: &[PictureSpec]| {
                list.iter()
                    .map(|picture| picture.data.clone())
                    .collect::<Vec<_>>()
            };
            assert_eq!(data(&restored), data(&before), "{name}");
        } else {
            // Type, MIME type, description, bytes and FLAC picture facts.
            assert_eq!(restored, before, "{name}");
        }
    }

    // Odd FLAC picture facts are written as given, not recomputed.
    let odd = PictureSpec {
        kind: 4,
        mime: "image/png".to_owned(),
        description: "back".to_owned(),
        data: front.data.clone(),
        info: Some([7, 9, 16, 0]),
    };
    let (_scratch, path) = temp_copy("management_full.flac", "picture-facts");
    save_tags_with_pictures(&path, &[], Some(std::slice::from_ref(&odd))).unwrap();
    assert_eq!(
        read_document(track_file(&path)).unwrap().pictures,
        vec![odd],
        "flac picture facts"
    );
}

/// A frame over the listing cap is never listed, so a scrub of its id
/// removes only the small sibling, and undo brings that one back while
/// the large one stays put throughout.
#[test]
fn id3_large_frame_survives_scrub_and_undo() {
    use tags::save::read_document;
    let (_scratch, path) = temp_copy("management_full.mp3", "large-geob");
    let encode =
        |bytes: &[u8]| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
    let geob = |desc: &str, size: usize| {
        let mut payload = b"\x00application/octet-stream\x00blob.bin\x00".to_vec();
        payload.extend_from_slice(desc.as_bytes());
        payload.push(0);
        payload.extend((0..size).map(|index| (index % 251) as u8));
        payload
    };
    let large = geob("large", (1 << 20) + 4096);
    let small = encode(&geob("small", 64));
    save_tags(
        &path,
        &[TagEdit::native(
            "id3:GEOB",
            vec![encode(&large), small.clone()],
        )],
    )
    .unwrap();
    let listed = read_document(track_file(&path)).unwrap().native;
    assert_eq!(
        listed.get("id3:GEOB"),
        Some(&vec![small.clone()]),
        "only the small frame is listed"
    );
    let geob_payloads = |path: &Path| -> Vec<usize> {
        let tag = lofty::id3::v2::Id3v2Tag::from(
            lofty::read_from_path(path)
                .unwrap()
                .tag(lofty::tag::TagType::Id3v2)
                .unwrap()
                .clone(),
        );
        let mut sizes: Vec<usize> = tag
            .iter()
            .filter(|frame| frame.id().as_str() == "GEOB")
            .map(|frame| match frame {
                lofty::id3::v2::Frame::Binary(binary) => binary.as_bytes().len(),
                other => panic!("unexpected GEOB shape {other:?}"),
            })
            .collect();
        sizes.sort_unstable();
        sizes
    };
    let both = geob_payloads(&path);
    assert_eq!(both.len(), 2);
    // Scrub: the listed (small) frame goes, the large one stays.
    save_tags(&path, &[TagEdit::native("id3:GEOB", Vec::new())]).unwrap();
    assert_eq!(geob_payloads(&path), vec![both[1]], "the large frame stays");
    assert!(
        !read_document(track_file(&path))
            .unwrap()
            .native
            .contains_key("id3:GEOB")
    );
    // Undo: the small one is back beside it.
    save_tags(&path, &[TagEdit::native("id3:GEOB", vec![small.clone()])]).unwrap();
    assert_eq!(geob_payloads(&path), both, "both frames after undo");
    assert_eq!(
        read_document(track_file(&path))
            .unwrap()
            .native
            .get("id3:GEOB"),
        Some(&vec![small])
    );
}

/// An empty comment reads as absent, so a save drops it and keeps every
/// other comment, and a replay of the read document (what an undo
/// writes) saves cleanly.
#[test]
fn save_drops_empty_vorbis_values() {
    let (_scratch, path) = temp_copy("management_full.flac", "empty-vorbis");
    flac_inject_pairs(&path, &[("ZZZ_EMPTY_TEST", ""), ("LYRICS", "")]);
    let before = tags::save::read_document(track_file(&path)).unwrap();
    assert!(!before.native.contains_key("vorbis:ZZZ_EMPTY_TEST"));
    assert!(!before.values.contains_key(&TagField::Lyrics));
    let pairs_before: Vec<(String, String)> = vorbis_pairs(&path)
        .into_iter()
        .filter(|(key, value)| !value.is_empty() && key != "TITLE")
        .collect();
    assert_eq!(
        tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
            .unwrap()
            .refusal,
        None
    );
    save_tags(&path, &[TagEdit::set_title("WRAP TITLE")]).unwrap();
    assert!(vorbis_key_values(&path, "ZZZ_EMPTY_TEST").is_empty());
    assert!(vorbis_key_values(&path, "LYRICS").is_empty());
    assert_eq!(
        vorbis_key_values(&path, "TITLE"),
        vec!["WRAP TITLE".to_owned()]
    );
    let pairs_after: Vec<(String, String)> = vorbis_pairs(&path)
        .into_iter()
        .filter(|(key, _)| key != "TITLE")
        .collect();
    assert_eq!(pairs_after, pairs_before);
    let title = before.values[&TagField::Title].clone();
    save_tags(&path, &[TagEdit::new(TagField::Title, title.clone())]).unwrap();
    assert_eq!(vorbis_key_values(&path, "TITLE"), title);
}

#[test]
fn mixed_v23_detector() {
    // Synthetic pure v2.3: TYER + TDAT, no complaint.
    let pure = id3v2_bytes(3, &[("TYER", b"2024"), ("TDAT", b"0203")]);
    let report = inspect_id3_bytes(&pure).unwrap();
    assert_eq!(report.version_major, 3);
    assert_eq!(mixed_v23_detail(&report), None);

    // Synthetic mixed v2.3: a literal TDRC plus v2.4 sort frames.
    let mixed = id3v2_bytes(3, &[("TDRC", b"2024-03-02"), ("TSOP", b"Alpha")]);
    let report = inspect_id3_bytes(&mixed).unwrap();
    let detail = mixed_v23_detail(&report).unwrap();
    assert!(detail.contains("TDRC"), "{detail}");

    // lofty's v2.3 writer drops TDEN and TDTG too.
    let mixed = id3v2_bytes(3, &[("TDEN", b"2024"), ("TDTG", b"2024")]);
    let detail = mixed_v23_detail(&inspect_id3_bytes(&mixed).unwrap()).unwrap();
    assert!(
        detail.contains("TDEN") && detail.contains("TDTG"),
        "{detail}"
    );

    // iTunes' and the legacy sort frames alone are not v2.4 frames.
    let itunes = id3v2_bytes(
        3,
        &[
            ("TSO2", b"Alpha"),
            ("TCMP", b"1"),
            ("GRP1", b"Group"),
            ("XSOP", b"Alpha"),
        ],
    );
    assert_eq!(mixed_v23_detail(&inspect_id3_bytes(&itunes).unwrap()), None);

    // v2.4 tags are never "mixed".
    let modern = id3v2_bytes(4, &[("TDRC", b"2024-03-02"), ("TSOP", b"Alpha")]);
    let report = inspect_id3_bytes(&modern).unwrap();
    assert_eq!(mixed_v23_detail(&report), None);
}

/// Minimal synthetic ID3v2 tag: header plus text frames with empty flags.
fn id3v2_bytes(major: u8, frames: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, payload) in frames {
        // 1 encoding byte + payload.
        let size = payload.len() + 1;
        body.extend_from_slice(id.as_bytes());
        if major == 4 {
            body.extend_from_slice(&[
                ((size >> 21) & 0x7F) as u8,
                ((size >> 14) & 0x7F) as u8,
                ((size >> 7) & 0x7F) as u8,
                (size & 0x7F) as u8,
            ]);
        } else {
            body.extend_from_slice(&(size as u32).to_be_bytes());
        }
        body.extend_from_slice(&[0, 0]);
        body.push(3);
        body.extend_from_slice(payload);
    }
    let size = body.len();
    let mut out = vec![b'I', b'D', b'3', major, 0, 0];
    out.extend_from_slice(&[
        ((size >> 21) & 0x7F) as u8,
        ((size >> 14) & 0x7F) as u8,
        ((size >> 7) & 0x7F) as u8,
        (size & 0x7F) as u8,
    ]);
    out.extend_from_slice(&body);
    out
}

// ---------------------------------------------------------------------------
// Credits, work, comment and AcoustID fields
// ---------------------------------------------------------------------------

/// Every ID3 frame of a file in order: id and payload, read from the
/// bytes.
pub(crate) fn id3_frames(path: &Path) -> (u8, Vec<(String, Vec<u8>)>) {
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(&bytes[..3], b"ID3");
    let major = bytes[3];
    let syncsafe = |part: &[u8]| {
        part.iter()
            .fold(0usize, |acc, byte| (acc << 7) | usize::from(byte & 0x7F))
    };
    let end = 10 + syncsafe(&bytes[6..10]);
    let mut frames = Vec::new();
    let mut offset = 10;
    while offset + 10 <= end && bytes[offset] != 0 {
        let id = String::from_utf8(bytes[offset..offset + 4].to_vec()).unwrap();
        let size = if major == 4 {
            syncsafe(&bytes[offset + 4..offset + 8])
        } else {
            u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize
        };
        frames.push((id, bytes[offset + 10..offset + 10 + size].to_vec()));
        offset += 10 + size;
    }
    (major, frames)
}

/// The strings of an ID3 text payload (encoding byte first), without the
/// trailing terminator.
pub(crate) fn id3_strings(payload: &[u8]) -> Vec<String> {
    let (encoding, body) = payload.split_first().unwrap();
    let mut out: Vec<String> = match encoding {
        0 => body
            .split(|byte| *byte == 0)
            .map(|part| part.iter().map(|byte| char::from(*byte)).collect())
            .collect(),
        3 => body
            .split(|byte| *byte == 0)
            .map(|part| String::from_utf8(part.to_vec()).unwrap())
            .collect(),
        1 | 2 => {
            let units: Vec<u16> = body
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| u16::from_be_bytes(pair))
                .collect();
            // A string with no byte-order mark keeps the one before's.
            let mut order = false;
            units
                .split(|unit| *unit == 0)
                .map(|part| {
                    let (part, swap) = match part.first() {
                        Some(0xFEFF) => (&part[1..], false),
                        Some(0xFFFE) => (&part[1..], true),
                        _ => (part, order),
                    };
                    order = swap;
                    let units: Vec<u16> = part
                        .iter()
                        .map(|unit| if swap { unit.swap_bytes() } else { *unit })
                        .collect();
                    String::from_utf16(&units).unwrap()
                })
                .collect()
        }
        other => panic!("encoding {other}"),
    };
    while out.last().is_some_and(String::is_empty) {
        out.pop();
    }
    out
}

/// The values of one text frame.
pub(crate) fn id3_text_values(path: &Path, id: &str) -> Vec<String> {
    id3_frames(path)
        .1
        .iter()
        .find(|(frame, _)| frame == id)
        .map(|(_, payload)| id3_strings(payload))
        .unwrap_or_default()
}

/// The values of the `TXXX` frame with this description.
pub(crate) fn id3_txxx_values(path: &Path, description: &str) -> Vec<String> {
    id3_frames(path)
        .1
        .iter()
        .filter(|(id, _)| id == "TXXX")
        .map(|(_, payload)| id3_strings(payload))
        .find(|strings| strings.first().map(String::as_str) == Some(description))
        .map(|strings| strings[1..].to_vec())
        .unwrap_or_default()
}

/// The role and name pairs of a `TIPL`, `TMCL` or `IPLS` frame.
pub(crate) fn id3_people(path: &Path, id: &str) -> Vec<(String, String)> {
    let frames: Vec<Vec<u8>> = id3_frames(path)
        .1
        .into_iter()
        .filter(|(frame, _)| frame == id)
        .map(|(_, payload)| payload)
        .collect();
    assert!(frames.len() <= 1, "several {id} frames");
    frames
        .first()
        .map(|payload| {
            id3_strings(payload)
                .chunks(2)
                .map(|pair| (pair[0].clone(), pair[1].clone()))
                .collect()
        })
        .unwrap_or_default()
}

/// Every `COMM` frame: language, description, text.
pub(crate) fn id3_comments(path: &Path) -> Vec<(String, String, String)> {
    id3_frames(path)
        .1
        .iter()
        .filter(|(id, _)| id == "COMM")
        .map(|(_, payload)| {
            let language = String::from_utf8(payload[1..4].to_vec()).unwrap();
            let mut rest = vec![payload[0]];
            rest.extend_from_slice(&payload[4..]);
            let mut strings = id3_strings(&rest);
            strings.resize(2, String::new());
            (language, strings[0].clone(), strings[1].clone())
        })
        .collect()
}

/// A raw ID3v2.3 tag holding these frames in this order.
pub(crate) fn id3v23_raw(frames: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, payload) in frames {
        body.extend_from_slice(id.as_bytes());
        body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(payload);
    }
    let size = body.len();
    let mut out = vec![b'I', b'D', b'3', 3, 0, 0];
    out.extend_from_slice(&[
        ((size >> 21) & 0x7F) as u8,
        ((size >> 14) & 0x7F) as u8,
        ((size >> 7) & 0x7F) as u8,
        (size & 0x7F) as u8,
    ]);
    out.extend_from_slice(&body);
    out
}

/// A UTF-16 people payload: each string big-endian with its own
/// byte-order mark (Picard, mutagen), or, as lofty 0.25's v2.3 writer
/// lays one out, a single little-endian mark at the start.
fn utf16_people(pairs: &[(&str, &str)], one_mark: bool) -> Vec<u8> {
    let mut payload = vec![1];
    for (index, part) in pairs
        .iter()
        .flat_map(|(role, name)| [*role, *name])
        .enumerate()
    {
        if one_mark {
            if index == 0 {
                payload.extend_from_slice(&[0xFF, 0xFE]);
            }
            for unit in part.encode_utf16() {
                payload.extend_from_slice(&unit.to_le_bytes());
            }
        } else {
            payload.extend_from_slice(&[0xFE, 0xFF]);
            for unit in part.encode_utf16() {
                payload.extend_from_slice(&unit.to_be_bytes());
            }
        }
        payload.extend_from_slice(&[0, 0]);
    }
    payload
}

/// A v2.3 file holding these frames over the fixture's audio.
fn v23_file(test: &str, frames: &[(&str, &[u8])]) -> (ScratchDir, PathBuf) {
    let audio = mp3_audio_tail(&std::fs::read(fixture("management_full.mp3")).unwrap()).to_vec();
    let mut bytes = id3v23_raw(frames);
    bytes.extend_from_slice(&audio);
    let dir = ScratchDir::new(test);
    let path = dir.join("v23.mp3");
    std::fs::write(&path, &bytes).unwrap();
    (dir, path)
}

/// A raw ID3v2.4 tag holding these frames in this order.
fn id3v24_raw(frames: &[(&str, &[u8])]) -> Vec<u8> {
    let syncsafe = |len: usize| {
        [
            ((len >> 21) & 0x7F) as u8,
            ((len >> 14) & 0x7F) as u8,
            ((len >> 7) & 0x7F) as u8,
            (len & 0x7F) as u8,
        ]
    };
    let mut body = Vec::new();
    for (id, payload) in frames {
        body.extend_from_slice(id.as_bytes());
        body.extend_from_slice(&syncsafe(payload.len()));
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(payload);
    }
    let mut out = vec![b'I', b'D', b'3', 4, 0, 0];
    out.extend_from_slice(&syncsafe(body.len()));
    out.extend_from_slice(&body);
    out
}

/// The packets of the first logical stream of an Ogg file.
fn ogg_packets(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut packets = Vec::new();
    let mut assembly = Vec::new();
    let mut serial = None;
    let mut offset = 0;
    while offset + 27 <= bytes.len() {
        assert_eq!(&bytes[offset..offset + 4], b"OggS");
        let page_serial = u32::from_le_bytes(bytes[offset + 14..offset + 18].try_into().unwrap());
        let segments = bytes[offset + 26] as usize;
        let table = &bytes[offset + 27..offset + 27 + segments];
        let mut data = offset + 27 + segments;
        let ours = *serial.get_or_insert(page_serial) == page_serial;
        for len in table {
            let len = *len as usize;
            if ours {
                assembly.extend_from_slice(&bytes[data..data + len]);
                if len < 255 {
                    packets.push(std::mem::take(&mut assembly));
                }
            }
            data += len;
        }
        offset = data;
    }
    packets
}

/// A Vorbis comment payload's pairs in order.
fn vorbis_comment_pairs(payload: &[u8]) -> Vec<(String, String)> {
    let word = |at: usize| u32::from_le_bytes(payload[at..at + 4].try_into().unwrap()) as usize;
    let mut cursor = 4 + word(0);
    let count = word(cursor);
    cursor += 4;
    let mut out = Vec::new();
    for _ in 0..count {
        let len = word(cursor);
        cursor += 4;
        let pair = std::str::from_utf8(&payload[cursor..cursor + len]).unwrap();
        cursor += len;
        let (key, value) = pair.split_once('=').unwrap();
        out.push((key.to_owned(), value.to_owned()));
    }
    out
}

/// Every Vorbis comment pair of a FLAC, Ogg Vorbis or Opus file in order.
fn vorbis_pairs(path: &Path) -> Vec<(String, String)> {
    let bytes = std::fs::read(path).unwrap();
    if &bytes[..4] == b"fLaC" {
        let mut offset = 4;
        loop {
            let header = bytes[offset];
            let len =
                u32::from_be_bytes([0, bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
                    as usize;
            if header & 0x7F == 4 {
                return vorbis_comment_pairs(&bytes[offset + 4..offset + 4 + len]);
            }
            offset += 4 + len;
            assert_eq!(header & 0x80, 0, "comment block missing");
        }
    }
    let packet = &ogg_packets(&bytes)[1];
    let magic = if packet.starts_with(b"OpusTags") {
        8
    } else {
        7
    };
    vorbis_comment_pairs(&packet[magic..])
}

pub(crate) fn vorbis_key_values(path: &Path, key: &str) -> Vec<String> {
    vorbis_pairs(path)
        .into_iter()
        .filter(|(held, _)| held.eq_ignore_ascii_case(key))
        .map(|(_, value)| value)
        .collect()
}

/// The audio of any writable fixture: what follows the tags.
fn audio_bytes(path: &Path) -> Vec<u8> {
    let bytes = std::fs::read(path).unwrap();
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("flac") => flac_audio_tail(&bytes).to_vec(),
        Some("mp3") => mp3_audio_tail(&bytes).to_vec(),
        Some("m4a") => m4a_mdat(&bytes).to_vec(),
        // Ogg: every packet after the comment packet (the Vorbis setup
        // header and the audio).
        _ => ogg_packets(&bytes)[2..].concat(),
    }
}

/// An MP4 item compared whole: kind, freeform name, data payloads.
type AtomView = (Vec<u8>, Option<String>, Vec<Vec<u8>>);

/// One MP4 `ilst` item: its kind, freeform name, and data payloads with
/// their data types.
struct Mp4Atom {
    kind: [u8; 4],
    name: Option<String>,
    data: Vec<Vec<u8>>,
    types: Vec<u32>,
}

fn mp4_boxes(bytes: &[u8], start: usize, end: usize) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut offset = start;
    while offset + 8 <= end {
        let size = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = bytes[offset + 4..offset + 8].try_into().unwrap();
        out.push((kind, offset + 8, offset + size));
        offset += size;
    }
    out
}

fn mp4_atoms(path: &Path) -> Vec<Mp4Atom> {
    let bytes = std::fs::read(path).unwrap();
    let find = |start: usize, end: usize, kind: &[u8; 4]| {
        mp4_boxes(&bytes, start, end)
            .into_iter()
            .find(|(held, _, _)| held == kind)
            .map(|(_, content, end)| (content, end))
            .unwrap()
    };
    let (start, end) = find(0, bytes.len(), b"moov");
    let (start, end) = find(start, end, b"udta");
    let (start, end) = find(start, end, b"meta");
    let (start, end) = find(start + 4, end, b"ilst");
    mp4_boxes(&bytes, start, end)
        .into_iter()
        .map(|(kind, content, end)| {
            let mut name = None;
            let mut data = Vec::new();
            let mut types = Vec::new();
            for (child, inner, child_end) in mp4_boxes(&bytes, content, end) {
                match &child {
                    b"name" => {
                        name =
                            Some(String::from_utf8(bytes[inner + 4..child_end].to_vec()).unwrap());
                    }
                    b"data" => {
                        data.push(bytes[inner + 8..child_end].to_vec());
                        types.push(u32::from_be_bytes(
                            bytes[inner..inner + 4].try_into().unwrap(),
                        ));
                    }
                    _ => {}
                }
            }
            Mp4Atom {
                kind,
                name,
                data,
                types,
            }
        })
        .collect()
}

pub(crate) fn mp4_text(path: &Path, kind: &[u8; 4]) -> Vec<String> {
    mp4_atoms(path)
        .into_iter()
        .filter(|atom| &atom.kind == kind)
        .flat_map(|atom| atom.data)
        .map(|data| String::from_utf8(data).unwrap())
        .collect()
}

pub(crate) fn mp4_freeform(path: &Path, name: &str) -> Vec<String> {
    mp4_atoms(path)
        .into_iter()
        .filter(|atom| &atom.kind == b"----" && atom.name.as_deref() == Some(name))
        .flat_map(|atom| atom.data)
        .map(|data| String::from_utf8(data).unwrap())
        .collect()
}

/// A big-endian integer atom's values.
fn mp4_integers(path: &Path, kind: &[u8; 4]) -> Vec<u64> {
    mp4_atoms(path)
        .into_iter()
        .filter(|atom| &atom.kind == kind)
        .flat_map(|atom| atom.data)
        .map(|data| {
            data.iter()
                .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
        })
        .collect()
}

fn texts(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

fn pair(role: &str, name: &str) -> (String, String) {
    (role.to_owned(), name.to_owned())
}

const PERFORMERS: &[&str] = &[
    "A (guitar)",
    "B (lead vocals)",
    "C",
    "A (drums (drum set))",
    "Sunn O))) (guitar)",
];

/// The pairs [`PERFORMERS`] are written as: instrument, then name.
fn performer_pairs() -> Vec<(String, String)> {
    vec![
        pair("guitar", "A"),
        pair("lead vocals", "B"),
        pair("", "C"),
        pair("drums (drum set)", "A"),
        pair("guitar", "Sunn O)))"),
    ]
}

/// One value set for every field beyond the release facts.
fn credit_edits() -> Vec<TagEdit> {
    let many = |field: TagField, values: &[&str]| TagEdit::new(field, texts(values));
    vec![
        many(TagField::AlbumArtists, &["The Lanterns", "Guest"]),
        many(TagField::Work, &["Night Suite"]),
        many(
            TagField::MusicBrainzWorkId,
            &["c0ffee00-0000-4000-8000-00000000f001"],
        ),
        many(TagField::Movement, &["Allegro"]),
        many(TagField::MovementNumber, &["2"]),
        many(TagField::MovementCount, &["4"]),
        many(TagField::Composer, &["Ada Composer", "Ben Composer"]),
        many(TagField::Lyricist, &["Lyra Writer"]),
        many(TagField::Conductor, &["Carl Conductor"]),
        many(TagField::Performer, PERFORMERS),
        many(TagField::Arranger, &["Arlo Arranger"]),
        many(TagField::Remixer, &["Rémi Mixer"]),
        many(TagField::Producer, &["Pia Producer", "Pete Producer"]),
        many(TagField::Comment, &["A comment, with ünïcode"]),
        many(TagField::Copyright, &["2024 Night Bus"]),
        many(TagField::EncodedBy, &["DroppedNeedle"]),
        many(
            TagField::AcoustIdId,
            &["c0ffee00-0000-4000-8000-0000000a0001"],
        ),
        many(TagField::AcoustIdFingerprint, &["AQADtEmUaEkSRUkS"]),
    ]
}

fn value_of(edits: &[TagEdit], field: TagField) -> Vec<String> {
    edits
        .iter()
        .find(|edit| edit.field == field)
        .unwrap()
        .values
        .clone()
}

/// Saves `edits` and checks each lands where `check` reads it from the
/// bytes; a later title edit leaves them all as they are, and the audio
/// stays byte for byte.
fn credits_round_trip(path: &Path, edits: &[TagEdit], check: &dyn Fn(&Path)) {
    let name = path.display().to_string();
    let audio = audio_bytes(path);
    save_tags(path, edits).unwrap_or_else(|error| panic!("{name}: {error}"));
    check(path);
    let fields = tags::read_fields(track_file(path)).unwrap();
    save_tags(path, &[TagEdit::set_title("Later")])
        .unwrap_or_else(|error| panic!("{name}: {error}"));
    check(path);
    let after = tags::read_fields(track_file(path)).unwrap();
    for edit in edits {
        assert_eq!(after.get(&edit.field), fields.get(&edit.field), "{name}");
    }
    assert_eq!(audio_bytes(path), audio, "{name}: audio changed");
}

/// A pure ID3v2.3 tag over the fixture's audio.
fn pure_v23_copy(test: &str) -> (ScratchDir, PathBuf) {
    let audio = mp3_audio_tail(&std::fs::read(fixture("management_full.mp3")).unwrap()).to_vec();
    let mut tag = id3v2_bytes(
        3,
        &[
            ("TIT2", b"Management Track"),
            ("TPE1", b"Alpha feat. Beta"),
            ("TYER", b"2024"),
            ("TRCK", b"2"),
        ],
    );
    tag.extend_from_slice(&audio);
    let dir = ScratchDir::new(test);
    let path = dir.join("pure_v23.mp3");
    std::fs::write(&path, &tag).unwrap();
    (dir, path)
}

/// Every credit, work, comment and AcoustID field, and the other roles
/// (engineer, mixer, DJ-mixer, writer, director), lands in its Picard home
/// per format (Vorbis comments, ID3v2.4, a clean ID3v2.3 tag, MP4 atoms),
/// reads back as written, survives a later title save, and leaves the
/// audio (an MP4's `mdat`) byte for byte.
#[test]
fn credit_fields_land_in_their_homes() {
    for name in [
        "management_full.flac",
        "management_full.ogg",
        "management_full.opus",
    ] {
        let (_scratch, path) = temp_copy(name, "credits-vorbis");
        let edits = credit_edits();
        let check = |path: &Path| {
            for (key, field) in [
                ("ALBUMARTISTS", TagField::AlbumArtists),
                ("WORK", TagField::Work),
                ("MUSICBRAINZ_WORKID", TagField::MusicBrainzWorkId),
                ("MOVEMENTNAME", TagField::Movement),
                ("MOVEMENT", TagField::MovementNumber),
                ("MOVEMENTTOTAL", TagField::MovementCount),
                ("COMPOSER", TagField::Composer),
                ("LYRICIST", TagField::Lyricist),
                ("CONDUCTOR", TagField::Conductor),
                ("PERFORMER", TagField::Performer),
                ("ARRANGER", TagField::Arranger),
                ("REMIXER", TagField::Remixer),
                ("PRODUCER", TagField::Producer),
                ("COMMENT", TagField::Comment),
                ("COPYRIGHT", TagField::Copyright),
                ("ENCODEDBY", TagField::EncodedBy),
                ("ACOUSTID_ID", TagField::AcoustIdId),
                ("ACOUSTID_FINGERPRINT", TagField::AcoustIdFingerprint),
            ] {
                assert_eq!(
                    vorbis_key_values(path, key),
                    value_of(&edits, field),
                    "{name}: {key}"
                );
            }
            assert!(vorbis_key_values(path, "ENCODED-BY").is_empty(), "{name}");
        };
        credits_round_trip(&path, &edits, &check);
        let fields = tags::read_fields(track_file(&path)).unwrap();
        for edit in &edits {
            assert_eq!(fields.get(&edit.field), Some(&edit.values), "{name}");
        }
    }

    // ID3v2.4.
    let (_scratch, path) = temp_copy("management_full.mp3", "credits-v24");
    let edits = credit_edits();
    let check = |path: &Path| {
        assert_eq!(id3_frames(path).0, 4, "v2.4");
        for (description, field) in [
            ("ALBUMARTISTS", TagField::AlbumArtists),
            ("WORK", TagField::Work),
            ("MusicBrainz Work Id", TagField::MusicBrainzWorkId),
            ("Acoustid Id", TagField::AcoustIdId),
            ("Acoustid Fingerprint", TagField::AcoustIdFingerprint),
        ] {
            assert_eq!(
                id3_txxx_values(path, description),
                value_of(&edits, field),
                "v2.4: {description}"
            );
        }
        for (id, field) in [
            ("MVNM", TagField::Movement),
            ("TCOM", TagField::Composer),
            ("TEXT", TagField::Lyricist),
            ("TPE3", TagField::Conductor),
            ("TPE4", TagField::Remixer),
            ("TCOP", TagField::Copyright),
            ("TENC", TagField::EncodedBy),
        ] {
            assert_eq!(
                id3_text_values(path, id),
                value_of(&edits, field),
                "v2.4: {id}"
            );
        }
        assert!(
            id3_frames(path).1.iter().all(|(id, _)| id != "TIT1"),
            "v2.4"
        );
        assert_eq!(id3_text_values(path, "MVIN"), texts(&["2/4"]), "v2.4");
        assert_eq!(id3_people(path, "TMCL"), performer_pairs(), "v2.4");
        // The fixture's producer pair is replaced in place; the arranger
        // pair is added after it.
        assert_eq!(
            id3_people(path, "TIPL"),
            vec![
                pair("producer", "Pia Producer"),
                pair("producer", "Pete Producer"),
                pair("arranger", "Arlo Arranger"),
            ],
            "v2.4"
        );
        assert_eq!(
            id3_comments(path),
            vec![(
                "eng".to_owned(),
                String::new(),
                "A comment, with ünïcode".to_owned()
            )],
            "v2.4"
        );
    };
    credits_round_trip(&path, &edits, &check);
    let fields = tags::read_fields(track_file(&path)).unwrap();
    for edit in &edits {
        assert_eq!(
            fields.get(&edit.field),
            Some(&edit.values),
            "v2.4: {:?}",
            edit.field
        );
    }

    // Pure ID3v2.3 receiving multi-valued `AlbumArtists` and `Composer` upgrades
    // to ID3v2.4 so every value stays separate, moving performers to `TMCL` and
    // involved roles to `TIPL`.
    let (_scratch, path) = pure_v23_copy("tags-credits-v23");
    let check = |path: &Path| {
        assert_eq!(id3_frames(path).0, 4, "v2.3 upgraded to v2.4");
        for (description, field) in [
            ("ALBUMARTISTS", TagField::AlbumArtists),
            ("WORK", TagField::Work),
            ("MusicBrainz Work Id", TagField::MusicBrainzWorkId),
            ("Acoustid Id", TagField::AcoustIdId),
            ("Acoustid Fingerprint", TagField::AcoustIdFingerprint),
        ] {
            assert_eq!(
                id3_txxx_values(path, description),
                value_of(&edits, field),
                "v2.3 upgraded: {description}"
            );
        }
        for (id, field) in [
            ("MVNM", TagField::Movement),
            ("TCOM", TagField::Composer),
            ("TEXT", TagField::Lyricist),
            ("TPE3", TagField::Conductor),
            ("TPE4", TagField::Remixer),
            ("TCOP", TagField::Copyright),
            ("TENC", TagField::EncodedBy),
        ] {
            assert_eq!(
                id3_text_values(path, id),
                value_of(&edits, field),
                "v2.3 upgraded: {id}"
            );
        }
        assert_eq!(
            id3_text_values(path, "MVIN"),
            texts(&["2/4"]),
            "v2.3 upgraded"
        );
        assert_eq!(id3_people(path, "TMCL"), performer_pairs(), "v2.3 upgraded");
        assert_eq!(
            id3_people(path, "TIPL"),
            vec![
                pair("arranger", "Arlo Arranger"),
                pair("producer", "Pia Producer"),
                pair("producer", "Pete Producer"),
            ],
            "v2.3 upgraded"
        );
        assert_eq!(
            id3_comments(path),
            vec![(
                "eng".to_owned(),
                String::new(),
                "A comment, with ünïcode".to_owned()
            )],
            "v2.3 upgraded"
        );
    };
    credits_round_trip(&path, &edits, &check);
    let fields = tags::read_fields(track_file(&path)).unwrap();
    for edit in &edits {
        assert_eq!(
            fields.get(&edit.field),
            Some(&edit.values),
            "v2.3 upgraded: {:?}",
            edit.field
        );
    }

    // MP4, which has no home for performers or arrangers.
    let (_scratch, path) = temp_copy("management_full.m4a", "credits-m4a");
    let edits: Vec<TagEdit> = credit_edits()
        .into_iter()
        .filter(|edit| !matches!(edit.field, TagField::Performer | TagField::Arranger))
        .collect();
    let check = |path: &Path| {
        for (kind, field) in [
            (b"\xa9wrk", TagField::Work),
            (b"\xa9mvn", TagField::Movement),
            (b"\xa9wrt", TagField::Composer),
            (b"\xa9cmt", TagField::Comment),
            (b"cprt", TagField::Copyright),
            (b"\xa9too", TagField::EncodedBy),
        ] {
            assert_eq!(
                mp4_text(path, kind),
                value_of(&edits, field),
                "m4a: {field:?}"
            );
        }
        for (name, field) in [
            ("ALBUMARTISTS", TagField::AlbumArtists),
            ("MusicBrainz Work Id", TagField::MusicBrainzWorkId),
            ("LYRICIST", TagField::Lyricist),
            ("CONDUCTOR", TagField::Conductor),
            ("REMIXER", TagField::Remixer),
            ("PRODUCER", TagField::Producer),
            ("Acoustid Id", TagField::AcoustIdId),
            ("Acoustid Fingerprint", TagField::AcoustIdFingerprint),
        ] {
            assert_eq!(
                mp4_freeform(path, name),
                value_of(&edits, field),
                "m4a: {name}"
            );
        }
        assert_eq!(mp4_integers(path, b"\xa9mvi"), vec![2], "m4a");
        assert_eq!(mp4_integers(path, b"\xa9mvc"), vec![4], "m4a");
    };
    // `credits_round_trip` also holds the `mdat` byte for byte.
    credits_round_trip(&path, &edits, &check);
    let fields = tags::read_fields(track_file(&path)).unwrap();
    for edit in &edits {
        assert_eq!(
            fields.get(&edit.field),
            Some(&edit.values),
            "m4a: {:?}",
            edit.field
        );
    }

    // Engineer, mixer, DJ-mixer, writer and director, in every format.
    let many = |field: TagField, values: &[&str]| TagEdit::new(field, texts(values));
    let edits = vec![
        many(TagField::Engineer, &["Eve Engineer", "Ed Engineer"]),
        many(TagField::Mixer, &["Max Mixer"]),
        many(TagField::DjMixer, &["Dee Jay"]),
        many(TagField::Writer, &["Wanda Writer", "Will Writer"]),
        many(TagField::Director, &["Dora Director"]),
    ];
    let read_back = |path: &Path| {
        let fields = tags::read_fields(track_file(path)).unwrap();
        for edit in &edits {
            assert_eq!(
                fields.get(&edit.field),
                Some(&edit.values),
                "{}: {:?}",
                path.display(),
                edit.field
            );
        }
    };
    let people = |role_of: &dyn Fn(TagField) -> &'static str| {
        let mut pairs = Vec::new();
        for field in [TagField::Engineer, TagField::Mixer, TagField::DjMixer] {
            for name in value_of(&edits, field) {
                pairs.push((role_of(field).to_owned(), name));
            }
        }
        pairs
    };
    let role_of = |field: TagField| match field {
        TagField::Engineer => "engineer",
        TagField::Mixer => "mix",
        _ => "DJ-mix",
    };

    for name in ["management_full.flac", "management_full.ogg"] {
        let (_scratch, path) = temp_copy(name, "other-roles-vorbis");
        let check = |path: &Path| {
            for (key, field) in [
                ("ENGINEER", TagField::Engineer),
                ("MIXER", TagField::Mixer),
                ("DJMIXER", TagField::DjMixer),
                ("WRITER", TagField::Writer),
                ("DIRECTOR", TagField::Director),
            ] {
                assert_eq!(
                    vorbis_key_values(path, key),
                    value_of(&edits, field),
                    "other roles {name}: {key}"
                );
            }
        };
        credits_round_trip(&path, &edits, &check);
        read_back(&path);
    }

    let (_scratch, mp3) = temp_copy("management_full.mp3", "other-roles-v24");
    let check = |path: &Path| {
        assert_eq!(id3_frames(path).0, 4, "other roles v2.4");
        let mut tipl = vec![pair("producer", "Example Producer")];
        tipl.extend(people(&role_of));
        assert_eq!(id3_people(path, "TIPL"), tipl, "other roles v2.4");
        assert_eq!(
            id3_txxx_values(path, "Writer"),
            value_of(&edits, TagField::Writer),
            "other roles v2.4"
        );
        assert_eq!(
            id3_txxx_values(path, "DIRECTOR"),
            value_of(&edits, TagField::Director),
            "other roles v2.4"
        );
    };
    credits_round_trip(&mp3, &edits, &check);
    read_back(&mp3);

    // Pure ID3v2.3 receiving 2 `Writer` values upgrades to ID3v2.4 so both
    // writers stay separate and pairs land in `TIPL`.
    let (_scratch, v23) = pure_v23_copy("other-roles-v23");
    let check = |path: &Path| {
        assert_eq!(id3_frames(path).0, 4, "other roles v2.3 upgraded");
        assert_eq!(
            id3_people(path, "TIPL"),
            people(&role_of),
            "other roles v2.3 upgraded"
        );
        assert_eq!(
            id3_txxx_values(path, "Writer"),
            value_of(&edits, TagField::Writer),
            "other roles v2.3 upgraded"
        );
        assert_eq!(
            id3_txxx_values(path, "DIRECTOR"),
            value_of(&edits, TagField::Director),
            "other roles v2.3 upgraded"
        );
    };
    credits_round_trip(&v23, &edits, &check);
    read_back(&v23);

    let (_scratch, m4a) = temp_copy("management_full.m4a", "other-roles-m4a");
    let check = |path: &Path| {
        for (name, field) in [
            ("ENGINEER", TagField::Engineer),
            ("MIXER", TagField::Mixer),
            ("DJMIXER", TagField::DjMixer),
            ("writer", TagField::Writer),
        ] {
            assert_eq!(
                mp4_freeform(path, name),
                value_of(&edits, field),
                "other roles m4a: {name}"
            );
        }
        assert_eq!(
            mp4_text(path, b"\xa9dir"),
            value_of(&edits, TagField::Director),
            "other roles m4a"
        );
    };
    credits_round_trip(&m4a, &edits, &check);
    read_back(&m4a);
}

/// The fixtures v2's generator tagged read their credits, work and
/// AcoustID values under the fields, no longer as native items.
#[test]
fn management_fixtures_read_their_credits() {
    let id = |n: u8| format!("10000000-0000-4000-8000-00000000000{n}");
    for name in [
        "management_full.mp3",
        "management_full.flac",
        "management_full.ogg",
        "management_full.opus",
        "management_full.m4a",
    ] {
        let document = tags::save::read_document(track_file(&fixture(name))).unwrap();
        let get = |field: TagField| document.values.get(&field).cloned().unwrap_or_default();
        // The MP4 fixture carries no composer.
        if name != "management_full.m4a" {
            assert_eq!(
                get(TagField::Composer),
                texts(&["Example Composer"]),
                "{name}"
            );
        }
        assert_eq!(
            get(TagField::Lyricist),
            texts(&["Example Lyricist"]),
            "{name}"
        );
        assert_eq!(
            get(TagField::Producer),
            texts(&["Example Producer"]),
            "{name}"
        );
        assert_eq!(get(TagField::Work), texts(&["Example Work"]), "{name}");
        assert_eq!(get(TagField::MusicBrainzWorkId), vec![id(7)], "{name}");
        assert_eq!(get(TagField::Isrc), texts(&["GBABC2400001"]), "{name}");
        // The scan reads the ISRC as an edition tag, which matching uses.
        let path = fixture(name);
        let (scanned, _) =
            tags::read::read_scan_metadata(track_file(&path), format_for_path(&path).unwrap())
                .unwrap();
        assert_eq!(scanned.edition.isrcs, ["GBABC2400001"], "{name}");
        assert_eq!(get(TagField::AcoustIdId), vec![id(8)], "{name}");
        assert_eq!(
            get(TagField::AcoustIdFingerprint),
            texts(&["AQAD-management-fingerprint"]),
            "{name}"
        );
        for key in document.native.keys() {
            let folded = key.to_ascii_lowercase();
            assert!(
                ["composer", "lyricist", "tcom", "text", "work", "acoustid"]
                    .iter()
                    .all(|owned| !folded.ends_with(owned)),
                "{name}: {key} is still native"
            );
        }
    }
}

/// The fixture MP3 with its `TIPL` swapped for `tipl` and `extra` frames
/// after it, as a v2.4 tag, and its audio.
fn mp3_with_tipl(
    test: &str,
    tipl: &[u8],
    extra: &[(&str, &[u8])],
) -> (ScratchDir, PathBuf, Vec<u8>) {
    let (scratch, mp3) = temp_copy("management_full.mp3", test);
    let audio = mp3_audio_tail(&std::fs::read(&mp3).unwrap()).to_vec();
    let mut frames: Vec<(String, Vec<u8>)> = id3_frames(&mp3)
        .1
        .into_iter()
        .filter(|(id, _)| id != "TIPL")
        .collect();
    frames.push(("TIPL".to_owned(), tipl.to_vec()));
    for (id, payload) in extra {
        frames.push(((*id).to_owned(), payload.to_vec()));
    }
    let refs: Vec<(&str, &[u8])> = frames
        .iter()
        .map(|(id, payload)| (id.as_str(), payload.as_slice()))
        .collect();
    let mut bytes = id3v24_raw(&refs);
    bytes.extend_from_slice(&audio);
    std::fs::write(&mp3, &bytes).unwrap();
    (scratch, mp3, audio)
}

/// The ID3 frames of `path` but those `skip` names, sorted: text frames by
/// their values, any other by its payload.
fn id3_frames_but(path: &Path, skip: impl Fn(&str, &[u8]) -> bool) -> Vec<(String, Vec<String>)> {
    let mut frames: Vec<(String, Vec<String>)> = id3_frames(path)
        .1
        .into_iter()
        .filter(|(id, payload)| !skip(id.as_str(), payload.as_slice()))
        .map(|(id, payload)| {
            let decoded = if id.starts_with('T') {
                id3_strings(&payload)
            } else {
                vec![format!("{payload:?}")]
            };
            (id, decoded)
        })
        .collect();
    frames.sort();
    frames
}

/// An edit of one role leaves its neighbours as they were, in order, and
/// the audio too. Producer, comment and composer edits keep a foreign
/// `TIPL` pair, an iTunNORM `COMM`, an unknown `TXXX`, an unknown Vorbis
/// key and an unknown MP4 freeform. An engineer edit replaces only the
/// engineer pairs (a `mastering` pair, a producer and v2.3 musician
/// credits stay), and a writer edit updates another tagger's
/// `TXXX:WRITER` in place, as one frame.
#[test]
fn role_edits_leave_neighbours_alone() {
    let edits = [
        TagEdit::new(TagField::Producer, texts(&["New Producer"])),
        TagEdit::new(TagField::Comment, texts(&["New comment"])),
        TagEdit::new(TagField::Composer, texts(&["New Composer"])),
    ];

    // MP3: the fixture's TIPL swapped for one with neighbours, plus an
    // iTunNORM comment and an unknown TXXX.
    let itunnorm = b"\x00engiTunNORM\x00 00000A1B 00000C2D".to_vec();
    let (_scratch, mp3, audio) = mp3_with_tipl(
        "neighbours",
        b"\x03engineer\x00Eve Engineer\x00producer\x00Example Producer\x00mix\x00Max Mixer\x00",
        &[
            ("COMM", &itunnorm),
            ("TXXX", b"\x03ZZZ_UNHEARD_OF\x00mystery"),
        ],
    );
    let untouched =
        |path: &Path| id3_frames_but(path, |id, _| matches!(id, "TIPL" | "COMM" | "TCOM"));
    let before = untouched(&mp3);
    save_tags(&mp3, &edits).unwrap();
    assert_eq!(
        id3_people(&mp3, "TIPL"),
        vec![
            pair("engineer", "Eve Engineer"),
            pair("producer", "New Producer"),
            pair("mix", "Max Mixer"),
        ],
        "credits mp3"
    );
    let comments: Vec<Vec<u8>> = id3_frames(&mp3)
        .1
        .into_iter()
        .filter(|(id, _)| id == "COMM")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(comments.len(), 2, "credits mp3");
    assert!(comments.contains(&itunnorm), "iTunNORM changed");
    assert!(
        id3_comments(&mp3).contains(&("eng".to_owned(), String::new(), "New comment".to_owned())),
        "credits mp3"
    );
    assert_eq!(
        id3_text_values(&mp3, "TCOM"),
        texts(&["New Composer"]),
        "credits mp3"
    );
    assert_eq!(
        id3_txxx_values(&mp3, "ZZZ_UNHEARD_OF"),
        texts(&["mystery"]),
        "credits mp3"
    );
    assert_eq!(untouched(&mp3), before, "credits mp3");
    assert_eq!(audio_bytes(&mp3), audio, "credits mp3");

    // FLAC: an unknown key beside CUSTOM_KEEP; every untouched pair keeps
    // its place.
    let (_scratch, flac) = temp_copy("management_full.flac", "neighbours");
    flac_inject_pairs(&flac, &[("ZZZ_UNHEARD_OF_FIELD", "mystery")]);
    let edited = ["PRODUCER", "COMMENT", "COMPOSER"];
    let rest = |path: &Path| -> Vec<(String, String)> {
        vorbis_pairs(path)
            .into_iter()
            .filter(|(key, _)| !edited.contains(&key.as_str()))
            .collect()
    };
    let before = rest(&flac);
    save_tags(&flac, &edits).unwrap();
    assert_eq!(rest(&flac), before, "credits flac");
    assert_eq!(
        vorbis_key_values(&flac, "PRODUCER"),
        texts(&["New Producer"]),
        "credits flac"
    );
    assert_eq!(
        vorbis_key_values(&flac, "COMMENT"),
        texts(&["New comment"]),
        "credits flac"
    );

    // M4A: the fixture's unknown freeform and every other atom stay, in
    // their order.
    let (_scratch, m4a) = temp_copy("management_full.m4a", "neighbours");
    let rest = |path: &Path| -> Vec<AtomView> {
        mp4_atoms(path)
            .into_iter()
            .filter(|atom| {
                !(atom.kind == *b"\xa9cmt"
                    || atom.kind == *b"\xa9wrt"
                    || atom.name.as_deref() == Some("PRODUCER"))
            })
            .map(|atom| {
                // Number pairs lose their padding and integers their
                // width on any save; compare those by value.
                let data = atom
                    .data
                    .into_iter()
                    .map(|data| match &atom.kind {
                        b"trkn" | b"disk" => data[..6].to_vec(),
                        b"stik" | b"cpil" => data
                            .iter()
                            .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte))
                            .to_be_bytes()
                            .to_vec(),
                        _ => data,
                    })
                    .collect();
                (atom.kind.to_vec(), atom.name, data)
            })
            .collect()
    };
    let before = rest(&m4a);
    save_tags(&m4a, &edits).unwrap();
    assert_eq!(rest(&m4a), before, "credits m4a");
    assert_eq!(
        mp4_freeform(&m4a, "CUSTOM_KEEP"),
        texts(&["opaque local value"]),
        "credits m4a"
    );
    assert_eq!(
        mp4_freeform(&m4a, "PRODUCER"),
        texts(&["New Producer"]),
        "credits m4a"
    );

    // Engineer and writer: a TIPL with a mastering pair and a producer, an
    // unknown TXXX and another tagger's TXXX:WRITER.
    let engineer = TagEdit::new(TagField::Engineer, texts(&["New Engineer"]));
    let writer = TagEdit::new(TagField::Writer, texts(&["New Writer"]));
    let (_scratch, mp3, audio) = mp3_with_tipl(
        "other-roles-neighbours",
        b"\x03mastering\x00Mo Master\x00engineer\x00Old Engineer\x00producer\x00Example Producer\x00",
        &[
            ("TXXX", b"\x03ZZZ_UNHEARD_OF\x00mystery"),
            ("TXXX", b"\x03WRITER\x00Old Writer"),
        ],
    );
    let writer_frames = |path: &Path| -> Vec<Vec<String>> {
        id3_frames(path)
            .1
            .iter()
            .filter(|(id, _)| id == "TXXX")
            .map(|(_, payload)| id3_strings(payload))
            .filter(|strings| strings[0].eq_ignore_ascii_case("writer"))
            .collect()
    };
    let untouched = |path: &Path| {
        id3_frames_but(path, |id, payload| {
            id == "TIPL" || (id == "TXXX" && id3_strings(payload)[0].eq_ignore_ascii_case("writer"))
        })
    };
    let before = untouched(&mp3);
    save_tags(&mp3, &[engineer.clone(), writer]).unwrap();
    assert_eq!(
        id3_people(&mp3, "TIPL"),
        vec![
            pair("mastering", "Mo Master"),
            pair("engineer", "New Engineer"),
            pair("producer", "Example Producer"),
        ],
        "other roles mp3"
    );
    assert_eq!(
        writer_frames(&mp3),
        vec![texts(&["WRITER", "New Writer"])],
        "other roles mp3"
    );
    assert_eq!(
        id3_txxx_values(&mp3, "ZZZ_UNHEARD_OF"),
        texts(&["mystery"]),
        "other roles mp3"
    );
    assert_eq!(untouched(&mp3), before, "other roles mp3");
    assert_eq!(audio_bytes(&mp3), audio, "other roles mp3");

    let ipls = latin1(&[
        "guitar",
        "A",
        "engineer",
        "Old Engineer",
        "lead vocals",
        "B",
    ]);
    let (_scratch, v23) = v23_file(
        "other-roles-neighbours-v23",
        &[("TIT2", b"\x00Title"), ("IPLS", &ipls)],
    );
    let audio = audio_bytes(&v23);
    save_tags(&v23, std::slice::from_ref(&engineer)).unwrap();
    assert_eq!(
        id3_people(&v23, "IPLS"),
        vec![
            pair("guitar", "A"),
            pair("engineer", "New Engineer"),
            pair("lead vocals", "B"),
        ],
        "other roles v2.3"
    );
    assert_eq!(id3_frames(&v23).0, 3, "other roles v2.3");
    assert_eq!(audio_bytes(&v23), audio, "other roles v2.3");
}

/// An undo recorded before these fields existed names their tags as
/// native items. Replaying it, with the removal a restore adds for the
/// field, puts the original bytes back.
#[test]
fn native_replays_restore_owned_tags() {
    let encode =
        |bytes: &[u8]| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
    let replay = |path: &Path, field: TagField, key: &str, values: Vec<String>| {
        save_tags(
            path,
            &[
                TagEdit::verbatim(field, Vec::new()),
                TagEdit::native(key, values),
            ],
        )
        .unwrap_or_else(|error| panic!("{key}: {error}"));
    };

    let (_scratch, flac) = temp_copy("management_full.flac", "replay");
    let original = vorbis_key_values(&flac, "COMPOSER");
    save_tags(
        &flac,
        &[TagEdit::new(TagField::Composer, texts(&["Changed"]))],
    )
    .unwrap();
    replay(
        &flac,
        TagField::Composer,
        "vorbis:COMPOSER",
        original.clone(),
    );
    assert_eq!(vorbis_key_values(&flac, "COMPOSER"), original);

    let (_scratch, m4a) = temp_copy("management_full.m4a", "replay");
    let original = mp4_freeform(&m4a, "LYRICIST");
    save_tags(
        &m4a,
        &[TagEdit::new(TagField::Lyricist, texts(&["Changed"]))],
    )
    .unwrap();
    replay(
        &m4a,
        TagField::Lyricist,
        "mp4:----:LYRICIST",
        original.clone(),
    );
    assert_eq!(mp4_freeform(&m4a, "LYRICIST"), original);

    // MP3: TCOM, and a comment beside an iTunNORM, listed together as
    // `id3:COMM` the way the old reader listed them.
    let (_scratch, mp3) = temp_copy("management_full.mp3", "replay");
    let comment = b"\x03eng\x00old note".to_vec();
    let itunnorm = b"\x00engiTunNORM\x00 00000A1B".to_vec();
    id3_inject_frames(&mp3, &[("COMM", &comment), ("COMM", &itunnorm)]);
    let tcom = id3_text_values(&mp3, "TCOM");
    save_tags(
        &mp3,
        &[
            TagEdit::new(TagField::Composer, texts(&["Changed"])),
            TagEdit::new(TagField::Comment, texts(&["new note"])),
        ],
    )
    .unwrap();
    replay(&mp3, TagField::Composer, "id3:TCOM", tcom.clone());
    replay(
        &mp3,
        TagField::Comment,
        "id3:COMM",
        vec![encode(&comment), encode(&itunnorm)],
    );
    let mut comments: Vec<Vec<u8>> = id3_frames(&mp3)
        .1
        .into_iter()
        .filter(|(id, _)| id == "COMM")
        .map(|(_, payload)| payload)
        .collect();
    comments.sort();
    let mut original = vec![comment, itunnorm];
    original.sort();
    assert_eq!(comments, original);
    assert_eq!(id3_text_values(&mp3, "TCOM"), tcom);
}

/// v2 recorded a v2.3 file's tag as mutagen re-rendered it, which moves
/// every `IPLS` pair into a v2.4 `TIPL`. Restoring that baseline over the
/// v2.3 file keeps its musician credit beside the producer.
#[test]
fn v2_baseline_restore_keeps_v23_musician_credits() {
    use droppedneedle_library::publish::{staging, v2_baseline};
    let credits = [("guitar", "A"), ("producer", "P")];
    let ipls = utf16_people(&credits, false);
    let (_scratch, path) = v23_file(
        "v2-ipls",
        &[("TIT2", b"\x00Management Track"), ("IPLS", &ipls)],
    );
    let snapshot = id3v24_raw(&[
        ("TIT2", b"\x03Management Track"),
        ("TIPL", b"\x03guitar\x00A\x00producer\x00P\x00"),
    ]);
    let json = format!(
        r#"{{"snapshot_version":1,"probe":{{"detected_format":"mp3"}},
            "native_tags":{{"encoded_id3":"{}"}}}}"#,
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &snapshot)
    );
    let baseline = v2_baseline::translate(json.as_bytes(), "mp3", "music", "a.mp3")
        .unwrap()
        .doc;
    let current = staging::document_from_file(track_file(&path)).unwrap();
    let updates = staging::restore_updates(&baseline, &current, "a.mp3");
    let edits = staging::tag_edits(&updates);
    save_tags(&path, &edits).unwrap();
    assert_eq!(
        id3_people(&path, "IPLS"),
        vec![pair("guitar", "A"), pair("producer", "P")]
    );
}

/// On v2.4 a `TIPL` pair outside the involved roles is a musician
/// credit, as Picard reads it; a performer write moves it to `TMCL`.
#[test]
fn v24_tipl_musicians_read_as_performers() {
    let (_scratch, mp3) = temp_copy("management_full.mp3", "tipl-musicians");
    id3_inject_frames(&mp3, &[("TMCL", b"\x03bass\x00B\x00")]);
    let frames: Vec<(String, Vec<u8>)> = id3_frames(&mp3)
        .1
        .into_iter()
        .map(|(id, payload)| match id.as_str() {
            "TIPL" => (
                id,
                b"\x03guitar\x00A\x00producer\x00Example Producer\x00".to_vec(),
            ),
            _ => (id, payload),
        })
        .collect();
    let audio = mp3_audio_tail(&std::fs::read(&mp3).unwrap()).to_vec();
    let refs: Vec<(&str, &[u8])> = frames
        .iter()
        .map(|(id, payload)| (id.as_str(), payload.as_slice()))
        .collect();
    let mut bytes = id3v24_raw(&refs);
    bytes.extend_from_slice(&audio);
    std::fs::write(&mp3, &bytes).unwrap();
    let fields = tags::read_fields(track_file(&mp3)).unwrap();
    assert_eq!(
        fields[&TagField::Performer],
        texts(&["B (bass)", "A (guitar)"])
    );
    assert_eq!(fields[&TagField::Producer], texts(&["Example Producer"]));
    // An undo writes back every field as it read: nothing moves.
    // Payloads by frame id: ID3 frame order is not kept across a save.
    let people = |path: &Path| -> Vec<(String, Vec<u8>)> {
        let mut frames: Vec<(String, Vec<u8>)> = id3_frames(path)
            .1
            .into_iter()
            .filter(|(id, _)| matches!(id.as_str(), "TIPL" | "TMCL"))
            .collect();
        frames.sort();
        frames
    };
    let held = people(&mp3);
    save_tags(&mp3, &[TagEdit::set_title("Later")]).unwrap();
    let undo: Vec<TagEdit> = fields
        .iter()
        .map(|(field, values)| TagEdit::verbatim(*field, values.clone()))
        .collect();
    save_tags(&mp3, &undo).unwrap();
    assert_eq!(people(&mp3), held);
    assert_eq!(id3_text_values(&mp3, "TIT2"), texts(&["Management Track"]));
    save_tags(
        &mp3,
        &[TagEdit::new(
            TagField::Performer,
            texts(&["B (bass)", "A (guitar)", "C"]),
        )],
    )
    .unwrap();
    assert_eq!(
        id3_people(&mp3, "TMCL"),
        vec![pair("bass", "B"), pair("guitar", "A"), pair("", "C")]
    );
    assert_eq!(
        id3_people(&mp3, "TIPL"),
        vec![pair("producer", "Example Producer")]
    );
}

/// lofty writes a v2.3 `IPLS` with one little-endian byte-order mark for
/// the whole frame. Its names read as written, survive an unrelated
/// edit byte for byte, and survive a producer edit.
#[test]
fn lofty_v23_ipls_keeps_its_names() {
    let ipls = utf16_people(&[("guitar", "Ána"), ("producer", "Pål")], true);
    let (_scratch, path) = v23_file(
        "lofty-ipls",
        &[("TIT2", b"\x00Management Track"), ("IPLS", &ipls)],
    );
    let fields = tags::read_fields(track_file(&path)).unwrap();
    assert_eq!(fields[&TagField::Performer], texts(&["Ána (guitar)"]));
    assert_eq!(fields[&TagField::Producer], texts(&["Pål"]));
    save_tags(&path, &[TagEdit::set_title("Later")]).unwrap();
    let held: Vec<Vec<u8>> = id3_frames(&path)
        .1
        .into_iter()
        .filter(|(id, _)| id == "IPLS")
        .map(|(_, payload)| payload)
        .collect();
    assert_eq!(held, vec![ipls]);
    save_tags(
        &path,
        &[TagEdit::new(TagField::Producer, texts(&["New Producer"]))],
    )
    .unwrap();
    assert_eq!(
        id3_people(&path, "IPLS"),
        vec![pair("guitar", "Ána"), pair("producer", "New Producer")]
    );
}

/// A write of as many values as the role held keeps its pairs in their
/// places, so an undo puts interleaved pairs back in order. A comment
/// keeps its language.
#[test]
fn credit_undo_keeps_order_and_comment_language() {
    let (_scratch, mp3) = temp_copy("management_full.mp3", "interleaved");
    let audio = mp3_audio_tail(&std::fs::read(&mp3).unwrap()).to_vec();
    let mut frames: Vec<(String, Vec<u8>)> = id3_frames(&mp3)
        .1
        .into_iter()
        .filter(|(id, _)| id != "TIPL")
        .collect();
    frames.push((
        "TIPL".to_owned(),
        b"\x03producer\x00P1\x00engineer\x00E\x00producer\x00P2\x00".to_vec(),
    ));
    frames.push(("COMM".to_owned(), b"\x03deu\x00alt".to_vec()));
    let refs: Vec<(&str, &[u8])> = frames
        .iter()
        .map(|(id, payload)| (id.as_str(), payload.as_slice()))
        .collect();
    let mut bytes = id3v24_raw(&refs);
    bytes.extend_from_slice(&audio);
    std::fs::write(&mp3, &bytes).unwrap();
    let original = id3_people(&mp3, "TIPL");
    save_tags(
        &mp3,
        &[
            TagEdit::new(TagField::Producer, texts(&["X", "Y"])),
            TagEdit::new(TagField::Comment, texts(&["neu"])),
        ],
    )
    .unwrap();
    assert_eq!(
        id3_comments(&mp3),
        vec![("deu".to_owned(), String::new(), "neu".to_owned())]
    );
    save_tags(
        &mp3,
        &[TagEdit::verbatim(TagField::Producer, texts(&["P1", "P2"]))],
    )
    .unwrap();
    assert_eq!(id3_people(&mp3, "TIPL"), original);
}

/// An integer atom whose bytes happen to be printable (an iTunes `cnID`)
/// keeps its data type and value across a save, and the `ilst` items
/// keep their order.
#[test]
fn mp4_integer_atoms_keep_their_type_and_order() {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::AudioFile as _;
    use lofty::mp4::{Atom, AtomData, AtomIdent, DataType, Mp4File};
    use lofty::tag::TagExt as _;
    let (_scratch, m4a) = temp_copy("management_full.m4a", "typed-atom");
    // Planted with lofty itself, as an iTunes purchase carries it.
    let mut file =
        Mp4File::read_from(&mut std::fs::File::open(&m4a).unwrap(), ParseOptions::new()).unwrap();
    let mut ilst = file.ilst_mut().unwrap().clone();
    ilst.insert(Atom::new(
        AtomIdent::Fourcc(*b"cnID"),
        AtomData::Unknown {
            code: DataType::BeSignedInteger,
            data: b"Jk<-".to_vec(),
        },
    ));
    ilst.save_to_path(&m4a, WriteOptions::new()).unwrap();
    let view = |path: &Path| -> Vec<(Vec<u8>, Option<String>, Vec<u32>)> {
        mp4_atoms(path)
            .into_iter()
            .map(|atom| (atom.kind.to_vec(), atom.name, atom.types))
            .collect()
    };
    let cnid = |path: &Path| -> Vec<(u32, Vec<u8>)> {
        mp4_atoms(path)
            .into_iter()
            .filter(|atom| &atom.kind == b"cnID")
            .flat_map(|atom| atom.types.into_iter().zip(atom.data))
            .collect()
    };
    assert_eq!(cnid(&m4a), vec![(21, b"Jk<-".to_vec())]);
    let before = view(&m4a);
    save_tags(&m4a, &[TagEdit::set_title("Later")]).unwrap();
    assert_eq!(cnid(&m4a), vec![(21, b"Jk<-".to_vec())]);
    assert_eq!(view(&m4a), before);
}

/// An m4a from iTunes carries its genre as a legacy numeric `gnre` atom,
/// which reads as the genre it numbers. Other edits leave it alone; a
/// genre edit writes `©gen` in its place, and the save checks both as the
/// one genre field (#692).
#[test]
fn m4a_genre_edit_replaces_a_legacy_numeric_genre() {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::AudioFile as _;
    use lofty::mp4::{Atom, AtomData, AtomIdent, DataType, Mp4File};
    use lofty::tag::TagExt as _;
    let (_scratch, m4a) = temp_copy("management_full.m4a", "legacy-genre");
    let mut file =
        Mp4File::read_from(&mut std::fs::File::open(&m4a).unwrap(), ParseOptions::new()).unwrap();
    let mut ilst = file.ilst_mut().unwrap().clone();
    ilst.remove(&AtomIdent::Fourcc(*b"\xa9gen")).for_each(drop);
    // iTunes stores the ID3v1 genre number plus one: 18 is Rock.
    ilst.insert(Atom::new(
        AtomIdent::Fourcc(*b"gnre"),
        AtomData::Unknown {
            code: DataType::Reserved,
            data: vec![0, 18],
        },
    ));
    ilst.save_to_path(&m4a, WriteOptions::new()).unwrap();
    let gnre = |path: &Path| {
        mp4_atoms(path)
            .into_iter()
            .filter(|atom| &atom.kind == b"gnre")
            .flat_map(|atom| atom.data)
            .collect::<Vec<_>>()
    };
    assert_eq!(gnre(&m4a), [vec![0, 18]]);
    let genre =
        |path: &Path| tags::read_fields(track_file(path)).unwrap()[&TagField::Genre].clone();
    assert_eq!(genre(&m4a), texts(&["Rock"]), "it reads as its name");
    let kept = tags::save::tags_kept(track_file(&m4a), PicturesPlan::Untouched).unwrap();
    assert!(
        kept.left_alone.iter().all(|(key, _)| key != "mp4:gnre"),
        "{kept:?}"
    );

    save_tags(&m4a, &[TagEdit::set_title("Later")]).expect("saves");
    assert_eq!(gnre(&m4a), [vec![0, 18]], "another edit leaves it alone");
    assert!(mp4_text(&m4a, b"\xa9gen").is_empty());
    assert_eq!(genre(&m4a), texts(&["Rock"]));
    save_tags(
        &m4a,
        &[TagEdit::new(TagField::Genre, vec!["Indie".to_owned()])],
    )
    .expect("saves");
    assert_eq!(mp4_text(&m4a, b"\xa9gen"), ["Indie"]);
    assert!(gnre(&m4a).is_empty());

    // A `gnre` beside a `©gen`, which lofty drops on read, stays too.
    let mut file =
        Mp4File::read_from(&mut std::fs::File::open(&m4a).unwrap(), ParseOptions::new()).unwrap();
    let mut ilst = file.ilst_mut().unwrap().clone();
    ilst.insert(Atom::new(
        AtomIdent::Fourcc(*b"gnre"),
        AtomData::Unknown {
            code: DataType::Reserved,
            data: vec![0, 18],
        },
    ));
    ilst.save_to_path(&m4a, WriteOptions::new()).unwrap();
    assert_eq!(gnre(&m4a), [vec![0, 18]]);
    save_tags(&m4a, &[TagEdit::set_title("Both")]).expect("saves");
    assert_eq!(gnre(&m4a), [vec![0, 18]], "both atoms stay");
    assert_eq!(mp4_text(&m4a, b"\xa9gen"), ["Indie"]);
}

/// Atoms lofty's read drops survive a save as the file held them: an
/// 8-byte integer (lofty reads 1 to 4 bytes) and an empty integer payload,
/// as iTunes and some taggers write `cnID` and `pgap` (#692).
#[test]
fn m4a_atoms_lofty_cannot_read_survive_a_save() {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::AudioFile as _;
    use lofty::mp4::{Atom, AtomData, AtomIdent, DataType, Mp4File};
    use lofty::tag::TagExt as _;
    let (_scratch, m4a) = temp_copy("management_full.m4a", "dropped-atoms");
    let mut file =
        Mp4File::read_from(&mut std::fs::File::open(&m4a).unwrap(), ParseOptions::new()).unwrap();
    let mut ilst = file.ilst_mut().unwrap().clone();
    for (code, kind, data) in [
        (
            *b"cnID",
            DataType::BeSignedInteger,
            0x1_2345_6789u64.to_be_bytes().to_vec(),
        ),
        (*b"pgap", DataType::BeSignedInteger, Vec::new()),
    ] {
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(code),
            AtomData::Unknown { code: kind, data },
        ));
    }
    ilst.save_to_path(&m4a, WriteOptions::new()).unwrap();
    let held = |path: &Path| {
        mp4_atoms(path)
            .into_iter()
            .filter(|atom| matches!(&atom.kind, b"cnID" | b"pgap"))
            .map(|atom| (atom.kind, atom.types, atom.data))
            .collect::<Vec<_>>()
    };
    let planted = held(&m4a);
    assert_eq!(planted.len(), 2);

    save_tags(&m4a, &[TagEdit::set_title("Later")]).expect("saves");
    assert_eq!(held(&m4a), planted);
}

// ---------------------------------------------------------------------------
// Save wrapper: frames lofty would re-encode go back byte for byte
// ---------------------------------------------------------------------------

/// An MP3 whose ID3 tag (`major` 3 or 4) holds exactly these frames,
/// built by bytes over the management fixture's audio.
fn raw_id3_mp3(test: &str, major: u8, frames: &[(&str, Vec<u8>)]) -> (ScratchDir, PathBuf) {
    let unflagged: Vec<(&str, Vec<u8>, [u8; 2])> = frames
        .iter()
        .map(|(id, payload)| (*id, payload.clone(), [0, 0]))
        .collect();
    raw_id3_mp3_flagged(test, major, &unflagged)
}

/// [`raw_id3_mp3`] with each frame's two header flag bytes spelled out.
fn raw_id3_mp3_flagged(
    test: &str,
    major: u8,
    frames: &[(&str, Vec<u8>, [u8; 2])],
) -> (ScratchDir, PathBuf) {
    let syncsafe = |size: usize| {
        [
            ((size >> 21) & 0x7F) as u8,
            ((size >> 14) & 0x7F) as u8,
            ((size >> 7) & 0x7F) as u8,
            (size & 0x7F) as u8,
        ]
    };
    let mut body = Vec::new();
    for (id, payload, flags) in frames {
        body.extend_from_slice(id.as_bytes());
        if major == 4 {
            body.extend_from_slice(&syncsafe(payload.len()));
        } else {
            body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        }
        body.extend_from_slice(flags);
        body.extend_from_slice(payload);
    }
    body.resize(body.len() + 256, 0);
    let mut out = vec![b'I', b'D', b'3', major, 0, 0];
    out.extend_from_slice(&syncsafe(body.len()));
    out.extend_from_slice(&body);
    out.extend_from_slice(mp3_audio_tail(
        &std::fs::read(fixture("management_full.mp3")).unwrap(),
    ));
    let dir = ScratchDir::new(&format!("tags-{test}"));
    let path = dir.join("raw.mp3");
    std::fs::write(&path, out).unwrap();
    (dir, path)
}

/// Little-endian UTF-16 with its byte order mark.
fn utf16(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

/// A title save keeps every other frame byte for byte in a v2.3 and a
/// v2.4 tag, though lofty would rewrite each of these: Latin-1 pictures
/// and lyrics, a UTF-16 URL, the ratings Windows Media Player, MusicBee
/// and Picard write (a counter added, a rating rounded to stars) and
/// an `ETCO` it cannot write at all.
#[test]
fn title_save_keeps_frames_lofty_rewrites() {
    let frames: Vec<(&str, Vec<u8>)> = vec![
        ("TIT2", latin1(&["Probe"])),
        (
            "APIC",
            b"\0image/png\0\x03cover\0\x89PNG\r\n\x1a\ndata".to_vec(),
        ),
        ("USLT", b"\0eng\0Some lyrics\nline two".to_vec()),
        (
            "USLT",
            [
                &[1u8][..],
                b"eng",
                &utf16("d"),
                &[0, 0],
                &utf16("UTF-16 lyrics"),
            ]
            .concat(),
        ),
        (
            "WXXX",
            [&[1u8][..], &utf16("s"), &[0, 0], b"http://example.org/y"].concat(),
        ),
        ("POPM", b"Windows Media Player 9 Series\0\xC4".to_vec()),
        ("POPM", b"MusicBee\0\xBA".to_vec()),
        ("POPM", b"users@musicbrainz.org\0\x99\0\0\0\0".to_vec()),
        ("POPM", b"\0\x05".to_vec()),
        ("ETCO", vec![2, 3, 0, 0, 0, 1]),
    ];
    for major in [3, 4] {
        let (_dir, path) = raw_id3_mp3(&format!("kept-{major}"), major, &frames);
        let tail = after_id3v2(&path);
        let (_, before) = id3_view(&path);
        assert_eq!(
            tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
                .unwrap()
                .refusal,
            None
        );

        save_tags(&path, &[TagEdit::set_title("New")]).unwrap();
        let (after_major, after) = id3_view(&path);
        assert_eq!(after_major, major);
        assert_eq!(
            view_without(&after, &["TIT2"]),
            view_without(&before, &["TIT2"]),
            "v2.{major}"
        );
        assert_eq!(id3_text_values(&path, "TIT2"), texts(&["New"]));
        assert_eq!(after_id3v2(&path), tail);
    }
}

/// Lyrics written back as they are (an undo or a restore replays every
/// field) leave their `USLT` byte for byte. New text keeps the language
/// and description of the frame it replaces; a language that is not three
/// letters cannot be written, and a file with no lyrics names none, so
/// both go out as `XXX`.
#[test]
fn lyrics_keep_their_language() {
    let uslt = |lang: &[u8], desc: &str, text: &str| {
        let mut payload = vec![0];
        payload.extend_from_slice(lang);
        payload.extend_from_slice(format!("{desc}\0{text}").as_bytes());
        payload
    };
    // The frame's language, description and text, whatever its encoding.
    let held = |path: &Path| -> Vec<(Vec<u8>, String, String)> {
        id3_frames(path)
            .1
            .into_iter()
            .filter(|(id, _)| id == "USLT")
            .map(|(_, payload)| {
                let mut body = vec![payload[0]];
                body.extend_from_slice(&payload[4..]);
                let mut strings = id3_strings(&body).into_iter();
                (
                    payload[1..4].to_vec(),
                    strings.next().unwrap_or_default(),
                    strings.next().unwrap_or_default(),
                )
            })
            .collect()
    };
    let lyrics = |text: &str| [TagEdit::new(TagField::Lyrics, texts(&[text]))];
    for major in [3, 4] {
        let name = |what: &str| format!("lyrics-{what}-{major}");
        for (what, lang, kept) in [("eng", b"eng", b"eng"), ("no-lang", b"\0\0\0", b"XXX")] {
            let frames = [
                ("TIT2", latin1(&["Song"])),
                ("USLT", uslt(lang, "words", "One\nTwo")),
            ];
            let (_dir, path) = raw_id3_mp3(&name(what), major, &frames);
            let (_, before) = id3_view(&path);

            save_tags(&path, &lyrics("One\nTwo")).unwrap();
            assert_eq!(id3_view(&path).1, before, "{what} v2.{major}: same text");

            save_tags(&path, &lyrics("Three")).unwrap();
            assert_eq!(
                held(&path),
                [(kept.to_vec(), "words".to_owned(), "Three".to_owned())],
                "{what} v2.{major}: new text"
            );
        }

        // An empty frame reads as no lyrics: a restore's removal leaves it.
        let frames = [
            ("TIT2", latin1(&["Song"])),
            ("USLT", uslt(b"eng", "words", "")),
        ];
        let (_dir, path) = raw_id3_mp3(&name("empty"), major, &frames);
        let (_, before) = id3_view(&path);
        save_tags(&path, &[TagEdit::new(TagField::Lyrics, Vec::new())]).unwrap();
        assert_eq!(id3_view(&path).1, before, "v2.{major}: empty lyrics");

        let (_dir, path) = raw_id3_mp3(&name("none"), major, &[("TIT2", latin1(&["Song"]))]);
        save_tags(&path, &lyrics("New")).unwrap();
        assert_eq!(
            held(&path),
            [(b"XXX".to_vec(), String::new(), "New".to_owned())],
            "v2.{major}: no lyrics before"
        );
        save_tags(&path, &[TagEdit::new(TagField::Lyrics, Vec::new())]).unwrap();
        assert!(held(&path).is_empty(), "v2.{major}: removed");
    }
}

/// Status flags no longer block a save, so the `ETCO` from #671 (flags
/// `0x2000`) imports instead of refusing. Frames the save leaves alone
/// keep their payload and their status flags, raw and text frames alike;
/// the edited frame goes out with none, and a frame saved again with the
/// value it holds keeps them. Format flags and reserved bits in either
/// flag byte still refuse.
#[test]
fn frame_status_flags_do_not_block_a_save() {
    let etco = vec![2, 3, 0, 0, 0, 1];
    // v2.4: 0x40 tag alter, 0x20 file alter, 0x10 read only; v2.3 spells
    // them one bit higher.
    for (test, major, flags) in [
        ("status-v24", 4, [0x20, 0x00]),
        ("status-v24-read-only", 4, [0x10, 0x00]),
        ("status-v23", 3, [0xE0, 0x00]),
    ] {
        let frames: Vec<(&str, Vec<u8>, [u8; 2])> = vec![
            ("TIT2", latin1(&["Probe"]), flags),
            ("TPE1", latin1(&["Artist"]), flags),
            ("ETCO", etco.clone(), flags),
        ];
        let (_dir, path) = raw_id3_mp3_flagged(test, major, &frames);
        let tail = after_id3v2(&path);
        assert_eq!(
            tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
                .unwrap()
                .refusal,
            None,
            "{test}"
        );

        save_tags(&path, &[TagEdit::set_title("New")]).unwrap();
        let (after_major, after) = id3_view(&path);
        assert_eq!(after_major, major, "{test}");
        assert_eq!(
            after
                .iter()
                .find(|(id, _)| id == "ETCO")
                .map(|(_, body)| body),
            Some(&FrameBody::Raw(etco.clone())),
            "{test}: the ETCO payload survives"
        );
        assert_eq!(id3_text_values(&path, "TIT2"), texts(&["New"]), "{test}");
        assert_eq!(id3_text_values(&path, "TPE1"), texts(&["Artist"]), "{test}");
        assert_eq!(
            id3_frame_flags(&path, "ETCO"),
            Some(flags),
            "{test}: the untouched ETCO keeps its status flags"
        );
        assert_eq!(
            id3_frame_flags(&path, "TPE1"),
            Some(flags),
            "{test}: the untouched TPE1 keeps its status flags"
        );
        assert_eq!(
            id3_frame_flags(&path, "TIT2"),
            Some([0, 0]),
            "{test}: the edited TIT2 has none"
        );
        assert_eq!(after_id3v2(&path), tail, "{test}");

        // A restore writes every field back, changed or not: TPE1 saved
        // with the value it holds keeps its flags.
        save_tags(&path, &[TagEdit::new(TagField::Artist, texts(&["Artist"]))]).unwrap();
        assert_eq!(
            id3_frame_flags(&path, "TPE1"),
            Some(flags),
            "{test}: TPE1 saved with its own value keeps its status flags"
        );
    }

    // A format flag (compression 0x08/0x80) or a reserved bit changes or
    // hides the payload, and a data length indicator that does not match
    // the data says the frame is not what it claims, so the inventory
    // refuses and leaves the file.
    for (test, major, flags, refusal) in [
        (
            "length-v24",
            4,
            [0x00, 0x01],
            "data length indicator does not match its data",
        ),
        (
            "format-v24",
            4,
            [0x00, 0x08],
            "carries format or reserved flags this wrapper cannot preserve",
        ),
        (
            "format-v23",
            3,
            [0x00, 0x80],
            "carries format or reserved flags this wrapper cannot preserve",
        ),
        (
            "reserved-v24",
            4,
            [0x01, 0x00],
            "sets a reserved status bit this wrapper cannot preserve",
        ),
        (
            "reserved-second-byte-v23",
            3,
            [0x00, 0x01],
            "carries format or reserved flags this wrapper cannot preserve",
        ),
    ] {
        let frames: Vec<(&str, Vec<u8>, [u8; 2])> = vec![
            ("TIT2", latin1(&["Probe"]), [0, 0]),
            ("ETCO", etco.clone(), flags),
        ];
        let (_dir, path) = raw_id3_mp3_flagged(test, major, &frames);
        let before = std::fs::read(&path).unwrap();
        let reason = match tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched) {
            Err(TagsError::TagRead { reason, .. }) => reason,
            other => panic!("expected a refusal, got {other:?}"),
        };
        assert!(reason.contains(refusal), "{test}: {reason}");
        assert!(
            save_tags(&path, &[TagEdit::set_title("New")]).is_err(),
            "{test}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{test}");
    }
}

/// The two flag bytes of the first `id` frame in the file's ID3v2 tag.
fn id3_frame_flags(path: &Path, id: &str) -> Option<[u8; 2]> {
    let bytes = std::fs::read(path).unwrap();
    let major = bytes[3];
    let syncsafe = |part: &[u8]| {
        part.iter()
            .fold(0usize, |acc, byte| (acc << 7) | usize::from(byte & 0x7F))
    };
    let end = 10 + syncsafe(&bytes[6..10]);
    let mut offset = 10;
    while offset + 10 <= end && bytes[offset] != 0 {
        let size = if major == 4 {
            syncsafe(&bytes[offset + 4..offset + 8])
        } else {
            u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize
        };
        if &bytes[offset..offset + 4] == id.as_bytes() {
            return Some([bytes[offset + 8], bytes[offset + 9]]);
        }
        offset += 10 + size;
    }
    None
}

/// An unsynchronised tag no longer blocks a save: ID3v2.3 unsynchronised
/// as a whole, ID3v2.4 with the header flag (every frame, as many encoders
/// write it), and ID3v2.4 frames flagged one by one, one with a data
/// length indicator. The save reads each frame with unsynchronisation
/// undone and writes it without; the frames it leaves alone keep their
/// bytes and status flags, and the audio stays as it was.
#[test]
fn unsynchronised_tags_save_without_unsynchronisation() {
    // Bytes unsynchronisation escapes: 0xFF before a sync bit, before
    // 0x00, and at the end of a frame.
    let private = [&b"owner\0"[..], &[0xFF, 0xE0, 0x01, 0xFF, 0x00, 0x02, 0xFF]].concat();
    let artist = vec![0, b'A', 0xFF];
    let jpeg = vec![
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0xFF, 0x00, 0xFF, 0xD9,
    ];
    let apic = [&b"\0image/jpeg\0\x03cover\0"[..], &jpeg].concat();
    let ufid = [
        &b"http://example.org/ufid\0"[..],
        &[0xFF, 0xE0, 0x01, 0xFF, 0x00, 0x02],
    ]
    .concat();
    for (test, major, header, artist_flags, private_flags, apic_flags, ufid_flags) in [
        ("unsync-v23", 3, true, [0, 0], [0, 0], [0, 0], [0, 0]),
        ("unsync-v24-header", 4, true, [0, 0], [0, 0], [0, 0], [0, 0]),
        (
            "unsync-v24-frames",
            4,
            false,
            [0, 0x02],
            [0x20, 0x03],
            [0, 0x03],
            [0x40, 0x03],
        ),
    ] {
        let frames: Vec<(&str, Vec<u8>, [u8; 2])> = vec![
            ("TIT2", latin1(&["Probe"]), [0, 0]),
            ("TPE1", artist.clone(), artist_flags),
            ("PRIV", private.clone(), private_flags),
            ("APIC", apic.clone(), apic_flags),
            ("UFID", ufid.clone(), ufid_flags),
        ];
        let (_dir, path) = unsynchronised_id3_mp3(test, major, header, &frames);
        let tail = after_id3v2(&path);
        assert_eq!(
            tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
                .unwrap()
                .refusal,
            None,
            "{test}"
        );

        save_tags(&path, &[TagEdit::set_title("New")]).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes[5] & 0x80, 0, "{test}: the tag is saved synchronised");
        let (after_major, after) = id3_view(&path);
        assert_eq!(after_major, major, "{test}");
        assert_eq!(
            view_without(&after, &["TIT2"]),
            vec![
                ("APIC".to_owned(), FrameBody::Raw(apic.clone())),
                ("PRIV".to_owned(), FrameBody::Raw(private.clone())),
                ("TPE1".to_owned(), FrameBody::Text(texts(&["A\u{FF}"]))),
                ("UFID".to_owned(), FrameBody::Raw(ufid.clone())),
            ],
            "{test}"
        );
        assert_eq!(id3_text_values(&path, "TIT2"), texts(&["New"]), "{test}");
        assert_eq!(
            id3_frame_flags(&path, "PRIV"),
            Some([private_flags[0], 0]),
            "{test}: PRIV keeps its status flags, not its format flags"
        );
        assert_eq!(
            id3_frame_flags(&path, "APIC"),
            Some([apic_flags[0], 0]),
            "{test}: APIC clears its format flags"
        );
        assert_eq!(
            id3_frame_flags(&path, "UFID"),
            Some([ufid_flags[0], 0]),
            "{test}: UFID keeps its status flags, not its format flags"
        );
        let pictures = tags::save::read_document(track_file(&path))
            .unwrap()
            .pictures;
        assert_eq!(pictures.len(), 1, "{test}: embedded picture survives");
        assert_eq!(pictures[0].mime, "image/jpeg", "{test}");
        assert_eq!(pictures[0].description, "cover", "{test}");
        assert_eq!(pictures[0].data, jpeg, "{test}: JPEG bytes survive");
        assert_eq!(after_id3v2(&path), tail, "{test}");
    }

    // Upgrading an unsynchronised mixed/multi-valued ID3v2.3 tag to ID3v2.4
    // clears header bit 0x80 and keeps APIC and UFID byte-exact.
    {
        let frames: Vec<(&str, Vec<u8>, [u8; 2])> = vec![
            ("TIT2", latin1(&["Probe"]), [0, 0]),
            ("TDRC", latin1(&["2024"]), [0, 0]),
            ("TPE1", artist.clone(), [0, 0]),
            ("APIC", apic.clone(), [0, 0]),
            ("UFID", ufid.clone(), [0, 0]),
        ];
        let (_dir, path) = unsynchronised_id3_mp3("unsync-v23-upgrade", 3, true, &frames);
        let tail = after_id3v2(&path);
        assert_eq!(
            tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
                .unwrap()
                .refusal,
            None,
            "unsync-v23-upgrade"
        );
        save_tags(
            &path,
            &[TagEdit::new(TagField::Artist, texts(&["One", "Two"]))],
        )
        .unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes[3], 4, "unsync-v23-upgrade: upgraded to ID3v2.4");
        assert_eq!(
            bytes[5] & 0x80,
            0,
            "unsync-v23-upgrade: header unsynchronisation bit cleared"
        );
        let (after_major, after) = id3_view(&path);
        assert_eq!(after_major, 4, "unsync-v23-upgrade");
        assert_eq!(
            view_without(&after, &["TPE1"]),
            vec![
                ("APIC".to_owned(), FrameBody::Raw(apic.clone())),
                ("TDRC".to_owned(), FrameBody::Text(texts(&["2024"]))),
                ("TIT2".to_owned(), FrameBody::Text(texts(&["Probe"]))),
                ("UFID".to_owned(), FrameBody::Raw(ufid.clone())),
            ],
            "unsync-v23-upgrade"
        );
        assert_eq!(
            id3_text_values(&path, "TPE1"),
            texts(&["One", "Two"]),
            "unsync-v23-upgrade"
        );
        let pictures = tags::save::read_document(track_file(&path))
            .unwrap()
            .pictures;
        assert_eq!(pictures.len(), 1, "unsync-v23-upgrade");
        assert_eq!(pictures[0].data, jpeg, "unsync-v23-upgrade");
        assert_eq!(after_id3v2(&path), tail, "unsync-v23-upgrade");
    }

    // Fail-closed refusals: malformed whole-tag-unsynced ID3v2.4 tags (where
    // a buggy tagger wrote pre-unsync frame sizes and then unsynchronised the
    // whole body, leaving trailing non-padding bytes) and malformed Data
    // Length Indicators must refuse cleanly without touching the file.
    {
        let syncsafe = |size: usize| {
            [
                ((size >> 21) & 0x7F) as u8,
                ((size >> 14) & 0x7F) as u8,
                ((size >> 7) & 0x7F) as u8,
                (size & 0x7F) as u8,
            ]
        };
        let mut raw_body = Vec::new();
        for (id, payload) in [("TIT2", latin1(&["Probe"])), ("APIC", apic.clone())] {
            raw_body.extend_from_slice(id.as_bytes());
            raw_body.extend_from_slice(&syncsafe(payload.len()));
            raw_body.extend_from_slice(&[0, 0]);
            raw_body.extend_from_slice(&payload);
        }
        let mut unsynced_body = unsynchronise(&raw_body);
        unsynced_body.resize(unsynced_body.len() + 256, 0);
        let mut out = vec![b'I', b'D', b'3', 4, 0, 0x80];
        out.extend_from_slice(&syncsafe(unsynced_body.len()));
        out.extend_from_slice(&unsynced_body);
        out.extend_from_slice(mp3_audio_tail(
            &std::fs::read(fixture("management_full.mp3")).unwrap(),
        ));
        let dir = ScratchDir::new("tags-unsync-v24-misaligned");
        let path = dir.join("raw.mp3");
        std::fs::write(&path, &out).unwrap();

        let reason = match tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched) {
            Err(TagsError::TagRead { reason, .. }) => reason,
            other => panic!("expected misaligned v2.4 refusal, got {other:?}"),
        };
        assert!(
            reason.contains("unsynchronised tag has trailing non-padding bytes"),
            "unsync-v24-misaligned: {reason}"
        );
        assert!(save_tags(&path, &[TagEdit::set_title("New")]).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), out, "unsync-v24-misaligned");
    }

    for (test, payload, expected) in [
        (
            "dli-non-synchsafe",
            vec![0x00, 0x00, 0x00, 0x85, b'a', b'b', b'c', b'd', b'e'],
            "frame PRIV has a non-synchsafe data length indicator",
        ),
        (
            "dli-truncated",
            vec![0x00, 0x00, 0x01],
            "frame PRIV ends inside its data length indicator",
        ),
        (
            "dli-empty-payload",
            vec![0x00, 0x00, 0x00, 0x00],
            "frame PRIV has no data after its data length indicator",
        ),
    ] {
        let frames: Vec<(&str, Vec<u8>, [u8; 2])> = vec![
            ("TIT2", latin1(&["Probe"]), [0, 0]),
            ("PRIV", payload, [0, 0x01]),
        ];
        let (_dir, path) = raw_id3_mp3_flagged(test, 4, &frames);
        let before = std::fs::read(&path).unwrap();
        let reason = match tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched) {
            Err(TagsError::TagRead { reason, .. }) => reason,
            other => panic!("{test}: expected refusal, got {other:?}"),
        };
        assert!(reason.contains(expected), "{test}: {reason}");
        assert!(
            save_tags(&path, &[TagEdit::set_title("New")]).is_err(),
            "{test}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{test}");
    }
}

/// An MP3 whose ID3v2 tag is unsynchronised: ID3v2.3 as a whole when
/// `header` is set; ID3v2.4 every frame when `header` is set, else the
/// frames whose second flag byte has 0x02 (0x01 puts a data length
/// indicator first). Frame sizes count the bytes as stored, except in
/// ID3v2.3, which counts them before.
fn unsynchronised_id3_mp3(
    test: &str,
    major: u8,
    header: bool,
    frames: &[(&str, Vec<u8>, [u8; 2])],
) -> (ScratchDir, PathBuf) {
    let syncsafe = |size: usize| {
        [
            ((size >> 21) & 0x7F) as u8,
            ((size >> 14) & 0x7F) as u8,
            ((size >> 7) & 0x7F) as u8,
            (size & 0x7F) as u8,
        ]
    };
    let mut body = Vec::new();
    for (id, payload, flags) in frames {
        body.extend_from_slice(id.as_bytes());
        if major == 4 {
            let mut data = if header || flags[1] & 0x02 != 0 {
                unsynchronise(payload)
            } else {
                payload.clone()
            };
            if flags[1] & 0x01 != 0 {
                data.splice(0..0, syncsafe(payload.len()));
            }
            body.extend_from_slice(&syncsafe(data.len()));
            body.extend_from_slice(flags);
            body.extend_from_slice(&data);
        } else {
            body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            body.extend_from_slice(flags);
            body.extend_from_slice(payload);
        }
    }
    if major == 3 && header {
        body = unsynchronise(&body);
    }
    body.resize(body.len() + 256, 0);
    let mut out = vec![b'I', b'D', b'3', major, 0, if header { 0x80 } else { 0 }];
    out.extend_from_slice(&syncsafe(body.len()));
    out.extend_from_slice(&body);
    out.extend_from_slice(mp3_audio_tail(
        &std::fs::read(fixture("management_full.mp3")).unwrap(),
    ));
    let dir = ScratchDir::new(&format!("tags-{test}"));
    let path = dir.join("raw.mp3");
    std::fs::write(&path, out).unwrap();
    (dir, path)
}

/// `bytes` unsynchronised: a 0x00 after each 0xFF that a sync bit or a
/// 0x00 follows, or that ends them.
fn unsynchronise(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (index, &byte) in bytes.iter().enumerate() {
        out.push(byte);
        if byte == 0xFF
            && bytes
                .get(index + 1)
                .is_none_or(|next| *next == 0 || *next >= 0xE0)
        {
            out.push(0);
        }
    }
    out
}

/// What the writer would merge is refused by the pictures plan. Two frames
/// it keeps only once (two play counters, two `UFID`s of one owner) are
/// refused at preview in words, and a save leaves the file as it was. Two
/// byte-identical pictures lose nothing as one, so they save as one. Two
/// APICs differing only in text encoding, which the writer's single
/// encoding would merge so an undo could never put both back, and two FLAC
/// file icons, of which lofty's picture writer keeps one, are refused only
/// when a save writes pictures; a save that leaves them alone keeps both.
#[test]
fn kept_frame_refusals_by_pictures_plan() {
    let cases: Vec<(&str, Vec<u8>, Vec<u8>)> = vec![
        ("PCNT", vec![0, 0, 0, 1], vec![0, 0, 0, 2]),
        ("UFID", b"owner\0one".to_vec(), b"owner\0two".to_vec()),
    ];
    for (id, first, second) in cases {
        let frames = vec![("TIT2", latin1(&["Probe"])), (id, first), (id, second)];
        let (_dir, path) = raw_id3_mp3(&format!("unkept-{id}"), 3, &frames);
        let message = tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
            .unwrap()
            .refusal
            .unwrap();
        assert!(message.contains(&format!("two {id} frames")), "{message}");
        let before = std::fs::read(&path).unwrap();
        assert!(
            matches!(
                save_tags(&path, &[TagEdit::set_title("New")]),
                Err(TagsError::SaveRefused { .. })
            ),
            "{id}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{id}");
    }

    let refusal = |path: &Path, plan: PicturesPlan| {
        tags::save::tags_kept(track_file(path), plan)
            .unwrap()
            .refusal
    };
    let apic_count = |path: &Path| {
        std::fs::read(path)
            .unwrap()
            .windows(4)
            .filter(|window| window == b"APIC")
            .count()
    };

    // Two byte-identical pictures save as one, the picture unchanged.
    let picture = b"\0image/png\0\x03\0abc".to_vec();
    let frames = vec![
        ("TIT2", latin1(&["Probe"])),
        ("APIC", picture.clone()),
        ("APIC", picture.clone()),
    ];
    let (_dir, path) = raw_id3_mp3("identical-apic", 3, &frames);
    assert_eq!(
        refusal(&path, PicturesPlan::Untouched),
        None,
        "identical apic"
    );
    let before = tags::save::read_document(track_file(&path))
        .unwrap()
        .pictures;
    save_tags(&path, &[TagEdit::set_title("New")]).unwrap();
    let after = tags::save::read_document(track_file(&path)).unwrap();
    assert_eq!(after.values[&TagField::Title], vec!["New".to_owned()]);
    assert_eq!(after.pictures, before, "identical apic");
    assert_eq!(apic_count(&path), 1, "one picture frame kept");

    // Interleaved duplicate pictures [A, B, A] keep the last copy of A so
    // the saved order matches lofty's read order [B, A] and passes verify.
    let pic_a = b"\0image/png\0\x03\0aaa".to_vec();
    let pic_b = b"\0image/png\0\x04\0bbb".to_vec();
    let frames = vec![
        ("TIT2", latin1(&["Probe"])),
        ("APIC", pic_a.clone()),
        ("APIC", pic_b),
        ("APIC", pic_a),
    ];
    let (_dir, path) = raw_id3_mp3("interleaved-apic", 3, &frames);
    assert_eq!(
        refusal(&path, PicturesPlan::Untouched),
        None,
        "interleaved apic"
    );
    tags::save::check_file_writable(track_file(&path), &[TagEdit::set_title("New")], None)
        .expect("interleaved apic writable");
    let before = tags::save::read_document(track_file(&path))
        .unwrap()
        .pictures;
    assert_eq!(before.len(), 2, "interleaved apic reads two pictures");
    assert_eq!(before[0].data, b"bbb");
    assert_eq!(before[1].data, b"aaa");
    save_tags(&path, &[TagEdit::set_title("New")]).expect("interleaved apic saves cleanly");
    let after = tags::save::read_document(track_file(&path)).unwrap();
    assert_eq!(after.values[&TagField::Title], vec!["New".to_owned()]);
    assert_eq!(after.pictures, before, "interleaved apic order preserved");
    assert_eq!(apic_count(&path), 2, "two picture frames kept");

    // Three identical pictures collapse cleanly to one.
    let frames = vec![
        ("TIT2", latin1(&["Probe"])),
        ("APIC", picture.clone()),
        ("APIC", picture.clone()),
        ("APIC", picture.clone()),
    ];
    let (_dir, path) = raw_id3_mp3("triple-identical-apic", 3, &frames);
    assert_eq!(
        refusal(&path, PicturesPlan::Untouched),
        None,
        "triple identical apic"
    );
    let before = tags::save::read_document(track_file(&path))
        .unwrap()
        .pictures;
    assert_eq!(before.len(), 1, "triple identical apic reads one picture");
    save_tags(&path, &[TagEdit::set_title("New")]).unwrap();
    let after = tags::save::read_document(track_file(&path)).unwrap();
    assert_eq!(after.pictures, before, "triple identical apic");
    assert_eq!(apic_count(&path), 1, "one picture frame kept from three");

    // Same-payload APIC frames with differing status flags refuse on both
    // untouched and written picture plans, leaving the file untouched.
    let flagged_frames = vec![
        ("TIT2", latin1(&["Probe"]), [0, 0]),
        ("APIC", picture.clone(), [0, 0]),
        ("APIC", picture.clone(), [0x20, 0]),
    ];
    let (_dir, path) = raw_id3_mp3_flagged("flagged-apic", 3, &flagged_frames);
    let message = refusal(&path, PicturesPlan::Untouched).unwrap();
    assert!(message.contains("two APIC frames"), "{message}");
    let message = refusal(&path, PicturesPlan::Written).unwrap();
    assert!(message.contains("same picture twice"), "{message}");
    let before_bytes = std::fs::read(&path).unwrap();
    assert!(matches!(
        tags::save::check_file_writable(track_file(&path), &[TagEdit::set_title("New")], None),
        Err(TagsError::SaveRefused { .. })
    ));
    assert!(matches!(
        tags::save::check_file_writable(track_file(&path), &[], Some(&[])),
        Err(TagsError::SaveRefused { .. })
    ));
    assert!(matches!(
        save_tags(&path, &[TagEdit::set_title("New")]),
        Err(TagsError::SaveRefused { .. })
    ));
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before_bytes,
        "flagged apic file untouched"
    );

    // Written picture plan + undo round-trip on two identical APIC frames.
    let frames = vec![
        ("TIT2", latin1(&["Probe"])),
        ("APIC", picture.clone()),
        ("APIC", picture.clone()),
    ];
    let (_dir, path) = raw_id3_mp3("identical-apic-written-undo", 3, &frames);
    assert_eq!(
        refusal(&path, PicturesPlan::Written),
        None,
        "identical apic written plan"
    );
    let before = tags::save::read_document(track_file(&path))
        .unwrap()
        .pictures;
    assert_eq!(before.len(), 1, "two identical apics capture as one");
    let replacement = tags::save::PictureSpec {
        kind: 3,
        mime: "image/png".to_owned(),
        description: String::new(),
        data: b"replacement".to_vec(),
        info: None,
    };
    save_tags_with_pictures(&path, &[], Some(std::slice::from_ref(&replacement)))
        .expect("replace cover on identical apics");
    let replaced = tags::save::read_document(track_file(&path))
        .unwrap()
        .pictures;
    assert_eq!(replaced, vec![replacement]);
    save_tags_with_pictures(&path, &[], Some(&before))
        .expect("undo restores captured picture cleanly");
    let restored = tags::save::read_document(track_file(&path))
        .unwrap()
        .pictures;
    assert_eq!(restored, before);
    assert_eq!(apic_count(&path), 1, "one picture frame restored");

    // Mixed ID3v2.3 -> v2.4 upgrade (TDRC + two identical APIC frames).
    let frames = vec![
        ("TIT2", latin1(&["Probe"])),
        ("TDRC", latin1(&["2024"])),
        ("APIC", picture.clone()),
        ("APIC", picture),
    ];
    let (_dir, path) = raw_id3_mp3("mixed-v23-identical-apic", 3, &frames);
    let kept = tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched).unwrap();
    assert_eq!(kept.refusal, None, "mixed v2.3 identical apic");
    assert!(
        !kept.upgrade_notes.is_empty(),
        "mixed v2.3 reports upgrade note"
    );
    tags::save::check_file_writable(track_file(&path), &[TagEdit::set_title("New")], None)
        .expect("mixed v2.3 identical apic writable");
    let before = tags::save::read_document(track_file(&path))
        .unwrap()
        .pictures;
    assert_eq!(before.len(), 1);
    let report = save_tags(&path, &[TagEdit::set_title("New")])
        .expect("mixed v2.3 identical apic upgrades cleanly");
    assert_eq!(report.id3_version.as_deref(), Some("2.4"));
    let after = tags::save::read_document(track_file(&path)).unwrap();
    assert_eq!(after.values[&TagField::Title], vec!["New".to_owned()]);
    assert_eq!(after.values[&TagField::Date], vec!["2024".to_owned()]);
    assert_eq!(after.pictures, before, "mixed v2.3 identical apic");
    assert_eq!(std::fs::read(&path).unwrap()[3], 4, "upgraded to ID3v2.4");
    assert_eq!(apic_count(&path), 1, "one picture frame after v2.4 upgrade");

    // APICs differing only in text encoding read as two equal pictures.
    let frames = vec![
        ("TIT2", latin1(&["Probe"])),
        ("APIC", b"\0image/png\0\x03\0abc".to_vec()),
        ("APIC", b"\x03image/png\0\x03\0abc".to_vec()),
    ];
    let (_dir, path) = raw_id3_mp3("encoding-apic", 3, &frames);
    let message = refusal(&path, PicturesPlan::Written).unwrap();
    assert!(message.contains("same picture twice"), "{message}");
    assert_eq!(
        refusal(&path, PicturesPlan::Untouched),
        None,
        "encoding apic"
    );

    // Two FLAC pictures of type 1 (file icon).
    let (_scratch, path) = temp_copy("management_two_icons.flac", "two-icons");
    let message = refusal(&path, PicturesPlan::Written).unwrap();
    assert!(message.contains("two file icon pictures"), "{message}");
    assert_eq!(refusal(&path, PicturesPlan::Untouched), None, "two icons");
    let before = tags::save::read_document(track_file(&path))
        .unwrap()
        .pictures;
    assert_eq!(
        before.iter().filter(|picture| picture.kind == 1).count(),
        2,
        "two icons"
    );
    save_tags(&path, &[TagEdit::set_title("New")]).unwrap();
    assert_eq!(
        tags::save::read_document(track_file(&path))
            .unwrap()
            .pictures,
        before,
        "two icons"
    );
}

/// Zero padding between an MP3's ID3v2 tag and its first frame, outside
/// the tag's size, keeps the file readable and writable, pictures included.
/// Padding past what the save looks through is unreadable at preview, not
/// a save that fails at Apply.
#[test]
fn mp3_with_padding_after_the_tag_is_saved() {
    let (_scratch, path) = temp_copy("management_full.mp3", "padded");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..3], b"ID3");
    let size = bytes[6..10]
        .iter()
        .fold(0usize, |size, byte| (size << 7) | usize::from(*byte & 0x7F));
    let end = 10 + size;
    let padded = |zeros: usize| {
        let mut padded = bytes[..end].to_vec();
        padded.extend(std::iter::repeat_n(0u8, zeros));
        padded.extend_from_slice(&bytes[end..]);
        padded
    };
    std::fs::write(&path, padded(70 * 1024)).unwrap();
    assert!(matches!(
        tags::save::read_document(track_file(&path)),
        Err(TagsError::TagRead { .. })
    ));
    std::fs::write(&path, padded(1044)).unwrap();
    let pictures = tags::save::read_document(track_file(&path))
        .unwrap()
        .pictures;
    assert_eq!(
        tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
            .unwrap()
            .refusal,
        None
    );
    save_tags(&path, &[TagEdit::set_title("Padded")]).unwrap();
    let after = tags::save::read_document(track_file(&path)).unwrap();
    assert_eq!(after.values[&TagField::Title], vec!["Padded".to_owned()]);
    assert_eq!(after.pictures, pictures);
    assert!(std::fs::read(&path).unwrap().ends_with(&bytes[end..]));
}

/// A v2.3 tag saved as v2.4 (it holds a `TDRC`) keeps its chapters
/// readable: a chapter picture of 128 bytes or more has its embedded
/// frame size rewritten as syncsafe, its bytes unchanged.
#[test]
fn chapters_move_to_v24_readable() {
    let picture: Vec<u8> = (0..300u32).map(|byte| byte as u8).collect();
    let sub_frame = |id: &str, body: &[u8]| {
        let mut out = id.as_bytes().to_vec();
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(body);
        out
    };
    let mut chap = b"ch1\0".to_vec();
    chap.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0x27, 0x10]);
    chap.extend_from_slice(&[0xFF; 8]);
    chap.extend(sub_frame("TIT2", b"\0Intro"));
    chap.extend(sub_frame(
        "APIC",
        &[&b"\0image/png\0\x03\0"[..], &picture].concat(),
    ));
    let frames = vec![
        ("TIT2", latin1(&["Probe"])),
        ("TDRC", latin1(&["2024"])),
        ("CHAP", chap),
    ];
    let (_dir, path) = raw_id3_mp3("chapters", 3, &frames);
    assert_eq!(
        tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
            .unwrap()
            .refusal,
        None
    );

    let report = save_tags(&path, &[TagEdit::set_title("New")]).unwrap();
    assert_eq!(report.id3_version.as_deref(), Some("2.4"));
    let mut file = std::fs::File::open(&path).unwrap();
    let mpeg = <lofty::mpeg::MpegFile as lofty::file::AudioFile>::read_from(
        &mut file,
        lofty::config::ParseOptions::new(),
    )
    .unwrap();
    let chapter = mpeg
        .id3v2()
        .unwrap()
        .iter()
        .find_map(|frame| match frame {
            lofty::id3::v2::Frame::Chapter(chapter) => Some(chapter.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(chapter.id, "ch1");
    assert_eq!(chapter.times, 0..10_000);
    assert_eq!(chapter.title(), Some("Intro"));
    let pictures: Vec<Vec<u8>> = chapter
        .children
        .iter()
        .filter_map(|frame| match frame {
            lofty::id3::v2::Frame::Picture(apic) => Some(apic.picture.data().to_vec()),
            _ => None,
        })
        .collect();
    assert_eq!(pictures, vec![picture]);
}

// ---------------------------------------------------------------------------
// Scan and the tag editor read one file the same way
// ---------------------------------------------------------------------------

/// `YYYY`, `YYYY-MM` or `YYYY-MM-DD` from the start of a date, as scan
/// keeps a release date.
fn date_prefix(value: &str) -> Option<String> {
    let value = value.trim();
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    let mut out = value.get(..4).filter(|year| digits(year))?.to_owned();
    let mut rest = &value[4..];
    for _ in 0..2 {
        match rest.strip_prefix('-').and_then(|after| after.get(..2)) {
            Some(part) if digits(part) => {
                out.push('-');
                out.push_str(part);
                rest = &rest[3..];
            }
            _ => break,
        }
    }
    Some(out)
}

/// Scan reads tags through lofty's generic items, the tag editor through
/// its own byte parsers. For every committed fixture the editor can
/// write, both give the same value for each writable field scan reads,
/// so the catalog and the editor never show one file two ways. The
/// release date is the editor's date fields put through scan's rule.
#[test]
fn scan_and_editor_agree_on_writable_fields() {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(fixture(""))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    let mut checked = 0;
    let mut differences: Vec<String> = Vec::new();
    for path in paths {
        let Ok(format) = format_for_path(&path) else {
            continue;
        };
        if !tags::save::writable(format) {
            continue;
        }
        checked += 1;
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let (scan, _) = tags::read::read_scan_metadata(track_file(&path), format).unwrap();
        let editor = tags::save::read_document(track_file(&path)).unwrap();
        let mut agree = |label: &str, scanned: String, edited: String| {
            if scanned != edited {
                differences.push(format!("{name} {label}: scan {scanned}, editor {edited}"));
            }
        };
        // Scan splits values on NUL, and genres on `;` too, trims them and
        // drops repeats.
        let all = |field: TagField| -> Vec<String> {
            let mut out: Vec<String> = Vec::new();
            let splits = |c: char| c == '\0' || (c == ';' && field == TagField::Genre);
            for value in editor.values.get(&field).into_iter().flatten() {
                for part in value.split(splits).map(str::trim) {
                    if !part.is_empty() && !out.iter().any(|seen| seen == part) {
                        out.push(part.to_owned());
                    }
                }
            }
            out
        };
        let first = |field: TagField| all(field).into_iter().next();
        let number = |field: TagField| first(field).and_then(|value| value.parse::<u32>().ok());
        let gain = |field: TagField| {
            first(field).and_then(|value| {
                let lower = value.to_lowercase();
                lower
                    .strip_suffix("db")
                    .unwrap_or(&lower)
                    .trim()
                    .parse::<f64>()
                    .ok()
            })
        };
        let names = |listed: bool, credits: &[AudioArtistCredit]| -> Vec<String> {
            if listed {
                credits.iter().map(|credit| credit.name.clone()).collect()
            } else {
                Vec::new()
            }
        };
        for (label, scanned, field) in [
            ("title", Some(&scan.title), TagField::Title),
            ("artist", Some(&scan.artist), TagField::Artist),
            ("album", Some(&scan.album), TagField::Album),
        ] {
            let scanned = scanned.filter(|value| !value.is_empty()).cloned();
            agree(label, format!("{scanned:?}"), format!("{:?}", first(field)));
        }
        for (label, scanned, field) in [
            ("album_artist", &scan.album_artist, TagField::AlbumArtist),
            ("title_sort", &scan.title_sort, TagField::TitleSort),
            ("artist_sort", &scan.artist_sort, TagField::ArtistSort),
            ("album_sort", &scan.album_sort, TagField::AlbumSort),
            (
                "album_artist_sort",
                &scan.album_artist_sort,
                TagField::AlbumArtistSort,
            ),
            ("disc_subtitle", &scan.disc_subtitle, TagField::DiscSubtitle),
            (
                "original_date",
                &scan.original_release_date,
                TagField::OriginalDate,
            ),
            ("release_type", &scan.release_type, TagField::ReleaseType),
            ("media", &scan.edition.media, TagField::Media),
            ("barcode", &scan.edition.barcode, TagField::Barcode),
            (
                "catalog_number",
                &scan.edition.catalog_number,
                TagField::CatalogNumber,
            ),
            (
                "release_country",
                &scan.edition.release_country,
                TagField::ReleaseCountry,
            ),
            (
                "release_group_id",
                &scan.musicbrainz_release_group_id,
                TagField::MusicBrainzReleaseGroupId,
            ),
            (
                "release_id",
                &scan.musicbrainz_release_id,
                TagField::MusicBrainzReleaseId,
            ),
            (
                "recording_id",
                &scan.musicbrainz_recording_id,
                TagField::MusicBrainzRecordingId,
            ),
            (
                "release_track_id",
                &scan.musicbrainz_release_track_id,
                TagField::MusicBrainzReleaseTrackId,
            ),
            ("acoustid_id", &scan.acoustid_id, TagField::AcoustIdId),
        ] {
            agree(label, format!("{scanned:?}"), format!("{:?}", first(field)));
        }
        // For ID3v2 MP3s, scan recovers `/` or `;`-joined `ARTISTS` /
        // `ALBUMARTISTS` and their MBIDs when aligned to distinct 36-char
        // UUIDs, while the editor keeps the literal raw frame string so
        // Organize detects and heals it and Undo stays byte-faithful.
        let split_id3_mbids_editor = |raw: Vec<String>| -> (Vec<String>, Option<char>) {
            if format != AudioFormat::Mp3 || raw.len() != 1 {
                return (raw, None);
            }
            let value = &raw[0];
            let sep = match (value.contains('/'), value.contains(';')) {
                (true, false) => '/',
                (false, true) => ';',
                _ => return (raw, None),
            };
            let parts: Vec<String> = value.split(sep).map(|p| p.trim().to_owned()).collect();
            if parts.len() > 1
                && parts
                    .iter()
                    .all(|p| p.len() == 36 && uuid::Uuid::parse_str(p).is_ok())
            {
                (parts, Some(sep))
            } else {
                (raw, None)
            }
        };
        let split_id3_names_editor =
            |raw: Vec<String>, ids: &[String], sep: Option<char>| -> Vec<String> {
                let Some(sep) = sep else {
                    return raw;
                };
                if raw.len() != 1 || ids.len() <= 1 {
                    return raw;
                }
                let mut distinct = std::collections::HashSet::new();
                if !ids
                    .iter()
                    .all(|id| distinct.insert(id.to_ascii_lowercase()))
                {
                    return raw;
                }
                let parts: Vec<String> = raw[0].split(sep).map(|p| p.trim().to_owned()).collect();
                if parts.len() == ids.len() && parts.iter().all(|p| !p.is_empty()) {
                    parts
                } else {
                    raw
                }
            };
        let (ed_artist_ids, ed_artist_sep) =
            split_id3_mbids_editor(all(TagField::MusicBrainzArtistId));
        let (ed_album_artist_ids, ed_album_artist_sep) =
            split_id3_mbids_editor(all(TagField::MusicBrainzAlbumArtistId));
        let ed_artists =
            split_id3_names_editor(all(TagField::Artists), &ed_artist_ids, ed_artist_sep);
        let ed_album_artists = split_id3_names_editor(
            all(TagField::AlbumArtists),
            &ed_album_artist_ids,
            ed_album_artist_sep,
        );
        for (label, scanned, edited) in [
            ("genres", scan.genres.clone(), all(TagField::Genre)),
            (
                "artist_ids",
                scan.musicbrainz_artist_ids.clone(),
                ed_artist_ids,
            ),
            (
                "album_artist_ids",
                scan.musicbrainz_album_artist_ids.clone(),
                ed_album_artist_ids,
            ),
            (
                "artists",
                names(scan.artists_listed, &scan.artists),
                ed_artists,
            ),
            (
                "album_artists",
                names(scan.album_artists_listed, &scan.album_artists),
                ed_album_artists,
            ),
        ] {
            agree(label, format!("{scanned:?}"), format!("{edited:?}"));
        }
        agree(
            "compilation",
            scan.compilation.to_string(),
            (first(TagField::Compilation).as_deref() == Some("1")).to_string(),
        );
        agree(
            "track_number",
            scan.track_number.to_string(),
            number(TagField::TrackNumber).unwrap_or(0).to_string(),
        );
        agree(
            "disc_number",
            scan.disc_number.to_string(),
            number(TagField::DiscNumber).unwrap_or(1).to_string(),
        );
        agree(
            "disc_total",
            format!("{:?}", scan.edition.total_discs),
            format!(
                "{:?}",
                number(TagField::DiscTotal).filter(|total| *total > 0)
            ),
        );
        agree(
            "track_total",
            format!("{:?}", scan.edition.total_tracks),
            format!(
                "{:?}",
                number(TagField::TrackTotal).filter(|total| *total > 0)
            ),
        );
        let date = first(TagField::Date);
        agree(
            "year",
            format!("{:?}", scan.year),
            format!(
                "{:?}",
                date.as_deref()
                    .and_then(|date| date.get(..4)?.parse::<i32>().ok())
            ),
        );
        for (label, scanned, field) in [
            (
                "track_gain",
                scan.replaygain_track_gain,
                TagField::ReplayGainTrackGain,
            ),
            (
                "album_gain",
                scan.replaygain_album_gain,
                TagField::ReplayGainAlbumGain,
            ),
            (
                "track_peak",
                scan.replaygain_track_peak,
                TagField::ReplayGainTrackPeak,
            ),
            (
                "album_peak",
                scan.replaygain_album_peak,
                TagField::ReplayGainAlbumPeak,
            ),
        ] {
            agree(label, format!("{scanned:?}"), format!("{:?}", gain(field)));
        }
        // Scan's release date rule over what the editor reads: the
        // release date item, an MP4 date, a Vorbis `YEAR`, then the date
        // when it is not earlier than the original date.
        let native = |key: &str| {
            editor
                .native
                .iter()
                .find(|(held, _)| held.eq_ignore_ascii_case(key))
                .and_then(|(_, values)| values.first())
                .and_then(|value| date_prefix(value))
        };
        let vorbis = matches!(
            format,
            AudioFormat::Flac | AudioFormat::Ogg | AudioFormat::Opus
        );
        let release_item = match format {
            AudioFormat::Mp3 => "id3:TDRL",
            AudioFormat::M4a => "mp4:----:RELEASEDATE",
            _ => "vorbis:RELEASEDATE",
        };
        let dated = date.as_deref().and_then(date_prefix);
        let release_date = native(release_item)
            .or_else(|| dated.clone().filter(|_| format == AudioFormat::M4a))
            .or_else(|| native("vorbis:YEAR").filter(|_| vorbis))
            .or_else(|| {
                let original =
                    first(TagField::OriginalDate).and_then(|value| date_prefix(&value))?;
                dated.clone().filter(|date| *date >= original)
            });
        agree(
            "release_date",
            format!("{:?}", scan.edition.release_date),
            format!("{release_date:?}"),
        );
    }
    assert!(checked >= 10, "only {checked} writable fixtures found");
    assert!(
        differences.is_empty(),
        "scan and the editor disagree:\n{}",
        differences.join("\n")
    );
}

/// The FLAC metadata blocks of `bytes` as `(type, body)`, and the audio
/// after them.
pub(crate) fn flac_blocks(bytes: &[u8]) -> (Vec<(u8, Vec<u8>)>, Vec<u8>) {
    let mut blocks = Vec::new();
    let mut offset = 4;
    loop {
        let header = bytes[offset];
        let len = u32::from_be_bytes([0, bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
            as usize;
        blocks.push((header & 0x7F, bytes[offset + 4..offset + 4 + len].to_vec()));
        offset += 4 + len;
        if header & 0x80 != 0 {
            return (blocks, bytes[offset..].to_vec());
        }
    }
}

/// A FLAC stream holding `blocks` then `audio`.
pub(crate) fn flac_from_blocks(blocks: &[(u8, Vec<u8>)], audio: &[u8]) -> Vec<u8> {
    let mut out = b"fLaC".to_vec();
    for (index, (kind, body)) in blocks.iter().enumerate() {
        let last = if index + 1 == blocks.len() { 0x80 } else { 0 };
        out.push(kind | last);
        out.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        out.extend_from_slice(body);
    }
    out.extend_from_slice(audio);
    out
}

/// A Vorbis comment block body holding `vendor` and `pairs`.
pub(crate) fn comment_block(vendor: &str, pairs: &[&str]) -> Vec<u8> {
    let mut out = (vendor.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(vendor.as_bytes());
    out.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
    for pair in pairs {
        out.extend_from_slice(&(pair.len() as u32).to_le_bytes());
        out.extend_from_slice(pair.as_bytes());
    }
    out
}

/// A FLAC file carrying a second Vorbis comment block, against the spec
/// but written by some taggers, saves when the last block, the one every
/// tag read takes, holds every tag of the first: the save keeps it as one
/// block and changes nothing else. When the first holds a tag the last
/// lacks, the save would lose it, so it is refused and the file left as
/// it was (#714).
#[test]
fn flac_with_two_comment_blocks_keeps_the_last() {
    let (_scratch, path) = temp_copy("flac_full_01.flac", "flac-two-comment-blocks");
    let (mut blocks, audio) = flac_blocks(&std::fs::read(&path).unwrap());
    let first = blocks
        .iter()
        .position(|(kind, _)| *kind == 4)
        .expect("a comment block");
    blocks[first].1 = comment_block("first encoder", &["title=Second", "COMMENT="]);
    blocks.push((
        4,
        comment_block("second encoder", &["TITLE=Second", "MOOD=Calm"]),
    ));
    std::fs::write(&path, flac_from_blocks(&blocks, &audio)).unwrap();

    save_tags(&path, &[TagEdit::set_title("Edited")]).expect("saves");

    let (after, after_audio) = flac_blocks(&std::fs::read(&path).unwrap());
    assert_eq!(
        after.iter().filter(|(kind, _)| *kind == 4).count(),
        1,
        "one comment block"
    );
    assert_eq!(vorbis_values(&path, "TITLE"), ["Edited"]);
    assert_eq!(vorbis_values(&path, "MOOD"), ["Calm"]);
    assert_eq!(vorbis_vendor(&path), "second encoder");
    assert_eq!(after_audio, audio, "audio unchanged");

    blocks[first].1 = comment_block("first encoder", &["TITLE=Second", "GENRE=Jazz"]);
    std::fs::write(&path, flac_from_blocks(&blocks, &audio)).unwrap();
    let before = std::fs::read(&path).unwrap();
    let message = tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
        .unwrap()
        .refusal
        .expect("refused");
    assert!(message.contains("more than one tag block"), "{message}");
    let result = save_tags(&path, &[TagEdit::set_title("Edited")]);
    assert!(
        matches!(result, Err(TagsError::SaveRefused { .. })),
        "{result:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before, "file unchanged");
}

pub(crate) fn id3_syncsafe(len: usize) -> [u8; 4] {
    [
        ((len >> 21) & 0x7F) as u8,
        ((len >> 14) & 0x7F) as u8,
        ((len >> 7) & 0x7F) as u8,
        (len & 0x7F) as u8,
    ]
}

/// Build a valid ID3v2.3 tag holding `frames` as `(4-char id, payload)`.
fn id3v23_tag(frames: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, payload) in frames {
        body.extend_from_slice(*id);
        body.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(payload);
    }
    let mut tag = b"ID3\x03\x00\x00".to_vec();
    tag.extend_from_slice(&id3_syncsafe(body.len()));
    tag.extend_from_slice(&body);
    tag
}

/// Build a valid ID3v2.4 tag holding `frames`, with an optional `3DI` footer.
fn id3v24_tag(frames: &[(&[u8; 4], &[u8])], with_footer: bool) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, payload) in frames {
        body.extend_from_slice(*id);
        body.extend_from_slice(&id3_syncsafe(payload.len()));
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(payload);
    }
    let size = id3_syncsafe(body.len());
    let flags = if with_footer { 0x10 } else { 0x00 };
    let mut tag = vec![b'I', b'D', b'3', 0x04, 0x00, flags];
    tag.extend_from_slice(&size);
    tag.extend_from_slice(&body);
    if with_footer {
        tag.extend_from_slice(b"3DI\x04\x00\x10");
        tag.extend_from_slice(&size);
    }
    tag
}

/// FLAC streams behind leading ID3v2 prefixes (#806): ID3v2.3 (with and
/// without Vorbis comments) and ID3v2.4 save cleanly while preserving the
/// prefix, audio, vendor, pictures, lyrics, probe/fingerprint/loudness, and
/// scan parity; ID3v2.4 with a `3DI` footer reads cleanly but refuses save
/// untouched, and an overrunning ID3v2 prefix refuses without double-wrapping.
#[test]
fn flac_behind_id3v2_prefix_matrix() {
    let save_cases = [
        (
            "id3v23_with_vorbis_and_readers",
            "flac-id3v23-prefix",
            id3v23_tag(&[
                (b"TIT2", b"\x00Stale ID3 Title"),
                (b"TXXX", b"\x00CUSTOM_ID3\0kept-in-prefix"),
            ]),
            "Edited Behind ID3",
            true,
            false,
        ),
        (
            "id3v24_without_footer",
            "flac-id3v24-prefix",
            id3v24_tag(&[(b"TXXX", b"\x03CUSTOM_V24\0v24-prefix")], false),
            "Edited Behind V24",
            false,
            false,
        ),
        (
            "id3v23_without_vorbis_comments",
            "flac-no-comments-id3v2",
            id3v23_tag(&[(b"TXXX", b"\x00CUSTOM_ID3\0no-vorbis-yet")]),
            "Created Behind ID3",
            false,
            true,
        ),
    ];

    for (case, tag, prefix, new_title, check_full_readers, strip_vorbis) in save_cases {
        let (_scratch, path) = temp_copy("flac_full_01.flac", tag);
        if strip_vorbis {
            flac_strip_comments(&path);
        }
        let mut expected_extras = None;
        if check_full_readers {
            flac_inject_pairs(
                &path,
                &[
                    ("CUSTOM_KEEP", "unchanged"),
                    ("LYRICS", "[00:01.00]Hello from Vorbis"),
                ],
            );
            expected_extras = Some((
                vorbis_vendor(&path),
                tags::read_cover_art(track_file(&path)).unwrap(),
                tags::read_document(track_file(&path)).unwrap().pictures,
            ));
        }
        let raw_flac = std::fs::read(&path).unwrap();
        let (_, expected_audio) = flac_blocks(&raw_flac);

        let mut prefixed = prefix.clone();
        prefixed.extend_from_slice(&raw_flac);
        std::fs::write(&path, &prefixed).unwrap();

        save_tags(&path, &[TagEdit::set_title(new_title)])
            .unwrap_or_else(|err| panic!("{case}: prefixed FLAC save failed: {err:?}"));

        let after = std::fs::read(&path).unwrap();
        assert!(
            after.starts_with(&prefix),
            "{case}: ID3v2 prefix stripped or mutated (expected {} bytes {:?}, got {:?})",
            prefix.len(),
            prefix,
            &after[..after.len().min(prefix.len().max(16))]
        );
        let (_, after_audio) = flac_blocks(&after[prefix.len()..]);
        assert_eq!(after_audio, expected_audio, "{case}: audio unchanged");

        let doc = tags::read_document(track_file(&path)).expect("read_document");
        assert_eq!(
            doc.values.get(&TagField::Title).map(Vec::as_slice),
            Some(&[new_title.to_owned()][..]),
            "{case}: read_document title"
        );
        let (scan_tag, _) =
            tags::read::read_scan_metadata(track_file(&path), AudioFormat::Flac).expect("scan");
        assert_eq!(
            scan_tag.title, new_title,
            "{case}: scan read must not leak stale ID3v2 TIT2"
        );

        if let Some((expected_vendor, expected_cover, expected_pictures)) = expected_extras {
            assert_eq!(vorbis_vendor(&path), expected_vendor, "{case}: vendor");
            assert_eq!(
                doc.native.get("vorbis:CUSTOM_KEEP").map(Vec::as_slice),
                Some(&["unchanged".to_owned()][..]),
                "{case}: CUSTOM_KEEP"
            );
            assert_eq!(doc.pictures, expected_pictures, "{case}: pictures");
            assert_eq!(
                tags::read_cover_art(track_file(&path)).expect("read_cover_art"),
                expected_cover,
                "{case}: cover art"
            );
            let lyrics = tags::lyrics::read_file_lyrics(track_file(&path)).expect("lyrics");
            assert_eq!(lyrics.0, tags::lyrics::LyricsSource::Tag, "{case}");
            assert!(!lyrics.1.main.lines().is_empty(), "{case}");
            let kept = tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched)
                .expect("tags_kept");
            assert_eq!(kept.refusal, None, "{case}: tags_kept allows save");
            assert!(
                tags::probe(track_file(&path)).expect("probe").sample_rate > 0,
                "{case}"
            );
            assert!(
                !tags::generate_fingerprint(track_file(&path))
                    .expect("generate_fingerprint")
                    .fingerprint
                    .is_empty(),
                "{case}"
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            tags::loudness::analyse(track_file(&path), deadline).expect("loudness::analyse");
        }
    }

    // Refusal 1: ID3v2.4 with a 3DI footer still reads, but refuses save untouched.
    {
        let case = "id3v24_with_3di_footer";
        let (_scratch, path) = temp_copy("flac_full_01.flac", "flac-id3v24-footer");
        let raw_flac = std::fs::read(&path).unwrap();
        let mut with_footer = id3v24_tag(&[(b"TXXX", b"\x03CUSTOM_V24\0footer-prefix")], true);
        with_footer.extend_from_slice(&raw_flac);
        std::fs::write(&path, &with_footer).unwrap();
        let doc = tags::read_document(track_file(&path)).expect("read_document skips 3DI footer");
        assert!(doc.values.contains_key(&TagField::Title), "{case}");
        let result = save_tags(&path, &[TagEdit::set_title("Should Refuse")]);
        assert!(
            matches!(result, Err(TagsError::SaveRefused { .. })),
            "{case}: expected SaveRefused, got {result:?}"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            with_footer,
            "{case}: unchanged"
        );
    }

    // Refusal 2: overrunning ID3v2 header refuses cleanly without double-wrapping.
    {
        let case = "overrunning_id3v2_prefix";
        let (_scratch, path) = temp_copy("flac_full_01.flac", "flac-overrunning-id3v2");
        let raw_flac = std::fs::read(&path).unwrap();
        let mut bad = b"ID3\x03\x00\x00\x0F\x7F\x7F\x7F".to_vec();
        bad.extend_from_slice(&raw_flac);
        std::fs::write(&path, &bad).unwrap();

        let err = save_tags(&path, &[TagEdit::set_title("Blocked")])
            .expect_err("overrunning ID3v2 prefix must be refused");
        match &err {
            TagsError::SaveRefused {
                refusal: Refusal::NoByteInventory { detail },
                ..
            } => {
                assert!(detail.contains("tag overruns the file"), "{case}: {detail}");
                assert!(
                    !detail.contains("no byte inventory possible"),
                    "{case}: detail double-wrapped: {detail}"
                );
            }
            TagsError::TagRead { .. } => {}
            other => {
                panic!("{case}: expected SaveRefused(NoByteInventory) or TagRead, got {other:?}")
            }
        }
        assert!(
            !err.to_string()
                .contains("no byte inventory possible: no byte inventory possible"),
            "{case}: error double-wrapped: {err}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bad, "{case}: unchanged");

        for (label, result) in [
            (
                "read_document",
                tags::read_document(track_file(&path)).map(|_| ()),
            ),
            (
                "tags_kept",
                tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched).map(|_| ()),
            ),
        ] {
            let err = result.expect_err(&format!("{case}/{label}: must refuse overrunning prefix"));
            match err {
                TagsError::TagRead { reason, .. } => {
                    assert_eq!(
                        reason, "no byte inventory possible: tag overruns the file",
                        "{case}/{label}"
                    );
                }
                other => panic!("{case}/{label}: expected TagRead, got {other:?}"),
            }
        }
    }
}

/// Exact-duplicate MP3 text (`TCON`, `TXXX`) and raw (`PRIV`) frames
/// deduplicate losslessly and pass `AudioDigest` + `verify_id3`. Conflicting
/// duplicate text frames remain refused when untouched, but succeed cleanly
/// when the edit replaces that frame key.
#[test]
fn duplicate_mp3_frames_exact_dedup_and_conflicting_rules() {
    use droppedneedle_library::management::reasons;
    use droppedneedle_library::publish::staging;
    use droppedneedle_library::publish::{PublishError, TagTarget, TagUpdates};

    // 1. Exact-identical duplicate TCON, TXXX, and PRIV frames save cleanly.
    let exact_frames = vec![
        ("TIT2", latin1(&["Original"])),
        ("TCON", latin1(&["Rock"])),
        ("TCON", latin1(&["Rock"])),
        ("TXXX", latin1(&["CUSTOM_TAG", "same-value"])),
        ("TXXX", latin1(&["CUSTOM_TAG", "same-value"])),
        ("PRIV", b"com.example\0payload-bytes".to_vec()),
        ("PRIV", b"com.example\0payload-bytes".to_vec()),
    ];
    let (_dir1, exact_path) = raw_id3_mp3("dup-exact", 4, &exact_frames);
    let edit_title = [TagEdit::set_title("Renamed")];
    tags::save::check_file_writable(track_file(&exact_path), &edit_title, None)
        .expect("exact duplicates pass check_file_writable");
    save_tags(&exact_path, &edit_title).expect("exact duplicates save cleanly");
    let doc = tags::read_document(track_file(&exact_path)).expect("read after exact dedup");
    assert_eq!(doc.values[&TagField::Title], vec!["Renamed".to_owned()]);
    assert_eq!(doc.values[&TagField::Genre], vec!["Rock".to_owned()]);
    assert_eq!(
        doc.native.get("id3:TXXX:CUSTOM_TAG").map(Vec::as_slice),
        Some(&["same-value".to_owned()][..])
    );

    // 2. Conflicting duplicate TCON frames:
    //    - Untouched (editing only Title) MUST be refused at preview and apply,
    //      and map to PublishError::TagRefused -> WRITE_FAILED (never FILE_CHANGED).
    let conflict_frames = vec![
        ("TIT2", latin1(&["Conflict"])),
        ("TCON", latin1(&["Rock"])),
        ("TCON", latin1(&["Pop"])),
    ];
    let (_dir2, conflict_path) = raw_id3_mp3("dup-conflict", 4, &conflict_frames);
    let before_bytes = std::fs::read(&conflict_path).unwrap();
    let check_err = tags::save::check_file_writable(track_file(&conflict_path), &edit_title, None)
        .expect_err("unedited conflicting TCON refused at check_file_writable");
    assert!(matches!(
        check_err,
        TagsError::SaveRefused {
            refusal: Refusal::NoByteInventory { .. },
            ..
        }
    ));
    let save_err = save_tags(&conflict_path, &edit_title)
        .expect_err("unedited conflicting TCON refused at save");
    assert!(matches!(
        save_err,
        TagsError::SaveRefused {
            refusal: Refusal::NoByteInventory { .. },
            ..
        }
    ));
    assert_eq!(
        std::fs::read(&conflict_path).unwrap(),
        before_bytes,
        "refused save leaves file untouched"
    );

    // Verify staging::stage_tags maps SaveRefused to PublishError::TagRefused
    // and management::reasons::from_publish maps it to WRITE_FAILED (never FILE_CHANGED).
    let mut updates = TagUpdates::new();
    updates.insert(
        TagTarget::Field(TagField::Title),
        vec!["Renamed".to_owned()],
    );
    let pub_err = staging::stage_tags(&conflict_path, &updates, None)
        .expect_err("stage_tags refuses unedited conflicting duplicate");
    assert!(
        matches!(pub_err, PublishError::TagRefused(_)),
        "expected PublishError::TagRefused, got {pub_err:?}"
    );
    let reason = reasons::from_publish(&pub_err);
    assert_eq!(reason.code, "WRITE_FAILED");
    assert_ne!(reason.code, "FILE_CHANGED");

    //    - Replacing the conflicting key itself (Genre -> Jazz) succeeds cleanly!
    let edit_genre = [TagEdit::new(TagField::Genre, vec!["Jazz".to_owned()])];
    tags::save::check_file_writable(track_file(&conflict_path), &edit_genre, None)
        .expect("edited conflicting TCON passes check_file_writable");
    save_tags(&conflict_path, &edit_genre).expect("edited conflicting TCON saves cleanly");
    let after_doc = tags::read_document(track_file(&conflict_path)).expect("read after replace");
    assert_eq!(after_doc.values[&TagField::Genre], vec!["Jazz".to_owned()]);
}

/// Malformed odd-count `TIPL` does not poison `TMCL` performer edits and stays
/// preserved verbatim; type-0/binary MP4 `----` freeforms stay preserved with
/// their original data type and bytes; truncated audio bounds are rejected at
/// preview by `check_file_writable` without writing any temp file.
#[test]
fn opaque_tipl_and_binary_mp4_freeforms_preserved_and_preview_writable_gate() {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::AudioFile as _;
    use lofty::mp4::{Atom, AtomData, AtomIdent, DataType, Mp4File};
    use lofty::tag::TagExt as _;

    // 1. Odd-count TIPL (3 strings: producer, Alice, orphan_role) + valid TMCL.
    let odd_tipl = b"\x03producer\0Alice\0orphan_role".to_vec();
    let tmcl = b"\x03guitar\0Bob".to_vec();
    let frames = vec![
        ("TIT2", latin1(&["Opaque TIPL"])),
        ("TIPL", odd_tipl.clone()),
        ("TMCL", tmcl),
    ];
    let (_dir1, mp3_path) = raw_id3_mp3("opaque-tipl", 4, &frames);
    let edits = [
        TagEdit::set_title("Updated Title"),
        TagEdit::new(TagField::Performer, vec!["Charlie (drums)".to_owned()]),
    ];
    tags::save::check_file_writable(track_file(&mp3_path), &edits, None)
        .expect("odd-count TIPL must not block TMCL performer edit");
    save_tags(&mp3_path, &edits).expect("odd-count TIPL preserved across TMCL edit");
    let after_doc = tags::read_document(track_file(&mp3_path)).expect("read after TIPL save");
    assert_eq!(
        after_doc.values[&TagField::Performer],
        vec!["Charlie (drums)".to_owned()]
    );
    assert!(
        std::fs::read(&mp3_path)
            .unwrap()
            .windows(odd_tipl.len())
            .any(|window| window == odd_tipl.as_slice()),
        "malformed TIPL payload preserved verbatim"
    );

    // 2. Binary / type-0 MP4 `----` freeform preserved byte-for-byte with DataType::Reserved (0).
    let (_scratch, m4a_path) = temp_copy("management_full.m4a", "binary-freeform");
    let raw_payload = vec![0x00, 0x01, 0x02, 0xFE, 0xFF];
    {
        let mut file = Mp4File::read_from(
            &mut std::fs::File::open(&m4a_path).unwrap(),
            ParseOptions::new(),
        )
        .unwrap();
        let mut ilst = file.ilst_mut().unwrap().clone();
        ilst.insert(Atom::new(
            AtomIdent::Freeform {
                mean: "com.apple.iTunes".into(),
                name: "iTunNORM".into(),
            },
            AtomData::Unknown {
                code: DataType::Reserved,
                data: raw_payload.clone(),
            },
        ));
        ilst.save_to_path(&m4a_path, WriteOptions::new()).unwrap();
    }
    let m4a_edit = [TagEdit::set_title("Kept Binary Freeform")];
    tags::save::check_file_writable(track_file(&m4a_path), &m4a_edit, None)
        .expect("binary MP4 freeform passes check_file_writable");
    save_tags(&m4a_path, &m4a_edit).expect("binary MP4 freeform saves cleanly");
    let kept: Vec<(u32, Vec<u8>)> = mp4_atoms(&m4a_path)
        .into_iter()
        .filter(|atom| &atom.kind == b"----" && atom.name.as_deref() == Some("iTunNORM"))
        .flat_map(|atom| atom.types.into_iter().zip(atom.data))
        .collect();
    assert_eq!(kept, vec![(0, raw_payload)]);

    // 3. Preview-time `check_file_writable` rejects truncated/corrupt MP3 audio bounds
    //    with zero temp files created.
    let (_dir3, corrupt_mp3) = raw_id3_mp3("corrupt-bounds", 4, &[("TIT2", latin1(&["Short"]))]);
    let raw = std::fs::read(&corrupt_mp3).unwrap();
    // Truncate everything after the ID3v2 header + frames so audio bounds are empty/missing.
    let tag_end = 10
        + ((raw[6] as usize & 0x7F) << 21
            | (raw[7] as usize & 0x7F) << 14
            | (raw[8] as usize & 0x7F) << 7
            | (raw[9] as usize & 0x7F));
    std::fs::write(&corrupt_mp3, &raw[..tag_end]).unwrap();
    let err = tags::save::check_file_writable(
        track_file(&corrupt_mp3),
        &[TagEdit::set_title("Blocked")],
        None,
    )
    .expect_err("truncated audio bounds refused at preview");
    assert!(matches!(err, TagsError::SaveRefused { .. }), "{err:?}");
    let entries: Vec<_> = std::fs::read_dir(corrupt_mp3.parent().unwrap())
        .unwrap()
        .collect();
    assert_eq!(entries.len(), 1, "check_file_writable writes no temp files");
}

#[test]
fn mixed_v23_duplicates_and_case_colliding_txxx_handling() {
    // 1. Mixed ID3v2.3 tag with exact-identical duplicate `TYER` ("2020", "2020")
    //    and v2.4 `TDRC` ("2020"): deduplication before upgrade lets it save cleanly.
    let (_d1, dup_v23) = raw_id3_mp3(
        "mixed-v23-exact-dup-tyer",
        3,
        &[
            ("TIT2", latin1(&["Old Title"])),
            ("TYER", latin1(&["2020"])),
            ("TYER", latin1(&["2020"])),
            ("TDRC", latin1(&["2020"])),
        ],
    );
    let edit_title = [TagEdit::set_title("New Title")];
    tags::save::check_file_writable(track_file(&dup_v23), &edit_title, None)
        .expect("exact-identical duplicate TYER in mixed v2.3 passes preflight");
    save_tags(&dup_v23, &edit_title)
        .expect("exact-identical duplicate TYER in mixed v2.3 saves cleanly");
    let doc = tags::read_document(track_file(&dup_v23)).expect("read saved mixed v2.3");
    assert_eq!(doc.values[&TagField::Title], vec!["New Title".to_owned()]);
    assert_eq!(doc.values[&TagField::Date], vec!["2020".to_owned()]);

    // 2. Mixed ID3v2.3 tag with conflicting duplicate `TYER` ("2020", "2021")
    //    and `TDRC` ("2020"): must be refused instead of dropping only the first copy.
    let (_d2, conflict_v23) = raw_id3_mp3(
        "mixed-v23-conflict-tyer",
        3,
        &[
            ("TIT2", latin1(&["Old Title"])),
            ("TALB", latin1(&["Kept Album"])),
            ("TYER", latin1(&["2020"])),
            ("TYER", latin1(&["2021"])),
            ("TDRC", latin1(&["2020"])),
        ],
    );
    let err = tags::save::check_file_writable(track_file(&conflict_v23), &edit_title, None)
        .expect_err("conflicting duplicate TYER in mixed v2.3 must refuse at preflight");
    assert!(matches!(err, TagsError::SaveRefused { .. }), "{err:?}");
    let save_err = save_tags(&conflict_v23, &edit_title)
        .expect_err("conflicting duplicate TYER in mixed v2.3 must refuse on save");
    assert!(
        matches!(save_err, TagsError::SaveRefused { .. }),
        "{save_err:?}"
    );
    //    A save that writes the date replaces the conflicting copies with its
    //    own value, as a v2.3 save that edits the field does.
    let edit_date = [
        TagEdit::set_title("New Title"),
        TagEdit::verbatim(TagField::Date, vec!["2022".to_owned()]),
    ];
    tags::save::check_file_writable(track_file(&conflict_v23), &edit_date, None)
        .expect("a date edit covers the conflicting TYER at preflight");
    save_tags(&conflict_v23, &edit_date).expect("a date edit covers the conflicting TYER");
    let doc = tags::read_document(track_file(&conflict_v23)).expect("read saved tag");
    assert_eq!(doc.values[&TagField::Title], vec!["New Title".to_owned()]);
    assert_eq!(doc.values[&TagField::Date], vec!["2022".to_owned()]);
    assert_eq!(doc.values[&TagField::Album], vec!["Kept Album".to_owned()]);
    //    A native edit covers no field: conflicting titles in a tag that
    //    moves to ID3v2.4 still refuse rather than both being dropped.
    let (_d2b, conflict_title) = raw_id3_mp3(
        "mixed-v23-conflict-tit2",
        3,
        &[
            ("TIT2", latin1(&["A"])),
            ("TIT2", latin1(&["B"])),
            ("TDRC", latin1(&["2020"])),
        ],
    );
    let edit_native = [TagEdit::native("id3:TMED", Vec::new())];
    let err = tags::save::check_file_writable(track_file(&conflict_title), &edit_native, None)
        .expect_err("a native edit does not cover conflicting TIT2 at preflight");
    assert!(matches!(err, TagsError::SaveRefused { .. }), "{err:?}");
    let save_err = save_tags(&conflict_title, &edit_native)
        .expect_err("a native edit does not cover conflicting TIT2 on save");
    assert!(
        matches!(save_err, TagsError::SaveRefused { .. }),
        "{save_err:?}"
    );

    // 3. Case-colliding `TXXX` descriptions (`BARCODE` vs `barcode`):
    //    - Unedited save (changing Title only) must refuse at preflight and save.
    //    - Editing Barcode replaces both case-matching TXXX frames and passes
    //      both preflight and post-save verification without VerifyMismatch.
    let txxx = |desc: &str, val: &str| {
        let mut payload = vec![3u8]; // UTF-8
        payload.extend_from_slice(desc.as_bytes());
        payload.push(0);
        payload.extend_from_slice(val.as_bytes());
        payload
    };
    let (_d3, txxx_case) = raw_id3_mp3(
        "case-colliding-txxx",
        4,
        &[
            ("TIT2", latin1(&["Case TXXX"])),
            ("TXXX", txxx("BARCODE", "111")),
            ("TXXX", txxx("barcode", "222")),
        ],
    );
    let unedited_err = tags::save::check_file_writable(track_file(&txxx_case), &edit_title, None)
        .expect_err("unedited case-colliding TXXX must refuse at preflight");
    assert!(
        matches!(unedited_err, TagsError::SaveRefused { .. }),
        "{unedited_err:?}"
    );
    let edit_barcode = [
        TagEdit::set_title("Case TXXX Updated"),
        TagEdit::new(TagField::Barcode, vec!["999".to_owned()]),
    ];
    tags::save::check_file_writable(track_file(&txxx_case), &edit_barcode, None)
        .expect("editing case-colliding TXXX passes preflight");
    save_tags(&txxx_case, &edit_barcode)
        .expect("editing case-colliding TXXX saves and verifies without VerifyMismatch");
    let after = tags::read_document(track_file(&txxx_case)).expect("read after TXXX save");
    assert_eq!(after.values[&TagField::Barcode], vec!["999".to_owned()]);

    // 4. Equal-value, equal-status case-variant `TXXX` frames merge into one,
    //    keeping the canonical Picard spelling regardless of frame order.
    let artists_first = [
        ("TIT2", latin1(&["Equal TXXX"])),
        ("TXXX", txxx("ARTISTS", "Alpha\0Beta")),
        ("TXXX", txxx("Artists", "Alpha\0Beta")),
    ];
    let mixed_first = [
        ("TIT2", latin1(&["Equal TXXX"])),
        ("TXXX", txxx("Artists", "Alpha\0Beta")),
        ("TXXX", txxx("ARTISTS", "Alpha\0Beta")),
    ];
    for (name, frames) in [
        ("equal-txxx-canonical-first", artists_first.as_slice()),
        ("equal-txxx-mixed-first", mixed_first.as_slice()),
    ] {
        let (_d, path) = raw_id3_mp3(name, 4, frames);
        let edit_equal_title = [TagEdit::set_title("Equal TXXX Updated")];
        tags::save::check_file_writable(track_file(&path), &edit_equal_title, None)
            .unwrap_or_else(|err| panic!("{name} passes preflight: {err}"));
        save_tags(&path, &edit_equal_title).unwrap_or_else(|err| panic!("{name} saves: {err}"));
        let doc = tags::read_document(track_file(&path)).expect("read saved equal TXXX");
        assert_eq!(
            doc.values[&TagField::Artists],
            vec!["Alpha".to_owned(), "Beta".to_owned()],
            "{name}"
        );
        assert_eq!(
            id3_txxx_values(&path, "ARTISTS"),
            vec!["Alpha".to_owned(), "Beta".to_owned()],
            "{name}: canonical ARTISTS survives"
        );
        assert!(
            id3_txxx_values(&path, "Artists").is_empty(),
            "{name}: non-canonical Artists removed"
        );
    }

    //    Pure ID3v2.3 single-valued equal-value case variants stay ID3v2.3 and
    //    preserve the canonical spelling.
    let (_d_v23_eq, v23_equal) = raw_id3_mp3(
        "equal-txxx-v23-mixed-first",
        3,
        &[
            ("TIT2", latin1(&["Equal v23 TXXX"])),
            ("TXXX", txxx("Artists", "Alpha")),
            ("TXXX", txxx("ARTISTS", "Alpha")),
        ],
    );
    let edit_v23_title = [TagEdit::set_title("Equal v23 TXXX Updated")];
    tags::save::check_file_writable(track_file(&v23_equal), &edit_v23_title, None)
        .expect("v2.3 equal-value case-variant TXXX passes preflight");
    save_tags(&v23_equal, &edit_v23_title).expect("v2.3 equal-value case-variant TXXX saves");
    assert_eq!(
        inspect_id3_bytes(&std::fs::read(&v23_equal).expect("read v23 bytes"))
            .expect("inspect v23")
            .version_major,
        3,
        "single-valued equal-value merge stays ID3v2.3"
    );
    assert_eq!(
        id3_txxx_values(&v23_equal, "ARTISTS"),
        vec!["Alpha".to_owned()]
    );
    assert!(id3_txxx_values(&v23_equal, "Artists").is_empty());

    // 5. 3+ frame mixed case-variant conflicts keep every frame intact and
    //    refuse untouched saves until the field itself is edited.
    let (_d_multi, multi_conflict) = raw_id3_mp3(
        "multi-frame-case-variant-txxx-conflict",
        4,
        &[
            ("TIT2", latin1(&["Multi Conflict"])),
            ("TXXX", txxx("ARTISTS", "A")),
            ("TXXX", txxx("Artists", "B")),
            ("TXXX", txxx("artists", "A")),
            ("TXXX", txxx("ArTiStS", "A")),
        ],
    );
    let err = tags::save::check_file_writable(track_file(&multi_conflict), &edit_title, None)
        .expect_err("3+ frame case-variant conflict refuses at preflight");
    assert!(matches!(err, TagsError::SaveRefused { .. }), "{err:?}");
    let save_err = save_tags(&multi_conflict, &edit_title)
        .expect_err("3+ frame case-variant conflict refuses on save");
    assert!(
        matches!(save_err, TagsError::SaveRefused { .. }),
        "{save_err:?}"
    );
    let multi_doc =
        tags::read_document(track_file(&multi_conflict)).expect("read conflicting multi TXXX");
    assert_eq!(multi_doc.values[&TagField::Artists], vec!["A".to_owned()]);
    assert_eq!(
        id3_frames(&multi_conflict)
            .1
            .iter()
            .filter(|(id, _)| id == "TXXX")
            .count(),
        4,
        "all 4 conflicting TXXX frames stay intact on disk"
    );
    let (_d_custom, custom_conflict) = raw_id3_mp3(
        "multi-frame-custom-txxx-conflict",
        4,
        &[
            ("TIT2", latin1(&["Custom Conflict"])),
            ("TXXX", txxx("CUSTOM", "A")),
            ("TXXX", txxx("Custom", "B")),
            ("TXXX", txxx("custom", "A")),
            ("TXXX", txxx("CuStOm", "A")),
        ],
    );
    let custom_doc =
        tags::read_document(track_file(&custom_conflict)).expect("read custom multi conflict");
    for key in [
        "id3:TXXX:CUSTOM",
        "id3:TXXX:Custom",
        "id3:TXXX:custom",
        "id3:TXXX:CuStOm",
    ] {
        assert!(
            custom_doc.native.contains_key(key),
            "read_document must keep conflicting frame {key}: {:?}",
            custom_doc.native
        );
    }
    let edit_artists = [
        TagEdit::set_title("Multi Conflict Updated"),
        TagEdit::new(TagField::Artists, vec!["New Artist".to_owned()]),
    ];
    tags::save::check_file_writable(track_file(&multi_conflict), &edit_artists, None)
        .expect("editing Artists covers the 3+ frame case-variant conflict");
    save_tags(&multi_conflict, &edit_artists)
        .expect("editing Artists saves all 3+ case variants away");
    let resolved =
        tags::read_document(track_file(&multi_conflict)).expect("read resolved multi conflict");
    assert_eq!(
        resolved.values[&TagField::Artists],
        vec!["New Artist".to_owned()]
    );
    assert_eq!(
        id3_frames(&multi_conflict)
            .1
            .iter()
            .filter(|(id, _)| id == "TXXX")
            .count(),
        1,
        "editing Artists collapses all 4 conflicting frames to one"
    );
}

/// An Ogg stream whose extension names the other codec (Opus in `.ogg`,
/// Vorbis in `.opus`) must sniff its real codec across tag reads,
/// header/cover-art reads, `tags_kept`, and `save_tags`, keeping its cover.
#[test]
fn ogg_codec_mismatch_sniffs_across_read_cover_kept_and_save() {
    for (source, name) in [
        ("management_full.opus", "track.ogg"),
        ("management_full.ogg", "track.opus"),
    ] {
        let dir = ScratchDir::new("ogg-codec-mismatch");
        let path = dir.join(name);
        std::fs::copy(fixture(source), &path).expect("copy fixture under the other extension");
        let (tf, format) = (track_file(&path), format_for_path(&path).expect("Ogg"));
        let (read, header) =
            tags::read::read_scan_metadata(tf, format).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(!read.title.is_empty(), "{name}: title");
        assert!(header.sample_rate.is_some(), "{name}: sample rate");

        let cover = || tags::read_cover_art_from(&std::fs::File::open(&path).unwrap(), &path);
        let cover_before = cover().expect("read cover art");
        assert!(cover_before.is_some(), "{name}: fixture has a cover");
        let kept = tags::save::tags_kept(tf, PicturesPlan::Written).expect("tags_kept");
        assert!(kept.refusal.is_none(), "{name}: {:?}", kept.refusal);

        let edits = [TagEdit::set_title("Sniffed Title")];
        let saved = save_tags(&path, &edits).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(saved.edits_applied, 1);
        let reread = tags::read::read_tag_only(tf, format).expect("reread");
        assert_eq!(reread.title, "Sniffed Title", "{name}");
        assert_eq!(cover().unwrap(), cover_before, "{name}: cover kept");
    }
}

/// Described ID3 `COMM` frames are keyed as `id3:COMM:<desc>` so SoundCheck
/// frames (`iTunNORM`) stay intact when junk comments are scrubbed, owned
/// empty-description `COMM` stays on `TagField::Comment`, and legacy
/// `"id3:COMM"` replay still restores described frames.
#[test]
fn id3_comm_descriptions_scrub_independently_and_legacy_undo_restores() {
    use tags::save::read_document;
    let (_scratch, path) = temp_copy("management_full.mp3", "comm-desc");
    let encode =
        |bytes: &[u8]| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
    let itunnorm = encode(b"\x03engiTunNORM\x00 00001000 00001000");
    let junk = encode(b"\x03engJunkTag\x00spam value");

    save_tags(
        &path,
        &[
            TagEdit::new(TagField::Comment, vec!["User comment".to_owned()]),
            TagEdit::native("id3:COMM:iTunNORM", vec![itunnorm.clone()]),
            TagEdit::native("id3:COMM:JunkTag", vec![junk.clone()]),
        ],
    )
    .expect("save described COMM frames");

    let doc = read_document(track_file(&path)).expect("read");
    assert_eq!(
        doc.values.get(&TagField::Comment),
        Some(&vec!["User comment".to_owned()])
    );
    assert_eq!(
        doc.native.get("id3:COMM:iTunNORM"),
        Some(&vec![itunnorm.clone()])
    );
    assert_eq!(
        doc.native.get("id3:COMM:JunkTag"),
        Some(&vec![junk.clone()])
    );
    assert!(!doc.native.contains_key("id3:COMM"));

    // Scrubbing `id3:COMM:JunkTag` leaves `iTunNORM` and owned `Comment` untouched.
    save_tags(&path, &[TagEdit::native("id3:COMM:JunkTag", Vec::new())]).expect("scrub junk COMM");
    let after_scrub = read_document(track_file(&path)).expect("read after scrub");
    assert_eq!(
        after_scrub.values.get(&TagField::Comment),
        Some(&vec!["User comment".to_owned()])
    );
    assert_eq!(
        after_scrub.native.get("id3:COMM:iTunNORM"),
        Some(&vec![itunnorm.clone()])
    );
    assert!(!after_scrub.native.contains_key("id3:COMM:JunkTag"));

    // Legacy undo replay using bare `"id3:COMM"` restores all described frames.
    save_tags(
        &path,
        &[TagEdit::native(
            "id3:COMM",
            vec![itunnorm.clone(), junk.clone()],
        )],
    )
    .expect("legacy COMM replay");
    let restored = read_document(track_file(&path)).expect("read after legacy replay");
    assert_eq!(
        restored.native.get("id3:COMM:iTunNORM"),
        Some(&vec![itunnorm])
    );
    assert_eq!(restored.native.get("id3:COMM:JunkTag"), Some(&vec![junk]));
    assert_eq!(
        restored.values.get(&TagField::Comment),
        Some(&vec!["User comment".to_owned()])
    );
}

/// Restoring a scrubbed undecodable `id3:COMM` frame must preserve kept
/// described `COMM` frames (such as `iTunNORM`), and description-scoped
/// `id3:COMM:<desc>` edits must match case-sensitively so `"Note"` and
/// `"note"` stay independent.
#[test]
fn id3_comm_undecodable_restore_keeps_described_frames_and_case_distinct_descs() {
    use tags::save::read_document;
    let (_scratch, path) = temp_copy("management_full.mp3", "comm-undecodable-restore");
    let encode =
        |bytes: &[u8]| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, bytes);
    let itunnorm = encode(b"\x03engiTunNORM\x00 00001000 00001000");
    // Latin-1 COMM missing the NUL separator between description and text ->
    // `decode_lang_text` fails so it is classified as undecodable `id3:COMM`.
    let undecodable = encode(b"\x00engNoNull");
    let upper_note = encode(b"\x03engNote\x00upper");
    let lower_note = encode(b"\x03engnote\x00lower");

    // Plant iTunNORM + undecodable + case-distinct Note/note on the MP3.
    save_tags(
        &path,
        &[
            TagEdit::native("id3:COMM:iTunNORM", vec![itunnorm.clone()]),
            TagEdit::native("id3:COMM", vec![undecodable.clone()]),
            TagEdit::native("id3:COMM:Note", vec![upper_note.clone()]),
            TagEdit::native("id3:COMM:note", vec![lower_note.clone()]),
        ],
    )
    .expect("plant COMM frames");
    let planted = read_document(track_file(&path)).expect("read planted");
    assert_eq!(
        planted.native.get("id3:COMM:iTunNORM"),
        Some(&vec![itunnorm.clone()])
    );
    assert_eq!(
        planted.native.get("id3:COMM"),
        Some(&vec![undecodable.clone()])
    );
    assert_eq!(
        planted.native.get("id3:COMM:Note"),
        Some(&vec![upper_note.clone()])
    );
    assert_eq!(
        planted.native.get("id3:COMM:note"),
        Some(&vec![lower_note.clone()])
    );

    // 1. Scrub undecodable `"id3:COMM"`, then restore it (simulating Baseline Restore).
    save_tags(&path, &[TagEdit::native("id3:COMM", Vec::new())]).expect("scrub undecodable");
    let scrubbed = read_document(track_file(&path)).expect("read scrubbed");
    assert!(!scrubbed.native.contains_key("id3:COMM"));
    assert_eq!(
        scrubbed.native.get("id3:COMM:iTunNORM"),
        Some(&vec![itunnorm.clone()])
    );

    save_tags(
        &path,
        &[TagEdit::native("id3:COMM", vec![undecodable.clone()])],
    )
    .expect("restore undecodable");
    let restored = read_document(track_file(&path)).expect("read restored");
    assert_eq!(
        restored.native.get("id3:COMM"),
        Some(&vec![undecodable]),
        "undecodable restored"
    );
    assert_eq!(
        restored.native.get("id3:COMM:iTunNORM"),
        Some(&vec![itunnorm.clone()]),
        "restoring undecodable COMM must NOT wipe kept iTunNORM"
    );

    // 2. Removing `id3:COMM:Note` must leave `id3:COMM:note` untouched.
    save_tags(&path, &[TagEdit::native("id3:COMM:Note", Vec::new())]).expect("remove Note");
    let after_case = read_document(track_file(&path)).expect("read after case remove");
    assert!(!after_case.native.contains_key("id3:COMM:Note"));
    assert_eq!(
        after_case.native.get("id3:COMM:note"),
        Some(&vec![lower_note]),
        "case-distinct id3:COMM:note must survive removal of id3:COMM:Note"
    );
    assert_eq!(
        after_case.native.get("id3:COMM:iTunNORM"),
        Some(&vec![itunnorm])
    );
}

// ---------------------------------------------------------------------------
// Pure ID3v2.3 multi-valued upgrade and MBID-aligned ID3v2 read recovery
// ---------------------------------------------------------------------------

/// Pure ID3v2.3 save version matrix: multi-valued edits and existing
/// multi-valued `TXXX` frames upgrade cleanly to ID3v2.4 with upgrade notes;
/// single-valued edits, slash-joined `ISRC`, `IPLS` people, and superseded
/// multi-valued edits stay ID3v2.3; unmovable `LINK` frames allow v2.3 edits
/// while refusing v2.4 upgrades; invalid multi-values fail preflight and save
/// as `UnencodableItem`.
#[test]
fn save_pure_v23_version_upgrade_and_refusal_matrix() {
    let link_payload = b"TIT2https://example.invalid/\0ref".to_vec();

    // 1. Multi-valued text/TXXX edit upgrades pure v2.3 to v2.4 and preserves audio + TCON=(24).
    {
        let case = "multi_valued_edit_upgrades_to_v24";
        let (_scratch, path) = v23_file(
            "tags-v23-multi-edit-upgrade",
            &[
                ("TIT2", &latin1(&["Arabian Nights"])),
                ("TPE1", &latin1(&["Alan Menken"])),
                ("TALB", &latin1(&["Aladdin"])),
                ("TCON", &latin1(&["(24)"])),
                ("TYER", &latin1(&["1992"])),
                ("TORY", &latin1(&["1992"])),
                ("TXXX", &latin1(&["CUSTOM_KEEP", "keep me"])),
            ],
        );
        let audio = mp3_audio_tail(&std::fs::read(&path).unwrap()).to_vec();
        let u1 = "10000000-0000-4000-8000-000000000001";
        let u2 = "10000000-0000-4000-8000-000000000002";
        let u3 = "10000000-0000-4000-8000-000000000003";
        let edits = vec![
            TagEdit::new(
                TagField::AlbumArtists,
                texts(&["Alan Menken", "Howard Ashman", "Tim Rice"]),
            ),
            TagEdit::new(TagField::MusicBrainzAlbumArtistId, texts(&[u1, u2, u3])),
        ];

        let inspected = tags::save::inspect_file(track_file(&path), false).unwrap();
        assert!(inspected.id3_lands_as_v23().unwrap(), "{case}");
        assert!(
            inspected
                .tags_kept(PicturesPlan::Untouched)
                .unwrap()
                .upgrade_notes
                .is_empty(),
            "{case}"
        );
        let kept = inspected
            .tags_kept_for_edits(PicturesPlan::Untouched, &edits)
            .unwrap();
        assert_eq!(kept.refusal, None, "{case}");
        assert_eq!(
            kept.upgrade_notes,
            vec![
                "This write saves tags with multiple values, which only ID3v2.4 can keep separate, \
                 so the file is saved as ID3v2.4."
                    .to_owned()
            ],
            "{case}"
        );

        let report = save_tags(&path, &edits).unwrap();
        assert_eq!(report.id3_version.as_deref(), Some("2.4"), "{case}");
        assert_eq!(id3_frames(&path).0, 4, "{case}");
        assert_eq!(
            id3_txxx_values(&path, "ALBUMARTISTS"),
            texts(&["Alan Menken", "Howard Ashman", "Tim Rice"]),
            "{case}"
        );
        assert_eq!(
            id3_txxx_values(&path, "MusicBrainz Album Artist Id"),
            texts(&[u1, u2, u3]),
            "{case}"
        );
        assert_eq!(
            id3_txxx_values(&path, "CUSTOM_KEEP"),
            texts(&["keep me"]),
            "{case}"
        );
        assert_eq!(id3_text_values(&path, "TCON"), texts(&["(24)"]), "{case}");
        let (read_tag, _) = tags::read_tags(track_file(&path)).unwrap();
        assert_eq!(read_tag.genre.as_deref(), Some("Soundtrack"), "{case}");
        assert_eq!(read_tag.album_artists.len(), 3, "{case}");
        assert_eq!(
            read_tag.musicbrainz_album_artist_ids,
            texts(&[u1, u2, u3]),
            "{case}"
        );
        assert_eq!(
            mp3_audio_tail(&std::fs::read(&path).unwrap()),
            audio,
            "{case}"
        );
    }

    // 2. Single values, slash-joined ISRC, and IPLS people credits stay v2.3.
    {
        let case = "single_values_isrc_and_people_stay_v23";
        let (_scratch, path) = v23_file(
            "tags-v23-single-isrc-people",
            &[
                ("TIT2", &latin1(&["Old Title"])),
                ("TPE1", &latin1(&["Solo Artist"])),
                ("TYER", &latin1(&["2020"])),
                ("TORY", &latin1(&["2018"])),
            ],
        );
        let audio = mp3_audio_tail(&std::fs::read(&path).unwrap()).to_vec();
        let edits = vec![
            TagEdit::new(TagField::Title, texts(&["New Title"])),
            TagEdit::new(TagField::Artist, texts(&["Solo Artist"])),
            TagEdit::new(TagField::AlbumArtist, texts(&["Solo Artist"])),
            TagEdit::new(TagField::Date, texts(&["2024-05-10"])),
            TagEdit::new(TagField::OriginalDate, texts(&["2019-03-08"])),
            TagEdit::new(TagField::Isrc, texts(&["GBABC2400001", "GBABC2400002"])),
            TagEdit::new(
                TagField::Producer,
                texts(&["Pia Producer", "Pete Producer"]),
            ),
            TagEdit::new(TagField::Engineer, texts(&["Ed Engineer", "Eva Engineer"])),
        ];

        let kept = tags::save::inspect_file(track_file(&path), false)
            .unwrap()
            .tags_kept_for_edits(PicturesPlan::Untouched, &edits)
            .unwrap();
        assert_eq!(kept.refusal, None, "{case}");
        assert!(
            kept.upgrade_notes.is_empty(),
            "{case}: {:?}",
            kept.upgrade_notes
        );

        let report = save_tags(&path, &edits).unwrap();
        assert_eq!(report.id3_version.as_deref(), Some("2.3"), "{case}");
        let bytes = std::fs::read(&path).unwrap();
        let byte_report = inspect_id3_bytes(&bytes).unwrap();
        assert_eq!(byte_report.version_major, 3, "{case}");
        for id in ["TYER", "TDAT", "TORY", "IPLS", "TSRC"] {
            assert!(
                byte_report.frame_ids.contains(&id.to_owned()),
                "{case}: {id}"
            );
        }
        assert_eq!(
            id3_text_values(&path, "TSRC"),
            texts(&["GBABC2400001/GBABC2400002"]),
            "{case}"
        );
        let fields = tags::read_fields(track_file(&path)).unwrap();
        for (field, want) in [
            (TagField::Isrc, texts(&["GBABC2400001", "GBABC2400002"])),
            (
                TagField::Producer,
                texts(&["Pia Producer", "Pete Producer"]),
            ),
            (TagField::Engineer, texts(&["Ed Engineer", "Eva Engineer"])),
        ] {
            assert_eq!(fields[&field], want, "{case}: {field:?}");
        }
        assert_eq!(mp3_audio_tail(&bytes), audio, "{case}");
    }

    // 3. Superseded multi-valued edits (field and native TXXX) stay v2.3.
    {
        let case = "superseded_multi_value_stays_v23";
        let (_scratch, path) = v23_file(
            "tags-v23-superseded",
            &[("TIT2", &latin1(&["Song"])), ("TYER", &latin1(&["2020"]))],
        );
        for (subcase, edits, txxx_key, want) in [
            (
                "field_supersede",
                vec![
                    TagEdit::new(TagField::AlbumArtists, texts(&["A", "B"])),
                    TagEdit::new(TagField::AlbumArtists, texts(&["A"])),
                ],
                "ALBUMARTISTS",
                "A",
            ),
            (
                "native_txxx_supersede",
                vec![
                    TagEdit::new(TagField::ArtistSort, texts(&["A, One", "B, Two"])),
                    TagEdit::native("id3:TXXX:ARTISTSORT", texts(&["Only, One"])),
                ],
                "ARTISTSORT",
                "Only, One",
            ),
        ] {
            let kept = tags::save::inspect_file(track_file(&path), false)
                .unwrap()
                .tags_kept_for_edits(PicturesPlan::Untouched, &edits)
                .unwrap();
            assert!(
                kept.upgrade_notes.is_empty(),
                "{case}/{subcase}: {:?}",
                kept.upgrade_notes
            );
            let report = save_tags(&path, &edits).unwrap();
            assert_eq!(
                report.id3_version.as_deref(),
                Some("2.3"),
                "{case}/{subcase}"
            );
            assert_eq!(
                id3_txxx_values(&path, txxx_key),
                texts(&[want]),
                "{case}/{subcase}"
            );
        }
    }

    // 4. Existing multi-valued TXXX in a v2.3 tag upgrades to v2.4 on any edit.
    {
        let case = "existing_multi_valued_txxx_upgrades_to_v24";
        let (_scratch, path) = v23_file(
            "tags-v23-existing-multi-txxx",
            &[
                ("TIT2", &latin1(&["Opener"])),
                ("TYER", &latin1(&["2022"])),
                ("TXXX", &latin1(&["ARTISTS", "Alpha", "Beta"])),
            ],
        );
        let audio = mp3_audio_tail(&std::fs::read(&path).unwrap()).to_vec();
        assert!(
            !tags::save::id3_lands_as_v23(track_file(&path)).unwrap(),
            "{case}"
        );
        let kept = tags::save::tags_kept(track_file(&path), PicturesPlan::Untouched).unwrap();
        assert_eq!(kept.refusal, None, "{case}");
        assert_eq!(
            kept.upgrade_notes,
            vec![
                "Its ID3v2.3 tag holds tags with multiple values, which only ID3v2.4 can keep \
                 separate, so it is saved as ID3v2.4."
                    .to_owned()
            ],
            "{case}"
        );
        let report = save_tags(&path, &[TagEdit::set_title("Renamed")]).unwrap();
        assert_eq!(report.id3_version.as_deref(), Some("2.4"), "{case}");
        assert_eq!(id3_frames(&path).0, 4, "{case}");
        assert_eq!(
            id3_txxx_values(&path, "ARTISTS"),
            texts(&["Alpha", "Beta"]),
            "{case}"
        );
        assert_eq!(id3_text_values(&path, "TDRC"), texts(&["2022"]), "{case}");
        assert_eq!(
            mp3_audio_tail(&std::fs::read(&path).unwrap()),
            audio,
            "{case}"
        );
    }

    // 5. Unmovable LINK allows single-valued v2.3 edits, refuses multi-valued upgrade untouched.
    {
        let case = "unmovable_link_refuses_upgrade";
        let (_scratch, path) = v23_file(
            "tags-v23-link-refusal",
            &[
                ("TIT2", &latin1(&["Initial"])),
                ("TYER", &latin1(&["2020"])),
                ("LINK", &link_payload),
            ],
        );
        let single = vec![TagEdit::set_title("Updated")];
        let kept_single = tags::save::inspect_file(track_file(&path), false)
            .unwrap()
            .tags_kept_for_edits(PicturesPlan::Untouched, &single)
            .unwrap();
        assert_eq!(kept_single.refusal, None, "{case} single");
        let report = save_tags(&path, &single).unwrap();
        assert_eq!(report.id3_version.as_deref(), Some("2.3"), "{case} single");

        let before = std::fs::read(&path).unwrap();
        let multi = vec![TagEdit::new(
            TagField::AlbumArtists,
            texts(&["Alan Menken", "Howard Ashman"]),
        )];
        let refusal_msg = tags::save::inspect_file(track_file(&path), false)
            .unwrap()
            .tags_kept_for_edits(PicturesPlan::Untouched, &multi)
            .unwrap()
            .refusal
            .expect("LINK refuses upgrade");
        assert!(refusal_msg.contains("LINK"), "{case}: {refusal_msg}");
        assert!(
            matches!(
                save_tags(&path, &multi),
                Err(TagsError::SaveRefused {
                    refusal: Refusal::SaveFailed { .. },
                    ..
                })
            ),
            "{case}: multi save"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{case}: unchanged");
    }

    // 6. Invalid multi-value on single field or empty multi-value fails as UnencodableItem before prepare.
    {
        let case = "invalid_multi_values_unencodable";
        let (_scratch, path) = v23_file(
            "tags-v23-invalid-before-prepare",
            &[
                ("TIT2", &latin1(&["Initial"])),
                ("TORY", &latin1(&["1992"])),
                ("LINK", &link_payload),
            ],
        );
        let before = std::fs::read(&path).unwrap();
        for (label, edit) in [
            (
                "original_date",
                TagEdit::new(TagField::OriginalDate, texts(&["1992", "1993"])),
            ),
            (
                "compilation",
                TagEdit::new(TagField::Compilation, texts(&["1", "0"])),
            ),
            (
                "replaygain_track_gain",
                TagEdit::new(
                    TagField::ReplayGainTrackGain,
                    texts(&["-6.50 dB", "-7.00 dB"]),
                ),
            ),
            (
                "album_artists_empty",
                TagEdit::new(TagField::AlbumArtists, vec!["A".to_owned(), String::new()]),
            ),
        ] {
            for (stage, res) in [
                (
                    "preflight",
                    tags::save::check_file_writable(
                        track_file(&path),
                        std::slice::from_ref(&edit),
                        None,
                    ),
                ),
                (
                    "save",
                    save_tags(&path, std::slice::from_ref(&edit)).map(|_| ()),
                ),
            ] {
                assert!(
                    matches!(
                        res,
                        Err(TagsError::SaveRefused {
                            refusal: Refusal::UnencodableItem { .. },
                            ..
                        })
                    ),
                    "{case}/{label}/{stage}: {res:?}"
                );
            }
            assert_eq!(std::fs::read(&path).unwrap(), before, "{case}/{label}");
        }
    }
}

/// Read-side ID3v2 recovery splits joined `ARTISTS`/`ALBUMARTISTS` only when
/// the same side's MusicBrainz artist IDs hold N > 1 distinct 36-char UUIDs
/// joined by the exact same delimiter (`/` or `;`), never splits `TPE1`/`TPE2`
/// or names containing `/` with mismatched counts, and leaves non-ID3v2 tags
/// untouched.
#[test]
fn id3v2_recovers_joined_artist_lists_only_when_mbids_align() {
    let u1 = "10000000-0000-4000-8000-0000000000a1";
    let u2 = "10000000-0000-4000-8000-0000000000b2";
    let u3 = "10000000-0000-4000-8000-0000000000c3";
    let u1_upper = u1.to_ascii_uppercase();
    assert_ne!(u1_upper, u1);
    let names_of = |credits: &[AudioArtistCredit]| -> Vec<String> {
        credits.iter().map(|c| c.name.clone()).collect()
    };

    // 1. Slash-joined 3 album artists (spaces around `/`, uppercase UUID) ->
    // 3 aligned credits, scalar MBID = first UUID, combined sort cleared.
    let (_d, path) = v23_file(
        "read-matrix-slash-album",
        &[
            ("TIT2", &latin1(&["Arabian Nights"])),
            ("TPE2", &latin1(&["Alan Menken, Howard Ashman & Tim Rice"])),
            (
                "TSO2",
                &latin1(&["Menken, Alan & Ashman, Howard & Rice, Tim"]),
            ),
            (
                "TXXX",
                &latin1(&["ALBUMARTISTS", "Alan Menken / Howard Ashman / Tim Rice"]),
            ),
            (
                "TXXX",
                &latin1(&[
                    "MusicBrainz Album Artist Id",
                    &format!("{u1_upper} / {u2} / {u3}"),
                ]),
            ),
        ],
    );
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert!(tag.album_artists_listed);
    assert_eq!(
        names_of(&tag.album_artists),
        texts(&["Alan Menken", "Howard Ashman", "Tim Rice"])
    );
    assert_eq!(
        tag.musicbrainz_album_artist_ids,
        vec![u1_upper.clone(), u2.to_owned(), u3.to_owned()]
    );
    assert_eq!(
        tag.musicbrainz_album_artist_id.as_deref(),
        Some(u1_upper.as_str())
    );
    assert!(tag.album_artists.iter().all(|c| c.sort_name.is_none()));

    // 2. Slash-joined 2 track artists -> 2 aligned credits + scalar MBID.
    let (_d, path) = v23_file(
        "read-matrix-slash-track",
        &[
            ("TIT2", &latin1(&["Song"])),
            ("TPE1", &latin1(&["LEA & Casper"])),
            ("TXXX", &latin1(&["ARTISTS", "LEA/Casper"])),
            (
                "TXXX",
                &latin1(&["MusicBrainz Artist Id", &format!("{u1}/{u2}")]),
            ),
        ],
    );
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert!(tag.artists_listed);
    assert_eq!(names_of(&tag.artists), texts(&["LEA", "Casper"]));
    assert_eq!(tag.musicbrainz_artist_ids, texts(&[u1, u2]));
    assert_eq!(tag.musicbrainz_artist_id.as_deref(), Some(u1));

    // 3. Semicolon-joined (Picard v2.3 style) -> 2 aligned track artists.
    let (_d, path) = v23_file(
        "read-matrix-semi",
        &[
            ("TIT2", &latin1(&["Song"])),
            ("TXXX", &latin1(&["ARTISTS", "Alpha; Beta"])),
            (
                "TXXX",
                &latin1(&["MusicBrainz Artist Id", &format!("{u1}; {u2}")]),
            ),
        ],
    );
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(names_of(&tag.artists), texts(&["Alpha", "Beta"]));
    assert_eq!(tag.musicbrainz_artist_ids, texts(&[u1, u2]));

    // 4. Semicolon-joined with slash inside one artist name -> keeps "AC/DC".
    let (_d, path) = v23_file(
        "read-matrix-semi-acdc",
        &[
            ("TIT2", &latin1(&["Song"])),
            ("TXXX", &latin1(&["ARTISTS", "AC/DC; Guest"])),
            (
                "TXXX",
                &latin1(&["MusicBrainz Artist Id", &format!("{u1}; {u2}")]),
            ),
        ],
    );
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(names_of(&tag.artists), texts(&["AC/DC", "Guest"]));
    assert_eq!(tag.musicbrainz_artist_ids, texts(&[u1, u2]));

    // 5 & 6. Single-artist names containing `/` ("AC/DC", "K/DA", "/v/") with 0
    // or 1 MBID -> never split.
    for (label, name, mbid) in [
        ("acdc-one", "AC/DC", Some(u1)),
        ("acdc-none", "AC/DC", None),
        ("kda-one", "K/DA", Some(u1)),
        ("v-one", "/v/", Some(u1)),
    ] {
        let mut frames: Vec<(&str, Vec<u8>)> = vec![
            ("TIT2", latin1(&["Song"])),
            ("TXXX", latin1(&["ARTISTS", name])),
        ];
        if let Some(id) = mbid {
            frames.push(("TXXX", latin1(&["MusicBrainz Artist Id", id])));
        }
        let refs: Vec<(&str, &[u8])> = frames.iter().map(|(id, p)| (*id, p.as_slice())).collect();
        let (_d, path) = v23_file(&format!("read-matrix-{label}"), &refs);
        let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
        assert_eq!(names_of(&tag.artists), vec![name.to_owned()], "{label}");
    }

    // 7. "AC/DC/Guest" + 2 UUIDs -> 3 segments != 2 UUIDs -> stays whole.
    let (_d, path) = v23_file(
        "read-matrix-acdc-mismatch",
        &[
            ("TIT2", &latin1(&["Song"])),
            ("TXXX", &latin1(&["ARTISTS", "AC/DC/Guest"])),
            (
                "TXXX",
                &latin1(&["MusicBrainz Artist Id", &format!("{u1}/{u2}")]),
            ),
        ],
    );
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(names_of(&tag.artists), texts(&["AC/DC/Guest"]));

    // 8. "A/B" in ARTISTS with no MBIDs -> stays whole.
    let (_d, path) = v23_file(
        "read-matrix-no-mbids",
        &[
            ("TIT2", &latin1(&["Song"])),
            ("TXXX", &latin1(&["ARTISTS", "A/B"])),
        ],
    );
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert_eq!(names_of(&tag.artists), texts(&["A/B"]));

    // 9. "A & B" in TPE1 (no ARTISTS) with "u1/u2" -> TPE1 never split, IDs
    // still cleanly split and scalar MBID gets u1.
    let (_d, path) = v23_file(
        "read-matrix-tpe1-only",
        &[
            ("TIT2", &latin1(&["Song"])),
            ("TPE1", &latin1(&["A & B"])),
            (
                "TXXX",
                &latin1(&["MusicBrainz Artist Id", &format!("{u1}/{u2}")]),
            ),
        ],
    );
    let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
    assert!(!tag.artists_listed);
    assert_eq!(names_of(&tag.artists), texts(&["A & B"]));
    assert_eq!(tag.musicbrainz_artist_ids, texts(&[u1, u2]));
    assert_eq!(tag.musicbrainz_artist_id.as_deref(), Some(u1));

    // 10. ID3v2.4 with NUL-separated [u1, u2] and single ARTISTS = "AC/DC" ->
    // `raw.len() == 2 != 1`, so `sep == None` and "AC/DC" stays whole.
    let audio = mp3_audio_tail(&std::fs::read(fixture("management_full.mp3")).unwrap()).to_vec();
    let mut v24_bytes = id3v24_raw(&[
        ("TIT2", &latin1(&["Song"])),
        ("TXXX", &latin1(&["ARTISTS", "AC/DC"])),
        ("TXXX", &latin1(&["MusicBrainz Artist Id", u1, u2])),
    ]);
    v24_bytes.extend_from_slice(&audio);
    let dir = ScratchDir::new("read-matrix-v24-nul");
    let v24_path = dir.join("v24.mp3");
    std::fs::write(&v24_path, &v24_bytes).unwrap();
    let (tag, _) = tags::read_tags(track_file(&v24_path)).unwrap();
    assert_eq!(names_of(&tag.artists), texts(&["AC/DC"]));
    assert_eq!(tag.musicbrainz_artist_ids, texts(&[u1, u2]));

    // 11. Duplicate UUID "u1/u1" and mixed-case "U1/u1" with "A/B" -> unsplit.
    for (label, ids) in [
        ("dup-exact", format!("{u1}/{u1}")),
        ("dup-case", format!("{u1_upper}/{u1}")),
    ] {
        let (_d, path) = v23_file(
            &format!("read-matrix-{label}"),
            &[
                ("TIT2", &latin1(&["Song"])),
                ("TXXX", &latin1(&["ARTISTS", "A/B"])),
                ("TXXX", &latin1(&["MusicBrainz Artist Id", &ids])),
            ],
        );
        let (tag, _) = tags::read_tags(track_file(&path)).unwrap();
        assert_eq!(names_of(&tag.artists), texts(&["A/B"]), "{label}");
    }

    // 12a. FLAC with "A/B" + "u1/u2" -> untouched (ID3v2 only).
    let (_d, flac_path) = temp_copy("management_full.flac", "read-matrix-flac-slash");
    save_tags(
        &flac_path,
        &[
            TagEdit::new(TagField::Artists, texts(&["A/B"])),
            TagEdit::new(
                TagField::MusicBrainzArtistId,
                texts(&[&format!("{u1}/{u2}")]),
            ),
        ],
    )
    .unwrap();
    let (flac_tag, _) = tags::read_tags(track_file(&flac_path)).unwrap();
    assert_eq!(names_of(&flac_tag.artists), texts(&["A/B"]));
    assert_eq!(flac_tag.musicbrainz_artist_ids, vec![format!("{u1}/{u2}")]);

    // 12b. WAV with ID3v2 chunk recovers cleanly; RIFF-INFO-only WAV is untouched.
    let wav_dir = ScratchDir::new("read-matrix-wav");
    let riff_only_path = wav_dir.join("riff_only.wav");
    let mut riff_bytes = std::fs::read(fixture("management_full_riff.wav")).unwrap();
    let needle = b"Alpha feat. Beta";
    let replacement = b"Alan/Howard/Rice";
    let pos = riff_bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("RIFF IART found");
    riff_bytes[pos..pos + needle.len()].copy_from_slice(replacement);
    std::fs::write(&riff_only_path, &riff_bytes).unwrap();
    let (riff_tag, _) = tags::read_tags(track_file(&riff_only_path)).unwrap();
    assert_eq!(riff_tag.artist, "Alan/Howard/Rice");
    assert_eq!(names_of(&riff_tag.artists), texts(&["Alan/Howard/Rice"]));

    let id3_wav_path = wav_dir.join("id3.wav");
    let mut wav_with_id3 = std::fs::read(fixture("management_full_riff.wav")).unwrap();
    let id3_chunk = id3v23_raw(&[
        ("TIT2", &latin1(&["WAV Song"])),
        ("TXXX", &latin1(&["ARTISTS", "Alan Menken/Howard Ashman"])),
        (
            "TXXX",
            &latin1(&["MusicBrainz Artist Id", &format!("{u1}/{u2}")]),
        ),
    ]);
    if !wav_with_id3.len().is_multiple_of(2) {
        wav_with_id3.push(0);
    }
    wav_with_id3.extend_from_slice(b"id3 ");
    wav_with_id3.extend_from_slice(&(id3_chunk.len() as u32).to_le_bytes());
    wav_with_id3.extend_from_slice(&id3_chunk);
    if !id3_chunk.len().is_multiple_of(2) {
        wav_with_id3.push(0);
    }
    let riff_size = (wav_with_id3.len() - 8) as u32;
    wav_with_id3[4..8].copy_from_slice(&riff_size.to_le_bytes());
    std::fs::write(&id3_wav_path, &wav_with_id3).unwrap();
    let (wav_id3_tag, _) = tags::read_tags(track_file(&id3_wav_path)).unwrap();
    assert!(wav_id3_tag.artists_listed);
    assert_eq!(
        names_of(&wav_id3_tag.artists),
        texts(&["Alan Menken", "Howard Ashman"])
    );
    assert_eq!(wav_id3_tag.musicbrainz_artist_ids, texts(&[u1, u2]));
    assert_eq!(wav_id3_tag.musicbrainz_artist_id.as_deref(), Some(u1));
}

#[test]
fn mp3_leading_tags_over_max_raw_header_bytes_refused_before_reading() {
    use std::io::Write as _;

    let scratch = ScratchDir::new("tags-mp3-raw-limit");
    let cap = tags::save::raw_header::MAX_RAW_HEADER_BYTES;
    let big = id3_syncsafe(cap);
    let second = [
        b"ID3\x04\x00\x80\x00\x00\x00\x0a".as_slice(),
        &[0u8; 10],
        b"ID3\x04\x00\x00",
        &big,
    ]
    .concat();
    let first = [b"ID3\x04\x00\x80".as_slice(), &big].concat();
    for (name, head) in [
        ("second_over_limit.mp3", second),
        ("first_over_limit.mp3", first),
    ] {
        let path = scratch.join(name);
        let mut file = std::fs::File::create(&path).unwrap();
        file.set_len(cap as u64 + 4096).unwrap();
        file.write_all(&head).unwrap();
        let err = tags::save::inspect_file(track_file(&path), true)
            .unwrap()
            .field_document()
            .unwrap_err();
        assert!(err.to_string().contains("exceeds"), "{name}: {err}");
    }
}

/// Covers mixed ID3v2.3 conflicting reads, pure ID3v2.4 conflicting legacy
/// frame resolution, untouched MP4 `covr` preservation when dropped by lofty,
/// and MP4 empty-`data` vs truly dataless `----` freeform handling.
#[test]
fn mixed_id3v23_and_v24_legacy_and_mp4_covr_empty_freeform() {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::AudioFile as _;
    use lofty::mp4::{Atom, AtomData, AtomIdent, DataType, Mp4File};
    use lofty::tag::TagExt as _;

    let txxx = |desc: &str, val: &str| {
        let mut payload = vec![3u8]; // UTF-8
        payload.extend_from_slice(desc.as_bytes());
        payload.push(0);
        payload.extend_from_slice(val.as_bytes());
        payload
    };

    // 1. Mixed ID3v2.3 with `TDRC="2020"` + conflicting duplicate `TYER`:
    //    `read_document` must succeed BEFORE saving, `read_tag_only` must still
    //    surface `TDRC` via `mixed_v23_date` fallback when `TYER` is conflicting
    //    and non-numeric, while an unrelated Title edit still refuses and an
    //    explicit Date edit succeeds cleanly.
    let (_d1, mixed_v23) = raw_id3_mp3(
        "mixed-v23-read-before-save",
        3,
        &[
            ("TIT2", latin1(&["Old Title"])),
            ("TYER", latin1(&["2020"])),
            ("TYER", latin1(&["2021"])),
            ("TDRC", latin1(&["2020"])),
        ],
    );
    let doc = tags::read_document(track_file(&mixed_v23))
        .expect("mixed ID3v2.3 with conflicting TYER must remain readable before save");
    assert_eq!(
        doc.values.get(&TagField::Date),
        Some(&vec!["2020".to_owned()])
    );
    // Scanner/tag-reader path (`mixed_v23_date` fallback when lofty yields no
    // RecordingDate on a mixed ID3v2.3 tag with conflicting `TYER` frames).
    let (_d1b, mixed_v23_scan_date) = raw_id3_mp3(
        "mixed-v23-scan-date-conflicting-tyer",
        3,
        &[
            ("TIT2", latin1(&["Mixed Date Read"])),
            ("TYER", latin1(&["bad1"])),
            ("TYER", latin1(&["bad2"])),
            ("TDRC", latin1(&["2020"])),
        ],
    );
    let scanned_tag =
        tags::read::read_tag_only(track_file(&mixed_v23_scan_date), tags::AudioFormat::Mp3)
            .expect("read_tag_only on mixed ID3v2.3 with conflicting TYER succeeds");
    assert_eq!(
        scanned_tag.year,
        Some(2020),
        "mixed_v23_date fallback must still recover TDRC when conflicting TYER breaks upgrade"
    );
    let title_only = [TagEdit::set_title("Unrelated")];
    assert!(matches!(
        tags::save::check_file_writable(track_file(&mixed_v23), &title_only, None),
        Err(TagsError::SaveRefused { .. })
    ));
    let edit_date = [
        TagEdit::set_title("Updated"),
        TagEdit::new(TagField::Date, vec!["2022".to_owned()]),
    ];
    tags::save::check_file_writable(track_file(&mixed_v23), &edit_date, None)
        .expect("date edit passes preflight on mixed v2.3");
    save_tags(&mixed_v23, &edit_date).expect("date edit saves cleanly on mixed v2.3");
    let after = tags::read_document(track_file(&mixed_v23)).unwrap();
    assert_eq!(
        after.values.get(&TagField::Date),
        Some(&vec!["2022".to_owned()])
    );
    assert!(
        !id3_frames(&mixed_v23).1.iter().any(|(id, _)| id == "TYER"),
        "conflicting TYER frames must be removed after upgrade"
    );

    // 2. Pure ID3v2.4 with conflicting legacy frames (`TYER`, `TORY`,
    //    `TXXX:ARTISTSORT`, `TXXX:DISCSUBTITLE`): unrelated Title edit and
    //    native `id3:TDRC` edit must refuse; field edits (including matching
    //    existing v2.4 value!) must clear the conflicting legacy frames cleanly.
    let (_d2, v24_legacy_date) = raw_id3_mp3(
        "v24-conflicting-tyer",
        4,
        &[
            ("TIT2", latin1(&["Legacy Date"])),
            ("TDRC", latin1(&["2020"])),
            ("TYER", latin1(&["2019"])),
            ("TYER", latin1(&["2021"])),
        ],
    );
    assert!(matches!(
        tags::save::check_file_writable(track_file(&v24_legacy_date), &title_only, None),
        Err(TagsError::SaveRefused { .. })
    ));
    assert!(matches!(
        tags::save::check_file_writable(
            track_file(&v24_legacy_date),
            &[TagEdit::native("id3:TDRC", vec!["2020".to_owned()])],
            None
        ),
        Err(TagsError::SaveRefused { .. })
    ));
    let same_date_edit = [TagEdit::new(TagField::Date, vec!["2020".to_owned()])];
    tags::save::check_file_writable(track_file(&v24_legacy_date), &same_date_edit, None)
        .expect("Date field edit must cover conflicting legacy TYER on v2.4");
    save_tags(&v24_legacy_date, &same_date_edit)
        .expect("Date field edit matching TDRC must still clear conflicting TYER");
    assert!(
        !id3_frames(&v24_legacy_date)
            .1
            .iter()
            .any(|(id, _)| id == "TYER"),
        "conflicting legacy TYER must be removed"
    );

    let (_d2b, v24_legacy_others) = raw_id3_mp3(
        "v24-conflicting-legacy-aliases",
        4,
        &[
            ("TIT2", latin1(&["Legacy Aliases"])),
            ("TSOP", latin1(&["Beatles, The"])),
            ("TXXX", txxx("ARTISTSORT", "Beatles")),
            ("TXXX", txxx("artistsort", "The Beatles")),
            ("TDOR", latin1(&["1969"])),
            ("TORY", latin1(&["1968"])),
            ("TORY", latin1(&["1970"])),
            ("TSST", latin1(&["Disc A"])),
            ("TXXX", txxx("DISCSUBTITLE", "Sub 1")),
            ("TXXX", txxx("discsubtitle", "Sub 2")),
        ],
    );
    let alias_edits = [
        TagEdit::new(TagField::ArtistSort, vec!["Beatles, The".to_owned()]),
        TagEdit::new(TagField::OriginalDate, vec!["1969".to_owned()]),
        TagEdit::new(TagField::DiscSubtitle, vec!["Disc A".to_owned()]),
    ];
    tags::save::check_file_writable(track_file(&v24_legacy_others), &alias_edits, None)
        .expect("field edits must cover conflicting v2.4 legacy aliases");
    save_tags(&v24_legacy_others, &alias_edits)
        .expect("field edits must remove conflicting v2.4 legacy aliases cleanly");

    // 3. MP4 `covr` genuinely dropped by lofty (DataType::Other(28) with 4-byte
    //    payload, which lofty's `handle_covr` discards and `mp4_data_item` would
    //    classify as an integer without its `covr` guard) must be preserved
    //    byte-for-byte when `pictures` is None, and replaced when `pictures` is Some.
    let (_d3, m4a_covr) = temp_copy("management_full.m4a", "mp4-dropped-covr");
    let weird_covr = vec![0xDE, 0xAD, 0xBE, 0xEF];
    {
        let mut file = Mp4File::read_from(
            &mut std::fs::File::open(&m4a_covr).unwrap(),
            ParseOptions::new(),
        )
        .unwrap();
        let mut ilst = file.ilst_mut().unwrap().clone();
        ilst.remove_pictures();
        ilst.insert(Atom::new(
            AtomIdent::Fourcc(*b"covr"),
            AtomData::Unknown {
                code: DataType::Other(28),
                data: weird_covr.clone(),
            },
        ));
        ilst.save_to_path(&m4a_covr, WriteOptions::new()).unwrap();
    }
    assert!(
        tags::read_document(track_file(&m4a_covr))
            .expect("read dropped-covr m4a")
            .pictures
            .is_empty(),
        "precondition: lofty must drop DataType::Other(28) covr on read"
    );
    save_tags(&m4a_covr, &[TagEdit::set_title("Kept Dropped Covr")])
        .expect("text-only MP4 edit must preserve dropped covr atom");
    let kept_covr: Vec<(u32, Vec<u8>)> = mp4_atoms(&m4a_covr)
        .into_iter()
        .filter(|atom| &atom.kind == b"covr")
        .flat_map(|atom| atom.types.into_iter().zip(atom.data))
        .collect();
    assert_eq!(kept_covr, vec![(28, weird_covr)]);
    tags::save::save_in_place_with_bytes(&m4a_covr, &[], Some(&[]), None)
        .expect("explicit picture clear replaces dropped covr");
    assert!(
        !mp4_atoms(&m4a_covr)
            .iter()
            .any(|atom| &atom.kind == b"covr"),
        "explicit pictures edit must remove dropped covr"
    );

    // 3b. Partial `covr` drop: M4A carrying a valid PNG plus an empty 0-byte
    //     `data` sub-box inside `covr` (which lofty drops on read so native_covr == 1
    //     != total_covr == 2) preserves BOTH sub-boxes on a text-only edit.
    let (_d3b, m4a_partial_covr) = temp_copy("management_full.m4a", "mp4-partial-covr");
    let png_bytes = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D,
    ];
    {
        let mut file = Mp4File::read_from(
            &mut std::fs::File::open(&m4a_partial_covr).unwrap(),
            ParseOptions::new(),
        )
        .unwrap();
        let mut ilst = file.ilst_mut().unwrap().clone();
        ilst.remove_pictures();
        ilst.insert(
            Atom::from_collection(
                AtomIdent::Fourcc(*b"covr"),
                vec![
                    AtomData::Unknown {
                        code: DataType::Png,
                        data: png_bytes.clone(),
                    },
                    AtomData::Unknown {
                        code: DataType::Png,
                        data: Vec::new(),
                    },
                ],
            )
            .unwrap(),
        );
        ilst.save_to_path(&m4a_partial_covr, WriteOptions::new())
            .unwrap();
    }
    assert_eq!(
        tags::read_document(track_file(&m4a_partial_covr))
            .expect("read partial-covr m4a")
            .pictures
            .len(),
        1,
        "precondition: lofty must keep only the non-empty PNG and drop the empty covr data sub-box"
    );
    save_tags(
        &m4a_partial_covr,
        &[TagEdit::set_title("Kept Partial Covr")],
    )
    .expect("text-only MP4 edit must preserve partially dropped covr");
    let kept_partial: Vec<(u32, Vec<u8>)> = mp4_atoms(&m4a_partial_covr)
        .into_iter()
        .filter(|atom| &atom.kind == b"covr")
        .flat_map(|atom| atom.types.into_iter().zip(atom.data))
        .collect();
    assert_eq!(kept_partial, vec![(14, png_bytes), (14, Vec::new())]);

    // 4a. MP4 `----` with 16-byte empty `data` sub-box (`type=0, data=[]`) is preserved byte-for-byte.
    let (_d4a, m4a_empty_data) = temp_copy("management_full.m4a", "mp4-empty-data-freeform");
    {
        let mut file = Mp4File::read_from(
            &mut std::fs::File::open(&m4a_empty_data).unwrap(),
            ParseOptions::new(),
        )
        .unwrap();
        let mut ilst = file.ilst_mut().unwrap().clone();
        ilst.insert(Atom::new(
            AtomIdent::Freeform {
                mean: "com.apple.iTunes".into(),
                name: "EMPTY_DATA".into(),
            },
            AtomData::Unknown {
                code: DataType::Reserved,
                data: Vec::new(),
            },
        ));
        ilst.save_to_path(&m4a_empty_data, WriteOptions::new())
            .unwrap();
    }
    save_tags(&m4a_empty_data, &[TagEdit::set_title("Kept Empty Data")])
        .expect("empty-data MP4 freeform must be preserved byte-for-byte");
    let kept_empty: Vec<(u32, Vec<u8>)> = mp4_atoms(&m4a_empty_data)
        .into_iter()
        .filter(|atom| &atom.kind == b"----" && atom.name.as_deref() == Some("EMPTY_DATA"))
        .flat_map(|atom| atom.types.into_iter().zip(atom.data))
        .collect();
    assert_eq!(kept_empty, vec![(0, Vec::new())]);

    // 4b. Truly dataless `----` atom (zero `data` sub-boxes: `mean` + `name` only):
    //     construct by taking a `----` atom with a 16-byte empty `data` sub-box and
    //     shrinking `----` and `ilst` by 16 bytes, placing a 16-byte `free` box right
    //     after `ilst` inside `meta` so `moov` size and `stco` offsets stay identical.
    let (_d4b, m4a_dataless) = temp_copy("management_full.m4a", "mp4-dataless-freeform");
    {
        let mut file = Mp4File::read_from(
            &mut std::fs::File::open(&m4a_dataless).unwrap(),
            ParseOptions::new(),
        )
        .unwrap();
        let mut ilst = file.ilst_mut().unwrap().clone();
        ilst.remove(&AtomIdent::Freeform {
            mean: "com.apple.iTunes".into(),
            name: "ARTISTS".into(),
        })
        .for_each(drop);
        ilst.insert(Atom::new(
            AtomIdent::Freeform {
                mean: "com.apple.iTunes".into(),
                name: "ARTISTS".into(),
            },
            AtomData::Unknown {
                code: DataType::Reserved,
                data: Vec::new(),
            },
        ));
        ilst.save_to_path(&m4a_dataless, WriteOptions::new())
            .unwrap();

        let mut bytes = std::fs::read(&m4a_dataless).unwrap();
        let find = |buf: &[u8], start: usize, end: usize, kind: &[u8; 4]| {
            mp4_boxes(buf, start, end)
                .into_iter()
                .find(|(held, _, _)| held == kind)
                .map(|(_, content, end)| (content - 8, content, end))
                .unwrap()
        };
        let (_, moov_c, moov_e) = find(&bytes, 0, bytes.len(), b"moov");
        let (_, udta_c, udta_e) = find(&bytes, moov_c, moov_e, b"udta");
        let (_, meta_c, meta_e) = find(&bytes, udta_c, udta_e, b"meta");
        let (ilst_s, ilst_c, ilst_e) = find(&bytes, meta_c + 4, meta_e, b"ilst");
        let target = mp4_boxes(&bytes, ilst_c, ilst_e)
            .into_iter()
            .find(|(kind, content, end)| {
                kind == b"----"
                    && mp4_boxes(&bytes, *content, *end)
                        .iter()
                        .any(|(ck, cc, ce)| ck == b"name" && &bytes[*cc + 4..*ce] == b"ARTISTS")
            })
            .expect("inserted ARTISTS freeform");
        let (ff_s, ff_c, ff_e) = (target.1 - 8, target.1, target.2);
        let (_, data_c, data_e) = find(&bytes, ff_c, ff_e, b"data");
        let data_s = data_c - 8;
        let removed_len = data_e - data_s;
        assert_eq!(removed_len, 16);
        assert_eq!(data_e, ff_e, "data box at end of freeform");
        // Shift trailing ilst bytes (after data_e up to ilst_e) left by 16 bytes.
        bytes.copy_within(data_e..ilst_e, data_s);
        // Write a 16-byte `free` box at the freed tail right after the shrunken ilst.
        let free_at = ilst_e - removed_len;
        bytes[free_at..free_at + 4].copy_from_slice(&(removed_len as u32).to_be_bytes());
        bytes[free_at + 4..free_at + 8].copy_from_slice(b"free");
        bytes[free_at + 8..ilst_e].fill(0);
        // Shrink freeform and ilst sizes by 16.
        let new_ff_len = ((ff_e - ff_s) - removed_len) as u32;
        bytes[ff_s..ff_s + 4].copy_from_slice(&new_ff_len.to_be_bytes());
        let new_ilst_len = ((ilst_e - ilst_s) - removed_len) as u32;
        bytes[ilst_s..ilst_s + 4].copy_from_slice(&new_ilst_len.to_be_bytes());
        std::fs::write(&m4a_dataless, &bytes).unwrap();
    }
    let dl_doc = tags::read_document(track_file(&m4a_dataless)).expect("read dataless m4a");
    assert!(
        !dl_doc.values.contains_key(&TagField::Artists),
        "dataless ARTISTS freeform must read as absent, not empty string: {:?}",
        dl_doc.values.get(&TagField::Artists)
    );
    let preflight_err = tags::save::check_file_writable(
        track_file(&m4a_dataless),
        &[TagEdit::set_title("Blocked Dataless")],
        None,
    )
    .expect_err("unrelated edit on dataless freeform must refuse at check_file_writable");
    assert!(
        matches!(preflight_err, TagsError::SaveRefused { .. }),
        "{preflight_err:?}"
    );
    let save_err = save_tags(&m4a_dataless, &[TagEdit::set_title("Blocked Dataless")])
        .expect_err("unrelated edit on dataless freeform must refuse on save");
    assert!(
        matches!(save_err, TagsError::SaveRefused { .. }),
        "{save_err:?}"
    );
    let replace_artists = [TagEdit::new(
        TagField::Artists,
        vec!["Radiohead".to_owned()],
    )];
    tags::save::check_file_writable(track_file(&m4a_dataless), &replace_artists, None)
        .expect("explicit edit targeting dataless freeform passes preflight");
    save_tags(&m4a_dataless, &replace_artists)
        .expect("explicit edit targeting dataless freeform succeeds");
    assert_eq!(
        mp4_freeform(&m4a_dataless, "ARTISTS"),
        vec!["Radiohead".to_owned()]
    );
}
