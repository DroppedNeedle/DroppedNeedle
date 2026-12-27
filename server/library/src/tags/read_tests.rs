use super::{
    FileType, Probe, ape_tag_from_items, audio_tag_from_values, id3v23_tag_bytes, is_read_failure,
};
use lofty::tag::{ItemKey, TagType};

/// A file whose reads fail with EIO after `limit` bytes, as on a mount
/// whose backend went down while stat and open still answer.
struct FailsAfter {
    inner: std::io::Cursor<&'static [u8]>,
    limit: u64,
}

impl std::io::Read for FailsAfter {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.limit.saturating_sub(self.inner.position());
        if left == 0 {
            return Err(std::io::Error::from_raw_os_error(libc::EIO));
        }
        let room = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        self.inner.read(&mut buf[..room])
    }
}

impl std::io::Seek for FailsAfter {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

/// An I/O failure partway through a file is a failed read in every
/// container, however deep lofty nests it, never a damaged file: the
/// sweeps clear rows on a damaged file and keep them on a failed read.
#[test]
fn an_io_error_inside_a_tag_is_a_read_failure() {
    // Each failure lands inside the tag. Above it lofty and ogg_pager drop
    // a failed read while walking atoms and page headers, which
    // `read_through` catches when the file then does not parse.
    let files: [(FileType, &'static [u8], &[u8], u64); 3] = [
        (
            FileType::Mp4,
            include_bytes!("../../../tests/fixtures/library/management_full.m4a"),
            b"ilst",
            8,
        ),
        (
            FileType::Opus,
            include_bytes!("../../../tests/fixtures/library/management_full.opus"),
            b"OpusTags",
            8,
        ),
        (
            FileType::Mpeg,
            include_bytes!("../../../tests/fixtures/library/management_full.mp3"),
            b"ID3",
            64,
        ),
    ];
    for (file_type, bytes, marker, past) in files {
        let start = bytes
            .windows(marker.len())
            .position(|name| name == marker)
            .expect("the fixture has its tag");
        let reader = FailsAfter {
            inner: std::io::Cursor::new(bytes),
            limit: start as u64 + past,
        };
        let error = Probe::with_file_type(reader, file_type)
            .read()
            .err()
            .unwrap_or_else(|| panic!("{file_type:?} read past the failure"));
        assert!(is_read_failure(&error), "{file_type:?}: {error}");
    }
}

/// A failed read of the header of `udta`, which holds an M4A's tags,
/// ends lofty's `moov` walk without an error and the file parses with
/// no tag. That read is not believed: the file is read to its end and
/// the failure surfaces.
#[test]
fn an_m4a_that_lost_its_tag_header_is_a_failed_read() {
    let bytes: &'static [u8] =
        include_bytes!("../../../tests/fixtures/library/management_full.m4a");
    let udta = bytes
        .windows(4)
        .position(|name| name == b"udta")
        .expect("the fixture has its udta");
    let mut reader = FailsAfter {
        inner: std::io::Cursor::new(bytes),
        limit: udta as u64 - 2,
    };
    let tagged = Probe::with_file_type(&mut reader, FileType::Mp4)
        .read()
        .expect("lofty drops the failed header read");
    assert!(lofty::file::TaggedFileExt::tags(&tagged).is_empty());
    let error =
        super::confirm_untagged_mp4(&tagged, &mut reader).expect_err("the failure surfaces");
    assert_eq!(error.raw_os_error(), Some(libc::EIO));
}

/// The tag `pairs` make for a `tag_type` file.
fn tag_of(tag_type: TagType, pairs: &'static [(ItemKey, &'static str)]) -> super::AudioTag {
    audio_tag_from_values(tag_type, |key| {
        pairs
            .iter()
            .filter(|(item, _)| *item == key)
            .map(|(_, value)| (*value).to_owned())
            .collect()
    })
}

/// A track total is kept as an edition hint, read from its own key or
/// from the "n/m" pair, and never from a track number alone. A file's
/// tag revision hashes its tag's `Debug` text with the edition hints
/// empty: reading the track total must not change that text, or every
/// unchanged file would read as changed on the next scan.
#[test]
fn edition_tags_read_and_keep_their_text() {
    let vorbis = tag_of(
        TagType::VorbisComments,
        &[(ItemKey::TrackNumber, "3"), (ItemKey::TrackTotal, "12")],
    );
    assert_eq!(vorbis.edition.total_tracks, Some(12));
    let none = tag_of(TagType::VorbisComments, &[(ItemKey::TrackNumber, "3")]);
    assert_eq!(none.edition.total_tracks, None);
    let zero = tag_of(TagType::VorbisComments, &[(ItemKey::TrackTotal, "0")]);
    assert_eq!(zero.edition.total_tracks, None);

    let ape = |value: &str| ape_tag_from_items(&[("Track".to_owned(), vec![value.to_owned()])]);
    assert_eq!(ape("3/12").edition.total_tracks, Some(12));
    assert_eq!(ape("3/12").track_number, 3);
    assert_eq!(ape("3").edition.total_tracks, None);
    assert_eq!(ape("3").track_number, 3);

    let empty = format!("{:?}", super::EditionTags::default());
    assert_eq!(
        empty,
        "EditionTags { media: None, barcode: None, catalog_number: None, \
         release_country: None, total_discs: None }"
    );
}

/// Serves an ID3v2.3 header whose tag size is one byte over 16 MiB,
/// then zeros, counting every byte it hands out.
struct Oversized {
    served: usize,
}

impl std::io::Read for Oversized {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        const HEADER: &[u8] = b"ID3\x03\x00\x00\x08\x00\x00\x01";
        for byte in buf.iter_mut() {
            *byte = HEADER.get(self.served).copied().unwrap_or(0);
            self.served += 1;
        }
        Ok(buf.len())
    }
}

/// A tag declared larger than the cap gives no date, and its body is
/// never read, so a hostile file cannot make a scan allocate it.
#[test]
fn oversized_id3v23_tag_is_not_read() {
    let mut reader = Oversized { served: 0 };
    assert!(id3v23_tag_bytes(&mut reader).unwrap().is_none());
    assert_eq!(reader.served, 10);
}

#[test]
fn flag_compilation_parses_truthy_variants_case_insensitively() {
    for truthy in ["1", " 1 ", "true", "TRUE", "True", "yes", " YES "] {
        let tag = audio_tag_from_values(TagType::VorbisComments, |key| {
            if key == ItemKey::FlagCompilation {
                vec![truthy.to_owned()]
            } else {
                Vec::new()
            }
        });
        assert!(tag.compilation, "{truthy:?}");
    }
    for falsy in ["0", "false", "no", ""] {
        let tag = audio_tag_from_values(TagType::VorbisComments, |key| {
            if key == ItemKey::FlagCompilation {
                vec![falsy.to_owned()]
            } else {
                Vec::new()
            }
        });
        assert!(!tag.compilation, "{falsy:?}");
    }
    let untagged_disc = tag_of(TagType::VorbisComments, &[(ItemKey::TrackTitle, "Song")]);
    assert_eq!(untagged_disc.disc_number, 1);
    assert!(!untagged_disc.disc_number_tagged);
    let tagged_disc = tag_of(TagType::VorbisComments, &[(ItemKey::DiscNumber, "1/2")]);
    assert_eq!(tagged_disc.disc_number, 1);
    assert!(tagged_disc.disc_number_tagged);
}
