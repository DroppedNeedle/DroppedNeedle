//! Discovery sections on artist and album pages: similar artists, top
//! songs, top albums, similar albums, and more by the same artist.
//!
//! ListenBrainz answers by default, with keyless MusicBrainz/iTunes fallbacks
//! where a person has not linked a ListenBrainz account.

mod sections;
mod similar;
mod top_songs;

#[cfg(test)]
mod tests;

pub(super) use self::sections::Section;
