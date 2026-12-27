//! Artists linked to MusicBrainz when their album is matched.
//!
//! While an album's match is accepted and the release's document is on
//! file, each credit of the album and of its mapped tracks is compared,
//! position by position, with the release's. A side whose credits line up
//! with the release's one for one proves, at each position, that the row
//! credited there is the MusicBrainz artist the release credits there,
//! when the names agree (as credited, or one of the artist's MusicBrainz
//! names when those were fetched). A name never picks a row: only the row
//! already at that position can be proven. Placeholder artists, Various
//! Artists rows and the sentinels prove nothing. A track whose file
//! credits only the lead of a release credit with guests is proven by the
//! album's proof of its one artist (`stand_in`).
//!
//! Proofs are stored per album and count only while the album, its match
//! and the credit they prove stay as they were ([`CURRENT_PROOF`]). A row
//! is then linked to `x` when its current proofs and its files' ids name
//! `x` and nothing else, and no other row holds `x`. These links are the
//! app's own (`automatic`): they follow the match and the files and give
//! way to a person. A person's or v2's link is never touched, except to
//! follow an artist MusicBrainz merged into another ([`merged_ids`]). A
//! release id MusicBrainz merged counts as the id it was merged into, and
//! the ids that disagree on a row are recorded to be asked about.
//!
//! Every change to a link, the app's or a person's, writes one audit row.
//! A person may link a row by hand or clear the link they set
//! ([`set_by_person`], [`clear_by_person`]); a change that would group the
//! row with another record is refused, so a hand-set link never starts a
//! merge.
//!
//! An album whose release document is not on file yet (an upgrade carries
//! matches but no documents) changes nothing: its proofs stay, and the
//! app's link of a row nothing proves stays while such an album credits
//! it. Identification fetches the missing documents when it is idle, and
//! a document that lands sends its albums through the next sweep.

mod manual;
mod proofs;
mod settle;

pub use manual::{
    ArtistLink, ArtistLinkError, LinkRefusal, LinkSource, StoredLink, artist_link, clear_by_person,
    set_by_person,
};
pub(crate) use manual::{without_new_join, would_group};
pub use proofs::{
    CreditState, Linked, MovedProof, ProofSubject, SWEEP_BATCH, automatic_links_after, link_album,
    placeholder, stale_albums,
};
pub(crate) use proofs::{
    RELEASE_DOCUMENT_MISSING, RELEASE_DOCUMENT_REFUSED, RELEASE_NOT_FOUND, mark_release_stale,
    mark_stale, release_settled, releases_waiting,
};
pub use settle::{
    LINK_CLEARED_BY_PERSON, LINK_GAVE_WAY, LINK_NOT_PROVEN, LINK_PROVEN, LINK_SET_BY_PERSON,
    LinkChange, UnlinkReason, plan, settle,
};
pub(crate) use settle::{audit_link, drop_app_link, settle_holders, touch_artist};
