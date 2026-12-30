//! What a Jam says: the message that carries each change to the people in
//! it, and the notice that tells one person they are invited or out. A Jam
//! is read over the API in the message's shape too, so both live here,
//! below every crate that sends one.

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// One queued song, as the web player shows and plays it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct PlayQueueTrack {
    /// Library track id, the stream key.
    pub id: String,
    /// Title.
    pub title: String,
    /// Track artist display name.
    pub artist_name: String,
    /// Lead track artist id, when credited.
    pub artist_id: Option<String>,
    /// Owning library album id.
    pub album_id: String,
    /// Album title.
    pub album_title: String,
    /// Disc number.
    pub disc_number: i64,
    /// Track number.
    pub track_number: i64,
    /// Duration, seconds.
    pub duration_seconds: Option<f64>,
    /// Codec label, lowercased: `alac` for an ALAC file, else its container.
    pub format: String,
    /// Bit rate, kbps.
    pub bit_rate: Option<i64>,
    /// Sample rate, Hz.
    pub sample_rate: Option<i64>,
    /// Bit depth (lossless and PCM files).
    pub bit_depth: Option<i64>,
    /// Channels.
    pub channels: Option<i64>,
}

/// Where a person stands in a Jam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JamPersonState {
    /// Asked to it, not in it yet.
    Invited,
    /// Waiting for the host to let them in.
    Waiting,
    /// In it.
    Joined,
}

crate::spelled!(JamPersonState {
    Invited => "invited",
    Waiting => "waiting",
    Joined => "joined",
});

/// A person in a Jam, asked to it, or waiting at its door.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct JamPerson {
    /// Their number in this Jam, which songs name them by.
    pub id: i64,
    /// Their account. Absent for a guest who joined without an account.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub user_id: Option<String>,
    /// The display name they chose, else "No display name"; for a guest, the
    /// name they typed.
    pub name: String,
    /// Where they stand.
    pub state: JamPersonState,
    /// Whether they host it.
    pub host: bool,
}

/// A song in a Jam. Whether it waits and when it plays is in the lists that
/// hold its id.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct JamSong {
    /// Its number in this Jam. The same track added twice is two songs.
    pub id: i64,
    /// Who added it, by their number. A number nobody among the people has
    /// says as much as none: whoever it was is out.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub added_by: Option<i64>,
    /// The song itself.
    pub track: PlayQueueTrack,
}

/// What a person in the Jam asked the host's playing device to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JamSteerAction {
    /// Skip to the next song.
    Next,
    /// Go back to the previous song.
    Previous,
    /// Jump to `position_ms` in the song.
    Seek,
}

/// A wish written beside the line for the host's playing device to carry out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct JamAsk {
    /// What was asked for.
    pub does: JamSteerAction,
    /// The song on the line when the person pressed.
    pub song_id: i64,
    /// Where to seek, milliseconds; present only when `does` is `seek`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub position_ms: Option<i64>,
    /// When the server took the wish, unix milliseconds.
    pub at_ms: i64,
}

/// What plays: this song, from this spot, since this time, on this player.
/// Only the host's word changes it. It is stored as it is sent, and a Jam
/// outlives an update of the server, so a field added here needs a default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct JamPlaying {
    /// The host's page that plays, by the id it made up for itself, or
    /// `app:<hex>` when one of the host's music apps plays.
    pub player: String,
    /// The song.
    pub song_id: i64,
    /// How far into it at `at_ms`, milliseconds.
    pub position_ms: i64,
    /// When that was so, unix milliseconds by the server's clock.
    pub at_ms: i64,
    /// False while paused.
    pub is_playing: bool,
    /// The crossfade it plays with, when the page said so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub fade: Option<JamFade>,
    /// A wish written beside the line for the host's playing device to carry
    /// out; cleared once obeyed or moot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub asked: Option<JamAsk>,
}

/// How the page that plays a Jam goes from one song to the next. Whoever
/// plays along does it the same way, so both are at the next song together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct JamFade {
    /// How long one song blends into the next, 0 to 12 seconds; 0 is off.
    pub seconds: i64,
    /// Whether it blends where a song fades out.
    pub smart: bool,
    /// Whether songs that follow each other on an album blend too.
    pub inside_albums: bool,
}

impl ToSql for JamPlaying {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        serde_json::to_string(self)
            .map(ToSqlOutput::from)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))
    }
}

impl FromSql for JamPlaying {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        serde_json::from_str(value.as_str()?).map_err(|error| FromSqlError::Other(error.into()))
    }
}

/// `jam_changed`: what a Jam looks like after a change, sent to everyone in
/// it. Every change raises `revision` by one, and messages leave in that
/// order. What did not move is absent, so someone who holds the revision
/// before this one takes it as it is, and anyone else reads the Jam again.
/// Reading a Jam answers the same shape with nothing left out.
///
/// Two things change with no message and no new revision: a person whose
/// account is deleted is gone, a host with the whole Jam, and one who chose
/// another display name has it. Only a read, or the next message with
/// `people`, shows either, and that comes with the next song at the latest.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct JamChanged {
    /// The Jam.
    pub id: String,
    /// Raised by one with every change.
    pub revision: i64,
    /// When this was made, unix milliseconds by the server's clock.
    pub now_ms: i64,
    /// When the Jam goes unless something changes first, unix milliseconds.
    pub expires_at: i64,
    /// Its name.
    pub name: String,
    /// Whether songs from anyone but the host wait for the host's OK.
    pub songs_wait: bool,
    /// Whether everyone with an account in the Jam may skip, seek and move
    /// songs. Guests never may.
    pub members_steer: bool,
    /// What plays.
    pub playing: JamPlaying,
    /// Everyone in it or asked to it. Absent when nobody came, went or
    /// changed state and the same song plays.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub people: Option<Vec<JamPerson>>,
    /// Every song's id in play order, those already played first. It comes
    /// together with `waiting`. An id with no song in hand, after the Jam
    /// was read again, has lost its file.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub queue: Option<Vec<i64>>,
    /// The ids of the songs that wait for the host's OK, oldest first.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub waiting: Option<Vec<i64>>,
    /// The songs this change added. Empty when it added more than 50: then
    /// everyone reads the Jam once.
    pub songs: Vec<JamSong>,
}

/// What happened to a person's place in a Jam.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum JamNoticeKind {
    /// The host asked them to it.
    Invited,
    /// They left, or the host took them out. For someone only asked: they
    /// turned it down, or the host took the invite back.
    Out,
    /// The host ended it.
    Ended,
}

/// `jam_notice`: the user is invited to a Jam, or is no longer in one or
/// asked to one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct JamNotice {
    /// Id for de-duplication.
    pub event_id: String,
    /// What happened.
    pub kind: JamNoticeKind,
    /// The Jam.
    pub jam_id: String,
    /// Its name.
    pub name: String,
    /// The display name its host chose, else "No display name".
    pub host_name: String,
}
