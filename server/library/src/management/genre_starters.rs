//! Curated, editable genre starter packs.
//!
//! Pure constructors with no static caches or `OnceLock`.

use droppedneedle_kernel::runtime_config::sections::{GenreAlias, GenreCasing};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// One editable starter pack of genre rules an admin can apply or merge into a profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct GenreStarterPack {
    pub id: String,
    pub name: String,
    pub description: String,
    pub collapse_subgenres: bool,
    pub casing: GenreCasing,
    pub maximum_count: i64,
    pub aliases: Vec<GenreAlias>,
    pub allowlist: Vec<String>,
    pub denylist: Vec<String>,
    pub preferred_casing: Vec<String>,
}

fn single(source: &str, target: &str) -> GenreAlias {
    GenreAlias {
        source: source.to_owned(),
        target: target.to_owned(),
        targets: Vec::new(),
    }
}

fn multi(source: &str, targets: &[&str]) -> GenreAlias {
    let list: Vec<String> = targets.iter().map(|t| (*t).to_owned()).collect();
    let first = list.first().cloned().unwrap_or_default();
    GenreAlias {
        source: source.to_owned(),
        target: first,
        targets: if list.len() > 1 { list } else { Vec::new() },
    }
}

fn common_denylist() -> Vec<String> {
    [
        "seen live",
        "favorites",
        "favourites",
        "unknown",
        "other",
        "misc",
        "none",
        "untitled",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Curated starter packs offered in Library Management -> Genres.
pub fn starter_packs() -> Vec<GenreStarterPack> {
    vec![broad_canonical_pack(), primary_subgenre_pack()]
}

fn broad_canonical_pack() -> GenreStarterPack {
    let allowlist = [
        "Rock",
        "Metal",
        "Punk Rock",
        "Pop",
        "Electronic",
        "Hip Hop",
        "R&B",
        "Soul",
        "Funk",
        "Jazz",
        "Blues",
        "Country",
        "Folk",
        "Classical",
        "Reggae",
        "Ska",
        "Latin",
        "Ambient",
        "Disco",
        "Industrial",
        "Experimental",
        "Gospel",
        "Soundtrack",
        "World",
        "Spoken Word",
        "Comedy",
        "New Age",
        "Holiday",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    let aliases = vec![
        single("rap", "Hip Hop"),
        single("hip-hop", "Hip Hop"),
        single("hiphop", "Hip Hop"),
        single("rnb", "R&B"),
        single("r & b", "R&B"),
        single("edm", "Electronic"),
        single("electronica", "Electronic"),
        single("dance", "Electronic"),
        single("punk", "Punk Rock"),
        single("hardcore", "Punk Rock"),
        single("ost", "Soundtrack"),
        single("soundtracks", "Soundtrack"),
        single("film score", "Soundtrack"),
        single("video game music", "Soundtrack"),
        single("score", "Soundtrack"),
        single("christmas", "Holiday"),
        single("christmas music", "Holiday"),
        single("xmas", "Holiday"),
        single("worldbeat", "World"),
        single("world fusion", "World"),
        single("singer-songwriter", "Folk"),
        single("bluegrass", "Country"),
        single("americana", "Country"),
        single("lounge", "Jazz"),
        single("easy listening", "Pop"),
    ];

    GenreStarterPack {
        id: "broad_canonical".to_owned(),
        name: "Broad canonical genres".to_owned(),
        description: "Rolls subgenres up into ~28 broad Title Case genres with built-in hierarchy collapsing and junk tags blocked.".to_owned(),
        collapse_subgenres: true,
        casing: GenreCasing::TitleCase,
        maximum_count: 3,
        aliases,
        allowlist,
        denylist: common_denylist(),
        preferred_casing: vec!["R&B".to_owned(), "Lo-Fi".to_owned()],
    }
}

fn primary_subgenre_pack() -> GenreStarterPack {
    let aliases = vec![
        // Rock
        multi("Pop Rock", &["Rock", "Pop Rock"]),
        multi("Alternative Rock", &["Rock", "Alternative Rock"]),
        multi("Indie Rock", &["Rock", "Indie Rock"]),
        multi("Progressive Rock", &["Rock", "Progressive Rock"]),
        multi("Psychedelic Rock", &["Rock", "Psychedelic Rock"]),
        multi("Hard Rock", &["Rock", "Hard Rock"]),
        multi("Classic Rock", &["Rock", "Classic Rock"]),
        multi("Garage Rock", &["Rock", "Garage Rock"]),
        multi("Blues Rock", &["Rock", "Blues Rock"]),
        multi("Folk Rock", &["Rock", "Folk Rock"]),
        multi("Country Rock", &["Rock", "Country Rock"]),
        multi("Southern Rock", &["Rock", "Southern Rock"]),
        multi("Stoner Rock", &["Rock", "Stoner Rock"]),
        multi("Post-Rock", &["Rock", "Post-Rock"]),
        multi("Math Rock", &["Rock", "Math Rock"]),
        multi("Noise Rock", &["Rock", "Noise Rock"]),
        multi("Art Rock", &["Rock", "Art Rock"]),
        multi("Glam Rock", &["Rock", "Glam Rock"]),
        multi("Shoegaze", &["Rock", "Shoegaze"]),
        multi("Grunge", &["Rock", "Grunge"]),
        multi("Britpop", &["Rock", "Britpop"]),
        multi("New Wave", &["Rock", "New Wave"]),
        // Punk
        multi("Punk Rock", &["Rock", "Punk Rock"]),
        multi("Post-Punk", &["Rock", "Post-Punk"]),
        multi("Pop Punk", &["Rock", "Pop Punk"]),
        multi("Hardcore Punk", &["Rock", "Hardcore Punk"]),
        multi("Post-Hardcore", &["Rock", "Post-Hardcore"]),
        multi("Emo", &["Rock", "Emo"]),
        multi("Gothic Rock", &["Rock", "Gothic Rock"]),
        // Metal
        multi("Heavy Metal", &["Metal", "Heavy Metal"]),
        multi("Death Metal", &["Metal", "Death Metal"]),
        multi("Black Metal", &["Metal", "Black Metal"]),
        multi("Thrash Metal", &["Metal", "Thrash Metal"]),
        multi("Doom Metal", &["Metal", "Doom Metal"]),
        multi("Power Metal", &["Metal", "Power Metal"]),
        multi("Progressive Metal", &["Metal", "Progressive Metal"]),
        multi("Sludge Metal", &["Metal", "Sludge Metal"]),
        multi("Folk Metal", &["Metal", "Folk Metal"]),
        multi("Viking Metal", &["Metal", "Folk Metal"]),
        multi("Symphonic Metal", &["Metal", "Symphonic Metal"]),
        multi("Gothic Metal", &["Metal", "Gothic Metal"]),
        multi("Industrial Metal", &["Metal", "Industrial Metal"]),
        multi("Alternative Metal", &["Metal", "Alternative Metal"]),
        multi("Nu Metal", &["Metal", "Nu Metal"]),
        multi("Metalcore", &["Metal", "Metalcore"]),
        multi("Deathcore", &["Metal", "Deathcore"]),
        multi("Grindcore", &["Metal", "Grindcore"]),
        // Pop
        multi("Synth-Pop", &["Pop", "Synth-Pop"]),
        multi("Dream Pop", &["Pop", "Dream Pop"]),
        multi("Indie Pop", &["Pop", "Indie Pop"]),
        multi("Dance-Pop", &["Pop", "Dance-Pop"]),
        multi("Electropop", &["Pop", "Electropop"]),
        multi("Art Pop", &["Pop", "Art Pop"]),
        multi("Chamber Pop", &["Pop", "Chamber Pop"]),
        multi("Bedroom Pop", &["Pop", "Bedroom Pop"]),
        multi("Hyperpop", &["Pop", "Hyperpop"]),
        multi("K-Pop", &["Pop", "K-Pop"]),
        multi("J-Pop", &["Pop", "J-Pop"]),
        multi("City Pop", &["Pop", "City Pop"]),
        // Hip Hop
        multi("East Coast Hip Hop", &["Hip Hop", "East Coast Hip Hop"]),
        multi("West Coast Hip Hop", &["Hip Hop", "West Coast Hip Hop"]),
        multi("Southern Hip Hop", &["Hip Hop", "Southern Hip Hop"]),
        multi("Boom Bap", &["Hip Hop", "Boom Bap"]),
        multi("Trap", &["Hip Hop", "Trap"]),
        multi("Drill", &["Hip Hop", "Drill"]),
        multi("Grime", &["Hip Hop", "Grime"]),
        multi("Jazz Rap", &["Hip Hop", "Jazz Rap"]),
        multi("Lo-Fi Hip Hop", &["Hip Hop", "Lo-Fi"]),
        // Electronic
        multi("House", &["Electronic", "House"]),
        multi("Deep House", &["Electronic", "House"]),
        multi("Tech House", &["Electronic", "House"]),
        multi("French House", &["Electronic", "House"]),
        multi("Techno", &["Electronic", "Techno"]),
        multi("Trance", &["Electronic", "Trance"]),
        multi("Drum and Bass", &["Electronic", "Drum and Bass"]),
        multi("Dubstep", &["Electronic", "Dubstep"]),
        multi("UK Garage", &["Electronic", "UK Garage"]),
        multi("Synthwave", &["Electronic", "Synthwave"]),
        multi("Vaporwave", &["Electronic", "Vaporwave"]),
        multi("IDM", &["Electronic", "IDM"]),
        multi("Trip Hop", &["Electronic", "Trip Hop"]),
        multi("Downtempo", &["Electronic", "Downtempo"]),
        multi("Breakbeat", &["Electronic", "Breakbeat"]),
        multi("Chiptune", &["Electronic", "Chiptune"]),
        // Jazz, Blues, R&B, Soul, Country, Folk, Reggae, Latin
        multi("Bebop", &["Jazz", "Bebop"]),
        multi("Jazz Fusion", &["Jazz", "Jazz Fusion"]),
        multi("Smooth Jazz", &["Jazz", "Smooth Jazz"]),
        multi("Acid Jazz", &["Jazz", "Acid Jazz"]),
        multi("Free Jazz", &["Jazz", "Free Jazz"]),
        multi("Delta Blues", &["Blues", "Delta Blues"]),
        multi("Chicago Blues", &["Blues", "Chicago Blues"]),
        multi("Contemporary R&B", &["R&B", "Contemporary R&B"]),
        multi("Neo Soul", &["Soul", "Neo Soul"]),
        multi("Bluegrass", &["Country", "Bluegrass"]),
        multi("Outlaw Country", &["Country", "Outlaw Country"]),
        multi("Americana", &["Country", "Americana"]),
        multi("Indie Folk", &["Folk", "Indie Folk"]),
        multi("Chamber Folk", &["Folk", "Chamber Folk"]),
        multi("Dub", &["Reggae", "Dub"]),
        multi("Dancehall", &["Reggae", "Dancehall"]),
        multi("Bossa Nova", &["Latin", "Bossa Nova"]),
    ];

    GenreStarterPack {
        id: "primary_subgenre".to_owned(),
        name: "Primary + subgenre".to_owned(),
        description: "Maps common subgenres to ordered [Primary, Subgenre] tag pairs (for example Pop Rock -> Rock, Pop Rock) in Title Case.".to_owned(),
        collapse_subgenres: false,
        casing: GenreCasing::TitleCase,
        maximum_count: 3,
        aliases,
        allowlist: Vec::new(),
        denylist: common_denylist(),
        preferred_casing: vec!["R&B".to_owned(), "Lo-Fi".to_owned(), "IDM".to_owned()],
    }
}
