//! The one rate table: every outside provider's pace, with where it was
//! read.
//!
//! This is the only place a provider rate is written. [`LimiterSet`]
//! builds one limiter per row, and each provider's executor paces through
//! the limiter of its row. Raise a row only after reading the provider's
//! documented limit again, and update its date and basis in the same
//! change. LAN services (slskd, SABnzbd) have no row and are never paced.
//!
//! [`LimiterSet`]: crate::limiter::LimiterSet

/// How fast one row's bucket refills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Rate {
    /// A fixed number of requests per second.
    Fixed(f64),
    /// Set by the operator in Settings and handed over with each request;
    /// zero or less means unpaced.
    Setting,
}

/// One provider's documented limit and the bucket built from it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RateRow {
    /// The row key, which the provider's executor names.
    pub source: &'static str,
    /// Sustained requests per second.
    pub per_second: Rate,
    /// How many requests may go at once after a quiet spell.
    pub burst: u32,
    /// Requests of this row allowed in flight at once, where the provider
    /// documents a concurrency limit.
    pub max_in_flight: Option<u32>,
    /// The day the basis was last read (`YYYY-MM-DD`).
    pub verified_on: &'static str,
    /// What the provider says, in one line.
    pub basis: &'static str,
    /// Where it was read; empty only for an operator-set rate or a provider
    /// that publishes no limit.
    pub url: &'static str,
}

/// Every row. Order is the admin view's order before it sorts.
pub const RATES: &[RateRow] = &[
    RateRow {
        source: "musicbrainz",
        per_second: Rate::Fixed(1.0),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "About 1 request per second per IP; over it every request is declined \
                with HTTP 503. No burst, so two callers never share an instant.",
        url: "https://musicbrainz.org/doc/MusicBrainz_API/Rate_Limiting",
    },
    RateRow {
        source: "brainzmash",
        per_second: Rate::Fixed(10.0),
        burst: 1,
        max_in_flight: Some(1),
        verified_on: "2026-10-18",
        basis: "No documented limit: the page asks for clean, responsible use and \
                approves apps case by case. Kept at the forced 10 per second, one in \
                flight; its 429 cooldown is the real governor.",
        url: "https://brainzmash.cc",
    },
    RateRow {
        source: "musicbrainz-mirror",
        per_second: Rate::Setting,
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "Set by the operator in Settings; 0 means unpaced. A mirror on a public \
                MusicBrainz host is paced at the musicbrainz row instead.",
        url: "",
    },
    RateRow {
        source: "listenbrainz",
        per_second: Rate::Fixed(1.0),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "Never more than one call per second; 429 when exceeded, with \
                X-RateLimit headers on every answer.",
        url: "https://listenbrainz.readthedocs.io/en/latest/users/api/index.html",
    },
    RateRow {
        source: "lastfm",
        per_second: Rate::Fixed(1.5),
        burst: 3,
        max_in_flight: None,
        verified_on: "2026-12-01",
        basis: "2 requests per second averaged over 5 minutes and 50,000 requests per month \
                (clause 4.4 of the 2026-12-01 API terms). Held at 1.5 per second with a burst \
                of 3; error 29 and 429 cool the bucket down.",
        url: "https://www.last.fm/api/tos",
    },
    RateRow {
        source: "audiodb",
        per_second: Rate::Fixed(0.48),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "Free users 30 requests per minute; after a 429 wait a minute. The \
                shared key is banned when over-used, so never raise it.",
        url: "https://www.theaudiodb.com/free_music_api",
    },
    RateRow {
        source: "audiodb-premium",
        per_second: Rate::Fixed(1.6),
        burst: 2,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "Premium 100 requests per minute, held a little under it.",
        url: "https://www.theaudiodb.com/free_music_api",
    },
    RateRow {
        source: "acoustid",
        per_second: Rate::Fixed(3.0),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "Do not make more than 3 requests per second.",
        url: "https://acoustid.org/webservice",
    },
    RateRow {
        source: "coverartarchive",
        per_second: Rate::Fixed(10.0),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "No rate limiting rules in place; some endpoints answer 503 when a user \
                exceeds a limit. Held at 10 per second, one at a time: a burst of 20 \
                cold-grid fetches was followed by a five-minute refusal from every \
                MetaBrainz host. Redirect hops to archive.org are not paced.",
        url: "https://musicbrainz.org/doc/Cover_Art_Archive/API",
    },
    RateRow {
        source: "wikimedia-api",
        per_second: Rate::Fixed(4.0),
        burst: 1,
        max_in_flight: Some(1),
        verified_on: "2026-10-18",
        basis: "Unauthenticated action API: concurrency of 1 and below 5 requests per \
                second overall. One bucket for Wikidata, Wikipedia and Commons.",
        url: "https://wikitech.wikimedia.org/wiki/Robot_policy",
    },
    RateRow {
        source: "wikimedia-media",
        per_second: Rate::Fixed(5.0),
        burst: 2,
        max_in_flight: Some(2),
        verified_on: "2026-10-18",
        basis: "upload.wikimedia.org: total concurrency of at most 2. The policy does \
                not name thumb.wikimedia.org or commons.wikimedia.org image pages; they \
                share this row, unverified.",
        url: "https://wikitech.wikimedia.org/wiki/Robot_policy",
    },
    RateRow {
        source: "audiodb-media",
        per_second: Rate::Fixed(5.0),
        burst: 2,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "No documented limit for the image CDN, which is not the 30 per minute \
                lookup API. Kept at 5 per second.",
        url: "",
    },
    RateRow {
        source: "discogs",
        per_second: Rate::Fixed(1.0 / 2.4),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "Official page refused the fetch (403); copies of the published spec give \
                25 per minute unauthenticated. Kept at one request every 2.4 seconds \
                with no burst.",
        url: "https://www.discogs.com/developers",
    },
    RateRow {
        source: "itunes",
        per_second: Rate::Fixed(0.25),
        burst: 5,
        max_in_flight: None,
        verified_on: "2026-12-21",
        basis: "Limited to approximately 20 calls per minute (subject to change). \
                Burst of 5 at 0.25/s caps any 60s window at 20 calls while letting \
                short interactive preview bursts through.",
        url: "https://performance-partners.apple.com/search-api",
    },
    RateRow {
        source: "lrclib",
        per_second: Rate::Fixed(1.0),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "No documented limit (the docs page renders empty); a volunteer service, \
                kept at one request per second.",
        url: "https://lrclib.net/docs",
    },
    RateRow {
        source: "lrclib-custom",
        per_second: Rate::Setting,
        burst: 1,
        max_in_flight: Some(4),
        verified_on: "2026-12-21",
        basis: "Self-hosted LRCLIB server set in Settings: unpaced with at most 4 in flight \
                and 429 cooldown. Public lrclib.net hosts use the paced lrclib row instead.",
        url: "",
    },
    RateRow {
        source: "youtube",
        per_second: Rate::Fixed(1.0),
        burst: 2,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "Quota only, 100 searches a day by default; no per-second limit. 1 per \
                second keeps a burst of searches from spending the day at once.",
        url: "https://developers.google.com/youtube/v3/getting-started",
    },
    RateRow {
        source: "github",
        per_second: Rate::Fixed(50.0 / 3600.0),
        burst: 10,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "Unauthenticated 60 requests per hour; on 403 or 429 wait for \
                retry-after or x-ratelimit-reset. Held at 50 per hour.",
        url: "https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api",
    },
    RateRow {
        source: "spotify",
        per_second: Rate::Fixed(2.0),
        burst: 5,
        max_in_flight: None,
        verified_on: "2026-10-30",
        basis: "Counted per app in a rolling 30-second window, with no number published; \
                past it 429 with Retry-After in seconds. Held at 2 per second, so a \
                playlist import of a few dozen pages stays well under it.",
        url: "https://developer.spotify.com/documentation/web-api/concepts/rate-limits",
    },
    RateRow {
        source: "spotify-links",
        per_second: Rate::Fixed(2.0),
        burst: 3,
        max_in_flight: Some(2),
        verified_on: "2026-12-24",
        basis: "No documented limit: Spotify short links (spotify.link / spotify.app.link, \
                Branch) resolved one hop per pasted link. Kept at 2 per second, two in flight, \
                separate from the Spotify Web API row.",
        url: "",
    },
    RateRow {
        source: "plextv",
        per_second: Rate::Fixed(1.0),
        burst: 5,
        max_in_flight: None,
        verified_on: "2026-10-30",
        basis: "No published limit; the only 429 documented is for JWT nonce requests, \
                which DroppedNeedle does not make. Plex's auth guide asks apps to check a \
                PIN once per second. Held at 1 per second with a burst of 5, so a \
                sign-in's reads after its PIN go together.",
        url: "https://developer.plex.tv/pms/",
    },
    RateRow {
        source: "newznab",
        per_second: Rate::Fixed(1.0),
        burst: 5,
        max_in_flight: None,
        verified_on: "2026-10-30",
        basis: "No documented limit common to Newznab indexers: each sets its own daily \
                API and grab caps, which it reports on its answers and the client holds \
                it to. Each indexer gets a bucket of its own of this shape, 1 per second \
                with a burst of 5, so one search's caps and query calls go together.",
        url: "",
    },
    RateRow {
        source: "hibp",
        per_second: Rate::Fixed(5.0),
        burst: 5,
        max_in_flight: Some(4),
        verified_on: "2026-10-30",
        basis: "There is no rate limit on the Pwned Passwords API. Held at 5 per second \
                with 4 in flight, so a burst of sign-ups stays a modest load on a free \
                service.",
        url: "https://haveibeenpwned.com/API/v3",
    },
    RateRow {
        source: "oidc",
        per_second: Rate::Fixed(10.0),
        burst: 20,
        max_in_flight: None,
        verified_on: "2026-10-30",
        basis: "No documented limit: the provider is whichever one the admin set, often \
                self-hosted, and paced all the same. 10 per second with a burst of 20 is \
                far above sign-in volume; a sign-in makes at most five calls.",
        url: "",
    },
    RateRow {
        source: "ticketmaster",
        per_second: Rate::Fixed(2.0),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "5000 calls per day and 5 requests per second; kept at 2 per second, \
                since the daily allowance binds a sweep first.",
        url: "https://developer.ticketmaster.com/products-and-docs/apis/getting-started/",
    },
    RateRow {
        source: "skiddle",
        per_second: Rate::Fixed(1.0),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "No documented limit: excessive requests may be limited or blocked. Kept \
                at 1 per second.",
        url: "https://www.skiddle.com/api/",
    },
    RateRow {
        source: "jambase",
        per_second: Rate::Fixed(1.0),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-12-14",
        basis: "120 calls per minute and 3,600 per hour per key. The Developer plan \
                includes 1,000 calls a month with billed overage; the caller budgets \
                the month. Kept at 1 per second.",
        url: "https://data.jambase.com/api/docs/rate-limits",
    },
    RateRow {
        source: "open-meteo",
        per_second: Rate::Fixed(2.0),
        burst: 1,
        max_in_flight: None,
        verified_on: "2026-10-18",
        basis: "Free API: under 600 calls per minute; kept at 2 per second for a city \
                picker.",
        url: "https://open-meteo.com/en/terms",
    },
    RateRow {
        source: "sonos",
        per_second: Rate::Fixed(5.0),
        burst: 10,
        max_in_flight: None,
        verified_on: "2026-12-30",
        basis: "No documented limit for the Sonos Control API or login service. \
                User-initiated calls only with zero background polling: one picker open \
                costs at most 2 calls (households + groups), cached 8 s with singleflight, \
                and a user action costs 1 call. Calls/day budget for one active install: \
                under 500 calls/day (a listener opening the picker 50 times and issuing \
                100 controls stays below 250/day). Held at 5 per second, burst 10.",
        url: "https://docs.sonos.com/",
    },
    RateRow {
        source: "soundiiz",
        per_second: Rate::Fixed(0.1),
        burst: 4,
        max_in_flight: Some(2),
        verified_on: "2026-12-19",
        basis: "Playlist Import API: up to 10 requests per minute per client IP. A burst \
                of 4, one every 10 seconds, and at most 2 in flight keep any minute at 10.",
        url: "https://support.soundiiz.com/hc/articles/36613501259922",
    },
];

/// One row by key.
#[must_use]
pub fn row(source: &str) -> Option<&'static RateRow> {
    RATES.iter().find(|row| row.source == source)
}

/// One shared rest: rows behind the same gateway that wait it out together
/// while each keeps its own pace.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SharedRest {
    /// The rest's name.
    pub name: &'static str,
    /// The member rows, by key.
    pub sources: &'static [&'static str],
    /// The day the basis was last read (`YYYY-MM-DD`).
    pub verified_on: &'static str,
    /// Why a wait rests every member, in one or two sentences.
    pub basis: &'static str,
    /// Where it was read.
    pub url: &'static str,
}

/// Every shared rest.
pub const SHARED_RESTS: &[SharedRest] = &[SharedRest {
    name: "metabrainz",
    sources: &["musicbrainz", "coverartarchive", "listenbrainz"],
    verified_on: "2026-11-25",
    basis: "The three hosts sit behind one MetaBrainz gateway, and a burst on one \
            once made every MetaBrainz host refuse this client for five minutes (the \
            coverartarchive row). A wait any of them asks for rests all three; each \
            keeps its own pace otherwise.",
    url: "https://musicbrainz.org/doc/MusicBrainz_API/Rate_Limiting",
}];

/// The shared rest a row belongs to, if any.
#[must_use]
pub fn shared_rest(source: &str) -> Option<&'static SharedRest> {
    SHARED_RESTS
        .iter()
        .find(|rest| rest.sources.contains(&source))
}
