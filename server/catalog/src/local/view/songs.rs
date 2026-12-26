//! The view song by song, for a person who does not see every song of the
//! albums their library shows: lists and totals of songs test each one.

use rusqlite::Connection;

use super::super::store::CatalogMemo;
use super::LibraryView;
use super::internals::Seen;
use super::sql::{ViewLead, ViewRule, ViewTally};

impl Seen {
    /// The person of `view`, whatever part of the library it asks for, when
    /// they do not see every song of the albums their library shows.
    pub(crate) fn with_marks(
        conn: &Connection,
        view: &LibraryView,
    ) -> rusqlite::Result<Option<Self>> {
        if view.user_id.is_empty() {
            return Ok(None);
        }
        let seen = Self {
            view: view.clone(),
            by_song: true,
            ..Self::everything()
        };
        Ok(seen.head(conn)?.marks.then_some(seen))
    }

    /// Whether lists and totals of songs test each one.
    pub(crate) fn by_song(&self) -> bool {
        self.by_song
    }

    /// `lead` as a list of songs reads it.
    pub(crate) fn over_songs(&self, lead: ViewLead) -> ViewLead {
        if self.by_song { lead.songs() } else { lead }
    }

    /// [`Seen::totals`] for a total of songs, which tests each where the
    /// person does not see every song of their albums: an album's own count
    /// does not hold for them.
    pub(crate) fn song_totals(&self) -> (ViewTally, bool) {
        if !self.by_song {
            return self.totals();
        }
        let tally = match (self.rule, self.view.whole) {
            (ViewRule::NotMine, _) => ViewTally::RestSongs,
            (_, true) => ViewTally::WalkSongs,
            (_, false) => ViewTally::MembersSongs,
        };
        (tally, false)
    }

    /// Run `count` for the view's total of songs over `conn`: once, or for
    /// everyone and for the albums the view leaves out.
    pub(crate) fn song_total<F>(&self, conn: &Connection, count: F) -> rusqlite::Result<u64>
    where
        F: Fn(&Connection, &Self, ViewLead) -> rusqlite::Result<u64>,
    {
        self.total_of(conn, self.song_totals(), count)
    }

    /// [`Self::totals_on_conn`] for totals of songs.
    pub(crate) fn song_totals_on_conn<F>(
        &self,
        conn: &Connection,
        memo: &CatalogMemo,
        key: &str,
        personal: bool,
        count: F,
    ) -> rusqlite::Result<Vec<u64>>
    where
        F: Fn(&Connection, &Self, ViewLead) -> rusqlite::Result<Vec<u64>>,
    {
        self.totals_of(conn, memo, key, personal, self.song_totals(), count)
    }
}
