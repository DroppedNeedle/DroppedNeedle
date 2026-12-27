//! Scrub preservation rules, ReplayGain tag builders, naming facts, naming
//! script variables, and sidecar patterns for a management profile.

use std::collections::BTreeMap;

use super::root_assignment;
use super::tags::{derived_variables, field_variables};
use crate::management::reasons::{self, ItemReason};
use crate::management::script::{self, Value, Variables};
use crate::management::settings;
use crate::matching::model::{Release, ReleaseTrack};
use crate::tags::{TagField, picard};
use droppedneedle_kernel::runtime_config::sections::{LibraryManagement, LibraryManagementProfile};

/// Native spellings (folded keys) a scrub never removes: every spelling
/// in the per-format maps (ID3 TXXX, the ID3 frame list, the Vorbis and MP4
/// key maps), plus spellings of other managed names (comment, encoder,
/// copyright, publisher, grouping). Spellings a writable field owns never
/// reach the scrub; they are listed so this set stays complete.
const SCRUB_KEEPS: &[&str] = &[
    "id3:comm:itunnorm",
    "id3:comm:itunpgap",
    "id3:comm:itunsmpb",
    "id3:grp1",
    "id3:ipls",
    "id3:mvin",
    "id3:mvnm",
    "id3:popm",
    "id3:sylt",
    "id3:talb",
    "id3:tbpm",
    "id3:tcmp",
    "id3:tcom",
    "id3:tcon",
    "id3:tcop",
    "id3:tdor",
    "id3:tdrc",
    "id3:tenc",
    "id3:text",
    "id3:tipl",
    "id3:tit1",
    "id3:tit2",
    "id3:tkey",
    "id3:tmcl",
    "id3:tmed",
    "id3:tmoo",
    "id3:tpe1",
    "id3:tpe2",
    "id3:tpe3",
    "id3:tpe4",
    "id3:tpos",
    "id3:tpub",
    "id3:trck",
    "id3:tso2",
    "id3:tsoa",
    "id3:tsop",
    "id3:tsot",
    "id3:tsrc",
    "id3:tsst",
    "id3:txxx:acoustid fingerprint",
    "id3:txxx:acoustid id",
    "id3:txxx:arranger",
    "id3:txxx:artists",
    "id3:txxx:asin",
    "id3:txxx:barcode",
    "id3:txxx:catalognumber",
    "id3:txxx:fmps_rating",
    "id3:txxx:initialkey",
    "id3:txxx:itunnorm",
    "id3:txxx:itunpgap",
    "id3:txxx:itunsmpb",
    "id3:txxx:label",
    "id3:txxx:mood",
    "id3:txxx:musicbrainz album artist id",
    "id3:txxx:musicbrainz album id",
    "id3:txxx:musicbrainz album release country",
    "id3:txxx:musicbrainz album status",
    "id3:txxx:musicbrainz album type",
    "id3:txxx:musicbrainz artist id",
    "id3:txxx:musicbrainz release group id",
    "id3:txxx:musicbrainz release track id",
    "id3:txxx:musicbrainz work id",
    "id3:txxx:producer",
    "id3:txxx:rating",
    "id3:txxx:replaygain_album_gain",
    "id3:txxx:replaygain_album_peak",
    "id3:txxx:replaygain_track_gain",
    "id3:txxx:replaygain_track_peak",
    "id3:txxx:work",
    "id3:uslt",
    "mp4:----:acoustid fingerprint",
    "mp4:----:acoustid id",
    "mp4:----:arranger",
    "mp4:----:artists",
    "mp4:----:asin",
    "mp4:----:barcode",
    "mp4:----:bpm",
    "mp4:----:catalognumber",
    "mp4:----:conductor",
    "mp4:----:discsubtitle",
    "mp4:----:fmps_rating",
    "mp4:----:initialkey",
    "mp4:----:isrc",
    "mp4:----:itunnorm",
    "mp4:----:itunpgap",
    "mp4:----:itunsmpb",
    "mp4:----:label",
    "mp4:----:lyricist",
    "mp4:----:media",
    "mp4:----:mood",
    "mp4:----:musicbrainz album artist id",
    "mp4:----:musicbrainz album id",
    "mp4:----:musicbrainz album release country",
    "mp4:----:musicbrainz album status",
    "mp4:----:musicbrainz album type",
    "mp4:----:musicbrainz artist id",
    "mp4:----:musicbrainz release group id",
    "mp4:----:musicbrainz release track id",
    "mp4:----:musicbrainz track id",
    "mp4:----:musicbrainz work id",
    "mp4:----:originaldate",
    "mp4:----:performer",
    "mp4:----:producer",
    "mp4:----:rating",
    "mp4:----:remixer",
    "mp4:----:replaygain_album_gain",
    "mp4:----:replaygain_album_peak",
    "mp4:----:replaygain_track_gain",
    "mp4:----:replaygain_track_peak",
    "mp4:aart",
    "mp4:cpil",
    "mp4:cprt",
    "mp4:disk",
    "mp4:rate",
    "mp4:soaa",
    "mp4:soal",
    "mp4:soar",
    "mp4:sonm",
    "mp4:tmpo",
    "mp4:trkn",
    "mp4:\u{a9}alb",
    "mp4:\u{a9}art",
    "mp4:\u{a9}cmt",
    "mp4:\u{a9}day",
    "mp4:\u{a9}gen",
    "mp4:\u{a9}lyr",
    "mp4:\u{a9}mvc",
    "mp4:\u{a9}mvi",
    "mp4:\u{a9}mvn",
    "mp4:\u{a9}nam",
    "mp4:\u{a9}too",
    "mp4:\u{a9}wrk",
    "mp4:\u{a9}wrt",
    "vorbis:acoustid_fingerprint",
    "vorbis:acoustid_id",
    "vorbis:album",
    "vorbis:albumartist",
    "vorbis:albumartists",
    "vorbis:albumartistsort",
    "vorbis:albumsort",
    "vorbis:arranger",
    "vorbis:artist",
    "vorbis:artists",
    "vorbis:artistsort",
    "vorbis:asin",
    "vorbis:barcode",
    "vorbis:bpm",
    "vorbis:catalognumber",
    "vorbis:comment",
    "vorbis:compilation",
    "vorbis:composer",
    "vorbis:conductor",
    "vorbis:copyright",
    "vorbis:date",
    "vorbis:description",
    "vorbis:discnumber",
    "vorbis:discsubtitle",
    "vorbis:disctotal",
    "vorbis:encoded-by",
    "vorbis:encodedby",
    "vorbis:fmps_rating",
    "vorbis:genre",
    "vorbis:initialkey",
    "vorbis:isrc",
    "vorbis:itunnorm",
    "vorbis:itunpgap",
    "vorbis:itunsmpb",
    "vorbis:key",
    "vorbis:label",
    "vorbis:lyricist",
    "vorbis:lyrics",
    "vorbis:media",
    "vorbis:mood",
    "vorbis:movement",
    "vorbis:movementname",
    "vorbis:movementnumber",
    "vorbis:movementtotal",
    "vorbis:musicbrainz_albumartistid",
    "vorbis:musicbrainz_albumid",
    "vorbis:musicbrainz_albumstatus",
    "vorbis:musicbrainz_albumtype",
    "vorbis:musicbrainz_artistid",
    "vorbis:musicbrainz_releasegroupid",
    "vorbis:musicbrainz_releasetrackid",
    "vorbis:musicbrainz_trackid",
    "vorbis:musicbrainz_workid",
    "vorbis:organization",
    "vorbis:originaldate",
    "vorbis:performer",
    "vorbis:producer",
    "vorbis:publisher",
    "vorbis:rating",
    "vorbis:releasecountry",
    "vorbis:releasestatus",
    "vorbis:releasetype",
    "vorbis:remixer",
    "vorbis:replaygain_album_gain",
    "vorbis:replaygain_album_peak",
    "vorbis:replaygain_track_gain",
    "vorbis:replaygain_track_peak",
    "vorbis:syncedlyrics",
    "vorbis:title",
    "vorbis:titlesort",
    "vorbis:totaldiscs",
    "vorbis:totaltracks",
    "vorbis:tracknumber",
    "vorbis:tracktotal",
    "vorbis:unsyncedlyrics",
    "vorbis:work",
];

/// The native items (folded keys) this profile's preserved names keep
/// from a scrub.
pub(in crate::management) fn scrub_preserved(profile: &LibraryManagementProfile) -> Vec<String> {
    profile
        .metadata
        .preserve_fields
        .iter()
        .flat_map(|name| preserved_native(name))
        .collect()
}

/// Whether a scrub removes this native item (`id3:GEOB`), given
/// [`scrub_preserved`].
pub(in crate::management) fn scrub_removes(preserved: &[String], key: &str) -> bool {
    let folded = key.to_ascii_lowercase();
    !preserved.contains(&folded) && !scrub_keeps(&folded)
}

/// Whether a scrub keeps this native item (a folded key): v2's managed
/// names in every spelling, every MusicBrainz and AcoustID id, per-email
/// Vorbis ratings, and ReplayGain items beyond the written ones.
fn scrub_keeps(folded: &str) -> bool {
    if SCRUB_KEEPS.contains(&folded) || folded.starts_with("vorbis:rating:") {
        return true;
    }
    let name = folded
        .split_once(':')
        .map_or(folded, |(_, rest)| rest)
        .trim_start_matches("txxx:")
        .trim_start_matches("----:");
    name.starts_with("musicbrainz")
        || name.starts_with("acoustid")
        || name.starts_with("replaygain")
}

/// The native items (folded keys) a preserved name keeps from a scrub,
/// for common names outside the managed fields (`grouping`, `mood`) and
/// for any key named outright (`vorbis:mood`). A managed field never
/// reaches the scrub.
fn preserved_native(name: &str) -> Vec<String> {
    let name = name.trim().to_ascii_lowercase();
    if name.contains(':') {
        return vec![name];
    }
    let keys: &[&str] = match name.as_str() {
        "grouping" => &["id3:tit1", "vorbis:grouping", "mp4:\u{a9}grp"],
        "bpm" => &["id3:tbpm", "vorbis:bpm"],
        "encoder" => &["id3:tsse", "vorbis:encoder"],
        "mood" => &["id3:tmoo", "vorbis:mood", "mp4:----:mood"],
        "language" => &["id3:tlan", "vorbis:language", "mp4:----:language"],
        "script" => &["id3:txxx:script", "vorbis:script", "mp4:----:script"],
        _ => &[],
    };
    keys.iter().map(|key| (*key).to_owned()).collect()
}

/// Effective override state for one tag field, resolving the last matching
/// entry (track overrides and live tag-editor edits beat album overrides).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldOverride<'a> {
    None,
    Preserve,
    Cleared,
    Set(&'a [String]),
}

/// True when `values` holds at least one non-empty, non-whitespace string.
pub(crate) fn has_non_empty(values: Option<&[String]>) -> bool {
    values.is_some_and(|vs| vs.iter().any(|v| !v.trim().is_empty()))
}

/// Effective override for `field` from `overrides`, letting later entries
/// (track overrides and tag edits) win over earlier album-wide entries.
pub(crate) fn effective_field_override<'a>(
    overrides: &'a crate::management::planner::Overrides,
    field: TagField,
) -> FieldOverride<'a> {
    let Some((_, mode, values)) = overrides
        .fields
        .iter()
        .rev()
        .find(|(candidate, _, _)| *candidate == field)
    else {
        return FieldOverride::None;
    };
    match mode.as_str() {
        "replace" if has_non_empty(Some(values.as_slice())) => FieldOverride::Set(values),
        "replace" | "clear" => FieldOverride::Cleared,
        _ => FieldOverride::Preserve,
    }
}

/// ReplayGain tag fields required by `settings` for a single-track or
/// whole-album plan.
pub(crate) fn replaygain_fields_needed(
    settings: &droppedneedle_kernel::runtime_config::sections::ReplayGainManagementSettings,
    whole_album: bool,
) -> &'static [TagField] {
    use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;
    const TRACK_FIELDS: &[TagField] =
        &[TagField::ReplayGainTrackGain, TagField::ReplayGainTrackPeak];
    const ALBUM_FIELDS: &[TagField] = &[
        TagField::ReplayGainTrackGain,
        TagField::ReplayGainTrackPeak,
        TagField::ReplayGainAlbumGain,
        TagField::ReplayGainAlbumPeak,
    ];
    if !settings.enabled || settings.mode == ReplayGainMode::Preserve {
        &[]
    } else if settings.album_aware && whole_album {
        ALBUM_FIELDS
    } else {
        TRACK_FIELDS
    }
}

/// Put measured ReplayGain into the file's fields as the profile's mode
/// says: preserve never writes, fill-missing writes absent fields only,
/// replace writes them all. Album values follow `album_aware`. Returns the
/// fields this section answers for when it runs. `unasked`: the plan did not
/// ask for the measuring and left this file for apply, so nothing is missing
/// yet that the file should warn about.
pub(super) fn replaygain(
    profile: &LibraryManagementProfile,
    overrides: &crate::management::planner::Overrides,
    measured: Option<&crate::management::enrich::ReplayGainValues>,
    note: Option<&str>,
    unasked: bool,
    desired: &mut BTreeMap<String, Vec<String>>,
    warnings: &mut Vec<String>,
) -> Result<&'static [TagField], ItemReason> {
    use droppedneedle_kernel::runtime_config::sections::ReplayGainMode;
    let settings = &profile.enrichment.replaygain;
    let fields = replaygain_fields_needed(settings, true);
    if fields.is_empty() {
        return Ok(&[]);
    }
    let mut unmeasured = false;
    let mut missing_from_override = false;
    for &field in fields {
        let present = has_non_empty(desired.get(field.name()).map(Vec::as_slice));
        match effective_field_override(overrides, field) {
            FieldOverride::Set(_) => continue,
            FieldOverride::Cleared => {
                missing_from_override = true;
                continue;
            }
            FieldOverride::Preserve => {
                if !present {
                    missing_from_override = true;
                }
                continue;
            }
            FieldOverride::None => {}
        }
        let value = measured.and_then(|found| match field {
            TagField::ReplayGainTrackGain => Some(&found.track_gain),
            TagField::ReplayGainTrackPeak => Some(&found.track_peak),
            TagField::ReplayGainAlbumGain => found.album_gain.as_ref(),
            TagField::ReplayGainAlbumPeak => found.album_peak.as_ref(),
            _ => None,
        });
        match value {
            Some(value) if settings.mode == ReplayGainMode::Replace || !present => {
                desired.insert(field.name().to_owned(), vec![value.clone()]);
            }
            Some(_) => {}
            None => unmeasured |= !present || settings.mode == ReplayGainMode::Replace,
        }
    }
    if (unmeasured || missing_from_override) && settings.required {
        return Err(reasons::metadata_unavailable("ReplayGain"));
    }
    if unmeasured {
        match note {
            Some(note) => {
                warnings.push(crate::management::enrich::replaygain_unmeasured(Some(note)))
            }
            // A file whose measuring this plan did not ask for and left for
            // apply is only listed as deferred.
            None if unasked => {}
            None => warnings.push(crate::management::enrich::replaygain_unmeasured(None)),
        }
    }
    Ok(fields)
}

/// Field values as the pages show them: one value as text, several as a
/// list, none as null.
pub fn json_value(values: &[String]) -> serde_json::Value {
    match values {
        [] => serde_json::Value::Null,
        [one] => serde_json::Value::String(one.clone()),
        many => serde_json::Value::from(many.to_vec()),
    }
}

/// True when `release` spans more than one medium.
pub(crate) fn is_multi_disc(release: &Release) -> bool {
    release.media.len() > 1
}

/// The release group's primary and secondary types in order.
pub(crate) fn release_types(release: &Release) -> Vec<String> {
    release
        .primary_type
        .iter()
        .chain(&release.secondary_types)
        .cloned()
        .collect()
}

/// Facts about a file that naming reads besides its tags.
pub struct NamingFacts<'a> {
    pub extension: &'a str,
    pub codec: &'a str,
    /// Kilobits a second, as the catalog stores it.
    pub bit_rate: Option<i64>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub medium_format: String,
    pub medium_number: i64,
    /// The edition's MusicBrainz disambiguation, or empty.
    pub album_disambiguation: String,
    /// The first album artist's MusicBrainz disambiguation, or empty.
    pub album_artist_disambiguation: String,
    /// The first track artist's MusicBrainz disambiguation, or empty.
    pub artist_disambiguation: String,
    /// The release's first credited artist, named as the album artist
    /// is, or empty.
    pub primary_album_artist: String,
    /// The release group's primary and secondary types, used as fallback when
    /// planned tags carry no `release_type`.
    pub release_types: Vec<String>,
    /// True when the release spans more than one medium.
    pub is_multi_disc: bool,
}

/// How a profile names a release's artists. A custom edition, or a
/// profile that writes no metadata, keeps the names as credited: there
/// is no MusicBrainz release to ask for the artists' own, or nothing
/// renamed them.
pub fn artist_naming<'a>(
    profile: &LibraryManagementProfile,
    release: &'a Release,
) -> picard::ArtistNaming<'a> {
    if !profile.metadata.enabled || crate::management::custom::is_synthetic(release) {
        picard::ArtistNaming::credited()
    } else {
        picard::ArtistNaming::new(
            &profile.metadata.artist_credits,
            release.artist_names.as_ref(),
        )
    }
}

/// How naming scripts name the album's main artist: as the profile names
/// artists when it writes artist names, else as credited, since no names
/// are fetched for it and its artist tags are the file's own.
pub fn main_artist_naming<'a>(
    profile: &LibraryManagementProfile,
    release: &'a Release,
) -> picard::ArtistNaming<'a> {
    if crate::management::enrich::names_wanted(profile) {
        artist_naming(profile, release)
    } else {
        picard::ArtistNaming::credited()
    }
}

/// The release's first credited artist under `naming`, worked out from
/// the release rather than the planned tags, which an ID3v2.3 file holds
/// joined into one value. Empty when the release credits no artist, and
/// `None` when the name `naming` needs was not fetched.
pub fn primary_album_artist(
    release: &Release,
    naming: &picard::ArtistNaming<'_>,
) -> Option<String> {
    let Some(artist) = release.artists.first() else {
        return Some(String::new());
    };
    naming
        .resolve(&artist.id, &artist.name, artist.sort_name.as_deref())
        .map(|(name, _)| name.trim().to_owned())
}

/// The first album artist's and the first track artist's MusicBrainz
/// disambiguation, empty where there is none. A track with no credit of
/// its own is credited to the release's artists, as its tags are. A
/// release stored before its credits kept the value takes it from the
/// artist names lookup, which naming scripts that read it ask for.
pub fn artist_disambiguations(release: &Release, track: &ReleaseTrack) -> (String, String) {
    let first = |artists: &[crate::matching::model::CreditedArtist]| {
        let artist = artists.first();
        artist
            .and_then(|artist| artist.disambiguation.clone())
            .or_else(|| {
                let id = artist?.id.to_ascii_lowercase();
                release
                    .artist_names
                    .as_ref()?
                    .artists
                    .get(&id)?
                    .disambiguation
                    .clone()
            })
            .unwrap_or_default()
    };
    let track_artists = if track.artists.is_empty() {
        &release.artists
    } else {
        &track.artists
    };
    (first(&release.artists), first(track_artists))
}

pub(super) fn first(fields: &BTreeMap<String, Vec<String>>, name: &str) -> String {
    fields
        .get(name)
        .and_then(|values| values.first())
        .cloned()
        .unwrap_or_default()
}

pub(super) fn list(fields: &BTreeMap<String, Vec<String>>, name: &str) -> Value {
    Value::List(fields.get(name).cloned().unwrap_or_default())
}

fn number(text: &str) -> Value {
    text.split('/')
        .next()
        .and_then(|part| part.trim().parse::<i64>().ok())
        .map_or_else(|| Value::Text(text.to_owned()), Value::Int)
}

/// The one-letter bucket for an album artist ("The Cure" files under C).
pub(super) fn initial(artist: &str) -> String {
    script::initial_bucket(artist)
}

/// Split one raw release-type string on `;`, and on `/` unless the token is
/// `"mixtape/street"` (case-insensitive) so ID3v2.3 `/`-joined tags parse
/// cleanly without corrupting `"Mixtape/Street"`.
fn split_release_type_tokens(raw: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    for piece in raw.split(';') {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.eq_ignore_ascii_case("mixtape/street") {
            tokens.push(trimmed);
            continue;
        }
        let parts: Vec<&str> = trimmed
            .split('/')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        let mut idx = 0;
        while idx < parts.len() {
            if idx + 1 < parts.len()
                && parts[idx].eq_ignore_ascii_case("mixtape")
                && parts[idx + 1].eq_ignore_ascii_case("street")
            {
                tokens.push("mixtape/street");
                idx += 2;
            } else {
                tokens.push(parts[idx]);
                idx += 1;
            }
        }
    }
    tokens
}

/// Classify raw release-type entries into display-cased primary and
/// deduplicated secondary lists.
fn classify_release_types(raw_entries: &[String]) -> (String, Vec<String>) {
    let mut primary = String::new();
    let mut secondary = Vec::new();
    for entry in raw_entries {
        for token in split_release_type_tokens(entry) {
            let folded = token.to_ascii_lowercase();
            let mb_primary = match folded.as_str() {
                "album" => Some("Album"),
                "single" => Some("Single"),
                "ep" => Some("EP"),
                "broadcast" => Some("Broadcast"),
                "other" => Some("Other"),
                _ => None,
            };
            if let Some(canonical) = mb_primary {
                if primary.is_empty() {
                    primary = canonical.to_owned();
                }
                continue;
            }
            let label = match folded.as_str() {
                "compilation" => "Compilation".to_owned(),
                "soundtrack" => "Soundtrack".to_owned(),
                "spokenword" => "Spokenword".to_owned(),
                "interview" => "Interview".to_owned(),
                "audiobook" => "Audiobook".to_owned(),
                "audio drama" => "Audio drama".to_owned(),
                "live" => "Live".to_owned(),
                "remix" => "Remix".to_owned(),
                "dj-mix" => "DJ-mix".to_owned(),
                "mixtape/street" => "Mixtape/Street".to_owned(),
                "demo" => "Demo".to_owned(),
                "field recording" => "Field recording".to_owned(),
                _ => script::title_case(token),
            };
            if !secondary.iter().any(|existing| existing == &label) {
                secondary.push(label);
            }
        }
    }
    (primary, secondary)
}

/// The variables a naming script reads, from the file's planned tags.
pub fn naming_variables(
    fields: &BTreeMap<String, Vec<String>>,
    facts: &NamingFacts<'_>,
) -> Variables {
    let mut variables = field_variables(fields);
    variables.extend(
        derived_variables(fields)
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value)),
    );
    let artist = first(fields, "artist");
    let album_artist = first(fields, "album_artist");
    let albumartist = if album_artist.is_empty() {
        artist.clone()
    } else {
        album_artist.clone()
    };
    let primary_album_artist = if facts.primary_album_artist.is_empty() {
        albumartist.clone()
    } else {
        facts.primary_album_artist.clone()
    };
    let raw_release_types: &[String] = match fields.get("release_type") {
        Some(values) if values.iter().any(|value| !value.trim().is_empty()) => values.as_slice(),
        _ => &facts.release_types,
    };
    let (primary_release_type, secondary_release_types) = classify_release_types(raw_release_types);
    let secondary_release_type = secondary_release_types.first().cloned().unwrap_or_default();
    let display_release_type = if !secondary_release_type.is_empty() {
        secondary_release_type.clone()
    } else {
        primary_release_type.clone()
    };
    let kbps = facts.bit_rate.unwrap_or(0);
    let pairs = [
        ("artist", Value::Text(artist)),
        ("artists", list(fields, "artists")),
        ("artist_sorts", list(fields, "artist_sort")),
        ("album_artist", Value::Text(album_artist)),
        (
            "album_artists",
            match fields.get("album_artists") {
                Some(values) if !values.is_empty() => Value::List(values.clone()),
                _ => Value::List(fields.get("album_artist").cloned().unwrap_or_default()),
            },
        ),
        ("album_artist_sorts", list(fields, "album_artist_sort")),
        ("primary_album_artist", Value::Text(primary_album_artist)),
        ("initial", Value::Text(initial(&albumartist))),
        ("albumartist", Value::Text(albumartist)),
        ("genre", Value::Text(first(fields, "genre"))),
        ("track", number(&first(fields, "track_number"))),
        ("disc", number(&first(fields, "disc_number"))),
        ("ext", Value::Text(facts.extension.to_owned())),
        ("extension", Value::Text(facts.extension.to_owned())),
        ("medium", Value::Text(first(fields, "media"))),
        (
            "musicbrainz_id",
            Value::Text(first(fields, "musicbrainz_release_group_id")),
        ),
        (
            "artist_mbid",
            Value::Text(first(fields, "musicbrainz_artist_id")),
        ),
        ("codec", Value::Text(facts.codec.to_owned())),
        (
            "quality",
            Value::Text(if facts.bit_depth.is_some() {
                "lossless".to_owned()
            } else {
                format!("{kbps}kbps")
            }),
        ),
        ("bitrate", Value::Int(kbps)),
        (
            "sample_rate",
            facts.sample_rate.map_or(Value::Null, Value::Int),
        ),
        ("bit_depth", facts.bit_depth.map_or(Value::Null, Value::Int)),
        (
            "album_disambiguation",
            Value::Text(facts.album_disambiguation.clone()),
        ),
        ("medium_format", Value::Text(facts.medium_format.clone())),
        ("medium_number", Value::Int(facts.medium_number)),
        (
            "albumartist_disambiguation",
            Value::Text(facts.album_artist_disambiguation.clone()),
        ),
        (
            "artist_disambiguation",
            Value::Text(facts.artist_disambiguation.clone()),
        ),
        ("primary_release_type", Value::Text(primary_release_type)),
        (
            "secondary_release_types",
            Value::List(secondary_release_types),
        ),
        (
            "secondary_release_type",
            Value::Text(secondary_release_type),
        ),
        ("display_release_type", Value::Text(display_release_type)),
        ("is_multi_disc", Value::Bool(facts.is_multi_disc)),
    ];
    for (name, value) in pairs {
        variables.insert(name.to_owned(), value);
    }
    variables
}

/// The files Library Management moves with an album in library folder
/// `root_id`, case-folded: its profile's sidecar patterns, or a new
/// profile's while no profile is set up. Empty while the settings don't
/// read, so nothing is taken as a sidecar on a guess.
pub(crate) fn sidecar_patterns(
    management: &droppedneedle_kernel::runtime_config::Live<LibraryManagement>,
    root_id: &str,
) -> Vec<Vec<char>> {
    use droppedneedle_kernel::runtime_config::sections::OrganizationManagementSettings;
    let Some(stored) = management.read() else {
        return Vec::new();
    };
    let mut settings = LibraryManagement::clone(&stored);
    settings::complete_fields(&mut settings);
    let assignment = root_assignment(&settings, root_id);
    let unset = assignment
        .profile_id
        .as_deref()
        .unwrap_or(&settings.default_profile_id)
        .is_empty();
    let patterns = if unset {
        OrganizationManagementSettings::default().sidecar_patterns
    } else {
        match settings::pin_profile(&settings, &assignment) {
            Ok(profile) => profile.organization.sidecar_patterns,
            Err(error) => {
                tracing::warn!(
                    root_id,
                    ?error,
                    "a library folder's sidecar patterns don't read; no sidecar is taken"
                );
                Vec::new()
            }
        }
    };
    patterns
        .iter()
        .map(|pattern| {
            crate::publish::paths::fold_component(pattern)
                .chars()
                .collect()
        })
        .collect()
}
