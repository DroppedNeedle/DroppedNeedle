//! Recorded third-party answers. Each row's fixture decodes through its
//! provider's client, and the same answer without one of its identity fields
//! fails decoding as a payload error. A provider adds a row per identity field
//! when its models land.

use std::sync::Arc;

use crate::common::ScratchDir;
use droppedneedle_kernel::test_support::ManualClock;
use droppedneedle_providers::acoustid::{self, BatchOutcome, Unanswered};
use droppedneedle_providers::executor::Method;
use droppedneedle_providers::geocoding::DEFAULT_CITY_COUNT;
use droppedneedle_providers::lastfm::{ArtistInfo, LastFmCredentials};
use droppedneedle_providers::listenbrainz::models::{
    ListenCountAnswer, ReleaseGroupPopularityAnswer,
};
use droppedneedle_providers::listenbrainz::{AskedExport, ExportStatus, ListenBrainzCredentials};
use droppedneedle_providers::musicbrainz::{self, Criticality, MbSource, SearchTerm};
use droppedneedle_providers::test_support::{Scripted, ScriptedWire};
use droppedneedle_providers::youtube::{YouTubeClient, YouTubeSettings, YoutubeError};
use droppedneedle_providers::{
    PayloadKind, ProviderEndpoints, ProviderError, Providers, RequestPriority,
};

const PRIORITY: RequestPriority = RequestPriority::UserInitiated;

/// The provider whose client reads a row's answer.
#[derive(Clone, Copy)]
enum Provider {
    Lrclib,
    Geocoding,
    DeezerTrack,
    DeezerAlbumSearch,
    DeezerAlbumTracks,
    DeezerArtist,
    DeezerArtistTop,
    DeezerSong,
    WikidataSearch,
    WikidataPictureClaims,
    ItunesAlbum,
    ItunesTrack,
    ItunesAlbumTracks,
    ItunesSong,
    WikidataEntity,
    WikidataClaims,
    WikipediaExtract,
    CommonsImage,
    WikidataRedirect,
    GithubReleases,
    AudioDbArtistMbid,
    AudioDbAlbumMbid,
    AudioDbArtistSearch,
    AudioDbAlbumSearch,
    SkiddleArtists,
    SkiddleEvents,
    DiscogsRelease(&'static str),
    DiscogsSearch,
    MusicBrainzRelease(&'static str, &'static [&'static str]),
    MusicBrainzReleaseGroup(&'static str, &'static [&'static str]),
    MusicBrainzArtist(&'static str, &'static [&'static str]),
    MusicBrainzRecording(&'static str, &'static [&'static str]),
    MusicBrainzUrl(&'static str, &'static [&'static str]),
    MusicBrainzArtistSearch(&'static str),
    MusicBrainzReleaseGroupSearch(&'static str),
    MusicBrainzReleaseSearch(&'static str, &'static str),
    MusicBrainzRecordingSearch(&'static str),
    MusicBrainzBrowse(&'static str),
    TicketmasterAttractions,
    TicketmasterEvents,
    AcoustIdBatch,
    LastFm(LastFmRead),
    ListenBrainz(ListenBrainzRead),
    YouTubeSearch,
    YouTubeVideos,
    YouTubeOEmbed,
}

/// The Last.fm read a row's answer goes through.
#[derive(Clone, Copy)]
enum LastFmRead {
    ArtistInfo,
    AlbumInfo,
    Similar,
    ArtistTopTracks,
    ArtistTopAlbums,
    ArtistTopTags,
    AlbumTopTags,
    ChartTopArtists,
    TagTopArtists,
}

/// The ListenBrainz read a row's answer goes through.
#[derive(Clone, Copy)]
enum ListenBrainzRead {
    RecordingGroups,
    Genres,
    Popularity,
    TopReleaseGroups,
    TopRecordings,
    ScoredSimilar,
    ArtistPopularity,
    SitewideArtists,
    SitewideReleaseGroups,
    ListenCount,
    Listens,
    ListensAfter,
    ExportCreate,
    ExportStatus,
    ExportList,
    Feedback,
    FreshReleases,
    SimilarUsers,
    RecommendationPlaylists,
    GenreActivity,
}

/// The album the Deezer album search fixture names first, and its track list.
const DEEZER_ALBUM_PATH: &str = "/album/1007321681/tracks";
const DEEZER_ALBUM_SEARCH_BODY: &str = include_str!("../fixtures/deezer/search_album.json");
const DEEZER_ALBUM_TRACKS_BODY: &str = include_str!("../fixtures/deezer/album_tracks.json");

/// The origins the Wikidata rows answer from, and the claim and image info
/// the Commons row reads before its own answer.
const WIKIDATA_ENTITY_URL: &str = "http://fake/wikidata/wiki/Special:EntityData/Q44190.json";
const WIKIDATA_CLAIMS_URL: &str = "http://fake/wikidata/w/api.php";
const WIKIDATA_CLAIMS_BODY: &str = include_str!("../fixtures/wikidata/claims_p18_found.json");
const WIKIPEDIA_EXTRACT_URL: &str = "http://fake/en.wiki/w/api.php";
const COMMONS_IMAGE_URL: &str = "http://fake/commons/w/api.php";
/// A merged item, asked for by its own id: the answer holds its target, Q1.
const WIKIDATA_REDIRECT_URL: &str = "http://fake/wikidata/wiki/Special:EntityData/Q13165295.json";
/// The GitHub releases list the release check reads.
const GITHUB_RELEASES_URL: &str = "http://fake/github/releases";
/// Radiohead, and the release group of OK Computer, as TheAudioDB's lookups
/// take them.
const AUDIODB_ARTIST_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
const AUDIODB_ALBUM_MBID: &str = "b1392450-e666-3926-a536-22c65f834433";
/// The releases and the artist of the recorded MusicBrainz answers, and the
/// include sets each was read with.
const MB_CLASSICAL_RELEASE_MBID: &str = "7ce871a0-34b2-40e0-a77e-39b1268f1f61";
const MB_POP_RELEASE_MBID: &str = "863644bd-df97-3259-a17c-e0d51a6ffcc0";
const MB_SAKAMOTO_RELEASE_MBID: &str = "82316878-b6ff-44da-8be3-96c253d36cc7";
const MB_UTADA_RELEASE_MBID: &str = "d4ed5eba-fa9d-4325-8279-093fccdb4a45";
const MB_MERGED_ARTIST_MBID: &str = "ffbcb0c1-37ad-4df8-a78d-e31bd590d7ea";
const MB_RECORDING_MBID: &str = "33ea7e59-3691-4414-92d3-6bce48d5d9cc";
const MB_OK_COMPUTER_GROUP_MBID: &str = "b1392450-e666-3926-a536-22c65f834433";
const MB_RADIOHEAD_MBID: &str = "a74b1b7f-71a5-4011-9441-d0b5e4122711";
/// The sitewide fresh releases: seven of 90 days' rows, as answered.
const FRESH_RELEASES_PATH: &str = "/1/explore/fresh-releases/";
const FRESH_RELEASES_BODY: &str =
    include_str!("../fixtures/listenbrainz/fresh_releases_sitewide.json");
/// The recording the recorded ListenBrainz metadata answer is about.
const LB_KARMA_POLICE_MBID: &str = "9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3";
const MB_RELEASE_INCLUDES: &[&str] = &[
    "artist-credits",
    "genres",
    "isrcs",
    "labels",
    "recordings",
    "release-groups",
    "url-rels",
];
const MB_RELEASE_GROUP_INCLUDES: &[&str] =
    &["artist-credits", "media", "releases", "tags", "url-rels"];
const MB_ARTIST_INCLUDES: &[&str] = &["aliases", "tags", "url-rels"];
const MB_DISCOGS_RELEASE_URL: &str = "https://www.discogs.com/release/249504";
const MB_URL_INCLUDES: &[&str] = &["release-group-rels", "release-rels"];
const MB_RELATION_INCLUDES: &[&str] = &[
    "artist-rels",
    "recording-level-rels",
    "recordings",
    "work-level-rels",
    "work-rels",
];
const MB_NAME_INCLUDES: &[&str] = &["aliases", "artist-credits", "recordings"];
const MB_NAME_AND_RELATION_INCLUDES: &[&str] = &[
    "aliases",
    "artist-credits",
    "artist-rels",
    "recording-level-rels",
    "recordings",
    "work-level-rels",
    "work-rels",
];

/// One recorded answer.
struct Row {
    name: &'static str,
    provider: Provider,
    /// The recorded body, as the provider sent it.
    body: &'static str,
    /// A JSON Pointer to the field that identifies the answer. Without it,
    /// decoding fails.
    identity: &'static str,
    /// The payload kind a missing identity fails as. An answer read whole
    /// fails as a decode error; a search page reports a hit without its id as
    /// a contract break.
    kind: PayloadKind,
}

const ROWS: &[Row] = &[
    Row {
        name: "lrclib /api/get",
        provider: Provider::Lrclib,
        body: include_str!("../fixtures/lrclib/get_found.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "open-meteo /v1/search, latitude",
        provider: Provider::Geocoding,
        body: include_str!("../fixtures/geocoding/search_liverpool.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/latitude",
    },
    Row {
        name: "open-meteo /v1/search, longitude",
        provider: Provider::Geocoding,
        body: include_str!("../fixtures/geocoding/search_liverpool.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/longitude",
    },
    Row {
        name: "deezer /search, track id",
        provider: Provider::DeezerTrack,
        body: include_str!("../fixtures/deezer/search_artist.json"),
        kind: PayloadKind::Decode,
        identity: "/data/0/id",
    },
    Row {
        name: "deezer /search/album, album id",
        provider: Provider::DeezerAlbumSearch,
        body: DEEZER_ALBUM_SEARCH_BODY,
        kind: PayloadKind::Decode,
        identity: "/data/0/id",
    },
    Row {
        name: "deezer /album/{id}/tracks, track id",
        provider: Provider::DeezerAlbumTracks,
        body: DEEZER_ALBUM_TRACKS_BODY,
        kind: PayloadKind::Decode,
        identity: "/data/0/id",
    },
    Row {
        name: "deezer /artist/{id}, artist id",
        provider: Provider::DeezerArtist,
        body: include_str!("../fixtures/deezer/artist.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "deezer /artist/{id}/top, track id",
        provider: Provider::DeezerArtistTop,
        body: include_str!("../fixtures/deezer/artist_top_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/data/0/id",
    },
    Row {
        name: "deezer /track/{id}, track id",
        provider: Provider::DeezerSong,
        body: include_str!("../fixtures/deezer/track.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "wikidata list=search, item id",
        provider: Provider::WikidataSearch,
        body: include_str!("../fixtures/wikidata/search_p434.json"),
        kind: PayloadKind::Decode,
        identity: "/query/search/0/title",
    },
    Row {
        name: "wikidata wbgetclaims for every property, claims",
        provider: Provider::WikidataPictureClaims,
        body: include_str!("../fixtures/wikidata/claims_all.json"),
        kind: PayloadKind::Decode,
        identity: "/claims",
    },
    Row {
        name: "itunes /search album, collection id",
        provider: Provider::ItunesAlbum,
        body: include_str!("../fixtures/itunes/search_album.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/collectionId",
    },
    Row {
        name: "itunes /search song, track id",
        provider: Provider::ItunesTrack,
        body: include_str!("../fixtures/itunes/search_track.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/trackId",
    },
    Row {
        name: "itunes /search song, album tracks, track id",
        provider: Provider::ItunesAlbumTracks,
        body: include_str!("../fixtures/itunes/search_album_tracks.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/trackId",
    },
    Row {
        name: "itunes /lookup song, track id",
        provider: Provider::ItunesSong,
        body: include_str!("../fixtures/itunes/lookup_song.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/trackId",
    },
    Row {
        name: "wikidata Special:EntityData, entity id",
        provider: Provider::WikidataEntity,
        body: include_str!("../fixtures/wikidata/entity_found.json"),
        kind: PayloadKind::Decode,
        identity: "/entities/Q44190/id",
    },
    Row {
        name: "wikidata Special:EntityData, the entity asked for",
        provider: Provider::WikidataEntity,
        body: include_str!("../fixtures/wikidata/entity_found.json"),
        kind: PayloadKind::Decode,
        identity: "/entities/Q44190",
    },
    Row {
        name: "wikidata wbgetclaims, P18 file name",
        provider: Provider::WikidataClaims,
        body: WIKIDATA_CLAIMS_BODY,
        kind: PayloadKind::Decode,
        identity: "/claims/P18/0/mainsnak/datavalue/value",
    },
    Row {
        name: "en.wikipedia query extracts, page id",
        provider: Provider::WikipediaExtract,
        body: include_str!("../fixtures/wikidata/extract_found.json"),
        kind: PayloadKind::Decode,
        identity: "/query/pages/38252/pageid",
    },
    Row {
        name: "commons imageinfo, file url",
        provider: Provider::CommonsImage,
        body: include_str!("../fixtures/wikidata/commons_imageinfo_found.json"),
        kind: PayloadKind::Decode,
        identity: "/query/pages/179695193/imageinfo/0/url",
    },
    Row {
        name: "commons imageinfo with author and licence, file url",
        provider: Provider::CommonsImage,
        body: include_str!("../fixtures/wikidata/commons_imageinfo_credit.json"),
        kind: PayloadKind::Decode,
        identity: "/query/pages/179695193/imageinfo/0/url",
    },
    Row {
        name: "wikidata Special:EntityData, redirected id, the target entity",
        provider: Provider::WikidataRedirect,
        body: include_str!("../fixtures/wikidata/entity_redirect.json"),
        kind: PayloadKind::Decode,
        identity: "/entities/Q1",
    },
    Row {
        name: "github /repos/{owner}/{repo}/releases, tag name",
        provider: Provider::GithubReleases,
        body: include_str!("../fixtures/github/releases_list.json"),
        kind: PayloadKind::Decode,
        identity: "/0/tag_name",
    },
    Row {
        name: "audiodb /artist-mb.php, artist list",
        provider: Provider::AudioDbArtistMbid,
        body: include_str!("../fixtures/audiodb/artist_mb_found.json"),
        kind: PayloadKind::Decode,
        identity: "/artists",
    },
    Row {
        name: "audiodb /artist-mb.php, artist id",
        provider: Provider::AudioDbArtistMbid,
        body: include_str!("../fixtures/audiodb/artist_mb_found.json"),
        kind: PayloadKind::Decode,
        identity: "/artists/0/idArtist",
    },
    Row {
        name: "audiodb /album-mb.php, album list",
        provider: Provider::AudioDbAlbumMbid,
        body: include_str!("../fixtures/audiodb/album_mb_found.json"),
        kind: PayloadKind::Decode,
        identity: "/album",
    },
    Row {
        name: "audiodb /album-mb.php, album id",
        provider: Provider::AudioDbAlbumMbid,
        body: include_str!("../fixtures/audiodb/album_mb_found.json"),
        kind: PayloadKind::Decode,
        identity: "/album/0/idAlbum",
    },
    Row {
        name: "audiodb /search.php, artist list",
        provider: Provider::AudioDbArtistSearch,
        body: include_str!("../fixtures/audiodb/search_artist_found.json"),
        kind: PayloadKind::Decode,
        identity: "/artists",
    },
    Row {
        name: "audiodb /search.php, artist id",
        provider: Provider::AudioDbArtistSearch,
        body: include_str!("../fixtures/audiodb/search_artist_found.json"),
        kind: PayloadKind::Decode,
        identity: "/artists/0/idArtist",
    },
    Row {
        name: "audiodb /searchalbum.php, album list",
        provider: Provider::AudioDbAlbumSearch,
        body: include_str!("../fixtures/audiodb/search_album_found.json"),
        kind: PayloadKind::Decode,
        identity: "/album",
    },
    Row {
        name: "audiodb /searchalbum.php, album id",
        provider: Provider::AudioDbAlbumSearch,
        body: include_str!("../fixtures/audiodb/search_album_found.json"),
        kind: PayloadKind::Decode,
        identity: "/album/0/idAlbum",
    },
    Row {
        name: "discogs /releases/{id}, release id (7 inch)",
        provider: Provider::DiscogsRelease("249504"),
        body: include_str!("../fixtures/discogs/release_249504.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "discogs /releases/{id}, release id (CD with index rows)",
        provider: Provider::DiscogsRelease("3562468"),
        body: include_str!("../fixtures/discogs/release_3562468.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "discogs /database/search, hit list",
        provider: Provider::DiscogsSearch,
        body: include_str!("../fixtures/discogs/search_found.json"),
        kind: PayloadKind::Decode,
        identity: "/results",
    },
    Row {
        name: "discogs /database/search, hit id",
        provider: Provider::DiscogsSearch,
        body: include_str!("../fixtures/discogs/search_found.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/id",
    },
    Row {
        name: "musicbrainz /release/{mbid}, release id (relations, classical)",
        provider: Provider::MusicBrainzRelease(MB_CLASSICAL_RELEASE_MBID, MB_RELATION_INCLUDES),
        body: include_str!("../fixtures/musicbrainz/release_relations_classical.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "musicbrainz /release/{mbid}, release id (relations, pop)",
        provider: Provider::MusicBrainzRelease(MB_POP_RELEASE_MBID, MB_RELATION_INCLUDES),
        body: include_str!("../fixtures/musicbrainz/release_relations_pop.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "musicbrainz /release/{mbid}, artist id (names, Sakamoto)",
        provider: Provider::MusicBrainzRelease(MB_SAKAMOTO_RELEASE_MBID, MB_NAME_INCLUDES),
        body: include_str!("../fixtures/musicbrainz/release_names_sakamoto.json"),
        kind: PayloadKind::Decode,
        identity: "/artist-credit/0/artist/id",
    },
    Row {
        name: "musicbrainz /release/{mbid}, release id (names, Utada)",
        provider: Provider::MusicBrainzRelease(MB_UTADA_RELEASE_MBID, MB_NAME_INCLUDES),
        body: include_str!("../fixtures/musicbrainz/release_names_utada.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "musicbrainz /release/{mbid}, recording id (names and relations, classical)",
        provider: Provider::MusicBrainzRelease(
            MB_CLASSICAL_RELEASE_MBID,
            MB_NAME_AND_RELATION_INCLUDES,
        ),
        body: include_str!("../fixtures/musicbrainz/release_names_classical.json"),
        kind: PayloadKind::Decode,
        identity: "/media/0/tracks/0/recording/id",
    },
    Row {
        name: "musicbrainz /artist/{mbid}, artist id (merge target)",
        provider: Provider::MusicBrainzArtist(MB_MERGED_ARTIST_MBID, &[]),
        body: include_str!("../fixtures/musicbrainz/artist_merged_canonical.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "musicbrainz /release/{mbid}, release id (all release includes, classical)",
        provider: Provider::MusicBrainzRelease(MB_CLASSICAL_RELEASE_MBID, MB_RELEASE_INCLUDES),
        body: include_str!("../fixtures/musicbrainz/release_lookup_classical.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "musicbrainz /release/{mbid}, release group id (all release includes, classical)",
        provider: Provider::MusicBrainzRelease(MB_CLASSICAL_RELEASE_MBID, MB_RELEASE_INCLUDES),
        body: include_str!("../fixtures/musicbrainz/release_lookup_classical.json"),
        kind: PayloadKind::Decode,
        identity: "/release-group/id",
    },
    Row {
        name: "musicbrainz /release/{mbid}, recording id (all release includes, classical)",
        provider: Provider::MusicBrainzRelease(MB_CLASSICAL_RELEASE_MBID, MB_RELEASE_INCLUDES),
        body: include_str!("../fixtures/musicbrainz/release_lookup_classical.json"),
        kind: PayloadKind::Decode,
        identity: "/media/0/tracks/0/recording/id",
    },
    Row {
        name: "musicbrainz /recording/{mbid}, recording id (url relations)",
        provider: Provider::MusicBrainzRecording(MB_RECORDING_MBID, &["url-rels"]),
        body: include_str!("../fixtures/musicbrainz/recording_lookup_url_rels.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "musicbrainz /recording/{mbid}, recording id (no include)",
        provider: Provider::MusicBrainzRecording(MB_RECORDING_MBID, &[]),
        body: include_str!("../fixtures/musicbrainz/recording_lookup_plain.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "musicbrainz /release-group/{mbid}, release group id (all release group includes)",
        provider: Provider::MusicBrainzReleaseGroup(
            MB_OK_COMPUTER_GROUP_MBID,
            MB_RELEASE_GROUP_INCLUDES,
        ),
        body: include_str!("../fixtures/musicbrainz/release_group_lookup_ok_computer.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "musicbrainz /release-group/{mbid}, release id (listed releases)",
        provider: Provider::MusicBrainzReleaseGroup(
            MB_OK_COMPUTER_GROUP_MBID,
            MB_RELEASE_GROUP_INCLUDES,
        ),
        body: include_str!("../fixtures/musicbrainz/release_group_lookup_ok_computer.json"),
        kind: PayloadKind::Decode,
        identity: "/releases/0/id",
    },
    Row {
        name: "musicbrainz /artist/{mbid}, artist id (aliases, tags, url relations)",
        provider: Provider::MusicBrainzArtist(MB_RADIOHEAD_MBID, MB_ARTIST_INCLUDES),
        body: include_str!("../fixtures/musicbrainz/artist_lookup_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/id",
    },
    Row {
        name: "musicbrainz /url, release id (Discogs release URL, release relations)",
        provider: Provider::MusicBrainzUrl(MB_DISCOGS_RELEASE_URL, MB_URL_INCLUDES),
        body: include_str!("../fixtures/musicbrainz/url_lookup_discogs_release.json"),
        kind: PayloadKind::Decode,
        identity: "/relations/0/release/id",
    },
    Row {
        name: "musicbrainz /artist, search hit id (text)",
        provider: Provider::MusicBrainzArtistSearch("Radiohead"),
        body: include_str!("../fixtures/musicbrainz/search_artist_radiohead.json"),
        kind: PayloadKind::Contract,
        identity: "/artists/0/id",
    },
    Row {
        name: "musicbrainz /release-group, search hit id (text)",
        provider: Provider::MusicBrainzReleaseGroupSearch("OK Computer"),
        body: include_str!("../fixtures/musicbrainz/search_release_group_ok_computer.json"),
        kind: PayloadKind::Contract,
        identity: "/release-groups/0/id",
    },
    Row {
        name: "musicbrainz /release, search hit id (title and artist)",
        provider: Provider::MusicBrainzReleaseSearch("OK Computer", "Radiohead"),
        body: include_str!("../fixtures/musicbrainz/search_release_ok_computer.json"),
        kind: PayloadKind::Contract,
        identity: "/releases/0/id",
    },
    Row {
        name: "musicbrainz /recording, search hit id (title and artist)",
        provider: Provider::MusicBrainzRecordingSearch(
            r#"recording:"Tuesday Morning" AND artist:"Paul Kossoff""#,
        ),
        body: include_str!("../fixtures/musicbrainz/search_recording_tuesday_morning.json"),
        kind: PayloadKind::Contract,
        identity: "/recordings/0/id",
    },
    Row {
        name: "musicbrainz /recording, release id (title and artist)",
        provider: Provider::MusicBrainzRecordingSearch(
            r#"recording:"Tuesday Morning" AND artist:"Paul Kossoff""#,
        ),
        body: include_str!("../fixtures/musicbrainz/search_recording_tuesday_morning.json"),
        kind: PayloadKind::Contract,
        identity: "/recordings/0/releases/0/id",
    },
    Row {
        name: "musicbrainz /release-group?artist, release group id (browse)",
        provider: Provider::MusicBrainzBrowse(MB_RADIOHEAD_MBID),
        body: include_str!("../fixtures/musicbrainz/browse_release_groups_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/release-groups/0/id",
    },
    Row {
        name: "lastfm artist.getInfo, artist name",
        provider: Provider::LastFm(LastFmRead::ArtistInfo),
        body: include_str!("../fixtures/lastfm/artist_getinfo.json"),
        kind: PayloadKind::Decode,
        identity: "/artist/name",
    },
    Row {
        name: "lastfm album.getInfo, album title",
        provider: Provider::LastFm(LastFmRead::AlbumInfo),
        body: include_str!("../fixtures/lastfm/album_getinfo.json"),
        kind: PayloadKind::Decode,
        identity: "/album/name",
    },
    Row {
        name: "lastfm artist.getSimilar, artist name",
        provider: Provider::LastFm(LastFmRead::Similar),
        body: include_str!("../fixtures/lastfm/artist_getsimilar.json"),
        kind: PayloadKind::Decode,
        identity: "/similarartists/artist/0/name",
    },
    Row {
        name: "lastfm artist.getSimilar, list",
        provider: Provider::LastFm(LastFmRead::Similar),
        body: include_str!("../fixtures/lastfm/artist_getsimilar.json"),
        kind: PayloadKind::Decode,
        identity: "/similarartists",
    },
    Row {
        name: "lastfm artist.getTopTracks, track name",
        provider: Provider::LastFm(LastFmRead::ArtistTopTracks),
        body: include_str!("../fixtures/lastfm/artist_gettoptracks.json"),
        kind: PayloadKind::Decode,
        identity: "/toptracks/track/0/name",
    },
    Row {
        name: "lastfm artist.getTopAlbums, album name",
        provider: Provider::LastFm(LastFmRead::ArtistTopAlbums),
        body: include_str!("../fixtures/lastfm/artist_gettopalbums.json"),
        kind: PayloadKind::Decode,
        identity: "/topalbums/album/0/name",
    },
    Row {
        name: "lastfm artist.getTopTags, tag name",
        provider: Provider::LastFm(LastFmRead::ArtistTopTags),
        body: include_str!("../fixtures/lastfm/artist_gettoptags.json"),
        kind: PayloadKind::Decode,
        identity: "/toptags/tag/0/name",
    },
    Row {
        name: "lastfm album.getTopTags, tag name",
        provider: Provider::LastFm(LastFmRead::AlbumTopTags),
        body: include_str!("../fixtures/lastfm/album_gettoptags.json"),
        kind: PayloadKind::Decode,
        identity: "/toptags/tag/0/name",
    },
    Row {
        name: "lastfm chart.getTopArtists, artist name",
        provider: Provider::LastFm(LastFmRead::ChartTopArtists),
        body: include_str!("../fixtures/lastfm/chart_gettopartists.json"),
        kind: PayloadKind::Decode,
        identity: "/artists/artist/0/name",
    },
    Row {
        name: "lastfm tag.getTopArtists, artist name",
        provider: Provider::LastFm(LastFmRead::TagTopArtists),
        body: include_str!("../fixtures/lastfm/tag_gettopartists.json"),
        kind: PayloadKind::Decode,
        identity: "/topartists/artist/0/name",
    },
    Row {
        name: "lastfm tag.getTopArtists, list",
        provider: Provider::LastFm(LastFmRead::TagTopArtists),
        body: include_str!("../fixtures/lastfm/tag_gettopartists.json"),
        kind: PayloadKind::Decode,
        identity: "/topartists",
    },
    Row {
        name: "skiddle /artists/, act id",
        provider: Provider::SkiddleArtists,
        body: include_str!("../fixtures/skiddle/artists_search.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/id",
    },
    Row {
        name: "skiddle /artists/, act name",
        provider: Provider::SkiddleArtists,
        body: include_str!("../fixtures/skiddle/artists_search.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/name",
    },
    Row {
        name: "skiddle /events/search/, event id",
        provider: Provider::SkiddleEvents,
        body: include_str!("../fixtures/skiddle/events_for_artist.json"),
        kind: PayloadKind::Decode,
        identity: "/results/0/id",
    },
    Row {
        name: "ticketmaster /attractions.json, act id",
        provider: Provider::TicketmasterAttractions,
        body: include_str!("../fixtures/ticketmaster/attractions_search_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/_embedded/attractions/0/id",
    },
    Row {
        name: "ticketmaster /attractions.json, act name",
        provider: Provider::TicketmasterAttractions,
        body: include_str!("../fixtures/ticketmaster/attractions_search_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/_embedded/attractions/0/name",
    },
    Row {
        name: "ticketmaster /events.json, event id",
        provider: Provider::TicketmasterEvents,
        body: include_str!("../fixtures/ticketmaster/events_fontaines_dc.json"),
        kind: PayloadKind::Decode,
        identity: "/_embedded/events/0/id",
    },
    Row {
        name: "ticketmaster /events.json, attraction id",
        provider: Provider::TicketmasterEvents,
        body: include_str!("../fixtures/ticketmaster/events_fontaines_dc.json"),
        kind: PayloadKind::Decode,
        identity: "/_embedded/events/0/_embedded/attractions/0/id",
    },
    Row {
        name: "acoustid /v2/lookup batch, result id",
        provider: Provider::AcoustIdBatch,
        body: include_str!("../fixtures/acoustid/batch_lookup.json"),
        kind: PayloadKind::Decode,
        identity: "/fingerprints/0/results/0/id",
    },
    Row {
        name: "acoustid /v2/lookup batch, recording id",
        provider: Provider::AcoustIdBatch,
        body: include_str!("../fixtures/acoustid/batch_lookup.json"),
        kind: PayloadKind::Decode,
        identity: "/fingerprints/0/results/0/recordings/0/id",
    },
    Row {
        name: "listenbrainz /1/metadata/recording/, release group",
        provider: Provider::ListenBrainz(ListenBrainzRead::RecordingGroups),
        body: include_str!("../fixtures/listenbrainz/recording_metadata_post.json"),
        kind: PayloadKind::Decode,
        identity: "/9e2ad5bc-c6f9-40d2-a36f-3122ee2072a3/release/release_group_mbid",
    },
    Row {
        name: "listenbrainz /1/metadata/release_group/, tag",
        provider: Provider::ListenBrainz(ListenBrainzRead::Genres),
        body: include_str!("../fixtures/listenbrainz/release_group_metadata.json"),
        kind: PayloadKind::Decode,
        identity: "/b1392450-e666-3926-a536-22c65f834433/tag/release_group/0/tag",
    },
    Row {
        name: "listenbrainz /1/metadata/release_group/, tag count",
        provider: Provider::ListenBrainz(ListenBrainzRead::Genres),
        body: include_str!("../fixtures/listenbrainz/release_group_metadata.json"),
        kind: PayloadKind::Decode,
        identity: "/b1392450-e666-3926-a536-22c65f834433/tag/release_group/0/count",
    },
    Row {
        name: "listenbrainz /1/popularity/release-group",
        provider: Provider::ListenBrainz(ListenBrainzRead::Popularity),
        body: include_str!("../fixtures/listenbrainz/popularity_release_group_post.json"),
        kind: PayloadKind::Decode,
        identity: "/0/release_group_mbid",
    },
    Row {
        name: "listenbrainz top release groups, id",
        provider: Provider::ListenBrainz(ListenBrainzRead::TopReleaseGroups),
        body: include_str!("../fixtures/listenbrainz/top_release_groups_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/0/release_group_mbid",
    },
    Row {
        name: "listenbrainz top release groups, count",
        provider: Provider::ListenBrainz(ListenBrainzRead::TopReleaseGroups),
        body: include_str!("../fixtures/listenbrainz/top_release_groups_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/0/total_listen_count",
    },
    Row {
        name: "listenbrainz top recordings, title",
        provider: Provider::ListenBrainz(ListenBrainzRead::TopRecordings),
        body: include_str!("../fixtures/listenbrainz/top_recordings_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/0/recording_name",
    },
    Row {
        name: "listenbrainz top recordings, count",
        provider: Provider::ListenBrainz(ListenBrainzRead::TopRecordings),
        body: include_str!("../fixtures/listenbrainz/top_recordings_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/0/total_listen_count",
    },
    Row {
        name: "listenbrainz labs similar artists, id",
        provider: Provider::ListenBrainz(ListenBrainzRead::ScoredSimilar),
        body: include_str!("../fixtures/listenbrainz/labs_similar_artists_radiohead.json"),
        kind: PayloadKind::Decode,
        identity: "/0/artist_mbid",
    },
    Row {
        name: "listenbrainz /1/popularity/artist, id",
        provider: Provider::ListenBrainz(ListenBrainzRead::ArtistPopularity),
        body: include_str!("../fixtures/listenbrainz/popularity_artist_post.json"),
        kind: PayloadKind::Decode,
        identity: "/0/artist_mbid",
    },
    Row {
        name: "listenbrainz sitewide artists, list",
        provider: Provider::ListenBrainz(ListenBrainzRead::SitewideArtists),
        body: include_str!("../fixtures/listenbrainz/sitewide_artists.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/artists",
    },
    Row {
        name: "listenbrainz sitewide artists, name",
        provider: Provider::ListenBrainz(ListenBrainzRead::SitewideArtists),
        body: include_str!("../fixtures/listenbrainz/sitewide_artists.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/artists/0/artist_name",
    },
    Row {
        name: "listenbrainz sitewide artists, count",
        provider: Provider::ListenBrainz(ListenBrainzRead::SitewideArtists),
        body: include_str!("../fixtures/listenbrainz/sitewide_artists.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/artists/0/listen_count",
    },
    Row {
        name: "listenbrainz sitewide release groups, list",
        provider: Provider::ListenBrainz(ListenBrainzRead::SitewideReleaseGroups),
        body: include_str!("../fixtures/listenbrainz/sitewide_release_groups.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/release_groups",
    },
    Row {
        name: "listenbrainz sitewide release groups, title",
        provider: Provider::ListenBrainz(ListenBrainzRead::SitewideReleaseGroups),
        body: include_str!("../fixtures/listenbrainz/sitewide_release_groups.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/release_groups/0/release_group_name",
    },
    Row {
        name: "listenbrainz sitewide release groups, artist",
        provider: Provider::ListenBrainz(ListenBrainzRead::SitewideReleaseGroups),
        body: include_str!("../fixtures/listenbrainz/sitewide_release_groups.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/release_groups/0/artist_name",
    },
    Row {
        name: "listenbrainz sitewide release groups, count",
        provider: Provider::ListenBrainz(ListenBrainzRead::SitewideReleaseGroups),
        body: include_str!("../fixtures/listenbrainz/sitewide_release_groups.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/release_groups/0/listen_count",
    },
    Row {
        name: "listenbrainz /1/user/{user}/listen-count",
        provider: Provider::ListenBrainz(ListenBrainzRead::ListenCount),
        body: include_str!("../fixtures/listenbrainz/listen_count_account.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/count",
    },
    Row {
        name: "listenbrainz /1/user/{user}/listens, list",
        provider: Provider::ListenBrainz(ListenBrainzRead::Listens),
        body: include_str!("../fixtures/listenbrainz/listens_account.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/listens",
    },
    Row {
        name: "listenbrainz /1/user/{user}/listens, listened_at",
        provider: Provider::ListenBrainz(ListenBrainzRead::Listens),
        body: include_str!("../fixtures/listenbrainz/listens_account.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/listens/0/listened_at",
    },
    Row {
        name: "listenbrainz /1/user/{user}/listens after min_ts, list",
        provider: Provider::ListenBrainz(ListenBrainzRead::ListensAfter),
        body: include_str!("../fixtures/listenbrainz/listens_account.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/listens",
    },
    Row {
        name: "listenbrainz POST /1/export/, export_id",
        provider: Provider::ListenBrainz(ListenBrainzRead::ExportCreate),
        body: include_str!("../fixtures/listenbrainz/export_waiting.json"),
        kind: PayloadKind::Decode,
        identity: "/export_id",
    },
    Row {
        name: "listenbrainz POST /1/export/, status",
        provider: Provider::ListenBrainz(ListenBrainzRead::ExportCreate),
        body: include_str!("../fixtures/listenbrainz/export_waiting.json"),
        kind: PayloadKind::Decode,
        identity: "/status",
    },
    Row {
        name: "listenbrainz /1/export/{id}, export_id",
        provider: Provider::ListenBrainz(ListenBrainzRead::ExportStatus),
        body: include_str!("../fixtures/listenbrainz/export_completed.json"),
        kind: PayloadKind::Decode,
        identity: "/export_id",
    },
    Row {
        name: "listenbrainz /1/export/{id}, status",
        provider: Provider::ListenBrainz(ListenBrainzRead::ExportStatus),
        body: include_str!("../fixtures/listenbrainz/export_completed.json"),
        kind: PayloadKind::Decode,
        identity: "/status",
    },
    Row {
        name: "listenbrainz /1/export/list, export_id",
        provider: Provider::ListenBrainz(ListenBrainzRead::ExportList),
        body: include_str!("../fixtures/listenbrainz/export_list.json"),
        kind: PayloadKind::Decode,
        identity: "/0/export_id",
    },
    Row {
        name: "listenbrainz /1/export/list, status",
        provider: Provider::ListenBrainz(ListenBrainzRead::ExportList),
        body: include_str!("../fixtures/listenbrainz/export_list.json"),
        kind: PayloadKind::Decode,
        identity: "/1/status",
    },
    Row {
        name: "listenbrainz get-feedback, list",
        provider: Provider::ListenBrainz(ListenBrainzRead::Feedback),
        body: include_str!("../fixtures/listenbrainz/feedback_account.json"),
        kind: PayloadKind::Decode,
        identity: "/feedback",
    },
    Row {
        name: "listenbrainz /1/explore/fresh-releases/, list",
        provider: Provider::ListenBrainz(ListenBrainzRead::FreshReleases),
        body: FRESH_RELEASES_BODY,
        kind: PayloadKind::Decode,
        identity: "/payload/releases",
    },
    Row {
        name: "listenbrainz /1/user/{user}/similar-users, list",
        provider: Provider::ListenBrainz(ListenBrainzRead::SimilarUsers),
        body: include_str!("../fixtures/listenbrainz/similar_users_account.json"),
        kind: PayloadKind::Decode,
        identity: "/payload",
    },
    Row {
        name: "listenbrainz /1/user/{user}/playlists/recommendations, list",
        provider: Provider::ListenBrainz(ListenBrainzRead::RecommendationPlaylists),
        body: include_str!("../fixtures/listenbrainz/recommendation_playlists_account.json"),
        kind: PayloadKind::Decode,
        identity: "/playlists",
    },
    Row {
        name: "listenbrainz /1/stats/user/{user}/genre-activity, list",
        provider: Provider::ListenBrainz(ListenBrainzRead::GenreActivity),
        body: include_str!("../fixtures/listenbrainz/genre_activity_user.json"),
        kind: PayloadKind::Decode,
        identity: "/payload/genre_activity",
    },
    Row {
        name: "youtube /search, video id",
        provider: Provider::YouTubeSearch,
        body: include_str!("../fixtures/youtube/search_found.json"),
        kind: PayloadKind::Decode,
        identity: "/items/0/id/videoId",
    },
    Row {
        name: "youtube /oembed, title",
        provider: Provider::YouTubeOEmbed,
        body: include_str!("../fixtures/youtube/oembed_video.json"),
        kind: PayloadKind::Decode,
        identity: "/title",
    },
    Row {
        name: "youtube /videos, video id",
        provider: Provider::YouTubeVideos,
        body: include_str!("../fixtures/youtube/videos_found.json"),
        kind: PayloadKind::Decode,
        identity: "/items/0/id",
    },
    Row {
        name: "youtube /videos, unknown id (empty list)",
        provider: Provider::YouTubeVideos,
        body: include_str!("../fixtures/youtube/videos_unknown_id.json"),
        kind: PayloadKind::Decode,
        identity: "/items",
    },
];

/// Serves `body` from the provider's address and reads it through the
/// provider's client: whether the answer is usable, or the typed failure.
async fn read(provider: Provider, body: &str) -> Result<bool, ProviderError> {
    match provider {
        Provider::Lrclib => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(
                "http://fake/lrclib/api/get",
                200,
                &[],
                body.as_bytes().to_vec(),
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    lrclib: "http://fake/lrclib".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let lookup = providers
                .lrclib
                .get_exact_lyrics(
                    "Bohemian Rhapsody",
                    "Queen",
                    "A Night at the Opera",
                    355,
                    PRIORITY,
                )
                .await?;
            Ok(lookup.found)
        }
        Provider::Geocoding => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(
                "http://fake/geocoding/v1/search",
                200,
                &[],
                body.as_bytes().to_vec(),
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    geocoding: "http://fake/geocoding/v1/search".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let cities = providers
                .geocoding
                .search_cities("Liverpool", DEFAULT_CITY_COUNT, PRIORITY)
                .await?;
            Ok(!cities.is_empty())
        }
        Provider::TicketmasterAttractions => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(
                "http://fake/ticketmaster/attractions.json",
                200,
                &[],
                body.as_bytes().to_vec(),
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    ticketmaster: "http://fake/ticketmaster".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let found = providers
                .ticketmaster
                .search_attractions("k", "Radiohead", PRIORITY)
                .await?;
            Ok(!found.is_empty())
        }
        Provider::TicketmasterEvents => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(
                "http://fake/ticketmaster/events.json",
                200,
                &[],
                body.as_bytes().to_vec(),
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    ticketmaster: "http://fake/ticketmaster".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let page = providers
                .ticketmaster
                .events_page("k", "K8vZ9179LP7", 0, PRIORITY)
                .await?;
            Ok(!page.events.is_empty())
        }
        Provider::DeezerTrack => {
            let providers = deezer(&[("/search", body)]);
            let found = providers
                .previews
                .deezer_track_preview("Queen", "Bohemian Rhapsody", PRIORITY)
                .await?;
            Ok(found.is_some())
        }
        Provider::DeezerAlbumSearch => {
            let providers = deezer(&[
                ("/search/album", body),
                (DEEZER_ALBUM_PATH, DEEZER_ALBUM_TRACKS_BODY),
            ]);
            let tracks = providers
                .previews
                .deezer_album_tracks("Queen", "A Night At The Opera", 4, PRIORITY)
                .await?;
            Ok(!tracks.is_empty())
        }
        Provider::DeezerAlbumTracks => {
            let providers = deezer(&[
                ("/search/album", DEEZER_ALBUM_SEARCH_BODY),
                (DEEZER_ALBUM_PATH, body),
            ]);
            let tracks = providers
                .previews
                .deezer_album_tracks("Queen", "A Night At The Opera", 4, PRIORITY)
                .await?;
            Ok(!tracks.is_empty())
        }
        Provider::ItunesAlbum => {
            let found = itunes(body)
                .itunes
                .find_album("Nirvana", "Nirvana", "US", PRIORITY)
                .await?;
            Ok(found.is_some())
        }
        Provider::ItunesTrack => {
            let found = itunes(body)
                .previews
                .itunes_track_preview("Nirvana", "Smells Like Teen Spirit", PRIORITY)
                .await?;
            Ok(found.is_some())
        }
        Provider::DeezerSong => {
            let track = deezer(&[("/track/13791930", body)])
                .previews
                .deezer_track(13_791_930, PRIORITY)
                .await?;
            Ok(track.is_some())
        }
        Provider::ItunesSong => {
            let song = itunes(body)
                .itunes
                .lookup_song(1_440_783_625, "us", PRIORITY)
                .await?;
            Ok(song.is_some())
        }
        Provider::DeezerArtist => {
            let picture = deezer(&[("/artist/415", body)])
                .previews
                .deezer_artist_picture(415, PRIORITY)
                .await?;
            Ok(picture.is_some())
        }
        Provider::DeezerArtistTop => {
            let tracks = deezer(&[("/artist/399/top", body)])
                .previews
                .artist_top_tracks_by_id(399, 3, PRIORITY)
                .await?;
            Ok(!tracks.is_empty())
        }
        Provider::WikidataSearch => {
            let item = wikidata_answers(&[(WIKIDATA_CLAIMS_URL, body)])
                .wikidata
                .item_for_musicbrainz_artist("5b11f4ce-a62d-471e-81fc-a69a8278c7da", PRIORITY)
                .await?;
            Ok(item.is_some())
        }
        Provider::WikidataPictureClaims => {
            let ids = wikidata_answers(&[(WIKIDATA_CLAIMS_URL, body)])
                .wikidata
                .artist_picture_ids("Q11649", PRIORITY)
                .await?;
            Ok(ids.is_some_and(|ids| ids.deezer_artist.is_some()))
        }
        Provider::ItunesAlbumTracks => {
            let tracks = itunes(body)
                .previews
                .itunes_album_tracks("Nirvana", "Nevermind", 4, PRIORITY)
                .await?;
            Ok(!tracks.is_empty())
        }
        Provider::WikidataEntity => {
            let providers = wikidata_answers(&[(WIKIDATA_ENTITY_URL, body)]);
            let title = providers
                .wikidata
                .wikipedia_title_from_wikidata("Q44190", "en", PRIORITY)
                .await?;
            Ok(title.is_some())
        }
        Provider::WikidataClaims => {
            let providers = wikidata_answers(&[(WIKIDATA_CLAIMS_URL, body)]);
            let file = providers
                .wikidata
                .claim_string("Q44190", "P18", PRIORITY)
                .await?;
            Ok(file.is_some())
        }
        Provider::WikipediaExtract => {
            let providers = wikidata_answers(&[(WIKIPEDIA_EXTRACT_URL, body)]);
            let extract = providers
                .wikidata
                .wikipedia_extract("Radiohead", "en", PRIORITY)
                .await?;
            Ok(extract.is_some())
        }
        Provider::CommonsImage => {
            let providers = wikidata_answers(&[
                (WIKIDATA_CLAIMS_URL, WIKIDATA_CLAIMS_BODY),
                (COMMONS_IMAGE_URL, body),
            ]);
            let image = providers
                .wikidata
                .get_artist_image("Q44190", PRIORITY)
                .await?;
            Ok(image.is_some())
        }
        Provider::WikidataRedirect => {
            let providers = wikidata_answers(&[(WIKIDATA_REDIRECT_URL, body)]);
            let title = providers
                .wikidata
                .wikipedia_title_from_wikidata("Q13165295", "en", PRIORITY)
                .await?;
            Ok(title.is_some())
        }
        Provider::GithubReleases => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(GITHUB_RELEASES_URL, 200, &[], body.as_bytes().to_vec());
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    github_releases: GITHUB_RELEASES_URL.to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let releases = providers.github.fetch(PRIORITY).await?;
            Ok(!releases.is_empty())
        }
        Provider::AudioDbArtistMbid => {
            let providers = audiodb("artist-mb.php", body);
            let artist = providers
                .audiodb
                .artist_by_mbid("", AUDIODB_ARTIST_MBID, PRIORITY)
                .await?;
            Ok(artist.is_some())
        }
        Provider::AudioDbAlbumMbid => {
            let providers = audiodb("album-mb.php", body);
            let album = providers
                .audiodb
                .album_by_mbid("", AUDIODB_ALBUM_MBID, PRIORITY)
                .await?;
            Ok(album.is_some())
        }
        Provider::AudioDbArtistSearch => {
            let providers = audiodb("search.php", body);
            let artist = providers
                .audiodb
                .search_artist("", "Radiohead", PRIORITY)
                .await?;
            Ok(artist.is_some())
        }
        Provider::AudioDbAlbumSearch => {
            let providers = audiodb("searchalbum.php", body);
            let album = providers
                .audiodb
                .search_album("", "Radiohead", "OK Computer", PRIORITY)
                .await?;
            Ok(album.is_some())
        }
        Provider::SkiddleArtists => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(
                "http://fake/skiddle/artists/",
                200,
                &[],
                body.as_bytes().to_vec(),
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    skiddle: "http://fake/skiddle".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let acts = providers
                .skiddle
                .search_artists("k", "Orbital", PRIORITY)
                .await?;
            Ok(!acts.is_empty())
        }
        Provider::SkiddleEvents => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(
                "http://fake/skiddle/events/search/",
                200,
                &[],
                body.as_bytes().to_vec(),
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    skiddle: "http://fake/skiddle".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let events = providers
                .skiddle
                .events_for_artist("k", "123487626", PRIORITY)
                .await?;
            Ok(!events.is_empty())
        }
        Provider::DiscogsRelease(release_id) => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(
                &format!("http://fake/discogs/releases/{release_id}"),
                200,
                &[],
                body.as_bytes().to_vec(),
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    discogs: "http://fake/discogs".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let release = providers
                .discogs
                .get_release(release_id, 1.0, PRIORITY)
                .await?;
            Ok(release.is_some())
        }
        Provider::DiscogsSearch => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(
                "http://fake/discogs/database/search",
                200,
                &[],
                body.as_bytes().to_vec(),
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    discogs: "http://fake/discogs".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let candidates = providers
                .discogs
                .search_releases("Nirvana Nevermind", 5, 1.0, PRIORITY)
                .await?;
            Ok(!candidates.is_empty())
        }
        Provider::MusicBrainzRelease(mbid, includes) => {
            let providers = musicbrainz_answer(&format!("/release/{mbid}"), body);
            let release = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .lookup_release(mbid, includes, Criticality::IdentityCritical)
                .await?;
            Ok(release.is_some())
        }
        Provider::MusicBrainzReleaseGroup(mbid, includes) => {
            let providers = musicbrainz_answer(&format!("/release-group/{mbid}"), body);
            let group = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .lookup_release_group(mbid, includes, Criticality::IdentityCritical)
                .await?;
            Ok(group.is_some())
        }
        Provider::MusicBrainzArtist(mbid, includes) => {
            let providers = musicbrainz_answer(&format!("/artist/{mbid}"), body);
            let artist = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .lookup_artist(mbid, includes, Criticality::IdentityCritical)
                .await?;
            Ok(artist.is_some())
        }
        Provider::MusicBrainzRecording(mbid, includes) => {
            let providers = musicbrainz_answer(&format!("/recording/{mbid}"), body);
            let recording = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .lookup_recording(mbid, includes, Criticality::IdentityCritical)
                .await?;
            Ok(recording.is_some())
        }
        Provider::MusicBrainzUrl(resource, includes) => {
            let providers = musicbrainz_answer("/url", body);
            let resolution = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .resolve_url(resource, includes, Criticality::IdentityCritical)
                .await?;
            Ok(!resolution.relations.is_empty())
        }
        Provider::MusicBrainzArtistSearch(text) => {
            let providers = musicbrainz_answer("/artist", body);
            let page = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .search_artists_text(text, 5, 0, SearchTerm::Typed, Criticality::IdentityCritical)
                .await?;
            Ok(!page.items.is_empty())
        }
        Provider::MusicBrainzReleaseGroupSearch(text) => {
            let providers = musicbrainz_answer("/release-group", body);
            let page = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .search_release_groups_text(
                    text,
                    5,
                    0,
                    SearchTerm::Typed,
                    Criticality::IdentityCritical,
                )
                .await?;
            Ok(!page.items.is_empty())
        }
        Provider::MusicBrainzReleaseSearch(title, artist) => {
            let providers = musicbrainz_answer("/release", body);
            let page = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .search_releases(title, artist, 5, Criticality::IdentityCritical)
                .await?;
            Ok(!page.items.is_empty())
        }
        Provider::MusicBrainzRecordingSearch(query) => {
            let providers = musicbrainz_answer("/recording", body);
            let page = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .search_recordings_query(query, 3, Criticality::IdentityCritical)
                .await?;
            Ok(page
                .items
                .first()
                .is_some_and(|hit| !hit.releases.is_empty()))
        }
        Provider::MusicBrainzBrowse(artist) => {
            let providers = musicbrainz_answer("/release-group", body);
            let page = providers
                .musicbrainz
                .fixed(MbSource::official(), PRIORITY)
                .browse_artist_release_groups(artist, 5, 0, Criticality::IdentityCritical)
                .await?;
            Ok(!page.items.is_empty())
        }
        Provider::AcoustIdBatch => {
            let wire = Arc::new(ScriptedWire::new());
            wire.on(
                Method::Post,
                "http://fake/acoustid/v2/lookup",
                Scripted::Answer {
                    status: 200,
                    headers: vec![("content-type".to_owned(), "application/json".to_owned())],
                    body: body.as_bytes().to_vec(),
                },
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    acoustid: "http://fake/acoustid".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let query = [acoustid::BatchQuery {
                fingerprint: "print",
                duration_secs: 218,
            }];
            // A 200 the batch could not use is an answer that did not
            // decode: the outcome carries no error to tell more.
            match providers
                .acoustid
                .lookup_batch_request("key", &query, PRIORITY)
                .await
            {
                BatchOutcome::Answered(entries) => {
                    Ok(entries.iter().any(|(_, results)| !results.is_empty()))
                }
                BatchOutcome::Unavailable(Unanswered::Failed) => Err(ProviderError::Payload {
                    provider: "acoustid",
                    kind: PayloadKind::Decode,
                    message: "the batch answer did not decode".to_owned(),
                }),
                other => panic!("acoustid batch: {other:?}"),
            }
        }
        Provider::LastFm(read) => lastfm(read, body).await,
        Provider::ListenBrainz(read) => listenbrainz(read, body).await,
        Provider::YouTubeSearch => {
            let scratch = ScratchDir::new("youtube-search-row");
            let wire = Arc::new(ScriptedWire::new());
            wire.answer(
                "http://fake/youtube/youtube/v3/search",
                200,
                &[],
                body.as_bytes().to_vec(),
            );
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    youtube: "http://fake/youtube".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            let client = YouTubeClient::new(
                providers.youtube.clone(),
                scratch.join("youtube_quota.json"),
                YouTubeSettings {
                    api_key: "k".to_owned(),
                    enabled: true,
                    api_enabled: true,
                    daily_quota_limit: 80,
                },
                Arc::new(ManualClock::at(0)),
                providers.cache.clone(),
            )
            .expect("the settings are valid");
            let found = client
                .search_video("Portishead", "Dummy", PRIORITY)
                .await
                .map_err(|error| match error {
                    YoutubeError::Provider(error) => error,
                    other => panic!("only a provider failure is possible here: {other}"),
                })?;
            Ok(found.is_some())
        }
        Provider::YouTubeVideos => {
            youtube_check(200, body).await?;
            Ok(true)
        }
        Provider::YouTubeOEmbed => {
            let wire = Arc::new(ScriptedWire::new());
            wire.answer("http://fake/oembed", 200, &[], body.as_bytes().to_vec());
            let providers = Providers::unpaced_at(
                wire,
                ProviderEndpoints {
                    youtube_oembed: "http://fake/oembed".to_owned(),
                    ..ProviderEndpoints::closed()
                },
            );
            Ok(providers
                .youtube
                .oembed("hTWKbfoikeg", PRIORITY)
                .await?
                .is_some())
        }
    }
}

/// The providers answering `path` under the ListenBrainz root with `status`
/// and `body`.
fn listenbrainz_answer(method: Method, path: &str, status: u16, body: &str) -> Providers {
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        method,
        &format!("http://fake/listenbrainz{path}"),
        Scripted::Answer {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        },
    );
    Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            listenbrainz: "http://fake/listenbrainz".to_owned(),
            ..ProviderEndpoints::closed()
        },
    )
}

/// The providers answering the labs similar-artists read with `status`
/// and `body`, and the wire, to count what was sent.
fn labs_answer(status: u16, body: &str) -> (Providers, Arc<ScriptedWire>) {
    let wire = Arc::new(ScriptedWire::new());
    wire.on(
        Method::Get,
        "http://fake/listenbrainz-labs/similar-artists/json",
        Scripted::Answer {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        },
    );
    let providers = Providers::unpaced_at(
        wire.clone(),
        ProviderEndpoints {
            listenbrainz_labs: "http://fake/listenbrainz-labs".to_owned(),
            ..ProviderEndpoints::closed()
        },
    );
    (providers, wire)
}

/// A linked person's identity: an artist's top release groups and
/// recordings are read only with a token.
fn linked() -> ListenBrainzCredentials {
    ListenBrainzCredentials {
        username: Some("listener".to_owned()),
        user_token: Some("token".to_owned()),
    }
}

/// Serves `body` from where `read` asks and reads it through the client.
async fn listenbrainz(read: ListenBrainzRead, body: &str) -> Result<bool, ProviderError> {
    let creds = linked();
    let answer = |method, path: String| listenbrainz_answer(method, &path, 200, body);
    Ok(match read {
        ListenBrainzRead::RecordingGroups => {
            !answer(Method::Post, "/1/metadata/recording/".to_owned())
                .listenbrainz
                .recording_release_groups(&[LB_KARMA_POLICE_MBID.to_owned()], &creds, PRIORITY)
                .await?
                .is_empty()
        }
        ListenBrainzRead::Genres => !answer(Method::Get, "/1/metadata/release_group/".to_owned())
            .listenbrainz
            .release_group_genres(&[MB_OK_COMPUTER_GROUP_MBID.to_owned()], &creds, PRIORITY)
            .await?[MB_OK_COMPUTER_GROUP_MBID]
            .release_group_tags
            .is_empty(),
        ListenBrainzRead::Popularity => {
            !answer(Method::Post, "/1/popularity/release-group".to_owned())
                .listenbrainz
                .release_group_popularity(&[MB_OK_COMPUTER_GROUP_MBID.to_owned()], &creds, PRIORITY)
                .await?
                .is_empty()
        }
        ListenBrainzRead::TopReleaseGroups => {
            let path = format!("/1/popularity/top-release-groups-for-artist/{MB_RADIOHEAD_MBID}");
            !answer(Method::Get, path)
                .listenbrainz
                .artist_top_release_groups(MB_RADIOHEAD_MBID, 5, &creds, PRIORITY)
                .await?
                .is_empty()
        }
        ListenBrainzRead::TopRecordings => {
            let path = format!("/1/popularity/top-recordings-for-artist/{MB_RADIOHEAD_MBID}");
            !answer(Method::Get, path)
                .listenbrainz
                .artist_top_recordings(MB_RADIOHEAD_MBID, 5, &creds, PRIORITY)
                .await?
                .is_empty()
        }
        ListenBrainzRead::ScoredSimilar => !labs_answer(200, body)
            .0
            .listenbrainz
            .scored_similar_artists(MB_RADIOHEAD_MBID, PRIORITY)
            .await?
            .is_empty(),
        ListenBrainzRead::ArtistPopularity => {
            !answer(Method::Post, "/1/popularity/artist".to_owned())
                .listenbrainz
                .artist_popularity(&[MB_RADIOHEAD_MBID.to_owned()], &creds, PRIORITY)
                .await?
                .is_empty()
        }
        ListenBrainzRead::SitewideArtists => {
            !answer(Method::Get, "/1/stats/sitewide/artists".to_owned())
                .listenbrainz
                .sitewide_top_artists("all_time", 5, 0, PRIORITY)
                .await?
                .is_empty()
        }
        ListenBrainzRead::SitewideReleaseGroups => {
            !answer(Method::Get, "/1/stats/sitewide/release-groups".to_owned())
                .listenbrainz
                .sitewide_top_release_groups("all_time", 5, 0, PRIORITY)
                .await?
                .is_empty()
        }
        ListenBrainzRead::ListenCount => {
            // `verify` turns a decode failure into a verdict, so the model is
            // read here directly.
            serde_json::from_str::<ListenCountAnswer>(body).map_err(|error| {
                ProviderError::Payload {
                    provider: "listenbrainz",
                    kind: PayloadKind::Decode,
                    message: error.to_string(),
                }
            })?;
            true
        }
        ListenBrainzRead::Listens => {
            !answer(Method::Get, "/1/user/DroppedNeedle/listens".to_owned())
                .listenbrainz
                .user_listens("DroppedNeedle", 3, &creds, PRIORITY)
                .await?
                .is_empty()
        }
        ListenBrainzRead::ListensAfter => {
            let page = answer(Method::Get, "/1/user/DroppedNeedle/listens".to_owned())
                .listenbrainz
                .listens_after("DroppedNeedle", 1_793_600_000, 1000, &creds, PRIORITY)
                .await?;
            page.read == 3 && page.listens.len() == 3 && page.newest_at == Some(1_793_640_555)
        }
        ListenBrainzRead::ExportCreate => {
            let asked = answer(Method::Post, "/1/export/".to_owned())
                .listenbrainz
                .create_export(None, &creds, PRIORITY)
                .await?;
            matches!(asked, AskedExport::Asked(export)
                if export.id == 123
                    && export.status == ExportStatus::Waiting
                    && export.kind.as_deref() == Some("export_all_user_data"))
        }
        ListenBrainzRead::ExportStatus => {
            let export = answer(Method::Get, "/1/export/123".to_owned())
                .listenbrainz
                .export(123, &creds, PRIORITY)
                .await?;
            // 2026-09-17T12:00:00Z and 2026-10-17T12:04:31Z.
            export.status == ExportStatus::Completed
                && export.created_at == Some(1_789_646_400)
                && export.available_until == Some(1_792_238_671)
        }
        ListenBrainzRead::ExportList => {
            let exports = answer(Method::Get, "/1/export/list".to_owned())
                .listenbrainz
                .exports(&creds, PRIORITY)
                .await?;
            exports.len() == 2
                && exports[0].status == ExportStatus::InProgress
                && exports[0].start_time == Some(1_767_225_600)
                && exports[1].start_time.is_none()
        }
        ListenBrainzRead::Feedback => {
            answer(
                Method::Get,
                "/1/feedback/user/DroppedNeedle/get-feedback".to_owned(),
            )
            .listenbrainz
            .user_loved_sample("DroppedNeedle", 5, PRIORITY)
            .await?
                > 0
        }
        ListenBrainzRead::FreshReleases => !answer(Method::Get, FRESH_RELEASES_PATH.to_owned())
            .listenbrainz
            .sitewide_fresh_releases(90, PRIORITY)
            .await?
            .is_empty(),
        // The recorded lists are empty for the new account: decoding them is the check.
        ListenBrainzRead::SimilarUsers => {
            answer(
                Method::Get,
                "/1/user/DroppedNeedle/similar-users".to_owned(),
            )
            .listenbrainz
            .similar_users("DroppedNeedle", PRIORITY)
            .await?;
            true
        }
        ListenBrainzRead::RecommendationPlaylists => {
            answer(
                Method::Get,
                "/1/user/DroppedNeedle/playlists/recommendations".to_owned(),
            )
            .listenbrainz
            .recommendation_playlists("DroppedNeedle", &creds, PRIORITY)
            .await?;
            true
        }
        ListenBrainzRead::GenreActivity => !answer(
            Method::Get,
            "/1/stats/user/DroppedNeedle/genre-activity".to_owned(),
        )
        .listenbrainz
        .user_genre_activity("DroppedNeedle", PRIORITY)
        .await?
        .is_empty(),
    })
}

/// Serves `body` from Last.fm's API root and reads it through `read`.
async fn lastfm(read: LastFmRead, body: &str) -> Result<bool, ProviderError> {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer("http://fake/lastfm/", 200, &[], body.as_bytes().to_vec());
    let providers = Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            lastfm: "http://fake/lastfm/".to_owned(),
            ..ProviderEndpoints::closed()
        },
    );
    let client = &providers.lastfm;
    let creds = LastFmCredentials {
        api_key: "key".to_owned(),
        ..LastFmCredentials::default()
    };
    Ok(match read {
        LastFmRead::ArtistInfo => client
            .artist_info(&creds, "Radiohead", None, PRIORITY)
            .await?
            .is_some_and(|artist| !artist.similar.is_empty() && !artist.tags.is_empty()),
        LastFmRead::AlbumInfo => client
            .album_info(&creds, "Radiohead", "OK Computer", None, PRIORITY)
            .await?
            .is_some_and(|album| album.tracks.len() == 12),
        LastFmRead::Similar => !client
            .similar_artists(&creds, "Radiohead", None, 3, PRIORITY)
            .await?
            .is_empty(),
        LastFmRead::ArtistTopTracks => !client
            .artist_top_tracks(&creds, "Radiohead", None, 3, PRIORITY)
            .await?
            .is_empty(),
        LastFmRead::ArtistTopAlbums => !client
            .artist_top_albums(&creds, "Radiohead", None, 3, PRIORITY)
            .await?
            .is_empty(),
        LastFmRead::ArtistTopTags => !client
            .artist_top_genres(&creds, "Radiohead", PRIORITY)
            .await?
            .is_empty(),
        LastFmRead::AlbumTopTags => !client
            .album_top_genres(&creds, "Radiohead", "OK Computer", PRIORITY)
            .await?
            .is_empty(),
        LastFmRead::ChartTopArtists => !client
            .chart_top_artists(&creds, 3, PRIORITY)
            .await?
            .is_empty(),
        LastFmRead::TagTopArtists => !client
            .tag_top_artists(&creds, "trip-hop", 1, PRIORITY)
            .await?
            .is_empty(),
    })
}

/// Serves `body` from TheAudioDB's free-key address for `endpoint` and returns
/// the providers that read it.
fn audiodb(endpoint: &str, body: &str) -> Providers {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("http://fake/audiodb/123/{endpoint}"),
        200,
        &[],
        body.as_bytes().to_vec(),
    );
    Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            audiodb: "http://fake/audiodb".to_owned(),
            ..ProviderEndpoints::closed()
        },
    )
}

/// Serves each `(path, body)` from the Deezer origin and returns the providers
/// that read them.
fn deezer(answers: &[(&str, &str)]) -> Providers {
    let wire = Arc::new(ScriptedWire::new());
    for (path, body) in answers {
        wire.answer(
            &format!("http://fake/deezer{path}"),
            200,
            &[],
            body.as_bytes().to_vec(),
        );
    }
    Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            deezer: "http://fake/deezer".to_owned(),
            ..ProviderEndpoints::closed()
        },
    )
}

/// Serves `body` from the iTunes search and lookup addresses and returns the
/// providers that read it.
fn itunes(body: &str) -> Providers {
    let wire = Arc::new(ScriptedWire::new());
    for url in ["http://fake/itunes/search", "http://fake/itunes/lookup"] {
        wire.answer(url, 200, &[], body.as_bytes().to_vec());
    }
    Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            itunes: "http://fake/itunes/search".to_owned(),
            ..ProviderEndpoints::closed()
        },
    )
}

/// Serves each `(url, body)` from the Wikidata, Wikipedia and Commons origins
/// and returns the providers that read them.
fn wikidata_answers(answers: &[(&str, &str)]) -> Providers {
    let wire = Arc::new(ScriptedWire::new());
    for (url, body) in answers {
        wire.answer(url, 200, &[], body.as_bytes().to_vec());
    }
    Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            wikidata: "http://fake/wikidata".to_owned(),
            wikipedia: "http://fake/{lang}.wiki".to_owned(),
            commons: "http://fake/commons".to_owned(),
            ..ProviderEndpoints::closed()
        },
    )
}

/// Serves `body` from the MusicBrainz address for `path` and returns the
/// providers that read it.
fn musicbrainz_answer(path: &str, body: &str) -> Providers {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        &format!("{}{path}", musicbrainz::MB_API_BASE),
        200,
        &[],
        body.as_bytes().to_vec(),
    );
    Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
            ..ProviderEndpoints::closed()
        },
    )
}

#[tokio::test]
async fn recorded_answers_decode_and_need_their_identity() {
    for row in ROWS {
        let usable = read(row.provider, row.body).await;
        assert!(matches!(usable, Ok(true)), "{}: {usable:?}", row.name);

        let mut answer: serde_json::Value =
            serde_json::from_str(row.body).expect("recorded body parses");
        let (parent, field) = row
            .identity
            .rsplit_once('/')
            .expect("identity is a JSON Pointer");
        answer
            .pointer_mut(parent)
            .and_then(serde_json::Value::as_object_mut)
            .expect("the identity's parent is an object")
            .remove(field)
            .expect("the recorded body carries its identity");
        let error = read(row.provider, &answer.to_string())
            .await
            .expect_err(row.name);
        assert!(
            matches!(&error, ProviderError::Payload { kind, .. } if *kind == row.kind),
            "{}: without `{}` the answer must fail as {:?}: {error:?}",
            row.name,
            row.identity,
            row.kind
        );
    }
}

/// Serves `body` at `status` as the one answer of a YouTube key check.
async fn youtube_check(status: u16, body: &str) -> Result<(), ProviderError> {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer(
        "http://fake/youtube/youtube/v3/videos",
        status,
        &[],
        body.as_bytes().to_vec(),
    );
    let providers = Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            youtube: "http://fake/youtube".to_owned(),
            ..ProviderEndpoints::closed()
        },
    );
    providers.youtube.check_key("k", PRIORITY).await
}

/// The refusals a YouTube answer carries. The forbidden part and the bad key
/// are recorded answers. A spent quota is not recorded, since reaching it
/// spends the day's quota, so its body names the reason Google's error
/// reference gives for it.
#[tokio::test]
async fn youtube_refusals_map_to_their_variants() {
    assert!(matches!(
        youtube_check(
            403,
            include_str!("../fixtures/youtube/videos_forbidden_part.json")
        )
        .await,
        Err(ProviderError::Forbidden { .. })
    ));
    assert!(matches!(
        youtube_check(
            400,
            include_str!("../fixtures/youtube/search_invalid_key.json")
        )
        .await,
        Err(ProviderError::Unauthorized { .. })
    ));
    assert!(matches!(
        youtube_check(
            403,
            r#"{"error":{"code":403,"errors":[{"reason":"quotaExceeded"}]}}"#
        )
        .await,
        Err(ProviderError::Disabled { .. })
    ));
}

/// Serves `body` as Last.fm's answer to `artist.getInfo` and reads it.
async fn lastfm_artist_info(body: &str) -> Result<Option<ArtistInfo>, ProviderError> {
    let wire = Arc::new(ScriptedWire::new());
    wire.answer("http://fake/lastfm/", 200, &[], body.as_bytes().to_vec());
    let providers = Providers::unpaced_at(
        wire,
        ProviderEndpoints {
            lastfm: "http://fake/lastfm/".to_owned(),
            ..ProviderEndpoints::closed()
        },
    );
    let creds = LastFmCredentials {
        api_key: "key".to_owned(),
        ..LastFmCredentials::default()
    };
    providers
        .lastfm
        .artist_info(&creds, "Radiohead", None, PRIORITY)
        .await
}

/// A page link the web UI would bind as an href is http or https or
/// nothing: a recorded answer whose links are scripts keeps the artist and
/// drops those links.
#[tokio::test]
async fn a_lastfm_link_that_is_not_a_web_address_reads_as_none() {
    let mut answer: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/lastfm/artist_getinfo.json"))
            .expect("recorded body parses");
    for pointer in [
        "/artist/url",
        "/artist/tags/tag/0/url",
        "/artist/similar/artist/0/url",
    ] {
        *answer.pointer_mut(pointer).expect(pointer) = "javascript:alert(1)".into();
    }
    let artist = lastfm_artist_info(&answer.to_string())
        .await
        .expect("the answer still decodes")
        .expect("the artist is kept");
    assert_eq!(artist.url, "");
    assert_eq!(artist.tags[0].url, "");
    assert_eq!(artist.similar[0].url, "");
    assert_eq!(artist.tags[1].url, "https://www.last.fm/tag/alternative");
}

/// A count Last.fm did not send is absent, never a real-looking 0.
#[tokio::test]
async fn a_lastfm_count_that_was_not_sent_reads_as_absent() {
    let mut answer: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/lastfm/artist_getinfo.json"))
            .expect("recorded body parses");
    answer
        .pointer_mut("/artist/stats")
        .and_then(serde_json::Value::as_object_mut)
        .expect("the recorded artist has counts")
        .remove("playcount")
        .expect("the recorded artist has a play count");
    let artist = lastfm_artist_info(&answer.to_string())
        .await
        .expect("the answer still decodes")
        .expect("the artist is kept");
    assert_eq!(artist.playcount, None);
    assert_eq!(artist.listeners, Some(8_489_583));
}

/// What the recorded answers mean once read: the values behind Discover and
/// the artist page, an album's type, date, listeners and credited artists,
/// an empty date as no date, and a row with no release.
#[tokio::test]
async fn listenbrainz_recorded_values_read_as_answered() {
    let creds = linked();
    let top = listenbrainz_answer(
        Method::Get,
        &format!("/1/popularity/top-recordings-for-artist/{MB_RADIOHEAD_MBID}"),
        200,
        include_str!("../fixtures/listenbrainz/top_recordings_radiohead.json"),
    )
    .listenbrainz
    .artist_top_recordings(MB_RADIOHEAD_MBID, usize::MAX, &creds, PRIORITY)
    .await
    .expect("the recording decodes");
    assert_eq!(top.len(), 2170, "no recorded row is dropped");
    assert_eq!(top[0].title, "Karma Police");
    assert_eq!(top[0].listen_count, 3_890_683);
    assert_eq!(top[0].release_name.as_deref(), Some("OK Computer"));
    let no_release = top
        .iter()
        .find(|row| row.title == "You (acoustic)")
        .expect("the recorded row without a release");
    assert_eq!(no_release.release_mbid, None);

    let groups = listenbrainz_answer(
        Method::Get,
        &format!("/1/popularity/top-release-groups-for-artist/{MB_RADIOHEAD_MBID}"),
        200,
        include_str!("../fixtures/listenbrainz/top_release_groups_radiohead.json"),
    )
    .listenbrainz
    .artist_top_release_groups(MB_RADIOHEAD_MBID, usize::MAX, &creds, PRIORITY)
    .await
    .expect("the recording decodes");
    assert_eq!(groups.len(), 347, "no recorded row is dropped");
    assert_eq!(groups[0].name, "In Rainbows");
    assert_eq!(groups[0].artist_name, "Radiohead");
    assert_eq!(groups[0].listen_count, 27_057_653);
    assert_eq!(groups[0].listeners, Some(277_665));
    assert_eq!(groups[0].primary_type.as_deref(), Some("Album"));
    assert_eq!(groups[0].first_release_date.as_deref(), Some("2007-10-10"));
    assert_eq!(
        groups[0].credited_artist_mbids,
        Some(vec![MB_RADIOHEAD_MBID.to_owned()])
    );
    let undated = groups
        .iter()
        .find(|group| group.name == "2+2=5, Are You Listening?")
        .expect("the recorded row with an empty date");
    assert_eq!(undated.first_release_date, None, "an empty date is no date");
    let shared = groups
        .iter()
        .find(|group| group.name == "Creep (Very 2021 rmx)")
        .expect("the recorded row with two credited artists");
    assert_eq!(shared.primary_type.as_deref(), Some("Single"));
    assert_eq!(
        shared.credited_artist_mbids,
        Some(vec![
            "8ed2e0b3-aa4c-4e13-bec3-dc7393ed4d6b".to_owned(),
            MB_RADIOHEAD_MBID.to_owned(),
        ])
    );
    let popularity: ReleaseGroupPopularityAnswer = serde_json::from_str(include_str!(
        "../fixtures/listenbrainz/popularity_release_group_post.json"
    ))
    .expect("the recording decodes");
    assert_eq!(popularity[0].total_user_count, Some(25_280));
}

/// The recorded labs lists and artist counts read as answered: the scored
/// list keeps its order, a null `reference_mbid` (seen on rows of earlier
/// reads) keeps its row, a row without a score is skipped, and an
/// unknown artist has no neighbours. A dataset labs no longer offers is a
/// failure, sent once, never an empty list. An id ListenBrainz does not
/// know has no counts.
#[tokio::test]
async fn listenbrainz_labs_and_artist_counts_read_as_answered() {
    use droppedneedle_providers::listenbrainz::ArtistPopularity;
    let recorded = include_str!("../fixtures/listenbrainz/labs_similar_artists_radiohead.json");
    let similar = labs_answer(200, recorded)
        .0
        .listenbrainz
        .scored_similar_artists(MB_RADIOHEAD_MBID, PRIORITY)
        .await
        .expect("the recording decodes");
    assert_eq!(similar.len(), 100, "no recorded row is dropped");
    assert_eq!(similar[0].name.as_deref(), Some("Nirvana"));
    assert_eq!(similar[0].score, 11_156);
    assert_eq!(
        similar[0].reference_mbid.as_deref(),
        Some(MB_RADIOHEAD_MBID)
    );
    assert!(
        similar
            .windows(2)
            .all(|pair| pair[0].score >= pair[1].score)
    );

    let mut rows: serde_json::Value = serde_json::from_str(recorded).expect("recorded body parses");
    rows[0]["reference_mbid"] = serde_json::Value::Null;
    rows[1]
        .as_object_mut()
        .expect("a row is an object")
        .remove("score");
    let edited = labs_answer(200, &rows.to_string())
        .0
        .listenbrainz
        .scored_similar_artists(MB_RADIOHEAD_MBID, PRIORITY)
        .await
        .expect("a null reference is not a failure");
    assert_eq!(edited.len(), 99, "only the row without a score is skipped");
    assert_eq!(edited[0].name.as_deref(), Some("Nirvana"));
    assert_eq!(edited[0].reference_mbid, None);

    let unknown = labs_answer(
        200,
        include_str!("../fixtures/listenbrainz/labs_similar_artists_unknown.json"),
    )
    .0
    .listenbrainz
    .scored_similar_artists("00000000-0000-4000-8000-000000000000", PRIORITY)
    .await
    .expect("an unknown artist is not a failure");
    assert!(unknown.is_empty());

    let (retired, wire) = labs_answer(
        400,
        include_str!("../fixtures/listenbrainz/labs_unknown_algorithm.html"),
    );
    let retired = retired
        .listenbrainz
        .scored_similar_artists(MB_RADIOHEAD_MBID, PRIORITY)
        .await;
    assert!(
        matches!(
            retired,
            Err(ProviderError::Disabled {
                provider: "listenbrainz-labs",
                ..
            })
        ),
        "{retired:?}"
    );
    assert_eq!(wire.sent().len(), 1, "a retired dataset is not asked again");

    let ids = [
        "00000000-0000-4000-8000-000000000000",
        "0383dadf-2a4e-4d10-a46a-e9e041da8eb3",
        "8bfac288-ccc5-448d-9573-c33ea2aa5c30",
        MB_RADIOHEAD_MBID,
        "b071f9fa-14b0-4217-8e97-eb41da73f598",
    ]
    .map(str::to_owned);
    let counts = listenbrainz_answer(
        Method::Post,
        "/1/popularity/artist",
        200,
        include_str!("../fixtures/listenbrainz/popularity_artist_post.json"),
    )
    .listenbrainz
    .artist_popularity(&ids, &ListenBrainzCredentials::default(), PRIORITY)
    .await
    .expect("the recording decodes");
    assert_eq!(counts.len(), 5, "every asked id is answered");
    assert_eq!(
        counts[MB_RADIOHEAD_MBID],
        ArtistPopularity {
            listen_count: Some(134_659_628),
            listeners: Some(461_120),
        }
    );
    assert_eq!(
        counts["00000000-0000-4000-8000-000000000000"],
        ArtistPopularity::default(),
        "an unknown id has no counts"
    );
}

/// The recorded sitewide charts keep their MBIDs: the artist list names one
/// `artist_mbid` where the release-group list names `artist_mbids`. A 204 is a
/// chart not computed yet, which reads as empty.
#[tokio::test]
async fn listenbrainz_sitewide_stats_read_as_answered() {
    let artists = listenbrainz_answer(
        Method::Get,
        "/1/stats/sitewide/artists",
        200,
        include_str!("../fixtures/listenbrainz/sitewide_artists.json"),
    )
    .listenbrainz
    .sitewide_top_artists("all_time", 5, 0, PRIORITY)
    .await
    .expect("the recording decodes");
    assert_eq!(artists.len(), 5, "no recorded row is dropped");
    assert_eq!(artists[0].artist_name, "Radiohead");
    assert_eq!(artists[0].listen_count, 3_654_336);
    assert_eq!(artists[0].artist_mbids, [MB_RADIOHEAD_MBID]);

    let groups = listenbrainz_answer(
        Method::Get,
        "/1/stats/sitewide/release-groups",
        200,
        include_str!("../fixtures/listenbrainz/sitewide_release_groups.json"),
    )
    .listenbrainz
    .sitewide_top_release_groups("all_time", 5, 0, PRIORITY)
    .await
    .expect("the recording decodes");
    assert_eq!(groups.len(), 5, "no recorded row is dropped");
    assert_eq!(groups[0].release_group_name, "OK Computer");
    assert_eq!(
        groups[0].release_group_mbid.as_deref(),
        Some(MB_OK_COMPUTER_GROUP_MBID)
    );
    assert_eq!(groups[0].artist_mbids, [MB_RADIOHEAD_MBID]);

    let computing = listenbrainz_answer(Method::Get, "/1/stats/sitewide/artists", 204, "")
        .listenbrainz
        .sitewide_top_artists("all_time", 5, 0, PRIORITY)
        .await
        .expect("a 204 is absence");
    assert!(computing.is_empty());
}

/// The sitewide fresh releases read as answered: every recorded row with
/// its date and types, and a row with no release group, no artist id or no
/// whole date skipped rather than shown.
#[tokio::test]
async fn listenbrainz_fresh_releases_read_as_answered() {
    let read = |body: String| async move {
        listenbrainz_answer(Method::Get, FRESH_RELEASES_PATH, 200, &body)
            .listenbrainz
            .sitewide_fresh_releases(90, PRIORITY)
            .await
            .expect("the answer decodes")
    };
    let rows = read(FRESH_RELEASES_BODY.to_owned()).await;
    assert_eq!(rows.len(), 7, "no recorded row is dropped");
    assert_eq!(rows[0].release_name, "Load The Beat Up");
    assert_eq!(rows[0].release_date, "2026-08-27");
    assert_eq!(rows[0].primary_type.as_deref(), Some("Single"));
    assert_eq!(
        rows[0].artist_mbids,
        ["659c2668-dc06-4ea6-824f-4134394eb0c9"]
    );
    assert_eq!(rows[2].primary_type, None, "a row with no primary type");
    assert_eq!(rows[3].secondary_type.as_deref(), Some("Audiobook"));
    assert_eq!(rows[3].artist_mbids.len(), 2);

    let mut answer: serde_json::Value =
        serde_json::from_str(FRESH_RELEASES_BODY).expect("recorded body parses");
    let releases = answer["payload"]["releases"]
        .as_array_mut()
        .expect("the recorded list");
    let drop = |row: &mut serde_json::Value, field: &str| {
        row.as_object_mut()
            .and_then(|row| row.remove(field))
            .expect("the recorded row has the field");
    };
    drop(&mut releases[0], "release_group_mbid");
    drop(&mut releases[1], "release_date");
    releases[2]["artist_mbids"] = serde_json::json!([]);
    releases[4]["release_date"] = serde_json::json!("2026-08");
    let rows = read(answer.to_string()).await;
    let names: Vec<&str> = rows.iter().map(|row| row.release_name.as_str()).collect();
    assert_eq!(
        names,
        [
            "We Have Ways of Making You Talk: New Histories of the Second World War",
            "Audiotree Live",
            "Yellow"
        ]
    );
}

/// The recorded answers that are not hits: an unknown release group has no
/// tags, a made-up token and an unknown user get their own verdicts.
#[tokio::test]
async fn listenbrainz_recorded_refusals_read_as_refusals() {
    let creds = ListenBrainzCredentials::default();
    let unknown = "00000000-0000-4000-8000-000000000000".to_owned();
    let genres = listenbrainz_answer(
        Method::Get,
        "/1/metadata/release_group/",
        200,
        include_str!("../fixtures/listenbrainz/release_group_metadata_unknown.json"),
    )
    .listenbrainz
    .release_group_genres(std::slice::from_ref(&unknown), &creds, PRIORITY)
    .await
    .expect("an unknown id is not a failure");
    assert!(genres[&unknown].release_group_tags.is_empty());

    let token = listenbrainz_answer(
        Method::Get,
        "/1/validate-token",
        200,
        include_str!("../fixtures/listenbrainz/validate_token_invalid.json"),
    )
    .listenbrainz
    .verify("someone", "made-up-token", PRIORITY)
    .await;
    assert!(!token.valid, "{token:?}");
    assert_eq!(token.message, "Token invalid or expired");

    // The 400 while an export is pending reads as that; another 400 is a
    // refusal.
    let linked = linked();
    let pending = listenbrainz_answer(
        Method::Post,
        "/1/export/",
        400,
        include_str!("../fixtures/listenbrainz/export_already_requested.json"),
    )
    .listenbrainz
    .create_export(None, &linked, PRIORITY)
    .await;
    assert_eq!(pending, Ok(AskedExport::AlreadyPending));
    let refused = listenbrainz_answer(
        Method::Post,
        "/1/export/",
        400,
        r#"{"code": 400, "error": "Request body must be a JSON object."}"#,
    )
    .listenbrainz
    .create_export(None, &linked, PRIORITY)
    .await;
    assert!(
        matches!(refused, Err(ProviderError::BadRequest { status: 400, .. })),
        "{refused:?}"
    );

    let user = "droppedneedle-no-such-user-fixture";
    let count = listenbrainz_answer(
        Method::Get,
        &format!("/1/user/{user}/listen-count"),
        404,
        include_str!("../fixtures/listenbrainz/listen_count_unknown_user.json"),
    )
    .listenbrainz
    .verify(user, "", PRIORITY)
    .await;
    assert!(!count.valid, "{count:?}");
    assert_eq!(count.message, format!("User '{user}' not found"));

    let listens = listenbrainz_answer(
        Method::Get,
        &format!("/1/user/{user}/listens"),
        404,
        include_str!("../fixtures/listenbrainz/listens_unknown_user.json"),
    )
    .listenbrainz
    .user_listens(user, 1, &creds, PRIORITY)
    .await;
    assert!(
        matches!(listens, Err(ProviderError::NotFound { .. })),
        "{listens:?}"
    );
}

/// A decode failure says where and how the answer broke, never what it
/// held: a value from the answer can be a key or a token.
#[tokio::test]
async fn a_decode_failure_never_quotes_the_answer() {
    let secret = "sk-0123456789abcdef";
    let error = lastfm_artist_info(&format!(r#"{{"artist": "{secret}"}}"#))
        .await
        .expect_err("a string is not an artist");
    assert!(
        matches!(
            &error,
            ProviderError::Payload {
                kind: PayloadKind::Decode,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(!format!("{error} {error:?}").contains(secret), "{error:?}");
}

/// The lines of the hand-made ListenBrainz export, read out of its ZIP.
fn export_lines() -> Vec<String> {
    use std::io::Read as _;
    let bytes: &[u8] = include_bytes!("../fixtures/listenbrainz/history_export.zip");
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("the fixture opens");
    let mut lines = Vec::new();
    for name in ["listens/2026/1.jsonl", "listens/2026/2.jsonl"] {
        let mut text = String::new();
        zip.by_name(name)
            .expect("the month is there")
            .read_to_string(&mut text)
            .expect("the month reads");
        lines.extend(text.lines().map(str::to_owned));
    }
    lines
}

/// Every line of an export decodes into a listen: ListenBrainz's mapping
/// names the ids first, the submitter's extras stand in where there is no
/// mapping, and the first credited artist is the listen's. A line without
/// its time, track or artist is refused, and so is a blank name.
#[test]
fn listenbrainz_export_lines_decode_and_need_their_identity() {
    use droppedneedle_providers::listenbrainz::history::{HistoryListen, LineError, parse_line};
    let lines = export_lines();
    let listens: Vec<HistoryListen> = lines
        .iter()
        .map(|line| parse_line(line).expect("the line decodes"))
        .collect();
    assert_eq!(listens.len(), 5);
    assert_eq!(
        listens[0],
        HistoryListen {
            listened_at: 1_767_312_000,
            track_name: "Paper Lanterns".to_owned(),
            artist_name: "The Quiet Harbour".to_owned(),
            release_name: Some("Low Tide".to_owned()),
            recording_mbid: Some("5dab7e96-c04f-4cbe-9e87-af6d4b5c9a05".to_owned()),
            release_mbid: Some("6ebc8fa7-d15a-4dcf-8f98-b07e5c6dab06".to_owned()),
            artist_mbid: Some("1f6d3a52-8c0b-4e7a-9a43-6b2f0d1e5c01".to_owned()),
        }
    );
    assert_eq!(
        (&listens[1].recording_mbid, &listens[1].artist_mbid),
        (&listens[0].recording_mbid, &listens[0].artist_mbid),
        "with no mapping, the submitter's ids"
    );
    assert_eq!(
        listens[2].artist_mbid.as_deref(),
        Some("2a7e4b63-9d1c-4f8b-8b54-7c3a1e2f6d02"),
        "the first of two credited artists"
    );
    assert_eq!(
        (&listens[3].recording_mbid, &listens[3].artist_mbid),
        (&None, &None),
        "a listen with no ids keeps its names"
    );

    let first: serde_json::Value = serde_json::from_str(&lines[0]).expect("json");
    for (path, field) in [
        ("", "listened_at"),
        ("track_metadata", "track_name"),
        ("track_metadata", "artist_name"),
    ] {
        let mut line = first.clone();
        let object = if path.is_empty() {
            &mut line
        } else {
            &mut line[path]
        };
        object.as_object_mut().expect("object").remove(field);
        let refused = parse_line(&line.to_string());
        assert!(
            matches!(refused, Err(LineError::Shape(_))),
            "a line with no {field}: {refused:?}"
        );
    }
    let mut blank = first.clone();
    blank["track_metadata"]["artist_name"] = serde_json::json!("  ");
    assert!(
        matches!(parse_line(&blank.to_string()), Err(LineError::Names)),
        "a blank artist"
    );
}

/// Each row of Deezer's recorded album track list carries its rank, which
/// the album leg reads; a row without one still decodes, as unranked.
#[tokio::test]
async fn a_deezer_album_track_reads_its_rank_and_decodes_without_one() {
    let tracks = deezer(&[
        ("/search/album", DEEZER_ALBUM_SEARCH_BODY),
        (DEEZER_ALBUM_PATH, DEEZER_ALBUM_TRACKS_BODY),
    ])
    .previews
    .deezer_album_tracks("Queen", "A Night At The Opera", 12, PRIORITY)
    .await
    .expect("decodes");
    let bohemian = tracks
        .iter()
        .find(|track| track.title == "Bohemian Rhapsody")
        .expect("on the album");
    assert_eq!(bohemian.rank, Some(958_949));
    assert!(tracks.iter().all(|track| track.rank.is_some()));

    let mut answer: serde_json::Value =
        serde_json::from_str(DEEZER_ALBUM_TRACKS_BODY).expect("json");
    for row in answer["data"].as_array_mut().expect("rows") {
        row.as_object_mut().expect("row").remove("rank");
    }
    let unranked = answer.to_string();
    let tracks = deezer(&[
        ("/search/album", DEEZER_ALBUM_SEARCH_BODY),
        (DEEZER_ALBUM_PATH, unranked.as_str()),
    ])
    .previews
    .deezer_album_tracks("Queen", "A Night At The Opera", 12, PRIORITY)
    .await
    .expect("decodes without a rank");
    assert_eq!(tracks.len(), 12);
    assert!(tracks.iter().all(|track| track.rank.is_none()));
}

/// Deezer's artist top-tracks endpoint decodes album title, duration and rank,
/// deduplicates titles case-insensitively and still decodes when optional
/// fields are absent.
#[tokio::test]
async fn deezer_artist_top_tracks_decodes_and_tolerates_missing_optional_fields() {
    let body = include_str!("../fixtures/deezer/artist_top_radiohead.json");
    let tracks = deezer(&[("/artist/399/top", body)])
        .previews
        .artist_top_tracks_by_id(399, 3, PRIORITY)
        .await
        .expect("decodes");
    assert_eq!(tracks.len(), 3);
    assert_eq!(tracks[0].title, "Creep");
    assert_eq!(tracks[0].artist_name, "Radiohead");
    assert_eq!(tracks[0].album_title.as_deref(), Some("Pablo Honey"));
    assert_eq!(tracks[0].duration_s, Some(238));
    assert_eq!(tracks[0].rank, Some(978_547));
    assert_eq!(tracks[1].title, "No Surprises");
    assert_eq!(tracks[2].title, "Karma Police");

    let mut stripped: serde_json::Value = serde_json::from_str(body).expect("json");
    for row in stripped["data"].as_array_mut().expect("rows") {
        let obj = row.as_object_mut().expect("row");
        obj.remove("album");
        obj.remove("duration");
        obj.remove("rank");
    }
    let stripped = stripped.to_string();
    let tracks = deezer(&[("/artist/399/top", stripped.as_str())])
        .previews
        .artist_top_tracks_by_id(399, 3, PRIORITY)
        .await
        .expect("decodes without optional fields");
    assert_eq!(tracks.len(), 3);
    assert!(tracks.iter().all(|track| track.album_title.is_none()));
    assert!(tracks.iter().all(|track| track.duration_s.is_none()));
    assert!(tracks.iter().all(|track| track.rank.is_none()));
}
