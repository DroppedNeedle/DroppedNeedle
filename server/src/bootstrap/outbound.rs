//! Where the outside services with an address fixed in code live.
//!
//! [`build_with`](super::build_with) reaches each of them at the address
//! given here. `main` passes [`Outbound::live`]; a test passes loopback
//! addresses. It is a constructor argument only: nothing reads it from the
//! environment or from settings. Services an admin points somewhere in
//! Settings (download clients, indexers, media servers, the OIDC issuer, a
//! MusicBrainz mirror) are reached only at the address saved there.
//!
//! It also carries the two provider ports the library's identification and
//! contributions read through. `main` leaves both alone, so the live
//! clients are built; a test puts scripted ones there. And it carries the
//! ffmpeg the server transcodes with: [`Outbound::live`] finds it on
//! `PATH` once, at boot; a test gives a stand-in or none.
//!
//! The setup guide's candidates are here too: fixed names and ports where
//! the services the user may run beside the app usually answer, used only
//! by the guide's keyless probe and never as a saved address, and the
//! mount table its folder look reads
//! ([`Outbound::live`] reads `/proc/self/mountinfo` once; a test gives its
//! own table or none).

use std::path::PathBuf;
use std::sync::Arc;

use crate::setup::SetupCandidates;
use droppedneedle_acquire::imports::mount::MountRow;
use droppedneedle_library::{contrib::ContribProviders, identify::providers::IdentifyProviders};
use droppedneedle_providers::{
    acoustid, audiodb, coverart, discogs, geocoding, github, hibp, itunes, jambase, lastfm,
    listenbrainz, lrclib, musicbrainz, plextv::PLEX_TV_BASE, skiddle, sonos, soundiiz, spotify,
    ticketmaster, wikidata, youtube,
};

/// A provider port the builder fills with its live client unless one is
/// given here.
#[derive(Clone)]
pub struct Port<T>(Option<T>);

impl<T: Clone> Port<T> {
    /// The live client.
    pub fn live() -> Self {
        Self(None)
    }

    /// `port` in place of the live client.
    pub fn given(port: T) -> Self {
        Self(Some(port))
    }

    /// The port given, if one was.
    pub fn get(&self) -> Option<T> {
        self.0.clone()
    }
}

impl<T> std::fmt::Debug for Port<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.0.is_some() { "given" } else { "live" })
    }
}

/// The base URL of every outside service whose address is fixed in code.
#[derive(Debug, Clone)]
pub struct Outbound {
    /// ListenBrainz API root: charts, wrapped, popularity, the Weekly Mix,
    /// scrobble forwarding and the token check.
    pub listenbrainz: String,
    /// ListenBrainz labs root: the scored similar-artist lists.
    pub listenbrainz_labs: String,
    /// Last.fm API endpoint: catalog reads, charts, scrobble forwarding
    /// and account linking.
    pub lastfm: String,
    /// TheAudioDB API root.
    pub audiodb: String,
    /// Wikidata origin.
    pub wikidata: String,
    /// Wikipedia origin pattern with `{lang}`.
    pub wikipedia: String,
    /// Wikimedia Commons origin.
    pub commons: String,
    /// iTunes Search endpoint: purchase links, previews, and keyless top songs.
    pub itunes: String,
    /// Cover Art Archive origin.
    pub cover_art_archive: String,
    /// Discogs API origin.
    pub discogs: String,
    /// LRCLIB origin.
    pub lrclib: String,
    /// The releases list behind the version check.
    pub github_releases: String,
    /// GitHub API origin (plugin installs).
    pub github_api: String,
    /// GitHub archive download origin (plugin installs).
    pub github_codeload: String,
    /// YouTube Data API host: search and the key check.
    pub youtube: String,
    /// YouTube's oEmbed endpoint: a song link's video title.
    pub youtube_oembed: String,
    /// AcoustID API origin.
    pub acoustid: String,
    /// The Pwned Passwords range API behind the password screen, up to
    /// the hash prefix.
    pub pwned_passwords: String,
    /// Soundiiz's playlist import endpoint, for the share pages' "Save to"
    /// buttons.
    pub soundiiz: String,
    /// Sonos Control API root.
    pub sonos_control: String,
    /// Sonos login service root: authorize page and token grants.
    pub sonos_login: String,
    /// plex.tv account API root.
    pub plex_tv: String,
    /// Spotify Web API root.
    pub spotify_api: String,
    /// Spotify accounts origin: the authorize page and the token grants.
    pub spotify_accounts: String,
    /// Spotify's short-link origin, which song links follow.
    pub spotify_links: String,
    /// A playlist cover origin allowed beside the Spotify CDN: the tests'
    /// mock CDN. `None` in production, where only https to `*.scdn.co`
    /// is fetched.
    pub spotify_cover_cdn: Option<String>,
    /// Ticketmaster Discovery root: events and the key check.
    pub ticketmaster: String,
    /// Skiddle API root: events and the key check.
    pub skiddle: String,
    /// JamBase Data API root: events, the quota and the key check.
    pub jambase: String,
    /// Open-Meteo geocoding search URL.
    pub geocoding: String,
    /// Official MusicBrainz API root.
    pub musicbrainz: String,
    /// BrainzMash API root.
    pub brainzmash: String,
    /// What library identification asks MusicBrainz and AcoustID through.
    pub identify_providers: Port<Arc<dyn IdentifyProviders>>,
    /// What library contributions ask Discogs and MusicBrainz through.
    pub contribution_providers: Port<ContribProviders>,
    /// The ffmpeg program transcodes run. `None` turns transcoding off:
    /// every stream is the file as it is.
    pub ffmpeg: Option<PathBuf>,
    /// The setup guide's candidate services, asked only by its probe.
    pub setup_candidates: SetupCandidates,
    /// The mount table the setup guide's folder look starts from.
    pub setup_mounts: Vec<MountRow>,
}

impl Outbound {
    /// The real services.
    pub fn live() -> Self {
        Self {
            listenbrainz: listenbrainz::DEFAULT_BASE_URL.to_owned(),
            listenbrainz_labs: listenbrainz::LABS_BASE_URL.to_owned(),
            lastfm: lastfm::DEFAULT_BASE_URL.to_owned(),
            audiodb: audiodb::DEFAULT_BASE_URL.to_owned(),
            wikidata: wikidata::WIKIDATA_BASE.to_owned(),
            wikipedia: wikidata::WIKIPEDIA_PATTERN.to_owned(),
            commons: wikidata::COMMONS_BASE.to_owned(),
            itunes: itunes::SEARCH_URL.to_owned(),
            cover_art_archive: coverart::COVER_ART_ARCHIVE_BASE.to_owned(),
            discogs: discogs::API_BASE.to_owned(),
            lrclib: lrclib::API_BASE.to_owned(),
            github_releases: github::GITHUB_RELEASES_URL.to_owned(),
            github_api: github::API_BASE.to_owned(),
            github_codeload: github::CODELOAD_BASE.to_owned(),
            youtube: youtube::YOUTUBE_API_HOST.to_owned(),
            youtube_oembed: youtube::OEMBED_URL.to_owned(),
            acoustid: acoustid::DEFAULT_BASE_URL.to_owned(),
            pwned_passwords: hibp::RANGE_BASE.to_owned(),
            soundiiz: soundiiz::IMPORT_URL.to_owned(),
            sonos_control: sonos::CONTROL_BASE.to_owned(),
            sonos_login: sonos::LOGIN_BASE.to_owned(),
            plex_tv: PLEX_TV_BASE.to_owned(),
            spotify_api: spotify::API_BASE.to_owned(),
            spotify_accounts: spotify::ACCOUNTS_BASE.to_owned(),
            spotify_links: spotify::LINKS_BASE.to_owned(),
            spotify_cover_cdn: None,
            ticketmaster: ticketmaster::TICKETMASTER_API_URL.to_owned(),
            skiddle: skiddle::SKIDDLE_API_URL.to_owned(),
            jambase: jambase::JAMBASE_API_URL.to_owned(),
            geocoding: geocoding::GEOCODING_API_URL.to_owned(),
            musicbrainz: musicbrainz::MB_API_BASE.to_owned(),
            brainzmash: musicbrainz::BRAINZMASH_API_BASE.to_owned(),
            identify_providers: Port::live(),
            contribution_providers: Port::live(),
            ffmpeg: droppedneedle_media::stream::transcode::ffmpeg_on_path(),
            setup_candidates: SetupCandidates::live(),
            setup_mounts: droppedneedle_acquire::imports::mount::read_mounts(),
        }
    }

    /// The addresses of the providers built once for every area.
    pub fn providers(&self) -> droppedneedle_providers::ProviderEndpoints {
        droppedneedle_providers::ProviderEndpoints {
            musicbrainz: self.musicbrainz.clone(),
            brainzmash: self.brainzmash.clone(),
            coverart: self.cover_art_archive.clone(),
            listenbrainz: self.listenbrainz.clone(),
            listenbrainz_labs: self.listenbrainz_labs.clone(),
            lastfm: self.lastfm.clone(),
            audiodb: self.audiodb.clone(),
            acoustid: self.acoustid.clone(),
            discogs: self.discogs.clone(),
            itunes: self.itunes.clone(),
            lrclib: self.lrclib.clone(),
            wikidata: self.wikidata.clone(),
            wikipedia: self.wikipedia.clone(),
            commons: self.commons.clone(),
            ticketmaster: self.ticketmaster.clone(),
            skiddle: self.skiddle.clone(),
            jambase: self.jambase.clone(),
            geocoding: self.geocoding.clone(),
            youtube: self.youtube.clone(),
            youtube_oembed: self.youtube_oembed.clone(),
            github_releases: self.github_releases.clone(),
            github_api: self.github_api.clone(),
            github_codeload: self.github_codeload.clone(),
            spotify_api: self.spotify_api.clone(),
            spotify_accounts: self.spotify_accounts.clone(),
            spotify_links: self.spotify_links.clone(),
            spotify_cover_cdn: self.spotify_cover_cdn.clone(),
            plex_tv: self.plex_tv.clone(),
            pwned_passwords: self.pwned_passwords.clone(),
            soundiiz: self.soundiiz.clone(),
            sonos_control: self.sonos_control.clone(),
            sonos_login: self.sonos_login.clone(),
        }
    }

    /// The provider ports the library uses: the live clients over
    /// `providers` and `mb_source`, or the ports given here.
    pub fn library(
        &self,
        providers: &droppedneedle_providers::Providers,
        mb_source: droppedneedle_providers::musicbrainz::LiveSource,
        clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
    ) -> droppedneedle_library::wiring::Endpoints {
        use droppedneedle_library::wiring::Endpoints;
        let live = Endpoints::live(providers, mb_source, clock);
        Endpoints {
            identify: match self.identify_providers.get() {
                Some(given) => Endpoints::identify_through(given),
                None => live.identify,
            },
            contributions: self
                .contribution_providers
                .get()
                .unwrap_or(live.contributions),
        }
    }
}
