//! The one list of Discover and home sections.
//!
//! Each entry names a section's page, key, zone, settings title and
//! description, the service it needs, the shared reads a discover build
//! makes for it, and how it takes part in the page's dedupe. The builds,
//! the section settings, ownership marking, dedupe and the "has content"
//! test all go through this list; nothing else lists sections.

use std::collections::HashSet;

use droppedneedle_kernel::db::{Db, DbError};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{Personalization, PersonalizationMode};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::discover::{read_all, sql};

/// A page with sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// The home page.
    Home,
    /// The discover page.
    Discover,
}

impl Page {
    /// The page's name in the section settings.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Discover => "discover",
        }
    }
}

/// One section of the home or discover page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SectionKey {
    /// Home: albums popular this week.
    PopularAlbums,
    /// Home: artists trending this week.
    TrendingArtists,
    /// The ListenBrainz weekly exploration playlist.
    WeeklyExploration,
    /// Home: the user's top albums this month.
    YourTopAlbums,
    /// Home: the user's latest plays.
    RecentlyPlayed,
    /// Home: the newest library albums.
    RecentlyAdded,
    /// Genre tiles.
    GenreList,
    /// Home: artists from the user's loved tracks.
    FavoriteArtists,
    /// Home: library artists.
    LibraryArtists,
    /// Home: library albums.
    LibraryAlbums,
    /// Discover: the person's weekly set.
    WeeklySet,
    /// Discover: album suggestions from a playlist.
    PlaylistDiscovery,
    /// Discover: one mix of tracks for each of the person's tastes.
    DailyMixes,
    /// Discover: album radios per seed artist.
    RadioSections,
    /// Home and Discover: the last 90 days' releases from the person's artists.
    NewFromYourArtists,
    /// Discover: albums missing from artists the person plays and the
    /// library collects.
    GapsInYourArtists,
    /// Discover: the person's own albums played a lot but not lately, and
    /// the ones they asked for and never played.
    FromYourShelves,
    /// Discover: the sound bench, more like one track by how it sounds.
    SoundBench,
    /// Home: library albums with a round birthday this year.
    Anniversaries,
    /// Home: library albums ordered by release year, newest first.
    LatestReleases,
}

impl SectionKey {
    /// The key's stored and wire spelling.
    pub fn name(self) -> String {
        match serde_json::to_value(self) {
            Ok(serde_json::Value::String(name)) => name,
            _ => String::new(),
        }
    }

    fn named(name: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(name.to_owned())).ok()
    }
}

/// A group of sections on a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SectionZone {
    /// Home: charts.
    WhatsHot,
    /// Home: personal shelves.
    ForYou,
    /// Home: the library.
    YourLibrary,
    /// Genre tiles.
    BrowseGenres,
    /// Discover: the weekly set, the weekly playlist, the playlist tool.
    Essentials,
    /// Discover: Daily Mixes and radio.
    MadeForYou,
    /// Discover: new releases.
    NewAndFresh,
    /// Discover: the user's own library and history.
    FromYourLibrary,
}

impl SectionZone {
    /// The zone's heading.
    pub fn label(self) -> &'static str {
        match self {
            Self::WhatsHot => "What's Hot",
            Self::ForYou => "For You",
            Self::YourLibrary => "Your Library",
            Self::BrowseGenres => "Browse Genres",
            Self::Essentials => "Essentials",
            Self::MadeForYou => "Made For You",
            Self::NewAndFresh => "New & Fresh",
            Self::FromYourLibrary => "From Your Library",
        }
    }
}

/// A service a section needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Requires {
    /// A linked ListenBrainz account.
    Listenbrainz,
    /// The library.
    Library,
    /// Sound analysis, switched on by an admin.
    SoundAnalysis,
}

impl Requires {
    /// The requirement's name in the section settings.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Listenbrainz => "listenbrainz",
            Self::Library => "library",
            Self::SoundAnalysis => "sound_analysis",
        }
    }
}

/// A read a discover build shares between sections. It is made only
/// when a section that is switched on needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// The user's top artists.
    Seeds,
    /// The user's ListenBrainz genres.
    Genres,
    /// The library's identified albums.
    LibraryAlbums,
}

/// How a section takes part in the discover page's dedupe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dedupe {
    /// It keeps every row.
    None,
    /// It drops albums a section of a lower rank already showed.
    Albums(u8),
}

/// What a section's rows stand on, for the health numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Basis {
    /// It claims to be about this person.
    Personal,
    /// The same for every account: the shared library.
    Library,
    /// Sitewide charts.
    Chart,
    /// The person's own plays shown back.
    OwnHistory,
}

/// One section.
#[derive(Debug)]
pub struct SectionDef {
    /// The page it is on.
    pub page: Page,
    /// Its key.
    pub key: SectionKey,
    /// The zone it is shown in.
    pub zone: SectionZone,
    /// Its title in the section settings.
    pub title: &'static str,
    /// Its description in the section settings.
    pub description: &'static str,
    /// The service it needs, when any.
    pub requires: Option<Requires>,
    /// The shared reads a discover build makes for it.
    pub inputs: &'static [Input],
    /// Its part in the dedupe.
    pub dedupe: Dedupe,
    /// Whether albums the library holds are left out of it when served.
    pub hides_owned: bool,
    /// What its rows stand on.
    pub basis: Basis,
}

const fn home(
    key: SectionKey,
    zone: SectionZone,
    title: &'static str,
    description: &'static str,
    requires: Option<Requires>,
    basis: Basis,
) -> SectionDef {
    SectionDef {
        page: Page::Home,
        key,
        zone,
        title,
        description,
        requires,
        inputs: &[],
        dedupe: Dedupe::None,
        hides_owned: false,
        basis,
    }
}

/// A Discover entry with no shared reads and no part in the dedupe;
/// [`SectionDef::reading`] adds them.
const fn discover(
    key: SectionKey,
    zone: SectionZone,
    title: &'static str,
    description: &'static str,
    requires: Option<Requires>,
    basis: Basis,
) -> SectionDef {
    SectionDef {
        page: Page::Discover,
        key,
        zone,
        title,
        description,
        requires,
        inputs: &[],
        dedupe: Dedupe::None,
        hides_owned: false,
        basis,
    }
}

impl SectionDef {
    /// This entry with the shared reads a build makes for it and its part
    /// in the dedupe.
    const fn reading(self, inputs: &'static [Input], dedupe: Dedupe) -> Self {
        Self {
            inputs,
            dedupe,
            ..self
        }
    }
}

use Basis as B;
use Input as I;
use SectionKey as K;
use SectionZone as Z;

/// Every section, each page's in page order.
pub const SECTIONS: &[SectionDef] = &[
    home(
        K::PopularAlbums,
        Z::WhatsHot,
        "Popular Now",
        "Albums popular across your music source this week.",
        None,
        B::Chart,
    ),
    home(
        K::TrendingArtists,
        Z::WhatsHot,
        "Trending Artists",
        "Artists trending across your music source right now.",
        None,
        B::Chart,
    ),
    home(
        K::WeeklyExploration,
        Z::ForYou,
        "Weekly Exploration",
        "Your ListenBrainz weekly exploration playlist.",
        Some(Requires::Listenbrainz),
        B::Personal,
    ),
    home(
        K::YourTopAlbums,
        Z::ForYou,
        "Your Top Albums",
        "What you personally played most this month.",
        None,
        B::OwnHistory,
    ),
    home(
        K::RecentlyPlayed,
        Z::ForYou,
        "Recently Played",
        "Your latest plays in DroppedNeedle.",
        None,
        B::OwnHistory,
    ),
    home(
        K::RecentlyAdded,
        Z::ForYou,
        "Recently Added",
        "The newest imports in your library.",
        Some(Requires::Library),
        B::Library,
    ),
    home(
        K::NewFromYourArtists,
        Z::ForYou,
        "New from your artists",
        "New music from artists you play, own or follow.",
        None,
        B::Personal,
    ),
    home(
        K::GenreList,
        Z::BrowseGenres,
        "Browse Genres",
        "Genre tiles built from your library.",
        Some(Requires::Library),
        B::Library,
    ),
    home(
        K::FavoriteArtists,
        Z::YourLibrary,
        "Favorite Artists",
        "Artists from your loved tracks.",
        None,
        B::OwnHistory,
    ),
    home(
        K::LibraryArtists,
        Z::YourLibrary,
        "Library Artists",
        "A shelf of artists from your library.",
        Some(Requires::Library),
        B::Library,
    ),
    home(
        K::LibraryAlbums,
        Z::YourLibrary,
        "Library Albums",
        "A shelf of albums from your library.",
        Some(Requires::Library),
        B::Library,
    ),
    home(
        K::LatestReleases,
        Z::YourLibrary,
        "Latest Releases",
        "Albums in your library, newest original release first.",
        Some(Requires::Library),
        B::Library,
    ),
    home(
        K::Anniversaries,
        Z::YourLibrary,
        "Milestone Anniversaries",
        "Library albums turning 10, 20, 30… this year.",
        Some(Requires::Library),
        B::Library,
    ),
    discover(
        K::WeeklySet,
        Z::Essentials,
        "This week",
        "Up to eight albums picked for you each week.",
        None,
        B::Personal,
    ),
    discover(
        K::WeeklyExploration,
        Z::Essentials,
        "Weekly Exploration",
        "Your ListenBrainz weekly exploration playlist.",
        Some(Requires::Listenbrainz),
        B::Personal,
    ),
    discover(
        K::PlaylistDiscovery,
        Z::Essentials,
        "Discover for a Playlist",
        "Album suggestions seeded from any playlist.",
        None,
        B::Personal,
    ),
    discover(
        K::DailyMixes,
        Z::MadeForYou,
        "Daily Mixes",
        "One mix for each of your tastes, new each day.",
        Some(Requires::Library),
        B::Personal,
    ),
    discover(
        K::RadioSections,
        Z::MadeForYou,
        "Radio Stations",
        "Album radios seeded by your top artists.",
        None,
        B::Personal,
    )
    .reading(&[I::Seeds, I::LibraryAlbums], Dedupe::Albums(6)),
    discover(
        K::NewFromYourArtists,
        Z::NewAndFresh,
        "New from your artists",
        "The last 90 days' releases from artists you play, own or follow.",
        None,
        B::Personal,
    ),
    SectionDef {
        hides_owned: true,
        ..discover(
            K::GapsInYourArtists,
            Z::NewAndFresh,
            "Gaps in artists you collect",
            "Albums missing from artists you play and own three or more albums of.",
            Some(Requires::Library),
            B::Personal,
        )
    },
    discover(
        K::FromYourShelves,
        Z::FromYourLibrary,
        "From your shelves",
        "Your albums played a lot but not lately, and ones you asked for and haven't played.",
        Some(Requires::Library),
        B::OwnHistory,
    ),
    discover(
        K::SoundBench,
        Z::FromYourLibrary,
        "By ear",
        "More like one of your tracks, found by how your own files sound.",
        Some(Requires::SoundAnalysis),
        B::OwnHistory,
    ),
    discover(
        K::GenreList,
        Z::BrowseGenres,
        "Browse Genres",
        "Genre tiles built from your library.",
        Some(Requires::Library),
        B::Library,
    )
    .reading(&[I::Genres], Dedupe::None),
];

/// A page's sections in page order.
pub fn of(page: Page) -> impl Iterator<Item = &'static SectionDef> {
    SECTIONS.iter().filter(move |def| def.page == page)
}

/// One section of a page.
pub fn find(page: Page, key: SectionKey) -> Option<&'static SectionDef> {
    of(page).find(|def| def.key == key)
}

/// The sections of `page` the user switched off. A failed read shows
/// every section, with a log line.
pub async fn switched_off(db: &Db, user_id: &str, page: Page) -> HashSet<SectionKey> {
    read_switched_off(db, user_id, page)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, page = page.as_str(), "section settings unreadable; showing every section");
            HashSet::new()
        })
}

/// The sections of `page` the user switched off, for work that waits
/// rather than act as if every section were on.
///
/// # Errors
///
/// The read's failure.
pub async fn read_switched_off(
    db: &Db,
    user_id: &str,
    page: Page,
) -> Result<HashSet<SectionKey>, DbError> {
    let rows: Vec<String> = read_all(
        db,
        "discover.sections.switched_off",
        sql::SECTIONS_SWITCHED_OFF.text(),
        (user_id.to_owned(), page.as_str()),
        |row| row.get(0),
    )
    .await?;
    Ok(rows
        .iter()
        .filter_map(|name| SectionKey::named(name))
        .filter(|key| find(page, *key).is_some())
        .collect())
}

/// The keys in `off`, sorted, as a saved build lists them.
pub fn sorted(off: &HashSet<SectionKey>) -> Vec<SectionKey> {
    let mut keys: Vec<SectionKey> = off.iter().copied().collect();
    keys.sort_by_key(|key| key.name());
    keys
}

/// The sections of `page` a build makes for a user who switched off
/// `off`, in page order.
pub fn wanted(page: Page, off: &HashSet<SectionKey>) -> Vec<&'static SectionDef> {
    of(page).filter(|def| !off.contains(&def.key)).collect()
}

/// Effective visibility of built-in Home shelves and the Discover preview card
/// for one user, resolved from `app_page_layouts`, `app_shared_page_layouts`,
/// and the live [`Personalization`] policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeVisibility {
    /// `Page::Home` sections explicitly hidden in the effective layout.
    pub hidden_sections: HashSet<SectionKey>,
    /// True unless `discover_preview_card` is explicitly listed in `hidden`.
    pub show_discover_preview: bool,
}

impl HomeVisibility {
    /// All built-in Home shelves and the Discover preview card visible.
    pub fn all_visible() -> Self {
        Self {
            hidden_sections: HashSet::new(),
            show_discover_preview: true,
        }
    }
}

impl Default for HomeVisibility {
    fn default() -> Self {
        Self::all_visible()
    }
}

#[derive(Deserialize)]
struct LayoutVisibilityDoc {
    #[serde(default)]
    items: Vec<serde_json::Value>,
    #[serde(default)]
    hidden: Vec<serde_json::Value>,
}

/// Resolve a user's effective Home visibility in one SQLite read.
///
/// Only explicit string entries in `hidden` that are not also present as
/// built-in tiles in `items` suppress a built-in section or
/// `discover_preview_card`, matching the layout decoder's precedence so new
/// built-ins remain visible by default. On database or JSON error, degrades
/// fail-open to showing all built-ins.
pub async fn effective_home_visibility(
    db: &Db,
    personalization: &Live<Personalization>,
    user_id: &str,
) -> HomeVisibility {
    let user_id_owned = user_id.to_owned();
    let row = match db
        .read("discover.sections.effective_home_visibility", move |conn| {
            conn.prepare_cached(sql::HOME_EFFECTIVE_LAYOUT.text())?
                .query_row([user_id_owned], sql::HomeEffectiveLayoutRow::read)
                .map_err(DbError::from)
        })
        .await
    {
        Ok(row) => row,
        Err(error) => {
            tracing::warn!(%error, "home layout unreadable; showing every section");
            return HomeVisibility::all_visible();
        }
    };
    let mode = personalization
        .read()
        .map_or(PersonalizationMode::Allow, |section| section.mode);
    let active_json = match mode {
        PersonalizationMode::Force => row.shared_json,
        PersonalizationMode::HouseDefault => row.personal_json.or(row.shared_json),
        PersonalizationMode::Allow => row.personal_json,
    };
    let Some(raw) = active_json else {
        return HomeVisibility::all_visible();
    };
    let parsed: LayoutVisibilityDoc = match serde_json::from_str(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            tracing::warn!(%error, "home layout JSON invalid; showing every section");
            return HomeVisibility::all_visible();
        }
    };
    // Match the page-layout decoder: if a built-in appears in both `items` and `hidden`,
    // `items` wins so the widget stays visible.
    let visible_builtins: HashSet<&str> = parsed
        .items
        .iter()
        .filter_map(|item| {
            (item.get("kind").and_then(serde_json::Value::as_str) == Some("builtin"))
                .then(|| item.get("widget").and_then(serde_json::Value::as_str))
                .flatten()
        })
        .collect();
    let mut hidden_sections = HashSet::new();
    let mut show_discover_preview = true;
    for entry in &parsed.hidden {
        let Some(name) = entry.as_str() else {
            continue;
        };
        if visible_builtins.contains(name) {
            continue;
        }
        if name == "discover_preview_card" {
            show_discover_preview = false;
            continue;
        }
        if let Some(key) = SectionKey::named(name)
            && find(Page::Home, key).is_some()
        {
            hidden_sections.insert(key);
        }
    }
    HomeVisibility {
        hidden_sections,
        show_discover_preview,
    }
}
