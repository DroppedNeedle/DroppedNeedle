//! The tag revision and the names, numbers and credits resolved from a
//! file's tags, path and placeholders.

use super::*;

/// A file's tag revision: a digest of its tag values, each under its name
/// in a fixed order. Pending contributions, previews and edition decisions
/// compare it to see a tag change. An absent value (no text, zero, an
/// empty list, an unset flag) adds nothing, so a field added here later
/// moves only the revisions of files that carry it. Edition hints are kept
/// beside the row and left out, so reading them is never a tag change.
pub(super) fn tag_revision(tag: &AudioTag) -> String {
    let AudioTag {
        title,
        artist,
        album,
        track_number,
        album_artist,
        disc_number,
        disc_number_tagged: _,
        year,
        genre,
        musicbrainz_release_group_id,
        musicbrainz_release_id,
        musicbrainz_recording_id,
        musicbrainz_release_track_id,
        musicbrainz_artist_id,
        musicbrainz_album_artist_id,
        acoustid_id,
        compilation,
        release_type,
        title_sort,
        artist_sort,
        album_sort,
        album_artist_sort,
        disc_subtitle,
        original_release_date,
        replaygain_track_gain,
        replaygain_album_gain,
        replaygain_track_peak,
        replaygain_album_peak,
        genres,
        artists,
        album_artists,
        musicbrainz_artist_ids,
        musicbrainz_album_artist_ids,
        artists_listed,
        album_artists_listed,
        edition: _,
    } = tag;
    let mut fields = TagFields::default();
    fields.text("title", title);
    fields.text("artist", artist);
    fields.text("album", album);
    fields.number("track_number", *track_number);
    fields.optional("album_artist", album_artist);
    fields.number("disc_number", *disc_number);
    if let Some(year) = year {
        fields.put("year", &year.to_le_bytes());
    }
    fields.optional("genre", genre);
    fields.optional("musicbrainz_release_group_id", musicbrainz_release_group_id);
    fields.optional("musicbrainz_release_id", musicbrainz_release_id);
    fields.optional("musicbrainz_recording_id", musicbrainz_recording_id);
    fields.optional("musicbrainz_release_track_id", musicbrainz_release_track_id);
    fields.optional("musicbrainz_artist_id", musicbrainz_artist_id);
    fields.optional("musicbrainz_album_artist_id", musicbrainz_album_artist_id);
    fields.optional("acoustid_id", acoustid_id);
    fields.flag("compilation", *compilation);
    fields.optional("release_type", release_type);
    fields.optional("title_sort", title_sort);
    fields.optional("artist_sort", artist_sort);
    fields.optional("album_sort", album_sort);
    fields.optional("album_artist_sort", album_artist_sort);
    fields.optional("disc_subtitle", disc_subtitle);
    fields.optional("original_release_date", original_release_date);
    fields.real("replaygain_track_gain", *replaygain_track_gain);
    fields.real("replaygain_album_gain", *replaygain_album_gain);
    fields.real("replaygain_track_peak", *replaygain_track_peak);
    fields.real("replaygain_album_peak", *replaygain_album_peak);
    fields.texts("genres", genres);
    fields.credits("artists", artists);
    fields.credits("album_artists", album_artists);
    fields.texts("musicbrainz_artist_ids", musicbrainz_artist_ids);
    fields.texts("musicbrainz_album_artist_ids", musicbrainz_album_artist_ids);
    fields.flag("artists_listed", *artists_listed);
    fields.flag("album_artists_listed", *album_artists_listed);
    Sha256::digest(&fields.0)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Named, length-prefixed values, the input of a tag revision.
#[derive(Default)]
struct TagFields(Vec<u8>);

impl TagFields {
    fn put(&mut self, name: &str, value: &[u8]) {
        self.0.extend_from_slice(name.as_bytes());
        self.0.push(0);
        self.0
            .extend_from_slice(&(value.len() as u64).to_le_bytes());
        self.0.extend_from_slice(value);
    }

    fn text(&mut self, name: &str, value: &str) {
        if !value.is_empty() {
            self.put(name, value.as_bytes());
        }
    }

    fn optional(&mut self, name: &str, value: &Option<String>) {
        if let Some(value) = value {
            self.put(name, value.as_bytes());
        }
    }

    fn number(&mut self, name: &str, value: u32) {
        if value != 0 {
            self.put(name, &value.to_le_bytes());
        }
    }

    fn real(&mut self, name: &str, value: Option<f64>) {
        if let Some(value) = value {
            self.put(name, &value.to_bits().to_le_bytes());
        }
    }

    fn flag(&mut self, name: &str, value: bool) {
        if value {
            self.put(name, &[1]);
        }
    }

    fn texts(&mut self, name: &str, values: &[String]) {
        if values.is_empty() {
            return;
        }
        let mut list = TagFields::default();
        for value in values {
            list.put("", value.as_bytes());
        }
        self.put(name, &list.0);
    }

    fn credits(&mut self, name: &str, credits: &[AudioArtistCredit]) {
        if credits.is_empty() {
            return;
        }
        let mut list = TagFields::default();
        for credit in credits {
            let AudioArtistCredit {
                name,
                credited_name,
                sort_name,
                musicbrainz_artist_id,
                join_phrase,
            } = credit;
            let mut one = TagFields::default();
            one.text("name", name);
            one.optional("credited_name", credited_name);
            one.optional("sort_name", sort_name);
            one.optional("musicbrainz_artist_id", musicbrainz_artist_id);
            one.text("join_phrase", join_phrase);
            list.put("", &one.0);
        }
        self.put(name, &list.0);
    }
}

/// Metadata resolved from tags, parsed file names and fallback placeholders
/// for one scanned file.
pub(super) struct ResolvedTags<'a> {
    pub(super) directory: String,
    pub(super) raw_album: &'a str,
    pub(super) earlier_album_artists: Vec<&'a str>,
    pub(super) title: String,
    pub(super) title_folded: String,
    pub(super) title_provenance: TagProvenance,
    pub(super) album_title: String,
    pub(super) album_title_provenance: TagProvenance,
    pub(super) album_artist: String,
    pub(super) album_artist_provenance: TagProvenance,
    pub(super) track_artist: String,
    pub(super) track_number: u32,
    pub(super) disc_number: i64,
    pub(super) year: Option<i32>,
    pub(super) release_mbid: Option<&'a str>,
}

pub(super) fn resolve_item_tags(
    item: &CommitIndexedItem,
    inferred_compilation: bool,
) -> ResolvedTags<'_> {
    resolve_tags_for_path(&item.relative_path, &item.tags.tag, inferred_compilation)
}

pub(super) fn resolve_tags_for_path<'a>(
    relative_path: &str,
    tag: &'a crate::tags::AudioTag,
    inferred_compilation: bool,
) -> ResolvedTags<'a> {
    let directory = grouping_directory(relative_path);
    let raw_album = tag.album.trim();
    let tagged_album_artist = tag
        .album_artist
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let raw_album_artist = tagged_album_artist.unwrap_or_else(|| {
        if inferred_compilation {
            VARIOUS_ARTISTS
        } else {
            untagged_album_artist(tag.compilation, &tag.artist)
        }
    });
    // The album artists earlier rules gave a file with no album artist tag
    // (its own artist, and its featured-stripped artist when promoted to
    // Various Artists). Existing albums filed under either keep their files.
    let raw_folded = fold_text(raw_album_artist);
    let mut earlier_album_artists: Vec<&'a str> = Vec::new();
    if tagged_album_artist.is_none() {
        let mut push_earlier = |candidate: &'a str| {
            let trimmed = candidate.trim();
            if trimmed.is_empty() {
                return;
            }
            let folded = fold_text(trimmed);
            if folded != raw_folded
                && !earlier_album_artists
                    .iter()
                    .any(|seen| fold_text(seen) == folded)
            {
                earlier_album_artists.push(trimmed);
            }
        };
        push_earlier(&tag.artist);
        if inferred_compilation || tag.compilation {
            push_earlier(without_featured(&tag.artist));
        }
    }
    let raw_title = tag.title.trim();
    let parsed = (raw_album.is_empty() || raw_album_artist.is_empty() || raw_title.is_empty())
        .then(|| parse_names_for_row(relative_path));
    let file_stem = std::path::Path::new(relative_path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("")
        .to_owned();
    let parsed_title = parsed
        .as_ref()
        .and_then(|names| names.title.clone())
        .filter(|title| *title != file_stem);
    let (title, title_provenance) = if !raw_title.is_empty() {
        (raw_title.to_owned(), TagProvenance::Tag)
    } else if let Some(parsed) = parsed_title {
        (parsed, TagProvenance::Parsed)
    } else {
        (file_stem.clone(), TagProvenance::Placeholder)
    };
    let (album_title, album_title_provenance) = if !raw_album.is_empty() {
        (raw_album.to_owned(), TagProvenance::Tag)
    } else if let Some(album) = parsed
        .as_ref()
        .and_then(|names| names.album.clone())
        .filter(|album| *album != file_stem)
    {
        (album, TagProvenance::Parsed)
    } else {
        (file_stem, TagProvenance::Placeholder)
    };
    let (album_artist, album_artist_provenance) = if !raw_album_artist.is_empty() {
        (raw_album_artist.to_owned(), TagProvenance::Tag)
    } else if let Some(artist) = parsed.as_ref().and_then(|names| names.artist.clone()) {
        (artist, TagProvenance::Parsed)
    } else {
        (UNKNOWN_ARTIST.to_owned(), TagProvenance::Placeholder)
    };
    let track_artist = non_empty(&tag.artist).unwrap_or_else(|| album_artist.clone());
    let track_number = if tag.track_number > 0 {
        tag.track_number
    } else {
        parsed
            .as_ref()
            .and_then(|names| names.track_number)
            .unwrap_or(0)
    };
    let disc_number = if tag.disc_number_tagged || tag.disc_number > 1 {
        i64::from(tag.disc_number.max(1))
    } else {
        let from_folder = parsed
            .as_ref()
            .and_then(|names| names.disc_number)
            .or_else(|| disc_number_from_path(relative_path));
        i64::from(from_folder.unwrap_or(1))
    };
    let year = tag
        .year
        .or_else(|| parsed.as_ref().and_then(|names| names.year));
    let release_mbid = tag
        .musicbrainz_release_id
        .as_deref()
        .map(str::trim)
        .filter(|mbid| !mbid.is_empty());
    let title_folded = fold_text(&title);
    ResolvedTags {
        directory,
        raw_album,
        earlier_album_artists,
        title,
        title_folded,
        title_provenance,
        album_title,
        album_title_provenance,
        album_artist,
        album_artist_provenance,
        track_artist,
        track_number,
        disc_number,
        year,
        release_mbid,
    }
}
