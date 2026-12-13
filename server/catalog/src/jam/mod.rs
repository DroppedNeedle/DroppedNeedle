//! Jams: a queue one person shares with the people they invite.
//!
//! A Jam is a list of songs and one line saying what plays: this song, from
//! this spot, since this time, on this page or music app of the host's. The
//! host's pages and Subsonic apps give their word each time a song starts,
//! pauses or jumps, and only a word moves the line. Everyone else looks and
//! asks for songs, which wait for the host's OK until the host switches that
//! off.
//!
//! **Who may do what.** The host everything, including opening or closing
//! the guest link and letting waiting guests in. Anyone who joined may read
//! it, add songs, and take out their own; accounts may also leave, and once
//! the host turns `members_steer` on they may ask the host's playing device
//! to skip or seek and reorder upcoming songs. Someone invited sees the
//! Jam's name and whose it is, and may join or turn it down. A guest (a
//! person row with no account) joins through the link and code, uses the
//! same add and remove functions under the guest song caps, never steers,
//! never becomes a principal, and never extends the Jam's idle timer. To
//! anyone else, an admin included, there is no such Jam. The rights are read
//! in the write they guard, so someone taken out a moment ago can do nothing
//! more.
//!
//! **Where songs go** is in [`rules`]: a request goes after the last one
//! still to come, else right after the song playing, and is never passed
//! unheard. Songs before the line that were played stay for a look back,
//! [`KEPT_PLAYED`] of them.
//!
//! **How a change goes out.** Every change is one write, which raises the
//! Jam's revision by one, puts its end off by [`IDLE_MS`] (for accounts'
//! changes, never for a guest's change or knock) and hands one `jam_changed`
//! per account in it to the hub, to be sent once the write has committed. So
//! the messages leave in the order the changes landed: one for each that did,
//! also when whoever asked has hung up, and none for one that did not.
//! Whoever missed one reads the Jam again.
//!
//! A Jam nobody changed for that long reads as gone, and its rows go when
//! the next Jam starts or someone joins one. A song names its track with no
//! foreign key, so a track that left the library keeps its place in the list
//! and only has no details to show.

mod app;
mod change;
mod guests;
mod http;
mod rules;
mod service;
pub(crate) mod sql;

pub use app::AppReport;
pub use guests::{Door, DoorGuest, GuestDoor, GuestSong, GuestTrackHit, GuestView, Knocked};
pub use http::routes;
pub use service::{JamError, JamService, Who};

use droppedneedle_kernel::events::{JamChanged, JamFade};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Most songs in a Jam: the one playing, those after it and those waiting.
/// The sentence that says it is full names the number.
pub const MAX_SONGS: usize = 500;
/// Most accounts in a Jam, the host and those invited included. A sentence
/// names it too.
pub const MAX_PEOPLE: usize = 20;
/// Most joined guests in a Jam. People waiting at the door do not count
/// toward this cap.
pub const MAX_GUESTS: usize = 50;
/// Most guests waiting at the door for the host's OK at once.
pub const MAX_DOOR: usize = 10;
/// Most songs to come or waiting that one guest may hold at once.
pub const MAX_GUEST_SONGS: usize = 5;
/// Most songs to come or waiting that all guests together may hold at once.
pub const MAX_ALL_GUEST_SONGS: usize = 100;
/// Wrong codes after which a right code waits at the door for the host's OK.
pub const MAX_GUEST_MISSES: i64 = 100;
/// Most library search hits returned to a guest.
pub const MAX_GUEST_SEARCH: usize = 20;
/// Songs kept before the one playing, once another is added.
pub const KEPT_PLAYED: usize = 20;
/// Most songs a Jam ever holds, those played included, so no call names more.
/// A sentence names the number too.
pub const MAX_HELD: usize = MAX_SONGS + KEPT_PLAYED;
/// Most new songs a message carries. Past it everyone reads the Jam once.
pub const MAX_SENT: usize = 50;
/// How long a Jam lasts after its last change, milliseconds.
pub const IDLE_MS: i64 = 8 * 60 * 60 * 1000;
/// How long a wish locks out another press on the same song, milliseconds.
pub const LOCK_MS: i64 = 5_000;
/// How long the host's page may still obey a wish, milliseconds.
pub const OBEY_MS: i64 = 8_000;

/// What a page of the host's says about the song it plays.
#[derive(Debug, Clone, Deserialize, ToSchema)]
pub struct JamWord {
    /// The page, by an id it made up for itself: 1 to 64 letters, digits,
    /// dashes or underscores.
    pub player: String,
    /// How far into the song, milliseconds.
    pub position_ms: i64,
    /// False while paused.
    pub is_playing: bool,
    /// When that was so, unix milliseconds by the server's clock as the page
    /// knows it. Absent, or over 10 seconds from the server's own time, it
    /// is when the word arrived.
    #[serde(default)]
    pub at_ms: Option<i64>,
    /// The crossfade it plays with.
    #[serde(default)]
    pub fade: Option<JamFade>,
    /// The `at_ms` of a wish on the line that this word answers.
    #[serde(default)]
    pub answered_at_ms: Option<i64>,
}

/// A Jam that invites the caller. Nothing else of it shows before they join.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct JamInvite {
    /// The Jam.
    pub jam_id: String,
    /// Its name.
    pub name: String,
    /// The display name its host chose, else "No display name".
    pub host_name: String,
}

/// The caller's Jam and invites.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct MyJam {
    /// The Jam they are in, with nothing left out. A song whose file has
    /// gone is in its lists and has no entry in `songs`.
    pub jam: Option<JamChanged>,
    /// The Jams that invite them, the newest invite first.
    pub invites: Vec<JamInvite>,
}

/// The Jam someone is in as their music apps list it: the song playing and
/// those after it. Songs already played or waiting for an OK are not in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JamPlaylist {
    /// The Jam.
    pub id: String,
    /// Its name.
    pub name: String,
    /// The display name its host chose, else "No display name". None when
    /// it is their own Jam.
    pub host_name: Option<String>,
    /// When it started, unix milliseconds.
    pub created_at: i64,
    /// When it last changed, unix milliseconds.
    pub changed_at: i64,
    /// How many songs it holds that the library can play.
    pub songs: i64,
    /// Their length, seconds.
    pub seconds: i64,
}
