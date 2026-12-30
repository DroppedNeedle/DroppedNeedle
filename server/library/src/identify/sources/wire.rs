//! MusicBrainz wire conversions into identification and matcher domain models.

use super::{Edition, ReleaseHit, SourceError};
use crate::matching::model::{
    ArtistAlias, ArtistName, ArtistNames, RELATIONS_VERSION, RecordingRelations, ReleaseRelations,
    RoleCredit, WorkCredit, credit_text,
};
use crate::matching::{CreditedArtist, Genre, Release, ReleaseMedium, ReleaseTrack};
use droppedneedle_providers::musicbrainz::models::Relation;
use droppedneedle_providers::musicbrainz::{
    ArtistCreditName, MbRelease, RecordingSearchHit, ReleaseSearchHit, hit_score,
};

/// Search hits that name their release group, with their track totals.
pub(super) fn release_hits(items: Vec<ReleaseSearchHit>) -> Vec<ReleaseHit> {
    items
        .into_iter()
        .filter_map(|hit| {
            let group = hit.release_group.as_ref()?.id.clone();
            let counts: Option<Vec<u32>> =
                hit.media.iter().map(|medium| medium.track_count).collect();
            Some(ReleaseHit {
                score: hit_score(hit.score, hit.ext_score),
                track_count: counts
                    .filter(|counts| !counts.is_empty())
                    .map(|counts| counts.iter().sum()),
                id: hit.id.to_ascii_lowercase(),
                release_group_id: group.to_ascii_lowercase(),
                title: hit.title.unwrap_or_default(),
            })
        })
        .collect()
}

/// Each release a recording search lists, once, with the score of the
/// best recording that carries it and the release's total track count.
pub(super) fn recording_release_hits(items: Vec<RecordingSearchHit>) -> Vec<ReleaseHit> {
    let mut hits: Vec<ReleaseHit> = Vec::new();
    for recording in items {
        let score = hit_score(recording.score, recording.ext_score);
        for release in recording.releases {
            let Some(group) = release.release_group else {
                continue;
            };
            let id = release.id.to_ascii_lowercase();
            if hits.iter().any(|hit| hit.id == id) {
                continue;
            }
            hits.push(ReleaseHit {
                id,
                release_group_id: group.id.to_ascii_lowercase(),
                score,
                track_count: release.track_count.filter(|count| *count > 0),
                title: String::new(),
            });
        }
    }
    hits
}

/// An edition-finder row from a release search hit; hits without a
/// release group are skipped.
pub fn edition_from_hit(hit: ReleaseSearchHit) -> Option<Edition> {
    let release_group_mbid = hit.release_group.as_ref()?.id.to_ascii_lowercase();
    let label = hit.label_info.first();
    let mut media_formats: Vec<String> = Vec::new();
    for format in hit.media.iter().filter_map(|medium| medium.format.clone()) {
        if !media_formats.contains(&format) {
            media_formats.push(format);
        }
    }
    let blank_none = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
    Some(Edition {
        score: hit_score(hit.score, hit.ext_score),
        artist_name: credit_text(&credits(&hit.artist_credit)),
        title: hit.title.clone().unwrap_or_default(),
        date: blank_none(hit.date.clone()),
        country: blank_none(hit.country.clone()),
        status: blank_none(hit.status.clone()),
        packaging: blank_none(hit.packaging.clone()),
        disc_count: hit.media.len() as u32,
        track_count: hit
            .media
            .iter()
            .filter_map(|medium| medium.track_count)
            .sum(),
        media_formats,
        label: blank_none(label.and_then(|info| info.label.as_ref()?.name.clone())),
        catalogue_number: blank_none(label.and_then(|info| info.catalog_number.clone())),
        barcode: blank_none(hit.barcode.clone()),
        disambiguation: blank_none(hit.disambiguation.clone()),
        release_mbid: hit.id.to_ascii_lowercase(),
        release_group_mbid,
    })
}

/// The matcher's release from the MusicBrainz wire shape. A release
/// without its group, or a track without its recording, breaks the
/// provider contract for this include set.
pub fn release_from_wire(wire: MbRelease, old_ids: Vec<String>) -> Result<Release, SourceError> {
    let group = wire.release_group.ok_or_else(|| {
        SourceError(format!(
            "release {} arrived without its release group",
            wire.id
        ))
    })?;
    let mut media = wire.media;
    media.sort_by_key(|medium| medium.position.unwrap_or(u32::MAX));
    let mut tracks = Vec::new();
    let mut summary = Vec::with_capacity(media.len());
    let mut absolute = 0;
    for (medium_index, medium) in media.into_iter().enumerate() {
        let disc = medium.position.unwrap_or(medium_index as u32 + 1);
        summary.push(ReleaseMedium {
            position: disc,
            format: medium.format.clone(),
            title: medium.title.clone().filter(|title| !title.is_empty()),
            track_count: medium.track_count.unwrap_or(medium.tracks.len() as u32),
        });
        for (track_index, track) in medium.tracks.iter().enumerate() {
            let recording = track.recording.as_ref().ok_or_else(|| {
                SourceError(format!("track {} arrived without its recording", track.id))
            })?;
            absolute += 1;
            tracks.push(ReleaseTrack {
                id: track.id.to_ascii_lowercase(),
                recording_id: recording.id.to_ascii_lowercase(),
                title: track.display_title().unwrap_or_default().to_owned(),
                artists: credits(track.credit()),
                disc,
                position: track.position.unwrap_or(track_index as u32 + 1),
                absolute_position: absolute,
                length_ms: track.length_ms(),
                isrcs: recording
                    .isrcs
                    .iter()
                    .map(|isrc| isrc.trim().to_ascii_uppercase())
                    .filter(|isrc| !isrc.is_empty())
                    .collect(),
                genres: wire_genres(&recording.genres),
            });
        }
    }
    let labels: Vec<String> = wire
        .label_info
        .iter()
        .filter_map(|info| info.label.as_ref()?.name.clone())
        .filter(|name| !name.is_empty())
        .collect();
    let catalog_numbers: Vec<String> = wire
        .label_info
        .iter()
        .filter_map(|info| info.catalog_number.clone())
        .filter(|number| !number.is_empty())
        .collect();
    Ok(Release {
        id: wire.id.to_ascii_lowercase(),
        release_group_id: group.id.to_ascii_lowercase(),
        title: wire.title.unwrap_or_default(),
        artists: credits(&wire.artist_credit),
        date: wire.date.filter(|date| !date.is_empty()),
        original_date: group.first_release_date.filter(|date| !date.is_empty()),
        country: wire.country.filter(|country| !country.is_empty()),
        status: wire.status,
        barcode: wire.barcode.filter(|barcode| !barcode.is_empty()),
        asin: wire.asin.filter(|asin| !asin.is_empty()),
        primary_type: group.primary_type,
        secondary_types: group.secondary_types,
        labels: dedup(labels),
        catalog_numbers: dedup(catalog_numbers),
        media: summary,
        tracks,
        old_ids,
        disambiguation: wire.disambiguation.filter(|note| !note.trim().is_empty()),
        genres: {
            let mut genres = wire_genres(&wire.genres);
            for genre in wire_genres(&group.genres) {
                if !genres.iter().any(|known| known.name == genre.name) {
                    genres.push(genre);
                }
            }
            genres
        },
        recording_relations: None,
        artist_names: None,
    })
}

/// Includes for the credited artists' own names and aliases, asked for
/// on their own once a profile writes MusicBrainz or translated names.
pub const NAME_INCLUDES: [&str; 3] = ["aliases", "artist-credits", "recordings"];

/// The credited artists' own names and aliases a names lookup gave: the
/// release's credit and each release track's. An artist named twice
/// keeps the entry that came with its aliases.
pub fn names_from_wire(wire: &MbRelease, fetched_at_ms: i64) -> ArtistNames {
    let mut artists: std::collections::BTreeMap<String, ArtistName> =
        std::collections::BTreeMap::new();
    let credits = wire.artist_credit.iter().chain(
        wire.media
            .iter()
            .flat_map(|medium| &medium.tracks)
            .flat_map(|track| track.credit()),
    );
    for entry in credits {
        let artist = &entry.artist;
        let id = artist.id.to_ascii_lowercase();
        if artists
            .get(&id)
            .is_some_and(|known| known.aliases.is_some() || artist.aliases.is_none())
        {
            continue;
        }
        let aliases = artist.aliases.as_ref().map(|aliases| {
            aliases
                .iter()
                .filter(|alias| !alias.name.trim().is_empty())
                .map(|alias| ArtistAlias {
                    name: alias.name.clone(),
                    sort_name: alias
                        .sort_name
                        .clone()
                        .filter(|sort| !sort.trim().is_empty()),
                    locale: alias
                        .locale
                        .clone()
                        .filter(|locale| !locale.trim().is_empty()),
                    primary: alias.primary.unwrap_or(false),
                    type_id: alias.type_id.clone(),
                })
                .collect()
        });
        artists.insert(
            id,
            ArtistName {
                name: artist.name.clone(),
                sort_name: artist.sort_name.clone().filter(|sort| !sort.is_empty()),
                aliases,
                disambiguation: artist
                    .disambiguation
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned),
            },
        );
    }
    ArtistNames {
        fetched_at_ms,
        artists,
    }
}

/// Includes for a release's recording and work credits, asked for on
/// their own once a profile writes them.
pub const RELATION_INCLUDES: [&str; 5] = [
    "artist-rels",
    "recording-level-rels",
    "recordings",
    "work-level-rels",
    "work-rels",
];

/// The tag role a MusicBrainz artist relationship credits: Picard
/// 2.13.3's `_ARTIST_REL_TYPES` (`picard/mbjson.py:48-73`) plus v2's
/// `performer` and `vocal`. `mastering` and `recording` stay unmapped, as
/// in Picard; other types write no tag. A folded type (librettist,
/// orchestrator, chorus master and the rest) takes the main role it is
/// written under and keeps its own type in [`RoleCredit::relation_type`].
fn credit_role(relation_type: &str) -> Option<&'static str> {
    Some(match relation_type {
        "arranger" | "orchestrator" | "instrument arranger" | "vocal arranger" => "arranger",
        "composer" => "composer",
        "conductor" => "conductor",
        "instrument"
        | "performer"
        | "vocal"
        | "chorus master"
        | "concertmaster"
        | "performing orchestra" => "performer",
        "lyricist" | "librettist" => "lyricist",
        "producer" => "producer",
        "remixer" => "remixer",
        "audio" | "engineer" | "live sound" | "sound" => "engineer",
        "mix" => "mixer",
        "mix-DJ" => "dj_mixer",
        "writer" => "writer",
        "audio director" | "video director" => "director",
        _ => return None,
    })
}

/// The credits on one recording's (or work's) relationships.
fn role_credits(relations: &[Relation]) -> Vec<RoleCredit> {
    relations
        .iter()
        .filter_map(|relation| {
            let role = credit_role(&relation.rel_type)?;
            // A DJ-mix with attributes credits one disc, which Picard
            // reads from release relationships; those are not fetched.
            if role == "dj_mixer" && !relation.attributes.is_empty() {
                return None;
            }
            let artist = relation.artist.as_ref()?;
            let credited = relation
                .target_credit
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty());
            let name = Some(artist.name.trim())
                .filter(|name| !name.is_empty())
                .or(credited)?
                .to_owned();
            Some(RoleCredit {
                role: role.to_owned(),
                relation_type: relation.rel_type.clone(),
                sort_name: artist
                    .sort_name
                    .clone()
                    .filter(|sort| !sort.trim().is_empty()),
                artist_id: artist.id.to_ascii_lowercase(),
                attributes: relation.attributes.clone(),
                credited: credited
                    .filter(|credited| *credited != name)
                    .map(str::to_owned),
                name,
            })
        })
        .collect()
}

/// The credits a relation lookup gave, by release-track id. A recording,
/// or a work it performs, that came without its `relations` list is left
/// out: not fetched, never "no credits".
pub fn relations_from_wire(wire: &MbRelease, fetched_at_ms: i64) -> ReleaseRelations {
    let mut tracks = std::collections::BTreeMap::new();
    for track in wire.media.iter().flat_map(|medium| &medium.tracks) {
        let Some(recording) = track.recording.as_ref() else {
            continue;
        };
        let Some(relations) = recording.relations.as_ref() else {
            continue;
        };
        let mut credits = role_credits(relations);
        let mut works: Vec<WorkCredit> = Vec::new();
        let mut complete = true;
        for relation in relations
            .iter()
            .filter(|relation| relation.rel_type == "performance")
        {
            let Some(work) = relation.work.as_ref() else {
                continue;
            };
            match work.relations.as_ref() {
                Some(work_relations) => credits.extend(role_credits(work_relations)),
                None => complete = false,
            }
            let id = work.id.to_ascii_lowercase();
            if !works.iter().any(|known| known.id == id) {
                works.push(WorkCredit {
                    id,
                    title: work.title.clone().filter(|title| !title.trim().is_empty()),
                });
            }
        }
        if !complete {
            continue;
        }
        tracks.insert(
            track.id.to_ascii_lowercase(),
            RecordingRelations {
                recording_id: recording.id.to_ascii_lowercase(),
                credits,
                works,
            },
        );
    }
    ReleaseRelations {
        fetched_at_ms,
        version: RELATIONS_VERSION,
        tracks,
    }
}

fn wire_genres(genres: &[droppedneedle_providers::musicbrainz::models::MbGenre]) -> Vec<Genre> {
    genres
        .iter()
        .filter(|genre| !genre.name.trim().is_empty())
        .map(|genre| Genre {
            name: genre.name.clone(),
            count: genre.count,
        })
        .collect()
}

fn credits(credit: &[ArtistCreditName]) -> Vec<CreditedArtist> {
    credit
        .iter()
        .map(|entry| CreditedArtist {
            id: entry.artist.id.to_ascii_lowercase(),
            name: if entry.name.is_empty() {
                entry.artist.name.clone()
            } else {
                entry.name.clone()
            },
            sort_name: entry
                .artist
                .sort_name
                .clone()
                .filter(|name| !name.is_empty()),
            join: entry.joinphrase.clone(),
            disambiguation: entry
                .artist
                .disambiguation
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned),
        })
        .collect()
}

fn dedup(values: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(values.len());
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}
