//! Jams: a person's queue shared with the people they invite.
//!
//! The host starts a Jam from their queue and invites people from the
//! server's accounts; an invited person joins from their own account. The
//! host's device plays the Jam and says which song plays; members add
//! songs, which wait for the host's OK while "Host approves songs" is on,
//! and remove their own. Only the host moves songs, removes anyone's,
//! clears what is next, changes the settings and ends the Jam.
//!
//! Every change is one write that bumps the Jam's revision and pushes its
//! expiry out ([`IDLE_MS`] after the last change), then tells each person
//! in it with a `jam_changed` notice on their event stream; people who
//! left or were removed hear `ended`. A Jam nobody changed for that long
//! reads as gone, and its rows are dropped when the next Jam starts. A
//! song names a library track by id with no foreign key, as a share's
//! songs do, so a track that left the library is skipped. The rights
//! checks run inside each write, so a person removed a moment ago cannot
//! act on the Jam.

mod http;
mod merge;
mod service;
pub(crate) mod sql;

use droppedneedle_kernel::events::JamTimeline;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use http::routes;
pub use service::{JamError, JamService};

/// Most songs one Jam holds, as a saved play queue does.
pub const MAX_SONGS: usize = 500;
/// Most songs one guest has in a Jam still to play.
pub const MAX_GUEST_SONGS: usize = 10;
/// Most people one Jam invites, the host aside.
pub const MAX_PEOPLE: usize = 20;
/// How long a Jam lasts after its last change, in milliseconds.
pub const IDLE_MS: i64 = 8 * 60 * 60 * 1000;

/// Whether members' songs wait for the host's OK.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JamApproval {
    /// Songs go straight into the queue.
    Direct,
    /// Members' songs wait until the host approves them. The default.
    HostApproves,
}

droppedneedle_kernel::spelled!(JamApproval {
    Direct => "direct",
    HostApproves => "host_approves",
});

/// Where a person stands in a Jam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JamMemberState {
    /// Invited, not joined yet.
    Invited,
    /// In the Jam.
    Joined,
}

droppedneedle_kernel::spelled!(JamMemberState {
    Invited => "invited",
    Joined => "joined",
});

/// Where a song stands in a Jam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JamSongState {
    /// A member's song waiting for the host's OK.
    Suggested,
    /// In the queue.
    Queued,
}

droppedneedle_kernel::spelled!(JamSongState {
    Suggested => "suggested",
    Queued => "queued",
});

/// A Jam as the people in it see it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct JamView {
    /// The Jam.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Who hosts it.
    pub host: JamPerson,
    /// Whether the caller hosts it.
    pub you_host: bool,
    /// Whether members' songs wait for the host's OK.
    pub approval: JamApproval,
    /// Whether members may skip songs and move them, as the host does.
    pub members_control: bool,
    /// The song playing now, when the host's device has said.
    pub playing_item_id: Option<i64>,
    /// Bumped by every change.
    pub revision: i64,
    /// When it started, in milliseconds.
    pub created_at: i64,
    /// When it last changed, in milliseconds.
    pub changed_at: i64,
    /// Everyone else in it, and the people invited.
    pub members: Vec<JamMember>,
    /// Its songs in play order, those suggested included.
    pub songs: Vec<JamSong>,
    /// Where its song is, as the host's device last said; none until it
    /// says, and after a restart until it says again.
    pub timeline: Option<JamTimeline>,
}

/// A person, by account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct JamPerson {
    /// Their account.
    pub user_id: String,
    /// Their display name.
    pub display_name: String,
}

/// A person in a Jam, or invited to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct JamMember {
    /// Their account.
    pub user_id: String,
    /// Their display name.
    pub display_name: String,
    /// Joined, or invited.
    pub state: JamMemberState,
}

/// One song of a Jam.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct JamSong {
    /// This song's place in the Jam; the same song added twice has two.
    pub item_id: i64,
    /// The library track.
    pub track_id: String,
    /// Its title.
    pub title: String,
    /// Its artist, when the files name one.
    pub artist: Option<String>,
    /// Its album.
    pub album: String,
    /// Its length in seconds, when known.
    pub duration_seconds: Option<f64>,
    /// Who added it; null once their account is gone, and for a guest.
    pub added_by: Option<String>,
    /// The name a guest gave, when a guest added it.
    pub guest_name: Option<String>,
    /// Queued, or waiting for the host's OK.
    pub state: JamSongState,
    /// Its library album.
    pub album_id: String,
    /// Its first credited library artist, when it has one.
    pub artist_id: Option<String>,
    /// Its disc number.
    pub disc_number: i64,
    /// Its track number; 0 when the files give none.
    pub track_number: i64,
    /// Its codec, as the library's track reads give it.
    pub format: String,
    /// Whether its album is known to have no cover.
    pub art_missing: bool,
}

/// The caller's Jam and the Jams they are invited to.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct MyJams {
    /// The Jam they host or have joined.
    pub jam: Option<JamView>,
    /// Jams they are invited to, newest first.
    pub invites: Vec<JamInvite>,
}

/// An invitation to a Jam.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct JamInvite {
    /// The Jam.
    pub jam_id: String,
    /// Its name.
    pub name: String,
    /// Its host's display name.
    pub host_name: String,
}

/// The Jam a host hosts, as their player app's play queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppQueue {
    /// Its queued songs' library tracks, in play order.
    pub track_ids: Vec<String>,
    /// The index of the song playing, when one is.
    pub current: Option<usize>,
    /// Where that song is, in milliseconds.
    pub position_ms: i64,
    /// When the Jam last changed, in milliseconds.
    pub changed_ms: i64,
}

/// A Jam as its guests see it, through its guest link: no accounts.
#[derive(Debug, Clone, PartialEq)]
pub struct GuestJam {
    /// Its name.
    pub name: String,
    /// Whether guests' songs wait for the host's OK.
    pub approval: JamApproval,
    /// The song playing now.
    pub playing_item_id: Option<i64>,
    /// Its songs in play order, those waiting included.
    pub songs: Vec<GuestSong>,
}

/// One song of a Jam as its guests see it.
#[derive(Debug, Clone, PartialEq)]
pub struct GuestSong {
    /// Its place in the Jam.
    pub item_id: i64,
    /// The library track.
    pub track_id: String,
    /// Its title.
    pub title: String,
    /// Its artist, when the files name one.
    pub artist: Option<String>,
    /// Queued, or waiting for the host's OK.
    pub state: JamSongState,
    /// The guest who added it, when one did.
    pub guest_id: Option<i64>,
}
