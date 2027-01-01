//! MusicBrainz wire shapes.
//!
//! Tolerant of unknown fields (serde skips them), optional where the
//! service is sparse, and strict only on identity. Every struct with an
//! `id` requires it: a missing entity id fails decoding with a contract
//! error, never a defaulted empty value that looks real.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::error::{PayloadKind, ProviderError};
use crate::executor::decode_failure;

/// One artist-credit entry: credited name, join phrase, and artist.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtistCreditName {
    /// Name as credited on this release (differs from canonical at times).
    #[serde(default)]
    pub name: String,
    /// Exact join phrase (`"; "`, `" & "`, `""`); provider evidence, never
    /// reconstructed (live 2026-07-31, management notes).
    #[serde(default)]
    pub joinphrase: String,
    /// The credited artist.
    pub artist: ArtistRef,
}

/// Minimal artist reference inside credits.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtistRef {
    /// Artist MBID: required identity.
    pub id: String,
    /// Canonical artist name.
    #[serde(default)]
    pub name: String,
    /// Sort name (`"Beatles, The"` style), when the service sends one.
    #[serde(rename = "sort-name", default)]
    pub sort_name: Option<String>,
    /// The artist's comment telling it apart from others of its name
    /// ("1964-1975 American rock band"). Every credited artist in the
    /// recorded release lookups of 2026-10-15
    /// (`server/tests/fixtures/musicbrainz/release_names_*.json`,
    /// `release_lookup_classical.json`) carries the key, `""` for none.
    #[serde(default)]
    pub disambiguation: Option<String>,
    /// Aliases, under the `aliases` include. Seen on 2026-10-15 per
    /// `server/tests/fixtures/musicbrainz/README.md`: BrainzMash release
    /// lookups with `inc=recordings+artist-credits+aliases` and the relation
    /// includes (`release_names_*.json`). The artists of the release's and
    /// each release track's credit carry the key, `[]` when the artist has
    /// none; recording-level credits and relationship artists never carry
    /// it. A missing key means not fetched.
    #[serde(default)]
    pub aliases: Option<Vec<Alias>>,
}

/// Release-group reference shared by search hits and release lookups.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReleaseGroupRef {
    /// Release-group MBID: required identity.
    pub id: String,
    /// Group title.
    #[serde(default)]
    pub title: Option<String>,
    /// First release date (`YYYY`, `YYYY-MM`, or `YYYY-MM-DD`).
    #[serde(rename = "first-release-date", default)]
    pub first_release_date: Option<String>,
    /// Primary type; explicitly null on some groups (live 2026-08-15:
    /// "Haunt Me" returned null `primary-type` and `primary-type-id`).
    #[serde(rename = "primary-type", default)]
    pub primary_type: Option<String>,
    /// Primary-type MBID; nullable for the same reason (the identifier was
    /// once modelled required and poisoned the shared breaker).
    #[serde(rename = "primary-type-id", default)]
    pub primary_type_id: Option<String>,
    /// Secondary types (`Compilation`, `Live`, `Remix`, ...).
    #[serde(rename = "secondary-types", default)]
    pub secondary_types: Vec<String>,
    /// Artist credit, when the include set carries it.
    #[serde(rename = "artist-credit", default)]
    pub artist_credit: Vec<ArtistCreditName>,
    /// Disambiguation comment.
    #[serde(default)]
    pub disambiguation: Option<String>,
    /// Community genres, under the `genres` include.
    #[serde(default)]
    pub genres: Vec<MbGenre>,
}

/// One MusicBrainz genre with its vote count.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MbGenre {
    /// Genre MBID.
    #[serde(default)]
    pub id: Option<String>,
    /// Genre name.
    pub name: String,
    /// Votes.
    #[serde(default)]
    pub count: Option<u32>,
}

/// Label reference inside label-info entries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LabelRef {
    /// Label MBID: required identity.
    pub id: String,
    /// Label name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// One label-info entry: catalogue number plus a nullable label object.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LabelInfo {
    /// Catalogue number; explicitly null on some entries even when the
    /// label object is present (live 2026-07-28, Anthony Green _Avalon_).
    #[serde(
        rename = "catalog-number",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub catalog_number: Option<String>,
    /// The label, or null.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<LabelRef>,
}

/// Medium summary inside releases.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Medium {
    /// Medium position within the release.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
    /// Medium title, when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Format (`CD`, `Vinyl`, ...); sparse on search summaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Track count; sparse on search summaries.
    #[serde(
        rename = "track-count",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub track_count: Option<u32>,
    /// Tracks, present only with the `recordings` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<Track>,
}

/// Recording reference inside release tracks.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordingRef {
    /// Recording MBID: required identity, distinct from the track id.
    pub id: String,
    /// Recording title: fallback only; edition surfaces prefer the
    /// release-track title (live 2026-07-29: Avalon track 14 differs from
    /// its recording by one word).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Recording length in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<u64>,
    /// Recording artist credit: fallback only; a present release-track
    /// credit wins (live 2026-07-31: Bach on the track, Gould on the
    /// recording of the same Goldberg track).
    #[serde(
        rename = "artist-credit",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub artist_credit: Vec<ArtistCreditName>,
    /// ISRCs, under `inc=isrcs`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isrcs: Vec<String>,
    /// Community genres, under the `genres` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<MbGenre>,
    /// Relationships, under the relation includes. Absent (not empty)
    /// when the request did not ask for them, so a missing key never
    /// reads as "MusicBrainz has none".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relations: Option<Vec<Relation>>,
}

/// One release track. The release-track `id` is not the recording MBID:
/// management retains both and never derives one from the other (live
/// 2026-07-21, management notes).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Track {
    /// Release-track MBID: required identity.
    pub id: String,
    /// Numeric position within the medium.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
    /// Display number (`"A1"`, `"14"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<String>,
    /// Release-track title: preferred over the recording title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Track length in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<u64>,
    /// Release-track credit, when the release carries its own.
    #[serde(
        rename = "artist-credit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub artist_credit: Option<Vec<ArtistCreditName>>,
    /// Linked recording, with the `recordings` include.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording: Option<RecordingRef>,
}

impl Track {
    /// Edition title: release-track title first, recording title fallback.
    pub fn display_title(&self) -> Option<&str> {
        self.title
            .as_deref()
            .or_else(|| self.recording.as_ref()?.title.as_deref())
    }

    /// Edition credit: release-track credit first, recording fallback.
    pub fn credit(&self) -> &[ArtistCreditName] {
        if let Some(credit) = self.artist_credit.as_ref() {
            return credit;
        }
        self.recording
            .as_ref()
            .map_or(&[], |recording| &recording.artist_credit)
    }

    /// Length in milliseconds, track first then recording.
    pub fn length_ms(&self) -> Option<u64> {
        self.length.or_else(|| self.recording.as_ref()?.length)
    }
}

/// Linked work reference inside relationships.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkRef {
    /// Work MBID: required identity.
    pub id: String,
    /// Work title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Work type display string; explicitly null on some linked works.
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    /// Work type MBID; explicitly null alongside it (live 2026-08-03) and
    /// must not fail decoding of an otherwise valid release.
    #[serde(rename = "type-id", default, skip_serializing_if = "Option::is_none")]
    pub type_id: Option<String>,
    /// The work's own relationships (composer, lyricist), under
    /// `work-level-rels`; absent when not asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relations: Option<Vec<Relation>>,
}

/// Generic entity pointer for relationship targets.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EntityRef {
    /// Target MBID: required identity.
    pub id: String,
}

/// One relationship. Relation `type-id` fields stay required: a
/// relationship-rich probe on 2026-08-15 returned null only for relation
/// `begin`/`end`, so identifiers stay strict until a live payload proves
/// otherwise (management notes).
///
/// The credit fields (artist name and sort name, `attributes`,
/// `target-credit`, `direction`, works' own `relations`) were seen on
/// 2026-10-15 per `server/tests/fixtures/musicbrainz/README.md`: two
/// BrainzMash release lookups with the relation includes
/// (`release_relations_*.json`). `target-credit` is an empty string when the
/// artist is credited under their own name, and `attributes` is always a
/// list, empty when there are none.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Relation {
    /// Relationship type name.
    #[serde(rename = "type")]
    pub rel_type: String,
    /// Relationship type MBID: required until proven otherwise.
    #[serde(rename = "type-id")]
    pub type_id: String,
    /// What the relationship links to (`artist`, `work`, `url`, ...).
    #[serde(
        rename = "target-type",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub target_type: Option<String>,
    /// `forward` or `backward`, from the entity that carries the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    /// Attributes (`piano`, `guest`, `lead vocals`, `live`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributes: Vec<String>,
    /// The name the artist is credited as here; empty when it is their
    /// own name.
    #[serde(
        rename = "target-credit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub target_credit: Option<String>,
    /// Linked work, for work relationships.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRef>,
    /// Linked artist, for artist relationships.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<ArtistRef>,
    /// Linked release, for release relationships.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<EntityRef>,
    /// Linked release group, for release-group relationships.
    #[serde(
        rename = "release-group",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub release_group: Option<EntityRef>,
    /// Linked URL, for URL relationships (`url-rels` include).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<UrlRef>,
    /// Whether the relationship has ended (a dead store page, an old
    /// homepage).
    #[serde(default)]
    pub ended: bool,
}

/// Linked URL inside a URL relationship.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UrlRef {
    /// The URL itself: the only field a URL relationship is useful for.
    pub resource: String,
}

/// One folksonomy tag with its vote count.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Tag {
    /// Tag text.
    pub name: String,
    /// Vote count, when sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<i64>,
}

/// One artist alias. `primary`, `locale` and `type-id` are null on
/// aliases that have none (seen on 2026-10-15 per
/// `server/tests/fixtures/musicbrainz/README.md`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Alias {
    /// Alias text.
    pub name: String,
    #[serde(rename = "sort-name", default)]
    pub sort_name: Option<String>,
    /// `en`, `en_GB`, `zh_Hant_TW`.
    #[serde(default)]
    pub locale: Option<String>,
    /// The primary alias for its locale.
    #[serde(default)]
    pub primary: Option<bool>,
    /// Alias type MBID ("Artist name", "Legal name", ...).
    #[serde(rename = "type-id", default)]
    pub type_id: Option<String>,
}

/// Full release lookup document (identity-readiness surface).
///
/// Seen on 2026-10-15 per `server/tests/fixtures/musicbrainz/README.md`
/// (BrainzMash ws/2, `release/{mbid}`): with
/// `inc=artist-rels+recording-level-rels+recordings+work-level-rels+work-rels`,
/// `release_relations_classical.json` and `release_relations_pop.json`; with
/// `inc=aliases+artist-credits+recordings`, `release_names_sakamoto.json` and
/// `release_names_utada.json`; with both sets, `release_names_classical.json`.
///
/// Verified against api.brainzmash.cc/ws/2/release/{mbid} on 2026-10-21:
/// tests/fixtures/musicbrainz/release_lookup_classical.json, read with
/// `inc=artist-credits+genres+isrcs+labels+recordings+release-groups+url-rels`
/// (BrainzMash mirror). The lookups with `inc=release-groups`, `url-rels`,
/// `recordings`, `labels+recordings+url-rels`,
/// `artist-credits+labels+recordings+release-groups+url-rels`,
/// `artist-credits+genres+isrcs+labels+recordings+release-groups`,
/// `artist-credits+isrcs+recordings+release-groups` and
/// `isrcs+recordings+release-groups` are subsets of that include set, so that
/// answer covers them as recorded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MbRelease {
    /// Release MBID: required identity.
    pub id: String,
    /// Release title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Disambiguation comment (`"deluxe edition"`, `"remaster"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disambiguation: Option<String>,
    /// Status; explicitly null on some releases (live 2026-08-15: "I
    /// Fought the Law" returned null `status` and `status-id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Status MBID; nullable for the same reason.
    #[serde(rename = "status-id", default, skip_serializing_if = "Option::is_none")]
    pub status_id: Option<String>,
    /// Release date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// Release country.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Barcode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub barcode: Option<String>,
    /// Amazon identifier, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asin: Option<String>,
    /// Packaging display string; explicitly null on several releases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub packaging: Option<String>,
    /// Packaging MBID; explicitly null alongside it (live 2026-07-28).
    #[serde(
        rename = "packaging-id",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub packaging_id: Option<String>,
    /// Release artist credit.
    #[serde(
        rename = "artist-credit",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub artist_credit: Vec<ArtistCreditName>,
    /// Label info entries.
    #[serde(rename = "label-info", default, skip_serializing_if = "Vec::is_empty")]
    pub label_info: Vec<LabelInfo>,
    /// Media, with track detail under the `recordings` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media: Vec<Medium>,
    /// Release group: present only with the `release-groups` include (live
    /// 2026-08-10: Clairo _Immunity_ omits it without that include).
    #[serde(
        rename = "release-group",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub release_group: Option<ReleaseGroupRef>,
    /// Relationships, under the relation includes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<Relation>,
    /// Community genres, under the `genres` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<MbGenre>,
}

/// Release-group lookup document.
///
/// Verified against api.brainzmash.cc/ws/2/release-group/{mbid} on 2026-10-21:
/// tests/fixtures/musicbrainz/release_group_lookup_ok_computer.json, read with
/// `inc=artist-credits+media+releases+tags+url-rels` (BrainzMash mirror). The
/// lookups with `inc=artist-credits+media+releases+url-rels` and
/// `inc=artist-credits+releases+tags+url-rels` are subsets of that include set,
/// so that answer covers them as recorded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MbReleaseGroup {
    /// Release-group MBID: required identity.
    pub id: String,
    /// Group title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// First release date.
    #[serde(
        rename = "first-release-date",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub first_release_date: Option<String>,
    /// Primary type; nullable (live 2026-08-15).
    #[serde(
        rename = "primary-type",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub primary_type: Option<String>,
    /// Primary-type MBID; nullable (live 2026-08-15).
    #[serde(
        rename = "primary-type-id",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub primary_type_id: Option<String>,
    /// Secondary types.
    #[serde(
        rename = "secondary-types",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub secondary_types: Vec<String>,
    /// Artist credit.
    #[serde(
        rename = "artist-credit",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub artist_credit: Vec<ArtistCreditName>,
    /// Sibling releases, under the `releases` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub releases: Vec<MbRelease>,
    /// Disambiguation comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disambiguation: Option<String>,
    /// Tags, under the `tags` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    /// Community genres, under the `genres` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<MbGenre>,
    /// Relationships, under the relation includes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<Relation>,
}

/// Area reference on artists.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AreaRef {
    /// Area MBID: required identity.
    pub id: String,
    /// Area name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Artist life span.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LifeSpan {
    /// Begin date, partial shapes allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub begin: Option<String>,
    /// End date, partial shapes allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// Whether the artist has ended (a split band, a deceased person).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended: Option<bool>,
}

/// Artist lookup document.
///
/// Seen on 2026-10-17 per `server/tests/fixtures/musicbrainz/README.md`
/// (BrainzMash ws/2, `artist/{mbid}` with no include):
/// `artist_merged_canonical.json`, the merge target. The 301 is answered
/// with `artist_merged_redirect.json` and the 404 with
/// `artist_merged_missing.json`.
///
/// Verified against api.brainzmash.cc/ws/2/artist/{mbid} on 2026-10-21:
/// tests/fixtures/musicbrainz/artist_lookup_radiohead.json, read with
/// `inc=aliases+tags+url-rels` (BrainzMash mirror). The lookup with
/// `inc=url-rels` is a subset of that include set, so that answer covers it as
/// recorded.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MbArtist {
    /// Artist MBID: required identity.
    pub id: String,
    /// Canonical name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Sort name.
    #[serde(rename = "sort-name", default, skip_serializing_if = "Option::is_none")]
    pub sort_name: Option<String>,
    /// Disambiguation comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disambiguation: Option<String>,
    /// Artist type (`Person`, `Group`, ...).
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub artist_type: Option<String>,
    /// Gender, for persons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gender: Option<String>,
    /// Home area.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<AreaRef>,
    /// Life span.
    #[serde(rename = "life-span", default, skip_serializing_if = "Option::is_none")]
    pub life_span: Option<LifeSpan>,
    /// ISO country code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Tags, under the `tags` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<Tag>,
    /// Aliases, under the `aliases` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<Alias>,
    /// Relationships, under the `url-rels` include.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<Relation>,
}

/// Release attached to a recording lookup.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct RecordingRelease {
    /// Release MBID: required identity.
    pub id: String,
    /// Release status (`Official`, `Bootleg`, ...).
    #[serde(default)]
    pub status: Option<String>,
    /// Release date.
    #[serde(default)]
    pub date: Option<String>,
    /// Release artist credit, under `inc=artist-credits`.
    #[serde(rename = "artist-credit", default)]
    pub artist_credit: Vec<ArtistCreditName>,
    /// Release group carrying the ranking fields (seen live on 2026-07-20).
    #[serde(rename = "release-group", default)]
    pub release_group: Option<ReleaseGroupRef>,
}

/// Recording lookup document.
///
/// Verified against api.brainzmash.cc/ws/2/recording/{mbid} on 2026-10-21:
/// tests/fixtures/musicbrainz/recording_lookup_url_rels.json, read with
/// `inc=url-rels`, and tests/fixtures/musicbrainz/recording_lookup_plain.json,
/// read with no include (BrainzMash mirror).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct MbRecording {
    /// Recording MBID: required identity (canonical after redirects).
    pub id: String,
    /// Recording title.
    #[serde(default)]
    pub title: Option<String>,
    /// Disambiguation comment (`"live"`, `"acoustic"`, ...).
    #[serde(default)]
    pub disambiguation: Option<String>,
    /// True for a music video recording.
    #[serde(default)]
    pub video: Option<bool>,
    /// Length in milliseconds.
    #[serde(default)]
    pub length: Option<u64>,
    /// ISRCs.
    #[serde(default)]
    pub isrcs: Vec<String>,
    /// Recording artist credit.
    #[serde(rename = "artist-credit", default)]
    pub artist_credit: Vec<ArtistCreditName>,
    /// Releases carrying this recording, under `inc=releases`.
    #[serde(default)]
    pub releases: Vec<RecordingRelease>,
    /// Relationships, under the relation includes.
    #[serde(default)]
    pub relations: Vec<Relation>,
}

/// Release search hit. The search index carries release-group,
/// artist-credit, label-info, and medium facets without any `inc`
/// parameter; optional fields stay absent on many releases (live
/// 2026-08-11).
///
/// Verified against api.brainzmash.cc/ws/2/release on 2026-10-21:
/// tests/fixtures/musicbrainz/search_release_ok_computer.json, a search for
/// `release:"OK Computer" AND artist:"Radiohead"` with `limit=5` (BrainzMash
/// mirror).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReleaseSearchHit {
    /// Release MBID: required identity.
    pub id: String,
    /// Plain score key.
    #[serde(default)]
    pub score: Option<i64>,
    /// Namespaced score key.
    #[serde(rename = "ext:score", default)]
    pub ext_score: Option<i64>,
    /// Release title.
    #[serde(default)]
    pub title: Option<String>,
    /// Artist credit facet.
    #[serde(rename = "artist-credit", default)]
    pub artist_credit: Vec<ArtistCreditName>,
    /// Release-group facet.
    #[serde(rename = "release-group", default)]
    pub release_group: Option<ReleaseGroupRef>,
    /// Release date.
    #[serde(default)]
    pub date: Option<String>,
    /// Release country.
    #[serde(default)]
    pub country: Option<String>,
    /// Release status.
    #[serde(default)]
    pub status: Option<String>,
    /// Packaging.
    #[serde(default)]
    pub packaging: Option<String>,
    /// Medium facet.
    #[serde(default)]
    pub media: Vec<Medium>,
    /// Label-info facet.
    #[serde(rename = "label-info", default)]
    pub label_info: Vec<LabelInfo>,
    /// Barcode.
    #[serde(default)]
    pub barcode: Option<String>,
    /// Disambiguation comment.
    #[serde(default)]
    pub disambiguation: Option<String>,
}

/// Recording search hit: the recording and the releases that carry it.
///
/// Verified against api.brainzmash.cc/ws/2/recording on 2026-10-22:
/// tests/fixtures/musicbrainz/search_recording_tuesday_morning.json, a
/// search for `recording:"Tuesday Morning" AND artist:"Paul Kossoff"` with
/// `limit=3` (BrainzMash mirror). Each release lists only the medium that
/// holds the recording; its own `track-count` is the release's total.
/// The hit's `title` and each release's `status` and `date` were checked
/// against the same search on musicbrainz.org/ws/2/recording on
/// 2026-11-03: every hit and release carried them, and the release-group
/// facet carried no `first-release-date`. The hit's `artist-credit`,
/// `length` and `video` and each release's `title` are in the same
/// fixture.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordingSearchHit {
    /// Recording MBID: required identity.
    pub id: String,
    /// Recording title.
    #[serde(default)]
    pub title: Option<String>,
    /// Artist credit facet.
    #[serde(rename = "artist-credit", default)]
    pub artist_credit: Vec<ArtistCreditName>,
    /// Length in milliseconds.
    #[serde(default)]
    pub length: Option<u64>,
    /// True for a music video.
    #[serde(default)]
    pub video: Option<bool>,
    /// Plain score key.
    #[serde(default)]
    pub score: Option<i64>,
    /// Namespaced score key.
    #[serde(rename = "ext:score", default)]
    pub ext_score: Option<i64>,
    /// The recording's ISRCs, sent with no include. Verified against
    /// musicbrainz.org/ws/2/recording on 2026-11-23, each hit's releases
    /// cut to two: tests/fixtures/musicbrainz/search_recording_isrc_bohemian_rhapsody.json,
    /// a search for `isrc:GBUM71029604`, and
    /// tests/fixtures/musicbrainz/search_recording_title_bohemian_rhapsody.json,
    /// a title search for `recording:"Bohemian Rhapsody" AND artist:"Queen"`,
    /// where the one hit with ISRCs carried them and the hits without sent
    /// no key, which reads as none.
    #[serde(default)]
    pub isrcs: Vec<String>,
    /// Releases carrying the recording.
    #[serde(default)]
    pub releases: Vec<RecordingSearchRelease>,
}

/// One release a recording search hit lists.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordingSearchRelease {
    /// Release MBID: required identity.
    pub id: String,
    /// Release title.
    #[serde(default)]
    pub title: Option<String>,
    /// Release status (`Official`, `Bootleg`, ...).
    #[serde(default)]
    pub status: Option<String>,
    /// Release date: the only date a hit has.
    #[serde(default)]
    pub date: Option<String>,
    /// The release's own artist credit. Verified against
    /// musicbrainz.org/ws/2/recording on 2026-11-24 with the app's
    /// User-Agent: a search for `isrc:GBUM71029604` listed 357 releases,
    /// every one with its `artist-credit`, and every release group with
    /// its `primary-type` (null on one) and, where it has any, its
    /// `secondary-types`; cut to six releases in
    /// tests/fixtures/musicbrainz/sync_isrc_bohemian_rhapsody.json.
    #[serde(rename = "artist-credit", default)]
    pub artist_credit: Vec<ArtistCreditName>,
    /// Release-group facet.
    #[serde(rename = "release-group", default)]
    pub release_group: Option<ReleaseGroupRef>,
    /// Tracks on the whole release, every medium.
    #[serde(rename = "track-count", default)]
    pub track_count: Option<u32>,
}

/// Release-group search hit.
///
/// Verified against api.brainzmash.cc/ws/2/release-group on 2026-10-21:
/// tests/fixtures/musicbrainz/search_release_group_ok_computer.json, a text
/// search for OK Computer with `limit=5` (BrainzMash mirror).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReleaseGroupSearchHit {
    /// Release-group MBID: required identity.
    pub id: String,
    /// Plain score key.
    #[serde(default)]
    pub score: Option<i64>,
    /// Namespaced score key.
    #[serde(rename = "ext:score", default)]
    pub ext_score: Option<i64>,
    /// Group title.
    #[serde(default)]
    pub title: Option<String>,
    /// Primary type.
    #[serde(rename = "primary-type", default)]
    pub primary_type: Option<String>,
    /// Secondary types.
    #[serde(rename = "secondary-types", default)]
    pub secondary_types: Vec<String>,
    /// First release date.
    #[serde(rename = "first-release-date", default)]
    pub first_release_date: Option<String>,
    /// Artist credit facet.
    #[serde(rename = "artist-credit", default)]
    pub artist_credit: Vec<ArtistCreditName>,
    /// Disambiguation comment.
    #[serde(default)]
    pub disambiguation: Option<String>,
    /// How many releases the group holds. Every hit of the fixture above,
    /// and of BrainzMash text searches for "the beatles", "queen" and "ok
    /// computer" on 2026-11-13, carries it. A missing key means not sent,
    /// never none.
    #[serde(default)]
    pub count: Option<u32>,
}

/// Artist search hit.
///
/// Verified against api.brainzmash.cc/ws/2/artist on 2026-10-21:
/// tests/fixtures/musicbrainz/search_artist_radiohead.json, a text search for
/// Radiohead with `limit=5` (BrainzMash mirror). The connection check sends the
/// same kind of search with another query, so it shares this answer shape.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ArtistSearchHit {
    /// Artist MBID: required identity.
    pub id: String,
    /// Plain score key.
    #[serde(default)]
    pub score: Option<i64>,
    /// Namespaced score key.
    #[serde(rename = "ext:score", default)]
    pub ext_score: Option<i64>,
    /// Canonical name.
    #[serde(default)]
    pub name: Option<String>,
    /// Sort name.
    #[serde(rename = "sort-name", default)]
    pub sort_name: Option<String>,
    /// Disambiguation comment.
    #[serde(default)]
    pub disambiguation: Option<String>,
    /// Artist type.
    #[serde(rename = "type", default)]
    pub artist_type: Option<String>,
    /// Home area.
    #[serde(default)]
    pub area: Option<AreaRef>,
}

/// Search page: items plus the envelope counters. The wire shape is
/// `{count, created, offset, <entities>}` (contribution probe 2026-07-21);
/// `created` is ignored and each search reads its own entity key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPage<T> {
    /// Total matches in the index.
    pub count: u64,
    /// Offset of this page.
    pub offset: u64,
    /// Decoded page items.
    pub items: Vec<T>,
}

/// Decode one search page from the entity array inside the envelope.
pub(crate) fn decode_search_page<T>(
    body: &[u8],
    array_key: &str,
) -> Result<SearchPage<T>, ProviderError>
where
    T: for<'de> Deserialize<'de>,
{
    let envelope: HashMap<String, serde_json::Value> =
        serde_json::from_slice(body).map_err(|error| ProviderError::Payload {
            provider: super::SOURCE,
            kind: PayloadKind::Decode,
            message: format!("unparseable search payload: {}", decode_failure(&error)),
        })?;
    let missing_id = |error: serde_json::Error| ProviderError::Payload {
        provider: super::SOURCE,
        kind: PayloadKind::Contract,
        message: format!(
            "search hit breaks the identity contract: {}",
            decode_failure(&error)
        ),
    };
    let items = match envelope.get(array_key) {
        None => Vec::new(),
        Some(value) => serde_json::from_value(value.clone()).map_err(missing_id)?,
    };
    let count = envelope
        .get("count")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    let offset = envelope
        .get("offset")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    Ok(SearchPage {
        count,
        offset,
        items,
    })
}

/// URL-resolution response: the full relation list, retained so a
/// multi-target response reads as ambiguity rather than silently selecting
/// its first item (live 2026-07-21, contribution notes).
///
/// Verified against api.brainzmash.cc/ws/2/url on 2026-10-21:
/// tests/fixtures/musicbrainz/url_lookup_discogs_release.json, read with
/// `inc=release-group-rels+release-rels` for
/// `resource=https://www.discogs.com/release/249504` (BrainzMash mirror). The
/// `inc=release-rels` and `inc=release-group-rels` lookups are subsets of that
/// include set, so that answer covers them as recorded. The same include set
/// for `https://en.wikipedia.org/wiki/OK_Computer` answered 404 that day, so no
/// answer is kept for it.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct UrlResolution {
    /// Resource URL echoed back.
    #[serde(default)]
    pub resource: Option<String>,
    /// Every relation found; 404 resolves to an empty list, not an error.
    #[serde(default)]
    pub relations: Vec<Relation>,
}

impl UrlResolution {
    /// Empty resolution for a 404: the URL simply has no relations.
    pub fn empty(resource: &str) -> Self {
        Self {
            resource: Some(resource.to_owned()),
            relations: Vec::new(),
        }
    }
}

/// Multi-resource URL-resolution envelope (`/ws/2/url?resource=u1&resource=u2...`).
///
/// Verified live against `api.brainzmash.cc/ws/2/url` with repeated `resource=`
/// parameters and `inc=artist-rels&fmt=json`: returns `{"urls": [...]}` where
/// each element matches [`UrlResolution`], omitting URLs absent from MusicBrainz.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct UrlBatchResponse {
    /// Resolved URLs present in MusicBrainz; missing URLs are omitted.
    #[serde(default)]
    pub urls: Vec<UrlResolution>,
}

/// One page of an artist's release groups from the browse endpoint
/// (`/release-group?artist=`). The envelope is
/// `{"release-group-count", "release-group-offset", "release-groups"}`.
///
/// Verified against api.brainzmash.cc/ws/2/release-group?artist={mbid} on
/// 2026-10-21: tests/fixtures/musicbrainz/browse_release_groups_radiohead.json,
/// with `inc=artist-credits`, `limit=5` and `offset=0` (BrainzMash mirror).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReleaseGroupBrowsePage {
    /// Total release groups the artist has.
    #[serde(rename = "release-group-count", default)]
    pub count: u64,
    /// Offset of this page.
    #[serde(rename = "release-group-offset", default)]
    pub offset: u64,
    /// This page's release groups.
    #[serde(rename = "release-groups", default)]
    pub items: Vec<ReleaseGroupRef>,
}

/// One page of an artist's releases from the browse endpoint
/// (`/release?artist=`) with the `release-groups` and `artist-credits`
/// includes. The envelope is
/// `{"release-count", "release-offset", "releases"}`. Only each release's
/// group is read: an artist credited on releases but on no release group
/// (a band whose album MusicBrainz credits to its singer) has its
/// discography there. Verified 2026-11-05 against the recorded
/// `/release?artist=` browse with those includes from musicbrainz.org,
/// `server/tests/fixtures/catalog/mb_artist_releases_band.json`.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReleaseBrowsePage {
    /// Total releases the artist has.
    #[serde(rename = "release-count", default)]
    pub count: u64,
    /// Offset of this page.
    #[serde(rename = "release-offset", default)]
    pub offset: u64,
    /// This page's releases.
    #[serde(default)]
    pub releases: Vec<ReleaseBrowseItem>,
}

/// One release of a [`ReleaseBrowsePage`], read for its group alone.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct ReleaseBrowseItem {
    /// Release MBID.
    pub id: String,
    /// The release's group, under the `release-groups` include.
    #[serde(rename = "release-group", default)]
    pub release_group: Option<ReleaseGroupRef>,
}

/// Label identity used by both search and lookup. Names are never identity keys.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MbLabel {
    /// Required provider identity.
    pub id: String,
    /// Printed name.
    pub name: String,
    /// Country, when recorded.
    #[serde(default)]
    pub country: Option<String>,
    /// Distinguishes labels with the same name.
    #[serde(default)]
    pub disambiguation: Option<String>,
}

/// A page of a label's release editions, not release groups.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabelBrowsePage {
    /// Total editions at the provider.
    #[serde(rename = "release-count")]
    pub count: u64,
    /// Exact editions, including label identities and catalogue numbers.
    pub releases: Vec<MbRelease>,
}
