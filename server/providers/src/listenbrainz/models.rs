//! ListenBrainz wire shapes for every read the client makes.
//!
//! Tolerant of unknown fields (serde skips them) and strict on identity: an
//! answer missing the field a caller keys on fails decoding, so a changed
//! answer reads as a payload error, never as "no listens" or "invalid".
//! Counts accept an integer or an integral float. A field read with `loose_*`
//! and no `default` must be there but may be null: that row alone is skipped.

use std::collections::HashMap;

use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer};

/// ListenBrainz's MusicBrainz mapping of a listen.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MbidMapping {
    /// Recording MBID.
    #[serde(default)]
    pub recording_mbid: Option<String>,
    /// Release MBID.
    #[serde(default)]
    pub release_mbid: Option<String>,
    /// Artist MBIDs.
    #[serde(default)]
    pub artist_mbids: Option<Vec<String>>,
}

/// `POST /1/metadata/recording/` with `inc=release` or `inc=artist release`:
/// recording MBID to its metadata.
///
/// Verified against api.listenbrainz.org/1/metadata/recording/ on 2026-11-02: tests/fixtures/listenbrainz/recording_metadata_post.json.
/// Verified against api.listenbrainz.org/1/metadata/recording/ on 2026-12-11: tests/fixtures/listenbrainz/recording_metadata_artist_post.json.
pub type RecordingMetadataAnswer = HashMap<String, RecordingMetadata>;

/// One recording's metadata.
#[derive(Debug, Clone, Deserialize)]
pub struct RecordingMetadata {
    /// The recording's own fields.
    #[serde(default)]
    pub recording: Option<RecordingFields>,
    /// The artist credit, under `inc=artist`.
    #[serde(default)]
    pub artist: Option<ArtistCredit>,
    /// The release the recording resolves to, under `inc=release`.
    #[serde(default)]
    pub release: Option<RecordingRelease>,
}

/// A recording's own fields.
#[derive(Debug, Clone, Deserialize)]
pub struct RecordingFields {
    /// Recording title.
    #[serde(default, deserialize_with = "loose_text")]
    pub name: Option<String>,
}

/// The release a recording resolves to.
#[derive(Debug, Clone, Deserialize)]
pub struct RecordingRelease {
    /// Release-group MBID: the identity the lookup exists for.
    pub release_group_mbid: String,
    /// Release title.
    #[serde(default, deserialize_with = "loose_text")]
    pub name: Option<String>,
}

/// `GET /1/cf/recommendation/user/{user}/recording`: the recordings
/// ListenBrainz's collaborative filtering recommends to a user, highest
/// score first, each with when the user last listened to it (null for
/// never). ListenBrainz answers 204 while it has none for the user and 404
/// for an unknown user (recorded 2026-12-11, no file).
///
/// Verified against api.listenbrainz.org/1/cf/recommendation/user/{user}/recording on 2026-12-11: tests/fixtures/listenbrainz/recording_recommendations_user.json.
#[derive(Debug, Clone, Deserialize)]
pub struct RecordingRecommendationsAnswer {
    /// The answer's payload.
    pub payload: RecordingRecommendationsPayload,
}

/// The recommendations of one user.
#[derive(Debug, Clone, Deserialize)]
pub struct RecordingRecommendationsPayload {
    /// The recommended recordings, best first. Required: an answer without
    /// the list is not "none".
    pub mbids: Vec<RecommendedRecordingRow>,
}

/// One recommended recording.
#[derive(Debug, Clone, Deserialize)]
pub struct RecommendedRecordingRow {
    /// Recording MBID: required identity.
    pub recording_mbid: String,
    /// When the user last listened to it, ISO 8601; null for never.
    /// Required: an answer without it does not say "never".
    #[serde(deserialize_with = "Option::deserialize")]
    pub latest_listened_at: Option<String>,
}

/// `POST /1/submit-listens`: the listens were taken.
///
/// Not recorded: submitting changes the account. ListenBrainz answers
/// `{"status": "ok"}` to every kind of submission, or an error status
/// (`listenbrainz/webserver/views/api.py`, `submit_listen`, read 2026-12-13).
#[derive(Debug, Clone, Deserialize)]
pub struct SubmitAnswer {
    /// Required: an answer without it does not say the listens were taken.
    pub status: SubmitStatus,
}

/// What a submission's answer says.
#[derive(Debug, Clone, Deserialize)]
pub enum SubmitStatus {
    /// Taken.
    #[serde(rename = "ok")]
    Ok,
}

/// `GET /1/metadata/release_group/` with `inc=artist tag release`:
/// release-group MBID to its metadata. An unknown MBID is left out, so an
/// answer for only unknown ids is `{}`.
///
/// Verified against api.listenbrainz.org/1/metadata/release_group/ on 2026-11-02: tests/fixtures/listenbrainz/release_group_metadata.json.
/// Verified against api.listenbrainz.org/1/metadata/release_group/ on 2026-11-02: tests/fixtures/listenbrainz/release_group_metadata_unknown.json.
pub type ReleaseGroupMetadataAnswer = HashMap<String, ReleaseGroupEntry>;

/// One release group's metadata. Only the tags are read.
#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseGroupEntry {
    /// Artist and release-group tags.
    #[serde(default)]
    pub tag: Option<TagGroups>,
}

/// The tag lists of one release group.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TagGroups {
    /// Tags on the credited artists.
    #[serde(default)]
    pub artist: Vec<TagItem>,
    /// Tags on the release group.
    #[serde(default)]
    pub release_group: Vec<TagItem>,
}

/// One tag. Curated genres carry `genre_mbid`; folksonomy tags omit it.
#[derive(Debug, Clone, Deserialize)]
pub struct TagItem {
    /// Tag text: required identity.
    pub tag: String,
    /// How many people applied it.
    #[serde(deserialize_with = "required_count")]
    pub count: i64,
    /// Curated genre MBID.
    #[serde(default)]
    pub genre_mbid: Option<String>,
}

/// `POST /1/popularity/release-group`: one row per asked MBID.
///
/// Verified against api.listenbrainz.org/1/popularity/release-group on 2026-11-02: tests/fixtures/listenbrainz/popularity_release_group_post.json.
/// Again on 2026-11-22 with no token and 347 ids
/// (tests/fixtures/listenbrainz/popularity_release_group_radiohead_post.json):
/// one row per id, sorted as sent, and 20 ids with both counts `null`.
pub type ReleaseGroupPopularityAnswer = Vec<ReleaseGroupPopularity>;

/// One release group's listen count.
#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseGroupPopularity {
    /// Release-group MBID: required identity.
    pub release_group_mbid: String,
    /// Total listens; absent or not a whole number when ListenBrainz has
    /// no count.
    #[serde(default, deserialize_with = "loose_count")]
    pub total_listen_count: Option<i64>,
    /// Distinct listeners, read like the listen count. On the recorded row
    /// in tests/fixtures/listenbrainz/popularity_release_group_post.json
    /// (2026-11-02).
    #[serde(default, deserialize_with = "loose_count")]
    pub total_user_count: Option<i64>,
}

/// `POST /1/popularity/recording`: one row per asked MBID, in the shape
/// of the release-group answer. Verified against
/// api.listenbrainz.org/1/popularity/recording on 2026-11-13: a known
/// recording answers a count, an unknown one `null`.
pub type RecordingPopularityAnswer = Vec<RecordingPopularity>;

/// One recording's listen count.
#[derive(Debug, Clone, Deserialize)]
pub struct RecordingPopularity {
    /// Recording MBID: required identity.
    pub recording_mbid: String,
    /// Total listens; absent or not a whole number when ListenBrainz has
    /// no count, and the row is skipped.
    #[serde(default, deserialize_with = "loose_count")]
    pub total_listen_count: Option<i64>,
    /// Distinct listeners behind those plays.
    #[serde(default, deserialize_with = "loose_count")]
    pub total_user_count: Option<i64>,
}

/// `GET /1/popularity/top-release-groups-for-artist/{mbid}`, most played
/// first.
///
/// Verified against api.listenbrainz.org/1/popularity/top-release-groups-for-artist/{mbid} on 2026-11-02: tests/fixtures/listenbrainz/top_release_groups_radiohead.json.
pub type TopReleaseGroupsAnswer = Vec<TopReleaseGroupRow>;

/// One of an artist's top release groups. The fields beside the count
/// are on every row of tests/fixtures/listenbrainz/top_release_groups_radiohead.json
/// (2026-11-02), and absent reads as unknown.
#[derive(Debug, Clone, Deserialize)]
pub struct TopReleaseGroupRow {
    /// Release-group MBID: required identity.
    pub release_group_mbid: String,
    /// Total listens: on every recorded row. The row is skipped if null.
    #[serde(deserialize_with = "loose_count")]
    pub total_listen_count: Option<i64>,
    /// Distinct listeners.
    #[serde(default, deserialize_with = "loose_count")]
    pub total_user_count: Option<i64>,
    /// The release group's own fields.
    #[serde(default)]
    pub release_group: Option<TopReleaseGroupFields>,
    /// The artist credit.
    #[serde(default)]
    pub artist: Option<ArtistCredit>,
}

/// A top release group's title, type and date.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TopReleaseGroupFields {
    /// Display name.
    #[serde(default)]
    pub name: Option<String>,
    /// MusicBrainz primary type (`Album`, `EP`, `Single`, `Broadcast`,
    /// `Other`); null on one recorded row.
    #[serde(default, rename = "type", deserialize_with = "loose_text")]
    pub primary_type: Option<String>,
    /// First release date, `YYYY`, `YYYY-MM` or `YYYY-MM-DD`; an empty
    /// string on 86 recorded rows, which reads as absent.
    #[serde(default, deserialize_with = "loose_text")]
    pub date: Option<String>,
}

/// An artist credit: its display name and the credited artists.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ArtistCredit {
    /// Display name of the whole credit.
    #[serde(default)]
    pub name: Option<String>,
    /// The credited artists, in credit order. Absent, not a list, or a
    /// list with an entry that is not an artist reads as unknown.
    #[serde(default, deserialize_with = "loose_credits")]
    pub artists: Option<Vec<CreditedArtist>>,
}

/// One artist in a credit.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CreditedArtist {
    /// The artist's MBID; on every recorded entry.
    #[serde(default, deserialize_with = "loose_text")]
    pub artist_mbid: Option<String>,
}

/// `GET /1/popularity/top-recordings-for-artist/{mbid}`, most played first.
///
/// Verified against api.listenbrainz.org/1/popularity/top-recordings-for-artist/{mbid} on 2026-11-02: tests/fixtures/listenbrainz/top_recordings_radiohead.json.
pub type TopRecordingsAnswer = Vec<TopRecordingRow>;

/// One of an artist's top recordings.
#[derive(Debug, Clone, Deserialize)]
pub struct TopRecordingRow {
    /// Recording title, which keys the row: on every recorded row. The row
    /// is skipped if it is null or blank.
    #[serde(deserialize_with = "loose_text")]
    pub recording_name: Option<String>,
    /// Credited artist name.
    #[serde(default)]
    pub artist_name: Option<String>,
    /// Total listens: on every recorded row. The row is skipped if null.
    #[serde(deserialize_with = "loose_count")]
    pub total_listen_count: Option<i64>,
    /// Recording MBID.
    #[serde(default)]
    pub recording_mbid: Option<String>,
    /// Release title.
    #[serde(default)]
    pub release_name: Option<String>,
    /// Release MBID.
    #[serde(default)]
    pub release_mbid: Option<String>,
}

/// `GET /similar-artists/json` on the labs host, for one artist: the
/// similar artists, highest score first.
///
/// Verified against labs.api.listenbrainz.org/similar-artists/json on 2026-11-22: tests/fixtures/listenbrainz/labs_similar_artists_radiohead.json (100 rows)
/// and tests/fixtures/listenbrainz/labs_similar_artists_unknown.json (`[]` for an id labs does not know).
/// A read of another artist the same day had rows whose `reference_mbid` was
/// null.
pub type ScoredSimilarArtistsAnswer = Vec<ScoredSimilarArtistRow>;

/// One scored similar artist. The other recorded fields (`comment`, `type`,
/// `gender`) are not read.
#[derive(Debug, Clone, Deserialize)]
pub struct ScoredSimilarArtistRow {
    /// Artist MBID: required identity.
    pub artist_mbid: String,
    /// Co-listening score: on every recorded row. The row is skipped
    /// without one.
    #[serde(default, deserialize_with = "loose_count")]
    pub score: Option<i64>,
    /// Display name.
    #[serde(default, deserialize_with = "loose_text")]
    pub name: Option<String>,
    /// The artist the score is measured from.
    #[serde(default, deserialize_with = "loose_text")]
    pub reference_mbid: Option<String>,
}

/// `POST /1/popularity/artist`: one row per asked MBID.
///
/// Verified against api.listenbrainz.org/1/popularity/artist on 2026-11-22: tests/fixtures/listenbrainz/popularity_artist_post.json.
/// An id ListenBrainz does not know answers a row with both counts null.
pub type ArtistPopularityAnswer = Vec<ArtistPopularityRow>;

/// One artist's listen and listener counts.
#[derive(Debug, Clone, Deserialize)]
pub struct ArtistPopularityRow {
    /// Artist MBID: required identity.
    pub artist_mbid: String,
    /// Total listens; null for an unknown id, which gives no count.
    #[serde(default, deserialize_with = "loose_count")]
    pub total_listen_count: Option<i64>,
    /// Distinct listeners, read like the listen count.
    #[serde(default, deserialize_with = "loose_count")]
    pub total_user_count: Option<i64>,
}

/// `GET /1/validate-token`.
///
/// Verified against api.listenbrainz.org/1/validate-token on 2026-11-02: tests/fixtures/listenbrainz/validate_token_invalid.json.
/// A made-up token gets a 200 with `valid: false`, not a 401.
/// Not verified: the answer to a good token, recorded later.
#[derive(Debug, Clone, Deserialize)]
pub struct ValidateTokenAnswer {
    /// The verdict: required, so a changed answer is never "invalid".
    pub valid: bool,
    /// The account the token belongs to, on a valid token.
    #[serde(default)]
    pub user_name: Option<String>,
}

/// `GET /1/user/{user}/listen-count`.
///
/// Verified against api.listenbrainz.org/1/user/{user}/listen-count on 2026-11-03: tests/fixtures/listenbrainz/listen_count_account.json.
/// Verified against api.listenbrainz.org/1/user/{user}/listen-count on 2026-11-02: tests/fixtures/listenbrainz/listen_count_unknown_user.json (the 404 only).
#[derive(Debug, Clone, Deserialize)]
pub struct ListenCountAnswer {
    /// The envelope.
    pub payload: ListenCountPayload,
}

/// The listen-count envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct ListenCountPayload {
    /// The user's listen count: required, so a changed answer is never
    /// "0 listens".
    #[serde(deserialize_with = "required_count")]
    pub count: i64,
}

/// `GET /1/stats/sitewide/artists` and `GET /1/stats/user/{user}/artists`.
///
/// Verified against api.listenbrainz.org/1/stats/sitewide/artists on 2026-11-02: tests/fixtures/listenbrainz/sitewide_artists.json.
/// The account answered 204 on 2026-11-03 (`count=5`), which reads as an
/// empty list. Not verified: the 200 answer of /1/stats/user/{user}/artists.
#[derive(Debug, Clone, Deserialize)]
pub struct ArtistStatsAnswer {
    /// The envelope.
    pub payload: ArtistStatsPayload,
}

/// The artist stats envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct ArtistStatsPayload {
    /// The ranked artists. Required: an answer without the list is not "no
    /// artists". A list not computed yet is a 204.
    pub artists: Vec<ArtistStatRow>,
}

/// One ranked artist. Name and count are on every recorded row; the row is
/// skipped if either is null.
#[derive(Debug, Clone, Deserialize)]
pub struct ArtistStatRow {
    /// Artist name, which keys the row.
    #[serde(deserialize_with = "loose_text")]
    pub artist_name: Option<String>,
    /// Listens in the range.
    #[serde(deserialize_with = "loose_count")]
    pub listen_count: Option<i64>,
    /// The one MBID the sitewide list sends (recorded 2026-11-02).
    #[serde(default, deserialize_with = "loose_text")]
    pub artist_mbid: Option<String>,
    /// The MBID list the user list is expected to send. Not verified: kept
    /// until the user answer is recorded.
    #[serde(default)]
    pub artist_mbids: Option<Vec<String>>,
}

/// `GET /1/stats/sitewide/release-groups` and
/// `GET /1/stats/user/{user}/release-groups`.
///
/// Verified against api.listenbrainz.org/1/stats/sitewide/release-groups on 2026-11-02: tests/fixtures/listenbrainz/sitewide_release_groups.json.
/// The account answered 204 on 2026-11-03 (`count=5`), which reads as an
/// empty list. Not verified: the 200 answer of /1/stats/user/{user}/release-groups.
#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseGroupStatsAnswer {
    /// The envelope.
    pub payload: ReleaseGroupStatsPayload,
}

/// The release-group stats envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseGroupStatsPayload {
    /// The ranked release groups. Required, as for the artist list.
    pub release_groups: Vec<ReleaseGroupStatRow>,
}

/// One ranked release group. Title, artist and count are on every recorded
/// row; the row is skipped if any is null.
#[derive(Debug, Clone, Deserialize)]
pub struct ReleaseGroupStatRow {
    /// Release group title.
    #[serde(deserialize_with = "loose_text")]
    pub release_group_name: Option<String>,
    /// Credited artist.
    #[serde(deserialize_with = "loose_text")]
    pub artist_name: Option<String>,
    /// Listens in the range.
    #[serde(deserialize_with = "loose_count")]
    pub listen_count: Option<i64>,
    /// Release group MBID, when mapped.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_group_mbid: Option<String>,
    /// Artist MBIDs, when mapped.
    #[serde(default)]
    pub artist_mbids: Option<Vec<String>>,
}

/// `GET /1/stats/user/{user}/recordings`.
///
/// The account answered 204 on 2026-11-03 (`count=5`), which reads as an
/// empty list. Not verified: the 200 answer.
#[derive(Debug, Clone, Deserialize)]
pub struct RecordingStatsAnswer {
    /// The envelope.
    pub payload: RecordingStatsPayload,
}

/// The recording stats envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct RecordingStatsPayload {
    /// The ranked recordings. Required, as for the artist list.
    pub recordings: Vec<RecordingStatRow>,
}

/// One ranked recording. The row is skipped if a name or the count is null.
#[derive(Debug, Clone, Deserialize)]
pub struct RecordingStatRow {
    /// Track title.
    #[serde(deserialize_with = "loose_text")]
    pub track_name: Option<String>,
    /// Credited artist.
    #[serde(deserialize_with = "loose_text")]
    pub artist_name: Option<String>,
    /// Listens in the range.
    #[serde(deserialize_with = "loose_count")]
    pub listen_count: Option<i64>,
    /// Recording MBID, when mapped.
    #[serde(default, deserialize_with = "loose_text")]
    pub recording_mbid: Option<String>,
}

/// `GET /1/stats/user/{user}/genre-activity`.
///
/// Verified against api.listenbrainz.org/1/stats/user/{user}/genre-activity on 2026-11-07: tests/fixtures/listenbrainz/genre_activity_user.json.
/// A list not computed yet is a 204, which reads as an empty list.
#[derive(Debug, Clone, Deserialize)]
pub struct GenreActivityAnswer {
    /// The envelope.
    pub payload: GenreActivityPayload,
}

/// The genre activity envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct GenreActivityPayload {
    /// One row per genre and hour bucket. Required, as for the artist list.
    pub genre_activity: Vec<GenreActivityRow>,
}

/// One genre in one hour bucket.
#[derive(Debug, Clone, Deserialize)]
pub struct GenreActivityRow {
    /// Genre label. The row is skipped if it is null or blank.
    #[serde(deserialize_with = "loose_text")]
    pub genre: Option<String>,
    /// Listens in the bucket. An absent count adds nothing to the genre.
    #[serde(default, deserialize_with = "loose_count")]
    pub listen_count: Option<i64>,
}

/// `GET /1/explore/fresh-releases/`: every release of the last days,
/// sitewide.
///
/// Verified against api.listenbrainz.org/1/explore/fresh-releases/ on 2026-11-25 with `days=90`, `past=true`, `future=false` and `sort=release_date`, no token: tests/fixtures/listenbrainz/fresh_releases_sitewide.json (seven of the 36,684 rows answered). Every row carried a release group, a list of artist ids and a `YYYY-MM-DD` date; 650 had no primary type and 3,528 one secondary type, sent as one string. Rows come oldest first.
#[derive(Debug, Clone, Deserialize)]
pub struct FreshReleasesAnswer {
    /// The envelope.
    pub payload: FreshReleasesPayload,
}

/// The fresh-releases envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct FreshReleasesPayload {
    /// The releases. Required: an answer without the list is not "nothing new".
    pub releases: Vec<FreshReleaseRow>,
}

/// One fresh release. The row is skipped if its release group, its title,
/// its artist ids or its date is missing, null or blank.
#[derive(Debug, Clone, Deserialize)]
pub struct FreshReleaseRow {
    /// Release group MBID.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_group_mbid: Option<String>,
    /// Release title.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_name: Option<String>,
    /// Credited artist, as the credit reads.
    #[serde(default, deserialize_with = "loose_text")]
    pub artist_credit_name: Option<String>,
    /// Credited artist MBIDs, in credit order.
    #[serde(default)]
    pub artist_mbids: Option<Vec<String>>,
    /// Release date, `YYYY-MM-DD`.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_date: Option<String>,
    /// The release group's primary type, as MusicBrainz spells it.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_group_primary_type: Option<String>,
    /// The release group's secondary type, one name.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_group_secondary_type: Option<String>,
    /// The release the row was found through.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_mbid: Option<String>,
}

/// `GET /1/feedback/user/{user}/get-feedback`.
///
/// Verified against api.listenbrainz.org/1/feedback/user/{user}/get-feedback on 2026-11-03 with `score=1&count=5`: tests/fixtures/listenbrainz/feedback_account.json. Its rows carry no metadata.
/// Not verified: `metadata=true`, which the loved-recordings and loved-artist reads send, so the `track_metadata` shape stays unconfirmed.
/// No spelling is removed: the recording covers the count read only, and both reads decode through this type. A list under no spelling fails decoding.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum FeedbackAnswer {
    /// The body inside a `payload`.
    Wrapped {
        /// The body.
        payload: FeedbackBody,
    },
    /// The body at the top level.
    Direct(FeedbackBody),
}

impl FeedbackAnswer {
    /// The feedback rows, under whichever spelling they came.
    #[must_use]
    pub fn rows(self) -> Vec<FeedbackRow> {
        let (Self::Wrapped { payload: body } | Self::Direct(body)) = self;
        match body {
            FeedbackBody::Rows(rows) | FeedbackBody::Keyed { feedback: rows } => rows,
        }
    }
}

/// The feedback list, bare or under a key.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum FeedbackBody {
    /// A bare list.
    Rows(Vec<FeedbackRow>),
    /// A list under `feedback` or `recordings`.
    Keyed {
        /// The rows.
        #[serde(alias = "recordings")]
        feedback: Vec<FeedbackRow>,
    },
}

/// One feedback row. Nothing here is required: the list is what the sample
/// counts, and a row with no title anywhere is skipped where titles matter.
#[derive(Debug, Clone, Deserialize)]
pub struct FeedbackRow {
    /// Metadata, first spelling.
    #[serde(default)]
    pub recording_metadata: Option<FeedbackMetadata>,
    /// Metadata, second spelling.
    #[serde(default)]
    pub track_metadata: Option<FeedbackMetadata>,
    /// Metadata, third spelling.
    #[serde(default)]
    pub metadata: Option<FeedbackMetadata>,
    /// Track title beside the metadata.
    #[serde(default, deserialize_with = "loose_text")]
    pub track_name: Option<String>,
    /// Artist name beside the metadata.
    #[serde(default, deserialize_with = "loose_text")]
    pub artist_name: Option<String>,
    /// Release title beside the metadata.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_name: Option<String>,
    /// Recording MBID.
    #[serde(default, deserialize_with = "loose_text")]
    pub recording_mbid: Option<String>,
    /// Release MBID.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_mbid: Option<String>,
}

/// The metadata of one feedback row.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FeedbackMetadata {
    /// Track title.
    #[serde(default, deserialize_with = "loose_text")]
    pub track_name: Option<String>,
    /// Track title, second spelling.
    #[serde(default, deserialize_with = "loose_text")]
    pub recording_name: Option<String>,
    /// Artist name.
    #[serde(default, deserialize_with = "loose_text")]
    pub artist_name: Option<String>,
    /// Artist name, second spelling.
    #[serde(default, deserialize_with = "loose_text")]
    pub artist: Option<String>,
    /// Release title.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_name: Option<String>,
    /// Release title, second spelling.
    #[serde(default, deserialize_with = "loose_text")]
    pub album_name: Option<String>,
    /// Recording MBID.
    #[serde(default, deserialize_with = "loose_text")]
    pub recording_mbid: Option<String>,
    /// Release MBID.
    #[serde(default, deserialize_with = "loose_text")]
    pub release_mbid: Option<String>,
    /// Artist MBIDs.
    #[serde(default)]
    pub artist_mbids: Option<Vec<String>>,
    /// A lone artist MBID.
    #[serde(default, deserialize_with = "loose_text")]
    pub artist_mbid: Option<String>,
    /// ListenBrainz's own MusicBrainz mapping.
    #[serde(default)]
    pub mbid_mapping: Option<MbidMapping>,
}

/// `GET /1/user/{user}/playlists/recommendations`, and the user's own and
/// collaborator lists (`/playlists`, `/playlists/collaborator`), which
/// answer the same shape.
///
/// Verified against api.listenbrainz.org/1/user/{user}/playlists/recommendations on 2026-11-03: tests/fixtures/listenbrainz/recommendation_playlists_account.json (an empty list, for a new account).
/// Verified against api.listenbrainz.org/1/user/{user}/playlists on
/// 2026-12-20, a public account's list: `count`, `offset`,
/// `playlist_count` and `playlists`, each entry's `playlist` a JSPF header
/// with an empty `track`. The older code read a 404 as "none yet"; no 404
/// is recorded for these endpoints.
#[derive(Debug, Clone, Deserialize)]
pub struct RecommendationPlaylistsAnswer {
    /// The playlists. Required: an answer without the list is not "none".
    pub playlists: Vec<PlaylistEntry>,
}

/// One entry of the recommendations list.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistEntry {
    /// The JSPF playlist.
    pub playlist: PlaylistHeader,
}

/// The header of a JSPF playlist.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistHeader {
    /// The playlist's URL, whose last segment is its id: required. The entry
    /// is skipped if it is null or blank.
    #[serde(deserialize_with = "loose_text")]
    pub identifier: Option<String>,
    /// Playlist title.
    #[serde(default, deserialize_with = "loose_text")]
    pub title: Option<String>,
    /// The ListenBrainz user who made it.
    #[serde(default, deserialize_with = "loose_text")]
    pub creator: Option<String>,
    /// Creation date as ListenBrainz sends it.
    #[serde(default, deserialize_with = "loose_text")]
    pub date: Option<String>,
    /// JSPF extensions.
    #[serde(default)]
    pub extension: Option<PlaylistExtensions>,
}

/// The JSPF extensions of a playlist.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistExtensions {
    /// The MusicBrainz playlist extension.
    #[serde(default, rename = "https://musicbrainz.org/doc/jspf#playlist")]
    pub musicbrainz: Option<PlaylistExtension>,
}

/// The MusicBrainz playlist extension.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistExtension {
    /// Its extra fields.
    #[serde(default)]
    pub additional_metadata: Option<PlaylistAdditionalMetadata>,
}

/// A playlist's extra fields.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistAdditionalMetadata {
    /// What made the playlist.
    #[serde(default)]
    pub algorithm_metadata: Option<AlgorithmMetadata>,
}

/// What made a playlist.
#[derive(Debug, Clone, Deserialize)]
pub struct AlgorithmMetadata {
    /// The algorithm, such as `weekly-jams`.
    #[serde(default, deserialize_with = "loose_text")]
    pub source_patch: Option<String>,
}

/// `GET /1/playlist/{id}`. A 404 is a playlist that was replaced or is
/// private to someone else.
///
/// Verified against a public playlist on 2026-12-20: `playlist` with
/// `title`, `creator`, `date` and `track`, each track's `identifier` a
/// list holding its `musicbrainz.org/recording/` URL.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistAnswer {
    /// The JSPF playlist.
    pub playlist: PlaylistBody,
}

/// A JSPF playlist with its tracks.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistBody {
    /// Playlist title.
    #[serde(default, deserialize_with = "loose_text")]
    pub title: Option<String>,
    /// Creation date as ListenBrainz sends it.
    #[serde(default, deserialize_with = "loose_text")]
    pub date: Option<String>,
    /// Tracks in playlist order.
    #[serde(default)]
    pub track: Option<Vec<PlaylistTrack>>,
}

/// One JSPF track. JSPF makes every field optional and no answer is recorded
/// yet, so a track missing its title or creator is skipped, not a failed
/// playlist.
#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistTrack {
    /// Track title.
    #[serde(default, deserialize_with = "loose_text")]
    pub title: Option<String>,
    /// Credited artist.
    #[serde(default, deserialize_with = "loose_text")]
    pub creator: Option<String>,
    /// Album title.
    #[serde(default, deserialize_with = "loose_text")]
    pub album: Option<String>,
    /// Identifier URLs; the recording's holds its MBID.
    #[serde(default, deserialize_with = "loose_strings")]
    pub identifier: Vec<String>,
    /// Length in milliseconds.
    #[serde(default, deserialize_with = "loose_count")]
    pub duration: Option<i64>,
    /// JSPF extensions.
    #[serde(default)]
    pub extension: Option<TrackExtensions>,
}

/// The JSPF extensions of a track.
#[derive(Debug, Clone, Deserialize)]
pub struct TrackExtensions {
    /// The MusicBrainz track extension.
    #[serde(default, rename = "https://musicbrainz.org/doc/jspf#track")]
    pub musicbrainz: Option<TrackExtension>,
}

/// The MusicBrainz track extension.
#[derive(Debug, Clone, Deserialize)]
pub struct TrackExtension {
    /// Its extra fields.
    #[serde(default)]
    pub additional_metadata: Option<TrackAdditionalMetadata>,
}

/// A track's extra fields.
#[derive(Debug, Clone, Deserialize)]
pub struct TrackAdditionalMetadata {
    /// The credited artists, in order.
    #[serde(default)]
    pub artists: Option<Vec<TrackArtist>>,
    /// The release the cover art comes from.
    #[serde(default, deserialize_with = "loose_text")]
    pub caa_release_mbid: Option<String>,
}

/// One credited artist of a track.
#[derive(Debug, Clone, Deserialize)]
pub struct TrackArtist {
    /// Artist MBID.
    #[serde(default, deserialize_with = "loose_text")]
    pub artist_mbid: Option<String>,
}

/// One export of a person's data: the answer to `POST /1/export/` and to
/// `GET /1/export/{id}`, and each row of `GET /1/export/list`.
///
/// Not recorded yet: written from ListenBrainz's description of the answer
/// (`docs/users/api/export.rst`) and the code that writes it
/// (`listenbrainz/db/user_data_export.py`, `_row_to_dict`), both read at
/// listenbrainz-server 6a2ea2a24 on 2026-11-23. `export_id` is an integer,
/// `status` one of `waiting`, `in_progress`, `completed` and `failed`,
/// `created` and `available_until` ISO 8601 times (the second null until
/// the export completes), `start_time` and `end_time` the range asked
/// for, in unix seconds, null when none was. The id and the status are
/// identity; tests/fixtures/listenbrainz/export_*.json hold answers in
/// that shape.
#[derive(Debug, Clone, Deserialize)]
pub struct ExportAnswer {
    /// The export's id.
    pub export_id: i64,
    /// What it exports.
    #[serde(rename = "type", default, deserialize_with = "loose_text")]
    pub kind: Option<String>,
    /// Where it stands.
    pub status: ExportStatus,
    /// When it was asked for.
    #[serde(default, deserialize_with = "loose_text")]
    pub created: Option<String>,
    /// Until when a completed one can be downloaded.
    #[serde(default, deserialize_with = "loose_text")]
    pub available_until: Option<String>,
    /// The first listen time asked for, unix seconds.
    #[serde(default, deserialize_with = "loose_count")]
    pub start_time: Option<i64>,
    /// The last listen time asked for, unix seconds.
    #[serde(default, deserialize_with = "loose_count")]
    pub end_time: Option<i64>,
}

/// Where an export stands, as ListenBrainz spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportStatus {
    /// Asked for, not started.
    Waiting,
    /// Being made.
    InProgress,
    /// Ready to download.
    Completed,
    /// It could not be made.
    Failed,
    /// A status this client does not know: read as still being made.
    #[serde(other)]
    Unknown,
}

/// `GET /1/export/list`: the person's exports, newest first.
pub type ExportListAnswer = Vec<ExportAnswer>;

/// `GET /1/user/{user}/listens` with `min_ts`, read for a person's kept
/// history: the listens as export lines, so they get the same checks as
/// an uploaded file.
///
/// Verified against api.listenbrainz.org/1/user/{user}/listens on
/// 2026-11-03 (tests/fixtures/listenbrainz/listens_account.json, without
/// `min_ts`). What `min_ts` does was read in listenbrainz-server 6a2ea2a24
/// on 2026-11-23 (`webserver/views/api.py` `get_listens`,
/// `listenstore/timescale_listenstore.py` `fetch_listens`): the oldest
/// `count` listens after `min_ts`, not including it, answered newest
/// first, so a full page goes on from its newest listen.
#[derive(Debug, Clone, Deserialize)]
pub struct ListensPageAnswer {
    /// The envelope.
    pub payload: ListensPagePayload,
}

/// The listens envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct ListensPagePayload {
    /// The listens, newest first. Required: an answer without the list is
    /// not "no listens".
    pub listens: Vec<ListensPageItem>,
}

/// One item of a listens page: a listen, or something that is not one,
/// which still counts toward the page being full.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ListensPageItem {
    /// A listen as an export line.
    Listen(Box<super::history::ExportLine>),
    /// Anything else.
    Other(IgnoredAny),
}

/// A count as ListenBrainz writes it: an integer, or a float with no
/// fraction.
#[derive(Deserialize)]
#[serde(untagged)]
enum Count {
    Int(i64),
    Float(f64),
    Other(IgnoredAny),
}

impl Count {
    fn value(self) -> Option<i64> {
        match self {
            Self::Int(count) => Some(count),
            Self::Float(float) if float.is_finite() && float.fract() == 0.0 => Some(float as i64),
            Self::Float(_) | Self::Other(_) => None,
        }
    }
}

/// A count that must be there and be a whole number.
fn required_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    Count::deserialize(deserializer)?
        .value()
        .ok_or_else(|| serde::de::Error::custom("expected a whole-number count"))
}

/// A count where anything but a whole number reads as absent.
fn loose_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
    Ok(Count::deserialize(deserializer)?.value())
}

/// Text where anything but a non-blank string reads as absent.
fn loose_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Loose {
        Text(String),
        Other(IgnoredAny),
    }
    Ok(match Loose::deserialize(deserializer)? {
        Loose::Text(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
        Loose::Text(_) | Loose::Other(_) => None,
    })
}

/// A list of credited artists where anything else, or a list holding
/// anything but artists, reads as absent.
fn loose_credits<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<CreditedArtist>>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Loose {
        List(Vec<CreditedArtist>),
        Other(IgnoredAny),
    }
    Ok(match Loose::deserialize(deserializer)? {
        Loose::List(list) => Some(list),
        Loose::Other(_) => None,
    })
}

/// A list of strings where anything else reads as empty.
fn loose_strings<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Loose {
        List(Vec<String>),
        Other(IgnoredAny),
    }
    Ok(match Loose::deserialize(deserializer)? {
        Loose::List(list) => list,
        Loose::Other(_) => Vec::new(),
    })
}
