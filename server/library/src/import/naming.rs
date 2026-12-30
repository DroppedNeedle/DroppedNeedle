//! Where an imported file goes: the library's import naming script,
//! rendered by the one script language (`management::script`) over the
//! variables Library Management names files with, built from the tags the
//! import writes. Callers with a destination folder pass its
//! `PathCompatibilitySettings` via [`render_with`]; [`render`] uses defaults.

use droppedneedle_kernel::runtime_config::sections::{ExtensionCase, PathCompatibilitySettings};
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::management::profile::{
    NamingFacts, artist_disambiguations, is_multi_disc, naming_variables, primary_album_artist,
    release_types,
};
use crate::management::script::{ScriptFault, Value, Variables, cased_extension, render_path};
use crate::management::settings::validate_naming_language;
use crate::matching::model::{CreditedArtist, ReleaseMedium, VARIOUS_ARTISTS_MBID};
use crate::matching::{Release, ReleaseTrack};
use crate::tags::picard::{ArtistNaming, release_tags};
use crate::tags::read::HeaderInfo;

/// The variables an imported file's name is made from. `format` is the
/// file's lowercase extension and `header` what its stream headers say.
pub fn variables(
    release: &Release,
    track: &ReleaseTrack,
    format: &str,
    header: &HeaderInfo,
) -> Variables {
    variables_with_extension_case(release, track, format, header, ExtensionCase::Preserve)
}

/// Like [`variables`], applying `extension_case` to `{ext}` / `{extension}`.
pub fn variables_with_extension_case(
    release: &Release,
    track: &ReleaseTrack,
    format: &str,
    header: &HeaderInfo,
    extension_case: ExtensionCase,
) -> Variables {
    let fields = release_tags(release, track);
    let medium = release
        .media
        .iter()
        .find(|medium| medium.position == track.disc);
    let (album_artist_disambiguation, artist_disambiguation) =
        artist_disambiguations(release, track);
    let extension = cased_extension(format, extension_case);
    let facts = NamingFacts {
        extension: &extension,
        codec: format,
        bit_rate: header.bitrate_kbps.map(i64::from),
        sample_rate: header.sample_rate.map(i64::from),
        bit_depth: header.bit_depth.map(i64::from),
        medium_format: medium
            .and_then(|medium| medium.format.clone())
            .unwrap_or_default(),
        medium_number: i64::from(track.disc),
        album_disambiguation: release.disambiguation.clone().unwrap_or_default(),
        album_artist_disambiguation,
        artist_disambiguation,
        // Names as credited never need a lookup, so this is always known.
        primary_album_artist: primary_album_artist(release, &ArtistNaming::credited())
            .unwrap_or_default(),
        release_types: release_types(release),
        is_multi_disc: is_multi_disc(release),
    };
    naming_variables(&fields, &facts)
}

/// The relative path `script` gives a file under the root at `root`,
/// cleaned with Library Management's default path settings. The file name
/// must be a name followed by `.{ext}`: a file without its audio
/// extension could be neither placed nor scanned.
pub fn render(script: &str, variables: &Variables, root: &str) -> Result<String, ScriptFault> {
    render_with(
        script,
        variables,
        &PathCompatibilitySettings::default(),
        root,
    )
}

/// Like [`render`], cleaning the path with `compat` instead of defaults.
pub fn render_with(
    script: &str,
    variables: &Variables,
    compat: &PathCompatibilitySettings,
    root: &str,
) -> Result<String, ScriptFault> {
    let path = render_path(script, variables, compat, root)?;
    let ext = variables.get("ext").map(Value::text).unwrap_or_default();
    let file_name = path.rsplit('/').next().unwrap_or_default();
    let named = file_name
        .len()
        .checked_sub(ext.len() + 1)
        .filter(|stem| *stem > 0)
        .and_then(|stem| file_name.get(stem..))
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(&format!(".{ext}")));
    if !named {
        return Err(ScriptFault {
            message: format!("The file name must end in .{ext}."),
            line: 1,
            column: 1,
            path_too_long: false,
        });
    }
    Ok(path)
}

/// The built-in example albums scripts and path rules are shown against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExampleAlbum {
    OneDisc,
    TwoDiscs,
    NameShared,
    Single,
    Ep,
    Live,
    Demo,
    Soundtrack,
    Compilation,
}

impl ExampleAlbum {
    pub const ALL: [Self; 3] = [Self::OneDisc, Self::TwoDiscs, Self::NameShared];

    pub const NAMING_RULES: [Self; 8] = [
        Self::OneDisc,
        Self::TwoDiscs,
        Self::Single,
        Self::Ep,
        Self::Live,
        Self::Demo,
        Self::Soundtrack,
        Self::Compilation,
    ];
}

/// One example track: its release, the file it comes as, and a tag the
/// file holds besides the release's.
pub struct ExampleTrack {
    pub release: Release,
    pub track: ReleaseTrack,
    pub format: &'static str,
    pub header: HeaderInfo,
    pub comment: &'static str,
}

impl ExampleTrack {
    /// The variables a naming script reads for this track.
    pub fn variables(&self) -> Variables {
        self.variables_with_extension_case(ExtensionCase::Preserve)
    }

    /// The variables a naming script reads for this track with `extension_case`
    /// applied to `{ext}` and `{extension}`.
    pub fn variables_with_extension_case(&self, extension_case: ExtensionCase) -> Variables {
        variables_with_extension_case(
            &self.release,
            &self.track,
            self.format,
            &self.header,
            extension_case,
        )
    }
}

fn artist(id: &str, name: &str, disambiguation: Option<&str>) -> CreditedArtist {
    CreditedArtist {
        id: id.to_owned(),
        name: name.to_owned(),
        sort_name: Some(name.to_owned()),
        join: String::new(),
        disambiguation: disambiguation.map(str::to_owned),
    }
}

fn medium(position: u32, track_count: u32) -> ReleaseMedium {
    ReleaseMedium {
        position,
        format: Some("CD".to_owned()),
        track_count,
        ..ReleaseMedium::default()
    }
}

fn lossless() -> HeaderInfo {
    HeaderInfo {
        bitrate_kbps: Some(1000),
        sample_rate: Some(44_100),
        bit_depth: Some(16),
        ..HeaderInfo::default()
    }
}

/// The track an example album is shown with. The first album's ids are
/// MusicBrainz's; the ids of the second and third are made up.
pub fn example_track(album: ExampleAlbum) -> ExampleTrack {
    let (release, track, format, header, comment) = match album {
        ExampleAlbum::OneDisc => {
            let track = ReleaseTrack {
                title: "Paranoid Android".to_owned(),
                disc: 1,
                position: 2,
                absolute_position: 2,
                ..ReleaseTrack::default()
            };
            let release = Release {
                release_group_id: "b1392450-e666-3926-a536-22c65f834433".to_owned(),
                title: "OK Computer".to_owned(),
                artists: vec![artist(
                    "a74b1b7f-71a5-4011-9441-d0b5e4122711",
                    "Radiohead",
                    None,
                )],
                date: Some("1997-05-21".to_owned()),
                original_date: Some("1997-05-21".to_owned()),
                primary_type: Some("Album".to_owned()),
                labels: vec!["Parlophone".to_owned()],
                media: vec![medium(1, 12)],
                tracks: vec![track.clone()],
                ..Release::default()
            };
            (release, track, "flac", lossless(), "Ripped with EAC")
        }
        ExampleAlbum::TwoDiscs => {
            let track = ReleaseTrack {
                title: "Bodies".to_owned(),
                disc: 2,
                position: 2,
                absolute_position: 16,
                ..ReleaseTrack::default()
            };
            let release = Release {
                release_group_id: "00000000-0000-4000-8000-000000000002".to_owned(),
                title: "Mellon Collie and the Infinite Sadness".to_owned(),
                artists: vec![artist(
                    "00000000-0000-4000-8000-000000000005",
                    "The Smashing Pumpkins",
                    None,
                )],
                date: Some("2012-12-04".to_owned()),
                original_date: Some("1995-10-23".to_owned()),
                primary_type: Some("Album".to_owned()),
                labels: vec!["Virgin".to_owned()],
                media: vec![medium(1, 14), medium(2, 14)],
                tracks: vec![track.clone()],
                disambiguation: Some("remastered".to_owned()),
                ..Release::default()
            };
            (release, track, "flac", lossless(), "")
        }
        ExampleAlbum::NameShared => {
            let track = ReleaseTrack {
                title: "Under My Wheels".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                ..ReleaseTrack::default()
            };
            let release = Release {
                release_group_id: "00000000-0000-4000-8000-000000000003".to_owned(),
                title: "Killer".to_owned(),
                artists: vec![artist(
                    "00000000-0000-4000-8000-000000000004",
                    "Alice Cooper",
                    Some("1964-1975 American rock band"),
                )],
                date: Some("1971-11-27".to_owned()),
                original_date: Some("1971-11-27".to_owned()),
                primary_type: Some("Album".to_owned()),
                labels: vec!["Warner Bros. Records".to_owned()],
                media: vec![medium(1, 8)],
                tracks: vec![track.clone()],
                ..Release::default()
            };
            let header = HeaderInfo {
                bitrate_kbps: Some(320),
                sample_rate: Some(44_100),
                ..HeaderInfo::default()
            };
            (release, track, "mp3", header, "")
        }
        ExampleAlbum::Single => {
            let track = ReleaseTrack {
                title: "Creep".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                ..ReleaseTrack::default()
            };
            let release = Release {
                release_group_id: "00000000-0000-4000-8000-000000000006".to_owned(),
                title: "Creep".to_owned(),
                artists: vec![artist(
                    "a74b1b7f-71a5-4011-9441-d0b5e4122711",
                    "Radiohead",
                    None,
                )],
                date: Some("1992-09-21".to_owned()),
                original_date: Some("1992-09-21".to_owned()),
                primary_type: Some("Single".to_owned()),
                labels: vec!["Parlophone".to_owned()],
                media: vec![medium(1, 4)],
                tracks: vec![track.clone()],
                ..Release::default()
            };
            (release, track, "flac", lossless(), "")
        }
        ExampleAlbum::Ep => {
            let track = ReleaseTrack {
                title: "My Iron Lung".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                ..ReleaseTrack::default()
            };
            let release = Release {
                release_group_id: "00000000-0000-4000-8000-000000000007".to_owned(),
                title: "My Iron Lung".to_owned(),
                artists: vec![artist(
                    "a74b1b7f-71a5-4011-9441-d0b5e4122711",
                    "Radiohead",
                    None,
                )],
                date: Some("1994-09-26".to_owned()),
                original_date: Some("1994-09-26".to_owned()),
                primary_type: Some("EP".to_owned()),
                labels: vec!["Parlophone".to_owned()],
                media: vec![medium(1, 8)],
                tracks: vec![track.clone()],
                ..Release::default()
            };
            (release, track, "flac", lossless(), "")
        }
        ExampleAlbum::Live => {
            let track = ReleaseTrack {
                title: "Folsom Prison Blues".to_owned(),
                disc: 2,
                position: 1,
                absolute_position: 17,
                ..ReleaseTrack::default()
            };
            let release = Release {
                release_group_id: "00000000-0000-4000-8000-000000000008".to_owned(),
                title: "At Folsom Prison".to_owned(),
                artists: vec![artist(
                    "00000000-0000-4000-8000-000000000010",
                    "Johnny Cash",
                    None,
                )],
                date: Some("2008-10-14".to_owned()),
                original_date: Some("1968-05-01".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: vec!["Live".to_owned()],
                labels: vec!["Columbia".to_owned()],
                media: vec![medium(1, 16), medium(2, 16)],
                tracks: vec![track.clone()],
                ..Release::default()
            };
            (release, track, "flac", lossless(), "")
        }
        ExampleAlbum::Demo => {
            let track = ReleaseTrack {
                title: "Hit the Lights".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                ..ReleaseTrack::default()
            };
            let release = Release {
                release_group_id: "00000000-0000-4000-8000-000000000009".to_owned(),
                title: "No Life 'til Leather".to_owned(),
                artists: vec![artist(
                    "00000000-0000-4000-8000-000000000011",
                    "Metallica",
                    None,
                )],
                date: Some("1982-07-01".to_owned()),
                original_date: Some("1982-07-01".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: vec!["Demo".to_owned()],
                media: vec![ReleaseMedium {
                    position: 1,
                    format: Some("Cassette".to_owned()),
                    track_count: 7,
                    ..ReleaseMedium::default()
                }],
                tracks: vec![track.clone()],
                ..Release::default()
            };
            (release, track, "flac", lossless(), "")
        }
        ExampleAlbum::Soundtrack => {
            let track = ReleaseTrack {
                title: "Main Titles".to_owned(),
                disc: 1,
                position: 1,
                absolute_position: 1,
                ..ReleaseTrack::default()
            };
            let release = Release {
                release_group_id: "00000000-0000-4000-8000-000000000014".to_owned(),
                title: "Blade Runner".to_owned(),
                artists: vec![artist(
                    "00000000-0000-4000-8000-000000000012",
                    "Vangelis",
                    None,
                )],
                date: Some("1994-06-06".to_owned()),
                original_date: Some("1994-06-06".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: vec!["Soundtrack".to_owned()],
                labels: vec!["EastWest".to_owned()],
                media: vec![medium(1, 12)],
                tracks: vec![track.clone()],
                ..Release::default()
            };
            (release, track, "flac", lossless(), "")
        }
        ExampleAlbum::Compilation => {
            let track = ReleaseTrack {
                title: "Action Woman".to_owned(),
                artists: vec![artist(
                    "00000000-0000-4000-8000-000000000013",
                    "The Litter",
                    None,
                )],
                disc: 1,
                position: 1,
                absolute_position: 1,
                ..ReleaseTrack::default()
            };
            let release = Release {
                release_group_id: "00000000-0000-4000-8000-000000000015".to_owned(),
                title: "Pebbles, Volume 1".to_owned(),
                artists: vec![artist(VARIOUS_ARTISTS_MBID, "Various Artists", None)],
                date: Some("1979-01-01".to_owned()),
                original_date: Some("1979-01-01".to_owned()),
                primary_type: Some("Album".to_owned()),
                secondary_types: vec!["Compilation".to_owned()],
                labels: vec!["BFD Records".to_owned()],
                media: vec![medium(1, 16)],
                tracks: vec![track.clone()],
                ..Release::default()
            };
            (release, track, "flac", lossless(), "")
        }
    };
    ExampleTrack {
        release,
        track,
        format,
        header,
        comment,
    }
}

/// Rich and all-optional-blank sample contexts for dual-context naming script
/// validation so scripts that only work when optional tags are populated
/// (such as a blank optional leaf filename) are rejected at save time.
pub(crate) fn validation_contexts() -> [Variables; 2] {
    let mut rich = example_track(ExampleAlbum::TwoDiscs).variables();
    for (name, sample) in [
        ("disc_subtitle", "Twilight to Starlight"),
        ("albumartist_disambiguation", "US rock band"),
        ("artist_disambiguation", "US rock band"),
        ("genre", "Alternative Rock"),
        ("primary_genre", "Alternative Rock"),
        ("secondary_release_type", "Live"),
        ("barcode", "724384086121"),
        ("asin", "B000002TPF"),
        ("isrc", "USVI29500001"),
        ("comment", "Remastered"),
        ("release_status", "official"),
        ("release_country", "US"),
        ("artwork_type", "front"),
        ("artwork_comment", "Cover"),
        ("artwork_extension", "jpg"),
        ("artwork_format", "jpeg"),
    ] {
        let empty = rich
            .get(name)
            .is_none_or(|value| value.text().trim().is_empty());
        if empty {
            rich.insert(name.to_owned(), Value::Text(sample.to_owned()));
        }
    }
    for (name, sample) in [
        ("genres", "Alternative Rock"),
        ("secondary_release_types", "Live"),
    ] {
        let empty = match rich.get(name) {
            Some(Value::List(items)) => items.is_empty(),
            _ => true,
        };
        if empty {
            rich.insert(name.to_owned(), Value::List(vec![sample.to_owned()]));
        }
    }

    const CORE_VARS: &[&str] = &[
        "albumartist",
        "album_artist",
        "album_artist_display",
        "album_artists",
        "primary_album_artist",
        "initial",
        "artist",
        "artist_display",
        "artists",
        "album",
        "title",
        "track",
        "track_number",
        "total_tracks",
        "disc",
        "disc_number",
        "total_discs",
        "medium_number",
        "is_multi_disc",
        "ext",
        "extension",
        "codec",
    ];
    const LIST_VARS: &[&str] = &[
        "secondary_release_types",
        "genres",
        "artist_sorts",
        "album_artist_sorts",
    ];
    let mut blank = example_track(ExampleAlbum::OneDisc).variables();
    for name in crate::management::settings::naming_variables() {
        if CORE_VARS.contains(&name) {
            continue;
        }
        let value = if LIST_VARS.contains(&name) {
            Value::List(Vec::new())
        } else if name == "bitrate" {
            Value::Int(0)
        } else if matches!(name, "sample_rate" | "bit_depth") {
            Value::Null
        } else {
            Value::Text(String::new())
        };
        blank.insert(name.to_owned(), value);
    }

    [rich, blank]
}

/// The path `script` gives the first example track, shown under the
/// setting and checked on save.
pub fn example(script: &str) -> Result<String, ScriptFault> {
    let example = example_track(ExampleAlbum::OneDisc);
    render(script, &example.variables(), "/music")
}

/// Check a naming script a person saves: it passes the checks every
/// naming script passes, and places both the rich and all-optional-blank
/// example tracks.
pub fn check(script: &str) -> Result<(), SettingsError> {
    validate_naming_language(script, "Import naming script")?;
    for context in validation_contexts() {
        render(script, &context, "/music").map_err(|fault| SettingsError::InvalidInput {
            message: format!("Import naming script: {fault}"),
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn example_albums_cover_naming_rules_and_extension_case() {
        assert_eq!(ExampleAlbum::ALL.len(), 3);
        assert_eq!(ExampleAlbum::NAMING_RULES.len(), 8);

        let ep = example_track(ExampleAlbum::Ep).variables();
        assert_eq!(
            ep.get("primary_release_type"),
            Some(&Value::Text("EP".to_owned()))
        );
        assert_eq!(
            ep.get("display_release_type"),
            Some(&Value::Text("EP".to_owned()))
        );
        assert_eq!(ep.get("is_multi_disc"), Some(&Value::Bool(false)));

        let live = example_track(ExampleAlbum::Live).variables();
        assert_eq!(
            live.get("primary_release_type"),
            Some(&Value::Text("Album".to_owned()))
        );
        assert_eq!(
            live.get("secondary_release_types"),
            Some(&Value::List(vec!["Live".to_owned()]))
        );
        assert_eq!(live.get("disc"), Some(&Value::Int(2)));
        assert_eq!(live.get("is_multi_disc"), Some(&Value::Bool(true)));

        let comp = example_track(ExampleAlbum::Compilation).variables();
        assert_eq!(comp.get("compilation"), Some(&Value::Text("1".to_owned())));
        assert_eq!(
            comp.get("secondary_release_types"),
            Some(&Value::List(vec!["Compilation".to_owned()]))
        );
        assert_eq!(
            comp.get("album_artist"),
            Some(&Value::Text("Various Artists".to_owned()))
        );
        assert_eq!(
            comp.get("artist"),
            Some(&Value::Text("The Litter".to_owned()))
        );

        let upper =
            example_track(ExampleAlbum::Single).variables_with_extension_case(ExtensionCase::Upper);
        assert_eq!(upper.get("ext"), Some(&Value::Text("FLAC".to_owned())));
        assert_eq!(
            upper.get("extension"),
            Some(&Value::Text("FLAC".to_owned()))
        );
    }

    #[test]
    fn check_validates_dual_context_and_rejects_leading_slash_and_blank_leaf() {
        // Leading optional segment is valid in both rich and all-optional-blank contexts.
        check("{release_type}/{albumartist}/{album}/{track:02d} - {title}.{ext}")
            .expect("leading optional segment passes dual-context check");

        // Literal leading slash / backslash must fail.
        assert!(check("/{albumartist}/{title}.{ext}").is_err());
        assert!(check("\\{albumartist}/{title}.{ext}").is_err());

        // Blank-leaf optional script passes a rich context but must fail dual-context validation.
        assert!(
            check("{albumartist}/{album}/{disc_subtitle}").is_err(),
            "optional leaf without fallback must fail import naming check"
        );
        assert!(
            check("{albumartist}/{album}/{disc_subtitle}.{ext}").is_err(),
            "optional leaf stem without fallback must fail import naming check"
        );
        assert!(
            validate_naming_language("{albumartist}/{album}/{disc_subtitle}", "Profile").is_err(),
            "optional leaf without fallback must fail management naming check"
        );
        assert!(
            validate_naming_language("{albumartist}/{album}/{disc_subtitle}.{ext}", "Profile")
                .is_err(),
            "optional leaf stem before .{{ext}} without fallback must fail management naming check"
        );
        assert!(
            validate_naming_language("{albumartist}/{album}/ . {ext}", "Profile").is_err(),
            "bare extension leaf after spaced dot must fail management naming check"
        );
        assert!(
            validate_naming_language("{albumartist}/{album}/.{ext}.", "Profile").is_err(),
            "bare extension leaf with trailing dot must fail management naming check"
        );
        validate_naming_language("{albumartist}/{album_disambiguation}/{title}", "Profile")
            .expect("intentionally extensionless management template must remain valid");
    }
}
