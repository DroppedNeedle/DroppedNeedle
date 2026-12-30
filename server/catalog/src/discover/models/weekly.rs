//! Weekly set, past weeks, and Discover preferences DTOs for `/api/v3`.

use droppedneedle_kernel::page::Page;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::{AlbumRef, PickReason};

// ---------------------------------------------------------------------------
// The weekly set
// ---------------------------------------------------------------------------

pub use super::super::engine::weekly::{Depth, SetDay, ShortReason};

/// Where the person's week stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WeekStatus {
    /// This week's set is out: `set` is it.
    Ready,
    /// This week's set is being chosen while facts it needs come in;
    /// `found_so_far` says how many picks are found. `set` is the last
    /// one, when there is one.
    BeingSetOut,
    /// The person's first set waits for their ListenBrainz history to be
    /// read, six hours at most.
    ReadingHistory,
    /// This week's set is not built yet and the last one stays, as `set`:
    /// while a service it waits on is not answering (`failing` says which
    /// and since when), or, for someone away a while, until their next
    /// visit (`failing` is null).
    KeptLastWeek,
    /// Nothing to make a set from yet.
    NothingYet,
}

/// A service a set waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetSource {
    /// ListenBrainz.
    Listenbrainz,
    /// MusicBrainz.
    Musicbrainz,
}

/// A service that stopped answering, and since when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SourceFailing {
    /// The service.
    pub source: SetSource,
    /// When it first failed (unix ms).
    pub since: i64,
}

/// What became of one pick, read from the person's request for it, the
/// library, their Later pile and what they told Discover.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PickState {
    /// They asked for it, and it is on its way.
    Asked,
    /// They asked for it, and the request waits for an admin.
    AwaitingApproval,
    /// They asked for it, and the request was turned down.
    Refused,
    /// They asked for it, and the download failed or was stopped.
    Failed,
    /// The library holds it.
    Arrived,
    /// It is on their Later pile.
    Later,
    /// They said no.
    No,
    /// They said they know it already.
    Known,
    /// They said not now.
    NotNow,
    /// They turned its artist down.
    NotArtist,
    /// Nothing yet.
    Open,
}

droppedneedle_kernel::spelled!(PickState {
    Asked => "asked",
    AwaitingApproval => "awaiting_approval",
    Refused => "refused",
    Failed => "failed",
    Arrived => "arrived",
    Later => "later",
    No => "no",
    Known => "known",
    NotNow => "not_now",
    NotArtist => "not_artist",
    Open => "open",
});

/// One taste a set's picks are filed under.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SetTaste {
    /// "Around" its heaviest artist.
    pub name: String,
    /// That artist's MusicBrainz id.
    pub anchor_artist_mbid: String,
    /// Its share of the person's taste; null for a person with no plays.
    #[serde(default)]
    pub share: Option<f64>,
    /// How many of the set's picks are filed under it.
    pub picks: i64,
}

/// What a set was made from, as counted when it was built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SetCounts {
    /// Plays in the app and imported listens counted.
    pub plays_counted: i64,
    /// The first of them (unix ms); null with none.
    #[serde(default)]
    pub history_from_at: Option<i64>,
    /// The latest of them (unix ms); null with none.
    #[serde(default)]
    pub history_to_at: Option<i64>,
    /// The person's artists the set started from.
    pub seeds: i64,
    /// Artists those point at; null when no pool was built.
    #[serde(default)]
    pub neighbours_found: Option<i64>,
    /// Of those, the ones the person knows or the library holds.
    #[serde(default)]
    pub known_left_out: Option<i64>,
    /// Artists everybody likes, left out; null when that rule did not run.
    #[serde(default)]
    pub hubs_left_out: Option<i64>,
    /// Artists on the library's shelves.
    pub shelf_artists: i64,
    /// Albums on the library's shelves.
    pub shelf_albums: i64,
    /// Whether the person's ListenBrainz history had been read in full.
    pub linked: bool,
}

/// One pick of a set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SetPick {
    /// Its place in the set, from 1.
    pub pick_no: i64,
    /// The album, with its year and type.
    pub album: AlbumRef,
    /// Why it is in the set, as shown when the set was built.
    pub reason: PickReason,
    /// The entry of the set's `tastes` it is filed under; null is "further
    /// out".
    #[serde(default)]
    pub taste_no: Option<i64>,
    /// What became of it.
    pub state: PickState,
    /// Whether the person has heard its sample.
    pub heard: bool,
}

/// One week's set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct WeeklySet {
    /// When its week starts (unix ms): 00:00 server time on the set day.
    pub week_start_at: i64,
    /// The ISO week number of that day.
    pub week_number: i64,
    /// When it was built (unix ms).
    pub built_at: i64,
    /// When the next set comes out (unix ms).
    pub next_set_at: i64,
    /// Why it holds fewer than eight; null for a full set.
    #[serde(default)]
    pub short_reason: Option<ShortReason>,
    /// The line shown after "Only {n} this week."; null for a full set.
    #[serde(default)]
    pub short_line: Option<String>,
    /// What it was made from.
    pub counts: SetCounts,
    /// The tastes its picks are filed under, largest share first.
    pub tastes: Vec<SetTaste>,
    /// Its picks, in order.
    pub picks: Vec<SetPick>,
}

/// The person's week: where it stands, and the set to show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct WeekResponse {
    /// Where it stands.
    pub status: WeekStatus,
    /// While `being_set_out`: how many picks are found so far.
    #[serde(default)]
    pub found_so_far: Option<i64>,
    /// While `kept_last_week` because a service is not answering: which,
    /// and since when. Null otherwise, `kept_last_week` for someone away a
    /// while included.
    #[serde(default)]
    pub failing: Option<SourceFailing>,
    /// This week's set when `ready`, else the newest one kept; null when
    /// there is none.
    #[serde(default)]
    pub set: Option<WeeklySet>,
}

/// One album past the week's set, from the person's pool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DigFurtherPick {
    /// The album, with its year and type.
    pub album: AlbumRef,
    /// Why it is offered.
    pub reason: PickReason,
}

/// How the person's weekly set is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DiscoverPrefs {
    /// The day their set comes out, from 00:00 server time. Friday unless
    /// they chose another; a new day counts from the next week.
    pub set_day: SetDay,
    /// How far from what they know their picks go. Next door unless they
    /// chose another; a new depth rebuilds their pool, and this week's set
    /// stays as it is.
    pub depth: Depth,
    /// Whether Discover keeps their playlists for their apps ("This week's
    /// set", "From your shelves", their Daily Mixes). On unless they turned
    /// it off; off removes them.
    pub app_playlists: bool,
}

// ---------------------------------------------------------------------------
// Past weeks
// ---------------------------------------------------------------------------

/// What the person did with a pick, as past weeks count and filter it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PickAnswer {
    /// They asked for it, whatever became of the request.
    Kept,
    /// It is on their Later pile.
    Later,
    /// They said they know it already.
    Known,
    /// They said no or not now, or turned its artist down.
    Passed,
    /// Nothing yet.
    Open,
}

impl PickAnswer {
    /// Every pick state, for [`Self::states`].
    const STATES: [PickState; 11] = [
        PickState::Asked,
        PickState::AwaitingApproval,
        PickState::Refused,
        PickState::Failed,
        PickState::Arrived,
        PickState::Later,
        PickState::No,
        PickState::Known,
        PickState::NotNow,
        PickState::NotArtist,
        PickState::Open,
    ];

    /// The answer a pick in `state` counts as.
    pub fn of(state: PickState) -> Self {
        match state {
            PickState::Asked
            | PickState::AwaitingApproval
            | PickState::Refused
            | PickState::Failed
            | PickState::Arrived => Self::Kept,
            PickState::Later => Self::Later,
            PickState::Known => Self::Known,
            PickState::No | PickState::NotNow | PickState::NotArtist => Self::Passed,
            PickState::Open => Self::Open,
        }
    }

    /// The pick states that count as this answer.
    pub fn states(self) -> Vec<PickState> {
        Self::STATES
            .into_iter()
            .filter(|state| Self::of(*state) == self)
            .collect()
    }
}

/// How many of some picks got each answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AnswerCounts {
    /// Asked for.
    pub kept: i64,
    /// On the Later pile.
    pub later: i64,
    /// Known already.
    pub known: i64,
    /// Passed on.
    pub passed: i64,
    /// Not answered.
    pub open: i64,
}

impl AnswerCounts {
    /// Counts `picks` more as `answer`.
    pub fn add(&mut self, answer: PickAnswer, picks: i64) {
        let count = match answer {
            PickAnswer::Kept => &mut self.kept,
            PickAnswer::Later => &mut self.later,
            PickAnswer::Known => &mut self.known,
            PickAnswer::Passed => &mut self.passed,
            PickAnswer::Open => &mut self.open,
        };
        *count += picks;
    }
}

/// One pick of a past week, as it was shown, with what became of it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PastPick {
    /// Its place in the set, from 1.
    pub pick_no: i64,
    /// The album, with its year and type.
    pub album: AlbumRef,
    /// Why it was in the set, as shown that week.
    pub reason: PickReason,
    /// What became of it.
    pub state: PickState,
    /// For a kept pick, when it arrived in the library (unix ms); null
    /// before it has.
    #[serde(default)]
    pub arrived_at: Option<i64>,
    /// For a kept pick, how often the person has played the album the
    /// library holds for it; null while they have not.
    #[serde(default)]
    pub plays: Option<i64>,
}

/// One past week: the picks of its set that match the filter, in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PastWeek {
    /// When its week started (unix ms).
    pub week_start_at: i64,
    /// The ISO week number of that day.
    pub week_number: i64,
    /// What the person did with every pick of the set, filter or not.
    pub tally: AnswerCounts,
    /// The picks that match the filter; every pick without one.
    pub picks: Vec<PastPick>,
}

/// What every set of the person's came to, counts only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct WeeksRecord {
    /// Picks in every set.
    pub picked: i64,
    /// Of them, the ones the person sampled.
    pub sampled: i64,
    /// What the person did with them.
    pub answers: AnswerCounts,
    /// From when "still played a month on" can be counted: the first kept
    /// pick's arrival plus 30 days (unix ms); null while none has arrived.
    #[serde(default)]
    pub counted_from_at: Option<i64>,
    /// Kept picks that arrived 30 days ago or more; null while none has.
    #[serde(default)]
    pub month_on: Option<i64>,
    /// Of those, the ones played after their first 30 days (within the
    /// first 90); null while `month_on` is.
    #[serde(default)]
    pub still_played: Option<i64>,
}

/// One page of past weeks, newest first; the first page also carries the
/// record of every set.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct PastWeeksPage {
    #[serde(flatten)]
    pub page: Page<PastWeek>,
    /// On the first page only.
    #[schema(required = true)]
    pub record: Option<WeeksRecord>,
}

/// An album the person kept from a set, and the week it was first picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FoundPick {
    /// The album's release-group id, lowercased.
    pub release_group_mbid: String,
    /// When that week started (unix ms).
    pub week_start_at: i64,
    /// Its ISO week number.
    pub week_number: i64,
}

/// The albums the person kept from their sets, newest week first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FoundOnDiscover {
    pub items: Vec<FoundPick>,
}
