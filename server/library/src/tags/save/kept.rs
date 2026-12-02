//! What a save keeps of a file's tag: whether it can keep the tag whole
//! at all, and the items it leaves as they are because undo could not
//! put them back exactly.

use crate::tags::{TagsError, TrackFile};

/// Why a save leaves a tag item as it is: a scrub does not remove it,
/// and no edit may replace it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LeftAlone {
    /// An MP4 item holding a value that is not text.
    NotText,
    /// An MP4 item holding an empty value.
    Empty,
    /// Two MP4 atoms of one code.
    HeldTwice,
    /// An ID3 frame over 1 MB, more than a tag document copies.
    OverSizeLimit,
}

/// What any tag write can keep of a file's tag.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagsKept {
    /// Why no tag write can keep the tag whole, in plain words. A save
    /// would refuse the file; the preview says so first.
    pub refusal: Option<String>,
    /// Items every write leaves as they are, by their native key
    /// (`mp4:cnID`, `mp4:----:iTunSMPB`, `id3:GEOB`), one per frame.
    pub left_alone: Vec<(String, LeftAlone)>,
    /// What a write does to the file's ID3 version, when it changes it.
    pub upgrade_notes: Vec<String>,
}

/// What a planned write does to the file's embedded pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PicturesPlan {
    /// They stay as they are.
    Untouched,
    /// They are replaced as a set.
    Written,
}

impl TagsKept {
    pub(super) fn refused(reason: String) -> Self {
        Self {
            refusal: Some(reason),
            left_alone: Vec::new(),
            upgrade_notes: Vec::new(),
        }
    }
}

/// What a tag write that does `pictures` can keep of this file's tag.
/// Read-only containers report nothing, as untagged files do unless a
/// picture write would lose one of their pictures.
pub fn tags_kept(at: TrackFile<'_>, pictures: PicturesPlan) -> Result<TagsKept, TagsError> {
    super::inspect::inspect_file(at, false)?.tags_kept(pictures)
}
