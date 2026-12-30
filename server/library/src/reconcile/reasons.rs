//! Why a duplicate group needs a look, or why a request was refused: one
//! stable code, one plain sentence, and what to do about it.

pub use crate::reasons::Reason;

const fn reason(code: &'static str, message: &'static str, action: &'static str) -> Reason {
    Reason {
        code,
        message,
        action,
    }
}

// Why a group is listed. The codes match v2's.
pub const CONFLICTING_PROVIDER_IDENTITIES: Reason = reason(
    "CONFLICTING_PROVIDER_IDENTITIES",
    "These records share a name but point at different MusicBrainz artists.",
    "If they really are different people, mark them as distinct. Otherwise fix the wrong album's match.",
);
pub const AMBIGUOUS_CREDIT_STRUCTURE: Reason = reason(
    "AMBIGUOUS_CREDIT_STRUCTURE",
    "An album by one of these records has an artist credit that could not be split cleanly.",
    "Check the album's artist credit, or mark the records as distinct if they are different people.",
);
pub const INCOMPLETE_PROVIDER_PROOF: Reason = reason(
    "INCOMPLETE_PROVIDER_PROOF",
    "Only some of these records are matched to MusicBrainz yet, so they cannot be merged safely.",
    "Identify the unmatched albums; the records merge once every one points at the same artist.",
);
pub const NAME_MATCH_WITHOUT_PROVIDER_PROOF: Reason = reason(
    "NAME_MATCH_WITHOUT_PROVIDER_PROOF",
    "These records only share a name; none of them is matched to MusicBrainz.",
    "Identify their albums, or mark the records as distinct if they are different people.",
);
pub const CREDITS_MOVED: Reason = reason(
    "CREDITS_MOVED_WITHOUT_PROOF",
    "A tag edit moved this record's songs to another record.",
    "Merge them if it is one artist, or mark them as distinct.",
);
pub const SHARED_PROVIDER_IDENTITY: Reason = reason(
    "SHARED_PROVIDER_IDENTITY",
    "A link set by hand names the MusicBrainz artist another record already is.",
    "Merge them if it is one artist, or mark them as distinct.",
);
pub const NAMESAKE_LINK_CONFLICT: Reason = reason(
    "NAMESAKE_LINK_CONFLICT",
    "Setting this MusicBrainz link would join records that share a name.",
    "Merge them if it is one artist, or mark them as distinct.",
);
pub const RESOLVED_BY_NAME: Reason = reason(
    crate::corrections::artist_convergence::MERGED_BY_NAME,
    "A tag edit changed only how this artist's name is written or sorted, so the records were merged.",
    "Nothing to do.",
);
pub const RESOLVED_SAME_NAME: Reason = reason(
    crate::corrections::artist_convergence::SAME_NAME_JOINED,
    "These records have the same name and nothing shows they are different artists, so they were joined.",
    "Undo if they are different artists.",
);
pub const RESOLVED_V2_PLACEHOLDER: Reason = reason(
    crate::corrections::artist_convergence::V2_PLACEHOLDER_FOLDED,
    "The upgrade merged v2's Unknown Artist into this one.",
    "Nothing to do.",
);
pub const RESOLVED_AUTOMATICALLY: Reason = reason(
    "AUTOMATIC_PROVIDER_PROVEN_ARTIST_CONVERGENCE",
    "These records were merged automatically because MusicBrainz proved they are one artist.",
    "Nothing to do.",
);

// Refusals.
pub const GROUP_NOT_FOUND: Reason = reason(
    "ARTIST_GROUP_NOT_FOUND",
    "This duplicate artist group no longer exists.",
    "Reload the list; the records may have been merged or marked distinct already.",
);
pub const GROUP_RESOLVED: Reason = reason(
    "ARTIST_GROUP_RESOLVED",
    "A group that was merged automatically cannot be marked distinct.",
    "Nothing to do.",
);
pub const JOIN_NOT_UNDOABLE: Reason = reason(
    "ARTIST_JOIN_NOT_UNDOABLE",
    "Only a join made because two records share a name can be undone.",
    "Nothing to do.",
);
pub const JOIN_UNDONE: Reason = reason(
    "ARTIST_JOIN_UNDONE",
    "This join was undone already.",
    "Reload the list.",
);
pub const GROUP_STALE: Reason = reason(
    "STALE_REVISION",
    "The artist records in this group changed since you opened it.",
    "Reload the group and check it again.",
);

/// The listed reason for a stored code. Unknown codes from an automatic
/// merge read as the generic automatic merge.
pub fn for_code(code: &str) -> Reason {
    match code {
        "CONFLICTING_PROVIDER_IDENTITIES" => CONFLICTING_PROVIDER_IDENTITIES,
        "AMBIGUOUS_CREDIT_STRUCTURE" => AMBIGUOUS_CREDIT_STRUCTURE,
        "INCOMPLETE_PROVIDER_PROOF" => INCOMPLETE_PROVIDER_PROOF,
        "NAME_MATCH_WITHOUT_PROVIDER_PROOF" => NAME_MATCH_WITHOUT_PROVIDER_PROOF,
        "CREDITS_MOVED_WITHOUT_PROOF" => CREDITS_MOVED,
        "SHARED_PROVIDER_IDENTITY" => SHARED_PROVIDER_IDENTITY,
        "NAMESAKE_LINK_CONFLICT" => NAMESAKE_LINK_CONFLICT,
        code if code == RESOLVED_BY_NAME.code => RESOLVED_BY_NAME,
        code if code == RESOLVED_SAME_NAME.code => RESOLVED_SAME_NAME,
        code if code == RESOLVED_V2_PLACEHOLDER.code => RESOLVED_V2_PLACEHOLDER,
        _ => RESOLVED_AUTOMATICALLY,
    }
}
