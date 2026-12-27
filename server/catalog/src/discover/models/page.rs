//! Discover page, taste, feedback, tuning, mixes, and evidence DTOs for `/api/v3`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{
    AlbumRef, ChartSection, FeedbackKind, FeedbackTarget, IntegrationStatus, ListenSource,
    MadeFrom, PageHealth, PickEvent, SectionKey, SectionZone, ServicePrompt, TuningKind,
    WeeklyExploration,
};

// ---------------------------------------------------------------------------
// Discover
// ---------------------------------------------------------------------------

/// How a listening service fared in a discover build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ServiceState {
    /// It answered only in part.
    Degraded,
    /// Every read of it failed.
    Unavailable,
}

/// Why a section switched on is not plainly built. The one list of these
/// reasons, for the page's sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SectionCondition {
    /// No build has made it since it was switched on.
    Building,
    /// Its last build failed, so the one built before is shown.
    Kept,
    /// Its last build failed and there is nothing earlier to show.
    SourceDown,
    /// It needs a service the person has not linked.
    NeedsLink,
    /// It came back under half its usual size.
    Thin,
    /// Every read answered, with nothing to show.
    Empty,
    /// It is built from the person's tastes, which are not worked out yet.
    NeedsTaste,
}

/// How one section of a page stands, when it is not plainly built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SectionState {
    /// Which section it is.
    pub key: SectionKey,
    /// The zone it is shown in.
    pub zone: SectionZone,
    /// How it stands.
    pub state: SectionCondition,
    /// The service behind it, when one is the cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<ListenSource>,
    /// When the section shown was built (unix seconds), for `kept`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<i64>,
}

/// One section of a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PageSection {
    /// Which section it is.
    pub key: SectionKey,
    /// The zone it is shown in.
    pub zone: SectionZone,
    /// Its rows.
    pub content: SectionContent,
}

/// A section's rows, tagged by `shape`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum SectionContent {
    /// One shelf.
    Shelf {
        /// The shelf.
        shelf: ChartSection,
    },
    /// Several shelves (radio).
    Shelves {
        /// The shelves.
        shelves: Vec<ChartSection>,
    },
    /// The weekly exploration playlist.
    Weekly {
        /// The playlist.
        weekly: WeeklyExploration,
    },
    /// New releases from the person's artists, dated and typed.
    NewReleases {
        /// The newest of them.
        new_releases: NewReleaseSheet,
    },
    /// Albums missing from artists the person plays and the library
    /// collects, each with the artist's albums the library holds.
    Gaps {
        /// The gaps, the person's heaviest artists first.
        gaps: Vec<Gap>,
    },
    /// The person's own albums turned over.
    OwnShelves {
        /// Its two lists.
        own_shelves: OwnShelves,
    },
    /// By ear: the sound bench, shown only while sound analysis is on.
    SoundBench {
        /// What the bench is first tuned to.
        sound_bench: SoundBench,
    },
    /// The person's Daily Mixes, one for each of their tastes.
    Mixes {
        /// The mixes, in page order.
        mixes: Vec<DailyMix>,
    },
}

/// The sound bench's first tuning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundBench {
    /// The person's most played analysed library track of the last 30
    /// days; none while they have played none, when the bench asks them
    /// to pick a track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<BenchTrack>,
    /// The sound model the library's files were read with.
    pub model: String,
    /// The analysis version the library's sound was read at.
    pub analysis_version: i64,
}

/// A library track on the sound bench.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BenchTrack {
    /// The local track id.
    pub track_id: String,
    pub title: String,
    pub artist_name: String,
    /// The local album id.
    pub album_id: String,
    pub album_title: Option<String>,
    /// Its length in whole seconds, when known.
    pub duration_seconds: Option<i64>,
    /// True when the owning album is known to have no cover art.
    #[serde(default)]
    pub art_missing: bool,
}

/// One release on a person's list of new releases from their artists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewRelease {
    /// The release: its date (`release_date`, `YYYY-MM-DD`), its type,
    /// whether the library holds it and whether a request for it is open.
    pub album: AlbumRef,
    /// Why it is listed, for a release by an artist close to theirs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// What kind of release it is besides its type, when it is a live
    /// set, a demo or a compilation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secondary_kind: Option<SecondaryKind>,
}

/// A new release's kind besides its type, of those the list names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecondaryKind {
    /// A live recording.
    Live,
    /// A demo.
    Demo,
    /// A compilation.
    Compilation,
}

impl SecondaryKind {
    /// The first of `types` (MusicBrainz secondary types, as spelled there)
    /// the list names, if any.
    pub fn of(types: &[String]) -> Option<Self> {
        types
            .iter()
            .find_map(|kind| match kind.trim().to_ascii_lowercase().as_str() {
                "live" => Some(Self::Live),
                "demo" => Some(Self::Demo),
                "compilation" => Some(Self::Compilation),
                _ => None,
            })
    }
}

/// The newest of a person's new releases, as the page shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewReleaseSheet {
    /// The newest releases, newest first.
    pub releases: Vec<NewRelease>,
    /// How many the whole list holds.
    pub total: u64,
    /// When ListenBrainz's list of new releases was read (unix seconds);
    /// none when none is kept, and the list holds only what the person's
    /// follows found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

/// An album missing from an artist the person plays and the library
/// collects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Gap {
    /// The missing album: its type and first release year when known, and
    /// whether a request for it is open.
    pub album: AlbumRef,
    /// The line: "You have 6 of their albums, not this one."
    pub reason: String,
    /// The artist's albums the library holds, oldest first, each with its
    /// library id and its year when tagged. The line counts them.
    pub held: Vec<AlbumRef>,
}

/// From your shelves: the person's own albums, in two lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OwnShelves {
    /// Played a lot, not lately: most played first.
    pub played_a_lot: Vec<OwnShelfAlbum>,
    /// Asked for and never played: the oldest arrival first.
    pub never_played: Vec<OwnShelfAlbum>,
    /// The first month of the person's history (`YYYY-MM`, server time);
    /// none while they have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_from: Option<String>,
    /// The month the lists were made in (`YYYY-MM`, server time).
    pub month: String,
}

/// One of the person's own albums on their shelves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OwnShelfAlbum {
    /// The album, with its library id.
    pub album: AlbumRef,
    /// The line built from its own numbers: "18 plays in February, none
    /// since.", "17 plays, last in July." or "Asked for in March, not
    /// played yet."
    pub line: String,
    /// The month of the person's last play of it (`YYYY-MM`, server time);
    /// none for one never played.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_played: Option<String>,
}

/// How a track came to be on a Daily Mix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MixTrackKind {
    /// A library track by one of the taste's own artists.
    Artist,
    /// A library track found by how it sounds: close to the taste's
    /// library tracks. Only library tracks are ever found by sound.
    Sound,
    /// A track from an album in the person's pool for this taste, one the
    /// library does not hold.
    New,
}

droppedneedle_kernel::spelled!(MixTrackKind {
    Artist => "artist",
    Sound => "sound",
    New => "new",
});

/// One circadian window of a person's Listening Clock.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TimeSlot {
    /// 05:00 to 11:59 local time.
    Morning,
    /// 12:00 to 16:59 local time.
    Afternoon,
    /// 17:00 to 21:59 local time.
    Evening,
    /// 22:00 to 04:59 local time.
    LateNight,
}

droppedneedle_kernel::spelled!(TimeSlot {
    Morning => "morning",
    Afternoon => "afternoon",
    Evening => "evening",
    LateNight => "late_night",
});

/// How a track came to be on a Listening Clock Time-of-Day mix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimeMixTrackKind {
    /// A library track the person actually played during this time slot.
    History,
    /// A library track chosen by sound proximity to the slot's listening centre.
    Sound,
}

droppedneedle_kernel::spelled!(TimeMixTrackKind {
    History => "history",
    Sound => "sound",
});

/// One track of a Daily Mix, in the mix's order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MixTrack {
    /// How it came to be on the mix.
    pub kind: MixTrackKind,
    /// Its title.
    pub title: String,
    /// Its artist's name.
    pub artist_name: String,
    /// Its artist's MusicBrainz id, lowercased, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_mbid: Option<String>,
    /// Its recording's MusicBrainz id, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_mbid: Option<String>,
    /// The library track, for one the library holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_track_id: Option<String>,
    /// The library file's container, for one the library holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_format: Option<String>,
    /// Its length in whole seconds, for one the library holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_seconds: Option<u32>,
    /// Its album: the library's for one it holds, the release group from
    /// the person's pool for a new one, with whether the library holds it
    /// or a request for it is open as the page is served.
    pub album: AlbumRef,
    /// Why a new track is offered, from the pool's evidence; none for a
    /// library track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<PickReason>,
}

/// One Daily Mix: the tracks built for one of the person's tastes on one
/// day, named by the taste's own artists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DailyMix {
    /// Its id, the same for its place on the page from day to day.
    pub id: String,
    /// Its name: the taste's most played artists, "Circa Survive, La
    /// Dispute and more".
    pub name: String,
    /// The artists its name names, most played first.
    pub artists: Vec<PickReasonArtist>,
    /// The UTC day it was built for (`YYYY-MM-DD`).
    pub day: String,
    /// How many of its tracks the library holds.
    pub yours: u32,
    /// How many of its tracks are new to the library.
    pub new: u32,
    /// Its tracks, in the order they play.
    pub tracks: Vec<MixTrack>,
}

/// Discover: its sections, in page order, plus the page-level fields. A
/// section with no rows is left out, and `section_states` says why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DiscoverResponse {
    /// The sections, in page order.
    pub sections: Vec<PageSection>,
    /// In page order, each section switched on that is not plainly built:
    /// kept from an earlier build, short, empty or missing, and why.
    #[serde(default)]
    pub section_states: Vec<SectionState>,
    /// Whether the weekly set is switched on for the user.
    pub weekly_set_enabled: bool,
    /// Integration availability behind the shelves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_status: Option<IntegrationStatus>,
    /// Connect-a-service cards.
    pub service_prompts: Vec<ServicePrompt>,
    /// Build timestamp (unix seconds), when built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_at: Option<i64>,
    /// Refresh-start timestamp (unix seconds), when refreshing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_started_at: Option<i64>,
    /// True while a fuller build runs in the background (the UI polls).
    pub refreshing: bool,
    /// Listening services that failed during the build, when any did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_status: Option<HashMap<ListenSource, ServiceState>>,
}

/// Body recording one discover interaction for personalization.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverActivityRequest {
    /// Surface the interaction happened on (`home`, `discover`, `queue`, `artist`).
    pub feature: String,
    /// Artist the interaction concerned, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_mbid: Option<String>,
    /// Artist-page section (`similar`, `top_songs`, `top_albums`), when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
    /// Provider behind the row, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ListenSource>,
}

/// Personalization cursor after recording activity.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverActivityResponse {
    /// The MusicBrainz source tier the activity was recorded under.
    pub source_mode: String,
    /// The MusicBrainz source id.
    pub source_id: String,
    /// The MusicBrainz source generation (bumps when the source changes).
    pub generation: i64,
}

/// One user's latest discover page numbers.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct PageHealthRow {
    /// The user's id.
    pub user_id: String,
    /// When the page was built, unix seconds.
    pub built_at: i64,
    /// Its numbers.
    pub health: PageHealth,
}

/// Every user's latest discover numbers: counts only, no music named.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverHealthResponse {
    /// Discover pages, one per user.
    pub pages: Vec<PageHealthRow>,
}

/// One thing a person tells Discover: about an album (`no`, `know_it`,
/// `not_now`, which need `release_group_mbid`) or an artist
/// (`not_artist`, which needs only `artist_mbid`). Names are kept as given
/// for the list.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverFeedbackRequest {
    /// What the person said.
    pub kind: FeedbackKind,
    /// MusicBrainz release-group id of the album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_group_mbid: Option<String>,
    /// MusicBrainz id of the artist the album is filed under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist_mbid: Option<String>,
    /// Album name, for the list.
    #[serde(default)]
    pub release_name: String,
    /// Artist name, for the list.
    #[serde(default)]
    pub artist_name: String,
    /// Where the answer was given, when the caller says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_from: Option<MadeFrom>,
}

/// One thing the web UI saw happen to a pick.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverPickEventRequest {
    /// MusicBrainz release-group id of the pick.
    pub release_group_mbid: String,
    /// What happened.
    pub event: PickEvent,
}

/// One thing a person told Discover, in effect.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverFeedbackEntry {
    /// Whether it is about an album or an artist.
    pub target: FeedbackTarget,
    /// The target's MusicBrainz id, lowercased: the album's release group
    /// or the artist.
    pub target_mbid: String,
    /// What the person said.
    pub kind: FeedbackKind,
    /// MusicBrainz release-group id, as given; empty when none was.
    pub release_group_mbid: String,
    /// MusicBrainz artist id, as given; empty when none was.
    pub artist_mbid: String,
    /// Album name, as given.
    pub release_name: String,
    /// Artist name, as given.
    pub artist_name: String,
    /// When it was said (unix seconds).
    pub created_at: i64,
    /// When it lapses (unix seconds); null while it holds until undone.
    #[serde(default)]
    pub expires_at: Option<i64>,
}

/// Everything a person told Discover that is in effect, newest first.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverFeedbackResponse {
    /// The answers, newest first.
    pub items: Vec<DiscoverFeedbackEntry>,
}

/// One way a person tuned what Discover offers them, about one of their
/// artists or every artist of one of their taste groups: exactly one of
/// `target` and `group_no`, or a source the person turns off.
/// `less_from_seed`, `more_from_seed`, `phase` and `not_this_source` are
/// taken today; `less_of_kind` is refused.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverTuningRequest {
    /// What the tuning is.
    pub kind: TuningKind,
    /// The MusicBrainz id of one of the person's own artists, or for
    /// `not_this_source` the source: `listenbrainz`.
    #[serde(default)]
    pub target: Option<String>,
    /// One of the person's taste groups, by its number: the tuning is kept
    /// for each artist the group holds now.
    #[serde(default)]
    pub group_no: Option<i64>,
}

/// One way a person tuned what Discover offers them.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverTuningEntry {
    /// What the tuning is.
    pub kind: TuningKind,
    /// What it is about, lowercased.
    pub target: String,
    /// The target's name, as the person's taste rows give it, or the
    /// source's.
    pub name: String,
    /// The taste group it was said for, by its anchor artist's MusicBrainz
    /// id (lowercased); null for a tuning about one artist.
    pub group_anchor_mbid: Option<String>,
    /// That group's name when it was said; null for one artist.
    pub group_label: Option<String>,
    /// When it was said (unix seconds).
    pub created_at: i64,
}

/// A person's taste as Discover reads it: the groups their picks are
/// shared out by, each with its artists, what it was worked out from, and
/// whether a tuning they made is still being followed.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverTasteResponse {
    /// What the taste was worked out from; null before their first taste
    /// build.
    pub made_from: Option<TasteMadeFrom>,
    /// Their groups, largest share first; empty without any.
    pub groups: Vec<TasteGroup>,
    /// Their picks are still catching up: a tuning they made is newer than
    /// the picks built from it, or a taste or pool build is queued or
    /// running.
    pub updating: bool,
}

/// What a person's taste was worked out from.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TasteMadeFrom {
    /// Their plays in the app.
    pub plays_counted: i64,
    /// Their listens imported from ListenBrainz.
    pub imported_listens_counted: i64,
    /// The earliest of them (unix seconds); null with none.
    pub history_from_at: Option<i64>,
}

/// One of a person's taste groups.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TasteGroup {
    /// Its number, by share: 0 is the largest.
    pub group_no: i64,
    /// Its heaviest artist's MusicBrainz id, lowercased: the key of a
    /// statement about the whole group.
    pub anchor_artist_mbid: String,
    /// The name of its heaviest artist, which it is named after.
    pub anchor_name: String,
    /// Its share of each set, 0 to 1.
    pub share: f64,
    /// Whether it is played more or less of late than all told.
    pub trend: super::super::engine::taste::Trend,
    /// The latest play of any artist in it (unix seconds); null with none.
    pub last_played_at: Option<i64>,
    /// Its artists, most played first.
    pub artists: Vec<TasteArtist>,
}

/// One artist in a person's taste group.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TasteArtist {
    /// MusicBrainz id, lowercased.
    pub artist_mbid: String,
    /// Name, as the person's rows give it.
    pub name: String,
    /// Their plays of it in the app.
    pub plays: i64,
    /// Their imported listens of it.
    pub imported_listens: i64,
    /// Whether their picks start from it.
    pub is_seed: bool,
    /// What they said about it, when they did.
    pub tuning: Option<TasteArtistTuning>,
}

/// A statement a person made about one artist.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct TasteArtistTuning {
    /// What it is.
    pub kind: TuningKind,
    /// The group it was said for, by its anchor's MusicBrainz id; null
    /// when said for the artist.
    pub group_anchor_mbid: Option<String>,
    /// That group's name; null when said for the artist.
    pub group_label: Option<String>,
}

/// Every way a person tuned what Discover offers them, newest first.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DiscoverTuningsResponse {
    /// The tunings, newest first.
    pub items: Vec<DiscoverTuningEntry>,
}

/// An album to put on the caller's Later pile, named for the list.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LaterRequest {
    /// The album's title.
    pub title: String,
    /// The album's artist.
    pub artist_name: String,
    /// The artist's MusicBrainz id, when known. One that is not an id is
    /// left out.
    #[serde(default)]
    pub artist_mbid: Option<String>,
}

/// One album on the caller's Later pile.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct LaterAlbum {
    /// The album, with whether an album request for it is open. The library
    /// owns none of the pile's albums: one it comes to own leaves the list.
    pub album: AlbumRef,
    /// When it went on the pile (unix seconds).
    pub added_at: i64,
}

/// An artist the caller names as one they love, named as it was shown.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StatedArtistRequest {
    /// The artist's name.
    pub artist_name: String,
}

/// One artist the caller named as one they love.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StatedArtist {
    /// The artist's MusicBrainz id, lowercased.
    pub artist_mbid: String,
    /// The artist's name, as it was shown.
    pub artist_name: String,
    /// When it was named (unix seconds).
    pub stated_at: i64,
}

/// The artists the caller named as ones they love.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct StatedArtistsResponse {
    /// The artists, in the order they were named.
    pub items: Vec<StatedArtist>,
    /// The most one person may name.
    pub limit: u32,
}

/// What a pick's reason rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PickReasonKind {
    /// The person's own artists lead to it.
    YourArtists,
    /// A service picked it for the person.
    Source,
    /// A fact about one of the person's artists leads to it: its band.
    Fact,
    /// One of the person's own tracks sounds like it. Not written: sound
    /// finds only what the library holds, and a library track is no pick,
    /// so no weekly set pick ever has it.
    Sound,
}

/// One of the person's own artists a reason names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PickReasonArtist {
    /// Its MusicBrainz id, lowercased.
    pub artist_mbid: String,
    /// Its name.
    pub name: String,
}

/// Why a pick is offered: one line built from the path that found it, and
/// the person's own artists it names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PickReason {
    /// What it rests on.
    pub kind: PickReasonKind,
    /// The line, a sentence or two.
    pub line: String,
    /// Up to three of the person's artists the line names, strongest
    /// first; none for a service's pick.
    pub artists: Vec<PickReasonArtist>,
}

/// How a pick was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FoundBy {
    /// People who play the person's artists also play its artist.
    CoListening,
    /// A service named it for the person.
    SourcePick,
    /// One of the person's artists' bands, members or other names, as
    /// MusicBrainz links them.
    BandLink,
    /// By how the person's own files sound. Nothing left this server. Not
    /// written: sound finds only what the library holds, never a pick.
    Sound,
}

/// A service a pick's facts came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    /// ListenBrainz.
    Listenbrainz,
    /// Last.fm.
    Lastfm,
    /// MusicBrainz.
    Musicbrainz,
}

/// One of the person's artists that led to a pick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EvidenceSeed {
    /// Its MusicBrainz id, lowercased.
    pub artist_mbid: String,
    /// Its name.
    pub name: String,
    /// The person's plays and imported listens of it.
    pub your_plays: i64,
    /// How many of its albums the library holds.
    pub albums_owned: i64,
    /// The pick's artist's place in its list of similar artists, from 1.
    pub rank: i64,
    /// How long that list is.
    pub of: i64,
    /// Whether the person already asked for less from it.
    pub turned_down: bool,
}

/// Whether a pick's artist is new to the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NewToYou {
    /// No plays or listens of the artist, or of the album, in their
    /// history.
    pub no_plays: bool,
    /// The library holds no album of the artist.
    pub not_in_library: bool,
}

/// Everything behind one pick: what "Why this?" opens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PickEvidence {
    /// MusicBrainz release-group id, lowercased.
    pub release_group_mbid: String,
    /// Album title.
    pub title: String,
    /// The artist it is filed under.
    pub artist_name: String,
    /// The line shown on the pick.
    pub reason: PickReason,
    /// The person's artists that led to it through co-listening, strongest
    /// first; none for a pick found otherwise.
    pub seeds: Vec<EvidenceSeed>,
    /// Whether its artist is new to the person.
    pub new_to_you: NewToYou,
    /// The album's listeners, as last counted; null when not counted.
    #[serde(default)]
    pub listeners: Option<i64>,
    /// Where that count came from; null when there is none.
    #[serde(default)]
    pub listeners_source: Option<EvidenceSource>,
    /// How it was found.
    pub found_by: FoundBy,
    /// The service the finding fact came from.
    pub source: EvidenceSource,
    /// When that fact was read (unix ms); null when not known.
    #[serde(default)]
    pub source_read_at: Option<i64>,
    /// For a pick found by sound: the person's own track that led here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_seed: Option<SoundSeed>,
}

/// The person's own library track a pick found by sound sounds like.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SoundSeed {
    /// The local track id.
    pub track_id: String,
    /// Its title.
    pub title: String,
    /// Its artist's name.
    pub artist_name: String,
}
