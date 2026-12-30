//! Profile-driven tag plan generation: field target mapping, mode evaluation,
//! tagging-script execution, and per-file tag update planning.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use super::CompiledScripts;
use super::variables::{
    artist_naming, first, has_non_empty, json_value, list, replaygain, scrub_preserved,
    scrub_removes,
};
use crate::management::models::{FieldMutation, PinnedProfile};
use crate::management::reasons::{self, ItemReason};
use crate::management::script::{self, Statement, Value, Variables};
use crate::matching::model::{Release, ReleaseTrack};
use crate::publish::{TagDocument, TagTarget, TagUpdate, TagUpdates};
use crate::tags::{TagEdit, TagField, picard, save};
use droppedneedle_kernel::runtime_config::sections::{
    FieldMode, GenreMode, GenreSource, LibraryManagementProfile, LyricsManagementSettings,
};

/// The tag field a profile field writes; genre is the Genres section's.
fn target(name: &str) -> Option<TagField> {
    use TagField::*;
    Some(match name {
        "title" => Title,
        "title_sort" => TitleSort,
        "artist" => Artist,
        "artists" => Artists,
        "artist_sort" => ArtistSort,
        "album" => Album,
        "album_sort" => AlbumSort,
        "album_artist" => AlbumArtist,
        "album_artists" => AlbumArtists,
        "album_artist_sort" => AlbumArtistSort,
        "track_number" => TrackNumber,
        "total_tracks" => TrackTotal,
        "disc_number" => DiscNumber,
        "total_discs" => DiscTotal,
        "disc_subtitle" => DiscSubtitle,
        "date" => Date,
        "original_date" => OriginalDate,
        "release_status" => ReleaseStatus,
        "release_country" => ReleaseCountry,
        "release_type" => ReleaseType,
        "compilation" => Compilation,
        "asin" => Asin,
        "media" => Media,
        "label" => Label,
        "catalog_number" => CatalogNumber,
        "barcode" => Barcode,
        "isrc" => Isrc,
        "musicbrainz_recording_id" => MusicBrainzRecordingId,
        "musicbrainz_release_track_id" => MusicBrainzReleaseTrackId,
        "musicbrainz_release_id" => MusicBrainzReleaseId,
        "musicbrainz_release_group_id" => MusicBrainzReleaseGroupId,
        "musicbrainz_artist_id" => MusicBrainzArtistId,
        "musicbrainz_album_artist_id" => MusicBrainzAlbumArtistId,
        "work" => Work,
        "musicbrainz_work_id" => MusicBrainzWorkId,
        "composer" => Composer,
        "lyricist" => Lyricist,
        "conductor" => Conductor,
        "performer" => Performer,
        "arranger" => Arranger,
        "remixer" => Remixer,
        "producer" => Producer,
        "engineer" => Engineer,
        "mixer" => Mixer,
        "dj_mixer" => DjMixer,
        "writer" => Writer,
        "director" => Director,
        "movement" => Movement,
        "movement_number" => MovementNumber,
        "movement_count" => MovementCount,
        "comment" => Comment,
        "copyright" => Copyright,
        "encoded_by" => EncodedBy,
        "acoustid_id" => AcoustIdId,
        "acoustid_fingerprint" => AcoustIdFingerprint,
        _ => return None,
    })
}

/// The script and naming spellings of tag fields.
const FIELD_SPELLINGS: [(&str, TagField); 8] = [
    ("albumartist", TagField::AlbumArtist),
    ("albumartists", TagField::AlbumArtists),
    ("track", TagField::TrackNumber),
    ("disc", TagField::DiscNumber),
    ("year", TagField::Date),
    ("publisher", TagField::Label),
    ("tracktotal", TagField::TrackTotal),
    ("disctotal", TagField::DiscTotal),
];

/// A tag field by its name or a script and naming spelling of it.
pub fn tag_field(name: &str) -> Option<TagField> {
    TagField::from_name(name).or_else(|| {
        FIELD_SPELLINGS
            .iter()
            .find(|(spelling, _)| *spelling == name)
            .map(|(_, field)| *field)
    })
}

/// A field's current values: the plain name, or its first Vorbis spelling.
fn current(doc: &TagDocument, field: TagField) -> Vec<String> {
    doc.managed
        .field_or_spelling(field)
        .cloned()
        .unwrap_or_default()
}

pub(super) fn mode_value(
    mode: FieldMode,
    clear: bool,
    existing: &[String],
    canonical: Option<&Vec<String>>,
) -> Option<Vec<String>> {
    match (mode, canonical) {
        (FieldMode::Disabled | FieldMode::Preserve, _) => None,
        (FieldMode::Replace, Some(values)) => Some(values.clone()),
        (FieldMode::Replace, None) if clear => Some(Vec::new()),
        (FieldMode::FillMissing, Some(values)) if existing.is_empty() => Some(values.clone()),
        (FieldMode::Merge, Some(values)) => {
            let mut merged = existing.to_vec();
            for value in values {
                if !merged.contains(value) {
                    merged.push(value.clone());
                }
            }
            Some(merged)
        }
        _ => None,
    }
}

/// [`mode_value`] for a field an existing ID3v2.3 file may hold as one
/// "/"-joined value: keeps separate values in `desired` so naming, scripts,
/// and the ID3v2.4 upgrade see the real list, while merge recognizes an
/// existing joined value as already present ("AC/DC" stays whole).
fn joined_mode_value(
    mode: FieldMode,
    clear: bool,
    existing: &[String],
    canonical: &Vec<String>,
) -> Option<Vec<String>> {
    if mode != FieldMode::Merge {
        return mode_value(mode, clear, existing, Some(canonical));
    }
    let joined_canonical = canonical.join("/");
    if existing.len() == 1 && existing[0] == joined_canonical {
        return Some(canonical.to_vec());
    }
    let mut merged = existing.to_vec();
    let joined_existing = existing.join("/");
    for value in canonical {
        if !merged.contains(value)
            && !format!("/{joined_existing}/").contains(&format!("/{value}/"))
        {
            merged.push(value.clone());
        }
    }
    Some(merged)
}

/// Fold the naming spellings a tagging script may set (`albumartist`)
/// onto their tag field, and say so for names nothing can write.
pub(crate) fn fold_script_names(
    desired: &mut BTreeMap<String, Vec<String>>,
    script_name: &str,
    warnings: &mut Vec<String>,
) {
    let names: Vec<String> = desired.keys().cloned().collect();
    for name in names {
        if TagField::from_name(&name).is_some() {
            continue;
        }
        let values = desired.remove(&name).unwrap_or_default();
        match tag_field(&name) {
            Some(field) => {
                desired.insert(field.name().to_owned(), values);
            }
            None => warnings.push(format!(
                "The script \"{script_name}\" set \"{name}\", which this server cannot write; it was skipped."
            )),
        }
    }
}

/// Values as one script value: one value as text, several as a list.
fn script_value(values: &[String]) -> Value {
    match values {
        [] => Value::Text(String::new()),
        [one] => Value::Text(one.clone()),
        many => Value::List(many.to_vec()),
    }
}

/// Every field as a script value.
pub fn field_variables(fields: &BTreeMap<String, Vec<String>>) -> Variables {
    fields
        .iter()
        .map(|(name, values)| (name.clone(), script_value(values)))
        .collect()
}

/// The values naming and tagging scripts both read, worked out from the
/// fields.
pub(super) fn derived_variables(
    fields: &BTreeMap<String, Vec<String>>,
) -> [(&'static str, Value); 5] {
    [
        ("artist_display", Value::Text(first(fields, "artist"))),
        (
            "album_artist_display",
            Value::Text(first(fields, "album_artist")),
        ),
        ("primary_genre", Value::Text(first(fields, "genre"))),
        ("genres", list(fields, "genre")),
        (
            "year",
            Value::Text(first(fields, "date").chars().take(4).collect()),
        ),
    ]
}

/// An empty derived value reads as absent, as a missing field does.
fn absent_when_empty(value: Value) -> Value {
    let empty = match &value {
        Value::Text(text) => text.is_empty(),
        Value::List(values) => values.is_empty(),
        _ => false,
    };
    if empty { Value::Null } else { value }
}

/// The variables a tagging script reads: the fields, their script
/// spellings, the values worked out from them, and the file's own custom
/// tags (`custom`, from [`custom_variables`]). A name the script itself
/// set reads as it set it.
pub fn tagging_variables(fields: &BTreeMap<String, Vec<String>>, custom: &Variables) -> Variables {
    let mut variables = field_variables(fields);
    let spellings = FIELD_SPELLINGS.iter().map(|(name, field)| {
        let values = fields.get(field.name()).cloned().unwrap_or_default();
        (*name, script_value(&values))
    });
    let derived = derived_variables(fields).map(|(name, value)| (name, absent_when_empty(value)));
    for (name, value) in spellings.chain(derived) {
        if !fields.contains_key(name) {
            variables.insert(name.to_owned(), value);
        }
    }
    for (name, value) in custom {
        variables
            .entry(name.clone())
            .or_insert_with(|| value.clone());
    }
    variables
}

/// `NAME` in a script's `custom.NAME`.
fn custom_name(name: &str) -> Option<&str> {
    name.get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("custom."))
        .map(|_| name[7..].trim())
        .filter(|name| !name.is_empty())
}

/// A custom item's own name: a Vorbis comment's, an ID3 `TXXX` frame's
/// description or an MP4 freeform item's.
fn native_custom_name(key: &str) -> Option<&str> {
    key.strip_prefix("vorbis:")
        .or_else(|| key.strip_prefix("id3:TXXX:"))
        .or_else(|| key.strip_prefix("mp4:----:"))
}

/// Every name `program` reads, and every target it sets or deletes.
fn program_names<'a>(
    program: &'a [Statement],
    reads: &mut Vec<&'a str>,
    targets: &mut Vec<&'a str>,
) {
    for statement in program {
        match statement {
            Statement::Set(target, expr) | Statement::Append(target, expr) => {
                targets.push(&target.name);
                reads.extend(expr.variables().into_iter().map(|(name, ..)| name));
            }
            Statement::Delete(target) => targets.push(&target.name),
            Statement::If(condition, body, alternate) => {
                reads.extend(condition.variables().into_iter().map(|(name, ..)| name));
                program_names(body, reads, targets);
                program_names(alternate, reads, targets);
            }
        }
    }
}

/// The file's custom tags (a [`TagDocument`]'s `custom`) under each
/// `custom.NAME` that `program` reads, matched by name ignoring case. A
/// name the file does not hold reads as nothing.
fn custom_variables(
    program: &[Statement],
    doc_custom: &BTreeMap<String, Vec<String>>,
) -> Variables {
    let (mut reads, mut targets) = (Vec::new(), Vec::new());
    program_names(program, &mut reads, &mut targets);
    reads
        .into_iter()
        .filter_map(|read| {
            let wanted = custom_name(read)?;
            let values = doc_custom.iter().find_map(|(key, values)| {
                native_custom_name(key)
                    .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
                    .then_some(values)
            })?;
            Some((read.to_owned(), script_value(values)))
        })
        .collect()
}

/// A warning for each custom tag `program` sets (a stored script from
/// before saves refused them): scripts read custom tags but never write
/// them.
fn custom_target_warnings(program: &[Statement], script_name: &str, warnings: &mut Vec<String>) {
    let (mut reads, mut targets) = (Vec::new(), Vec::new());
    program_names(program, &mut reads, &mut targets);
    let mut seen = BTreeSet::new();
    for target in targets {
        if script::is_custom_name(target) && seen.insert(target) {
            warnings.push(format!(
                "The script \"{script_name}\" sets \"{target}\", but custom tags are not written; it was skipped."
            ));
        }
    }
}

/// The tags one file should end up with.
pub struct TagPlan {
    /// What to write: changed fields only.
    pub updates: TagUpdates,
    /// Every tag field after the plan, for display and naming.
    pub desired: BTreeMap<String, Vec<String>>,
    pub mutations: Vec<FieldMutation>,
    pub warnings: Vec<String>,
    /// Native items outside the managed fields a scrub removes, with the
    /// values they held.
    pub scrubbed: Vec<(String, Vec<String>)>,
    /// Genre sources that could not be asked.
    pub deferred: Vec<String>,
}

/// One file as tag planning sees it.
#[derive(Clone, Copy)]
pub struct FileInput<'a> {
    pub release: &'a Release,
    pub track: &'a ReleaseTrack,
    /// The file's tags now.
    pub doc: &'a TagDocument,
    pub format: &'a str,
    /// The file starts as a pure ID3v2.3 tag: single-valued writes stay
    /// ID3v2.3 (narrowing dates to `TYER`/`TDAT`/`TIME` and `TORY`), while
    /// writes with multiple values on a text or `TXXX` frame other than `TSRC`
    /// upgrade it to ID3v2.4.
    pub id3v23: bool,
    /// False for containers the writer cannot tag.
    pub writable: bool,
    pub overrides: &'a crate::management::planner::Overrides,
    /// What the outside sources said about the album.
    pub extras: &'a crate::management::enrich::AlbumExtras,
    /// The library track the file is.
    pub track_id: &'a str,
    /// What LRCLIB said about the file's lyrics.
    pub lyrics: &'a crate::management::enrich::LyricsAnswer,
}

/// Whether preserved fields keep the file's genres untouched.
pub(in crate::management) fn genre_kept(profile: &LibraryManagementProfile) -> bool {
    profile
        .metadata
        .preserve_fields
        .iter()
        .any(|name| name == "genre")
}

/// Whether the plain-lyrics rule is already met without asking LRCLIB: plain
/// lyrics are off, or "Preserve existing" is on and the file has lyrics.
pub(in crate::management) fn plain_lyrics_met(
    settings: &LyricsManagementSettings,
    doc: &TagDocument,
) -> bool {
    !settings.enabled
        || !settings.write_plain
        || (settings.preserve_existing
            && doc
                .managed
                .field_or_spelling(TagField::Lyrics)
                .is_some_and(|values| values.iter().any(|value| !value.trim().is_empty())))
}

/// Plan the tags for one file from its edition, the profile and its
/// scripts. `writable` is false for containers the writer cannot tag:
/// their tags are left as they are and the plan says so.
pub fn plan_tags(
    pinned: &PinnedProfile,
    scripts: &CompiledScripts,
    file: &FileInput<'_>,
) -> Result<TagPlan, ItemReason> {
    let FileInput {
        release,
        track,
        doc,
        format,
        id3v23,
        writable,
        overrides,
        extras,
        track_id,
        lyrics,
    } = *file;
    let profile: &LibraryManagementProfile = &pinned.profile;
    let mut desired: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for field in TagField::ALL {
        let values = current(doc, field);
        if !values.is_empty() {
            desired.insert(field.name().to_owned(), values);
        }
    }
    let before = desired.clone();
    let mut warnings = Vec::new();
    let mut deferred: Vec<String> = Vec::new();
    let genre_kept = genre_kept(profile);
    let local = crate::management::custom::is_local(release);
    let custom = crate::management::custom::is_custom(release);
    const LOCAL_SKIPPED_MBIDS: [TagField; 7] = [
        TagField::MusicBrainzReleaseId,
        TagField::MusicBrainzReleaseTrackId,
        TagField::MusicBrainzReleaseGroupId,
        TagField::MusicBrainzRecordingId,
        TagField::MusicBrainzArtistId,
        TagField::MusicBrainzAlbumArtistId,
        TagField::MusicBrainzWorkId,
    ];
    let mut section_fields: BTreeSet<TagField> = BTreeSet::new();
    let local_genre_allowed = local
        && profile.genres.enabled
        && !genre_kept
        && profile.genres.sources.contains(&GenreSource::ExistingLocal);
    if (!local && profile.genres.enabled && !genre_kept) || local_genre_allowed {
        section_fields.insert(TagField::Genre);
        let existing = desired.get("genre").cloned().unwrap_or_default();
        let mut genre_settings = Cow::Borrowed(&profile.genres);
        if local {
            // Unmatched local albums normalize existing tags only so remote
            // sources like ListenBrainz never falsely defer.
            genre_settings.to_mut().sources = vec![GenreSource::ExistingLocal];
        }
        if matches!(format, "m4a" | "aac" | "wav")
            && profile.genres.write_primary_only_for_constrained_formats
        {
            genre_settings.to_mut().maximum_count = 1;
        }
        if custom {
            // A custom edition keeps its files' genres.
            genre_settings.to_mut().mode = GenreMode::FillMissing;
        }
        let projection = crate::management::genre::project_with_rules(
            &genre_settings,
            &scripts.genres,
            release,
            &extras.genres,
            &existing,
        );
        for source in &projection.deferred {
            // A plan that did not ask the source only lists it as deferred.
            if *source == "listenbrainz"
                && extras
                    .unasked
                    .contains(crate::management::enrich::Source::Listenbrainz)
            {
                continue;
            }
            let name = match *source {
                "listenbrainz" => "ListenBrainz",
                _ => "Last.fm",
            };
            warnings.push(crate::management::enrich::genres_unanswered(
                name,
                projection.preserved_existing,
            ));
        }
        deferred = projection
            .deferred
            .iter()
            .map(|source| (*source).to_owned())
            .collect();
        if !projection.preserved_existing && !projection.genres.is_empty() {
            desired.insert("genre".to_owned(), projection.genres);
        }
    }
    let lyrics_settings = &profile.enrichment.lyrics;
    if lyrics_settings.enabled && lyrics_settings.write_plain {
        section_fields.insert(TagField::Lyrics);
        if !plain_lyrics_met(lyrics_settings, doc)
            && let crate::management::enrich::LyricsAnswer::Found(found) = lyrics
            && let Some(plain) = &found.plain
        {
            desired.insert(TagField::Lyrics.name().to_owned(), vec![plain.clone()]);
        }
    }
    let file_extras = extras.files.get(track_id);
    let replaygain_note = extras
        .replaygain_track_notes
        .get(track_id)
        .map(String::as_str)
        .or(extras.replaygain_note.as_deref());
    section_fields.extend(replaygain(
        profile,
        overrides,
        file_extras.and_then(|extra| extra.replaygain.as_ref()),
        replaygain_note,
        extras
            .unasked
            .contains(crate::management::enrich::Source::Replaygain)
            && extras.replaygain_deferred.contains(track_id),
        &mut desired,
        &mut warnings,
    )?);
    // Saved overrides win over sections, the edition, and scripts. With Write
    // tags off, apply only overrides for fields an active section answered for.
    let mut overridden: BTreeSet<&'static str> = BTreeSet::new();
    for (field, mode, values) in &overrides.fields {
        if local && LOCAL_SKIPPED_MBIDS.contains(field) {
            continue;
        }
        if !profile.metadata.enabled && !section_fields.contains(field) {
            continue;
        }
        let name = field.name();
        let value = match mode.as_str() {
            "replace" if has_non_empty(Some(values.as_slice())) => values.clone(),
            "replace" | "clear" => Vec::new(),
            _ => before.get(name).cloned().unwrap_or_default(),
        };
        desired.insert(name.to_owned(), value);
        overridden.insert(name);
    }
    if profile.metadata.enabled {
        let synthetic = crate::management::custom::is_synthetic(release);
        let naming = artist_naming(profile, release);
        // Artist fields whose names were not fetched are left out, and
        // keep the file's values below, never cleared.
        let (mut canonical, unresolved) = if local {
            (BTreeMap::new(), Vec::new())
        } else {
            picard::named_release_tags(release, track, &naming)
        };
        // Credits come from the recording's MusicBrainz relationships;
        // without them (not fetched, or fetched for another recording) a
        // credit field is left alone, never cleared.
        let relations = if synthetic {
            None
        } else {
            release.track_relations(track)
        };
        if let Some(relations) = relations {
            canonical.extend(picard::credit_tags(
                relations,
                &naming,
                crate::management::enrich::other_roles(profile),
            ));
        }
        // Credits stored before the "Other roles" were fetched (used when
        // their refetch failed) do not say the track has none.
        let other_roles_fetched = release.recording_relations.as_ref().is_some_and(|stored| {
            stored.version >= crate::management::enrich::OTHER_ROLES_RELATIONS_VERSION
        });
        // AcoustID values come from the file's audio. These fields never
        // clear, so a value not worked out leaves the file's alone.
        if let Some(found) = file_extras {
            for (field, value) in [
                (TagField::AcoustIdFingerprint, &found.acoustid_print),
                (TagField::AcoustIdId, &found.acoustid_id),
            ] {
                if let Some(value) = value {
                    canonical.insert(field.name().to_owned(), vec![value.clone()]);
                }
            }
        }
        warnings.extend(
            extras
                .acoustid_notes
                .iter()
                .filter(|(track, _)| track == track_id)
                .map(|(_, note)| note.clone()),
        );
        let mut credits_missing = false;
        let mut names_missing = false;
        let mut preserved: BTreeSet<&str> = profile
            .metadata
            .preserve_fields
            .iter()
            .filter_map(|name| target(name).map(TagField::name))
            .collect();
        preserved.extend(overridden);
        if genre_kept {
            preserved.insert(TagField::Genre.name());
        }
        if custom {
            // A custom edition has no release behind it: the file keeps
            // whatever release ids it holds (v2's custom release claims).
            preserved.insert(TagField::MusicBrainzReleaseId.name());
            preserved.insert(TagField::MusicBrainzReleaseTrackId.name());
        }
        if local {
            // Unmatched local-tags planning never writes or clears MusicBrainz
            // identifiers, nor overwrites existing file tags from missing canonicals.
            for field in LOCAL_SKIPPED_MBIDS {
                preserved.insert(field.name());
            }
        }
        for managed in &profile.metadata.fields {
            let Some(field) = target(&managed.field) else {
                continue;
            };
            if preserved.contains(field.name()) {
                continue;
            }
            if local {
                // Only audio-derived AcoustID fields (inserted into `canonical`
                // above) may be applied; all other local file tags stay intact.
                if let Some(values) = canonical.get(field.name())
                    && let Some(next) = mode_value(
                        managed.mode,
                        false,
                        &desired.get(field.name()).cloned().unwrap_or_default(),
                        Some(values),
                    )
                {
                    desired.insert(field.name().to_owned(), next);
                }
                continue;
            }
            if unresolved.contains(&field) {
                names_missing |= !matches!(managed.mode, FieldMode::Disabled | FieldMode::Preserve);
                continue;
            }
            if let Some(asked) = crate::management::enrich::credit_asked(profile, &managed.field) {
                // Custom editions and roles the Relationships settings
                // leave out keep the file's credits.
                if synthetic || !asked {
                    continue;
                }
                if relations.is_none() {
                    credits_missing |= extras.credits
                        != crate::management::enrich::Credits::NotAsked
                        && !matches!(managed.mode, FieldMode::Disabled | FieldMode::Preserve);
                    continue;
                }
                if !other_roles_fetched
                    && crate::management::enrich::other_role_field(&managed.field)
                {
                    continue;
                }
                // A medley's work has no one title: the file keeps its own.
                if field == TagField::Work && relations.is_some_and(|found| found.works.len() > 1) {
                    continue;
                }
            }
            let existing = desired.get(field.name()).cloned().unwrap_or_default();
            if id3v23
                && save::joined_on_v23(field)
                && let Some(values) = canonical.get(field.name())
            {
                if let Some(values) = joined_mode_value(
                    managed.mode,
                    managed.clear_when_canonical_missing,
                    &existing,
                    values,
                ) {
                    desired.insert(field.name().to_owned(), values);
                }
                continue;
            }
            if let Some(values) = mode_value(
                managed.mode,
                managed.clear_when_canonical_missing,
                &existing,
                canonical.get(field.name()),
            ) {
                desired.insert(field.name().to_owned(), values);
            }
        }
        if credits_missing && extras.credits == crate::management::enrich::Credits::Ready {
            // Fetched within the week, yet not for this track's recording
            // (or a work came without its credits): asking again gives
            // the same, so the file keeps its credits and is not held.
            tracing::info!(
                release = release.id,
                track = track.id,
                "MusicBrainz credits do not cover this track's recording; its credits are kept"
            );
            warnings.push(
                "MusicBrainz now lists this track differently; its credits and work are left as \
                 they are until it is identified again."
                    .to_owned(),
            );
        } else if credits_missing {
            if extras.automatic {
                return Err(credits_unavailable());
            }
            // A plan that did not ask MusicBrainz only lists it as deferred.
            if !extras
                .unasked
                .contains(crate::management::enrich::Source::Musicbrainz)
            {
                warnings.push(
                    "MusicBrainz credits could not be read, so the file keeps its credits and \
                     work."
                        .to_owned(),
                );
            }
        }
        if names_missing && extras.names == crate::management::enrich::Credits::Ready {
            // Fetched just now or within the week, yet without an artist
            // the stored credits name: MusicBrainz changed the credit
            // since identification, and asking again gives the same.
            tracing::info!(
                release = release.id,
                "MusicBrainz no longer credits an artist the stored edition names; \
                 the artist tags are kept"
            );
            warnings.push(
                "MusicBrainz now credits this release differently; its artist tags are left as \
                 they are until it is identified again."
                    .to_owned(),
            );
        } else if names_missing && extras.names != crate::management::enrich::Credits::NotAsked {
            if extras.automatic {
                return Err(names_unavailable());
            }
            if !extras
                .unasked
                .contains(crate::management::enrich::Source::Musicbrainz)
            {
                warnings.push(
                    "MusicBrainz artist names could not be read, so the file keeps its artist \
                     tags."
                        .to_owned(),
                );
            }
        }
        let mut protected: BTreeSet<String> =
            preserved.iter().map(|name| (*name).to_owned()).collect();
        // A script spelling of a protected field is protected too.
        for (spelling, field) in FIELD_SPELLINGS {
            if protected.contains(field.name()) {
                protected.insert(spelling.to_owned());
            }
        }
        for (script, program) in &scripts.tagging {
            let program = program
                .as_ref()
                .map_err(|fault| reasons::script_failed(&script.name, &fault.to_string()))?;
            let custom = custom_variables(program, &doc.custom);
            let refresh =
                move |fields: &BTreeMap<String, Vec<String>>| tagging_variables(fields, &custom);
            custom_target_warnings(program, &script.name, &mut warnings);
            script::run_tagging(
                program,
                &mut desired,
                &protected,
                &refresh,
                &mut script::Budget::default(),
            )
            .map_err(|fault| reasons::script_failed(&script.name, &fault.to_string()))?;
            fold_script_names(&mut desired, &script.name, &mut warnings);
        }
    }
    desired.retain(|_, values| !values.is_empty());
    let mut updates = TagUpdates::new();
    let mut mutations = Vec::new();
    let mut already_held_v23: Vec<(String, Vec<String>)> = Vec::new();
    let mut v23_narrowed: Vec<(String, TagField, Vec<String>, Vec<String>)> = Vec::new();
    let names: BTreeSet<&String> = before.keys().chain(desired.keys()).collect();
    for name in names {
        let old = before.get(name).cloned().unwrap_or_default();
        let new = desired.get(name).cloned().unwrap_or_default();
        if old == new {
            continue;
        }
        let Some(field) = TagField::from_name(name) else {
            continue;
        };
        // Defer fields whose narrowed v2.3 form (`TORY`, `TYER`/`TDAT`/`TIME`)
        // already matches the file until we know whether accepted multi-valued
        // edits will upgrade this file to ID3v2.4.
        if id3v23 && old == save::as_v23_holds(field, &new) {
            v23_narrowed.push((name.clone(), field, old, new));
            continue;
        }
        if doc.opaque.contains(name) {
            warnings.push(format!(
                "\"{name}\" holds a value in a form undo could not put back, so it is left as it is."
            ));
            continue;
        }
        // MP4 has no home for some fields (performer, arranger).
        let homeless = format == "m4a" && field.mp4().is_none();
        if !new.is_empty() && (homeless || !save::accepts(&TagEdit::new(field, new.clone()))) {
            warnings.push(format!(
                "\"{name}\" cannot hold {} in a {} file, so it is left as it is.",
                new.join("; "),
                format.to_uppercase()
            ));
            continue;
        }
        mutations.push(FieldMutation {
            name: name.clone(),
            operation: if new.is_empty() { "clear" } else { "set" }.to_owned(),
            before: json_value(&old),
            after: json_value(&new),
        });
        updates.insert(TagTarget::Field(field), new);
    }
    // Scrubbing: every native item outside the managed
    // fields goes, except the ones the profile preserves and v2's other
    // managed spellings, which always stay. The values are recorded in
    // the before-state, so undo and a baseline restore put them back.
    let mut scrubbed = Vec::new();
    if profile.metadata.enabled && profile.metadata.scrub_unmanaged_tags {
        let preserved = scrub_preserved(profile);
        for (key, values) in &doc.custom {
            if !scrub_removes(&preserved, key) {
                continue;
            }
            let target = TagTarget::Native(key.clone());
            mutations.push(FieldMutation {
                name: target.name(),
                operation: "clear".to_owned(),
                before: json_value(values),
                after: serde_json::Value::Null,
            });
            updates.insert(target, Vec::new());
            scrubbed.push((key.clone(), values.clone()));
        }
    }
    if !writable && !updates.is_empty() {
        warnings.push(format!(
            "Tags cannot be written to {} files, so only the file's path is managed.",
            format.to_uppercase()
        ));
        updates = TagUpdates::new();
        mutations.clear();
        scrubbed.clear();
    }
    let upgrades_to_v24 = id3v23
        && writable
        && updates.iter().any(|update| {
            matches!(
                update,
                TagUpdate::Field { field, values }
                    if values.len() > 1 && save::joined_on_v23(field)
            )
        });
    for (name, field, old, new) in v23_narrowed {
        if !upgrades_to_v24 {
            already_held_v23.push((name, new));
            continue;
        }
        if doc.opaque.contains(&name) {
            warnings.push(format!(
                "\"{name}\" holds a value in a form undo could not put back, so it is left as it is."
            ));
            continue;
        }
        let homeless = format == "m4a" && field.mp4().is_none();
        if !new.is_empty() && (homeless || !save::accepts(&TagEdit::new(field, new.clone()))) {
            warnings.push(format!(
                "\"{name}\" cannot hold {} in a {} file, so it is left as it is.",
                new.join("; "),
                format.to_uppercase()
            ));
            continue;
        }
        mutations.push(FieldMutation {
            name,
            operation: if new.is_empty() { "clear" } else { "set" }.to_owned(),
            before: json_value(&old),
            after: json_value(&new),
        });
        updates.insert(TagTarget::Field(field), new);
    }
    // What the file holds after the write: skipped fields keep their value,
    // while date fields already held in ID3v2.3's narrowed form keep their
    // planned full date form for naming scripts.
    let mut desired = before;
    for (name, values) in already_held_v23 {
        if values.is_empty() {
            desired.remove(&name);
        } else {
            desired.insert(name, values);
        }
    }
    for update in updates.iter() {
        if let TagUpdate::Field { field, values } = update {
            if values.is_empty() {
                desired.remove(field.name());
            } else {
                desired.insert(field.name().to_owned(), values.to_vec());
            }
        }
    }
    Ok(TagPlan {
        updates,
        desired,
        mutations,
        warnings,
        scrubbed,
        deferred,
    })
}

/// An automatic run's file whose MusicBrainz credits could not be read:
/// it is written once they can be, never with its credits left stale.
fn credits_unavailable() -> ItemReason {
    ItemReason {
        code: "METADATA_UNAVAILABLE".to_owned(),
        message: "MusicBrainz credits for this file could not be read, so it was not written."
            .to_owned(),
        action: "Automatic management looks again by itself; a preview by hand writes the other \
                 fields and keeps the file's credits."
            .to_owned(),
    }
}

/// An automatic run's file whose artist names could not be read from
/// MusicBrainz: it is written once they can be.
fn names_unavailable() -> ItemReason {
    ItemReason {
        code: "METADATA_UNAVAILABLE".to_owned(),
        message: "MusicBrainz artist names for this file could not be read, so it was not written."
            .to_owned(),
        action: "Automatic management looks again by itself; a preview by hand writes the other \
                 fields and keeps the file's artist tags."
            .to_owned(),
    }
}
