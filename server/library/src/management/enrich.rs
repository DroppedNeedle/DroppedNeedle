//! What Library Management asks the outside world for while it plans an
//! album: ListenBrainz genres, LRCLIB lyrics, and the front
//! cover from the artwork cache. Planning runs on a blocking worker
//! thread, so each call is driven to completion there with a time limit;
//! an answer that does not come in time counts as *deferred*, never as
//! "nothing there", so a partial answer never replaces what a file holds.
//!
//! Deferred vs unasked sources: a plan records every source without an answer
//! in `deferred_sources`. Only a source the plan actually asked (`LiveSources`)
//! and could not reach/read adds a warning (making the file a warning). A
//! source a cache-only plan did not ask (`AlbumExtras::unasked`) adds neither,
//! though the file is still not counted as organized; ReplayGain counts as
//! unasked for a file only while it is also in `replaygain_deferred`.

use std::time::Duration;

use futures_util::future::BoxFuture;

use super::genre::Candidate;
use crate::identify::sqlite::SqliteIdentifyStore;
use crate::identify::stores::RELEASE_FRESH_SECS;
use crate::matching::Release;
use crate::matching::model::{RELATIONS_VERSION, ReleaseExtras};
use droppedneedle_kernel::runtime_config::sections::RelationshipType;

/// Longest one outside call may take while planning.
const CALL_LIMIT: Duration = Duration::from_secs(20);

/// What LRCLIB is asked for one track.
#[derive(Debug, Clone, PartialEq)]
pub struct LyricsQuery {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_seconds: f64,
}

/// Lyrics LRCLIB matched exactly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LyricsFound {
    pub plain: Option<String>,
    /// LRC text, one timed line per line.
    pub synced: Option<String>,
}

/// A front cover image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cover {
    pub bytes: Vec<u8>,
    pub mime: String,
}

/// Whether planning may call outside providers and decode audio, or must stay
/// strictly on local DB rows and local caches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlanEnrichmentMode {
    /// Read only local DB rows and local caches; never make outbound HTTP
    /// requests or CPU audio decodes. Any uncached enabled enrichment is
    /// recorded in `ItemDiff.deferred_sources`.
    LocalCacheOnly,
    /// Fetch uncached enrichments live and run audio analysis as configured.
    #[default]
    LiveFetch,
}

/// An outside source planning reads, by the name a deferred file lists it
/// under (`ItemDiff::deferred_sources`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Musicbrainz,
    Acoustid,
    Listenbrainz,
    Lrclib,
    Cover,
    Replaygain,
}

droppedneedle_kernel::spelled!(Source {
    Musicbrainz => "musicbrainz",
    Acoustid => "acoustid",
    Listenbrainz => "listenbrainz",
    Lrclib => "lrclib",
    Cover => "cover",
    Replaygain => "replaygain",
});

/// The sources one plan may ask live. It reads every other source from
/// local caches only and lists one it finds uncached as deferred.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveSources(u8);

impl LiveSources {
    const ALL_MASK: u8 = 0b0011_1111;
    pub const ALL: Self = Self(Self::ALL_MASK);
    pub const NONE: Self = Self(0);

    pub fn of(sources: impl IntoIterator<Item = Source>) -> Self {
        Self(
            sources
                .into_iter()
                .fold(0, |bits, source| bits | 1 << source as u8),
        )
    }

    pub fn contains(self, source: Source) -> bool {
        self.0 & 1 << source as u8 != 0
    }

    pub fn without(self, source: Source) -> Self {
        Self(self.0 & !(1 << source as u8))
    }

    /// The sources `self` leaves out.
    pub fn others(self) -> Self {
        Self(!self.0 & Self::ALL_MASK)
    }

    /// How a plan reads `source`.
    pub fn mode(self, source: Source) -> PlanEnrichmentMode {
        if self.contains(source) {
            PlanEnrichmentMode::LiveFetch
        } else {
            PlanEnrichmentMode::LocalCacheOnly
        }
    }
}

/// Answer from a cache-only peek (never performs live HTTP).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CachePeek<T> {
    /// Settled answer already present in local cache.
    Hit(T),
    /// Source is switched off or has no key; nothing would be fetched live.
    Off,
    /// Not in local cache; a live fetch would be needed.
    Uncached,
}

/// What a remote genre source answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GenreAnswer {
    Genres(Vec<Candidate>),
    /// Switched off by the admin, or no usable key: nothing was asked.
    Off,
}

/// The outside sources planning reads. `Err` means the source could not
/// answer now; `Ok(None)` (or an empty list) that it has nothing.
pub trait EnrichmentPort: Send + Sync {
    /// `background` asks at background priority (automatic runs).
    fn listenbrainz_genres<'a>(
        &'a self,
        release_group_mbid: &'a str,
        background: bool,
    ) -> BoxFuture<'a, Result<GenreAnswer, String>>;
    /// Cache-only peek for ListenBrainz genres (never dials out).
    fn peek_listenbrainz_genres<'a>(
        &'a self,
        _release_group_mbid: &'a str,
    ) -> BoxFuture<'a, CachePeek<Vec<Candidate>>> {
        Box::pin(async { CachePeek::Uncached })
    }
    /// Cache-only peek for MusicBrainz release-group genres or tags (never dials out).
    fn peek_musicbrainz_release_group_tags<'a>(
        &'a self,
        _release_group_mbid: &'a str,
    ) -> BoxFuture<'a, CachePeek<Vec<Candidate>>> {
        Box::pin(async { CachePeek::Uncached })
    }
    /// Explicit user-initiated MusicBrainz release-group genre lookup, cached
    /// and singleflight-coalesced through the provider cache store.
    fn fetch_musicbrainz_release_group_genres<'a>(
        &'a self,
        _release_group_mbid: &'a str,
    ) -> BoxFuture<'a, Result<Vec<Candidate>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// `background` asks at background priority (automatic runs).
    fn lyrics<'a>(
        &'a self,
        query: &'a LyricsQuery,
        background: bool,
    ) -> BoxFuture<'a, Result<Option<LyricsFound>, String>>;
    /// Cache-only peek for LRCLIB lyrics (never dials out).
    fn peek_lyrics<'a>(
        &'a self,
        _query: &'a LyricsQuery,
    ) -> BoxFuture<'a, CachePeek<Option<LyricsFound>>> {
        Box::pin(async { CachePeek::Uncached })
    }
    /// The cover of `release`, else of its release group. `background`
    /// asks at background priority (automatic runs).
    fn front_cover<'a>(
        &'a self,
        release: &'a Release,
        background: bool,
    ) -> BoxFuture<'a, Result<Option<Cover>, String>>;
    /// Cache-only peek for front cover art (never dials out).
    fn peek_front_cover<'a>(
        &'a self,
        _release: &'a Release,
    ) -> BoxFuture<'a, CachePeek<Option<Cover>>> {
        Box::pin(async { CachePeek::Uncached })
    }
    /// The archive's front cover for exactly this release: never local
    /// art or another edition's. `Ok(None)` when the archive has none.
    /// `background` asks at background priority (automatic runs).
    fn edition_cover<'a>(
        &'a self,
        release_mbid: &'a str,
        background: bool,
    ) -> BoxFuture<'a, Result<Option<Cover>, String>>;
    /// Cache-only peek for edition cover art (never dials out).
    fn peek_edition_cover<'a>(
        &'a self,
        _release_mbid: &'a str,
    ) -> BoxFuture<'a, CachePeek<Option<Cover>>> {
        Box::pin(async { CachePeek::Uncached })
    }
    /// The parts of a release `wants` names, in one MusicBrainz lookup:
    /// its recording and work credits, its credited artists' own names
    /// and aliases. `Err` when MusicBrainz could not answer or no longer
    /// has the release: nothing was fetched, which is never the same as
    /// "there are none". `background` asks at background priority
    /// (automatic runs).
    fn release_extras<'a>(
        &'a self,
        release_mbid: &'a str,
        wants: ExtrasWanted,
        background: bool,
    ) -> BoxFuture<'a, Result<ReleaseExtras, String>>;
    /// Look up to [`MAX_BATCH`](droppedneedle_providers::acoustid::MAX_BATCH)
    /// AcoustID prints in one request. An empty list asks only whether a
    /// key is set: `NoKey`, or an empty answer. `background` asks at
    /// background priority (automatic runs).
    fn acoustid_lookup<'a>(
        &'a self,
        prints: &'a [AcoustIdPrint],
        background: bool,
    ) -> BoxFuture<'a, AcoustIdAnswer>;
}

/// An AcoustID print of a file's audio, with its length.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcoustIdPrint {
    pub print: String,
    pub duration_seconds: u32,
}

/// What AcoustID said about a list of prints.
#[derive(Debug, Clone, PartialEq)]
pub enum AcoustIdAnswer {
    /// No key in Settings.
    NoKey,
    /// AcoustID refused the key in Settings.
    KeyRefused,
    /// No usable answer now, and why: the work waits.
    Unavailable(droppedneedle_providers::acoustid::Unanswered),
    /// The library settings holding the key do not read: the work waits.
    SettingsUnreadable,
    /// The results for each print, in the order asked.
    Answered(Vec<Vec<droppedneedle_providers::acoustid::BatchResult>>),
}

/// Which parts of a release one lookup asks for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExtrasWanted {
    pub relations: bool,
    pub names: bool,
}

/// Whether a plan has a part of the release it asks for (the credits, the
/// artist names).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Credits {
    /// The profile does not need the part, or the edition is a custom
    /// one.
    #[default]
    NotAsked,
    /// The stored document carries it, fetched within the week.
    Ready,
    /// A refetch failed, so the older stored part is used.
    Stale,
    /// It could not be fetched now.
    Unavailable,
}

/// The release parts a plan asks for, and whether each is there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReleaseParts {
    pub credits: Credits,
    pub names: Credits,
}

impl ReleaseParts {
    /// A part the plan needs could not be fetched now.
    pub fn unavailable(&self) -> bool {
        self.credits == Credits::Unavailable || self.names == Credits::Unavailable
    }
}

/// The profile fields filled from MusicBrainz credits, with the
/// Relationships type each needs (`None`: work fields, which ignore those
/// settings).
pub const CREDIT_FIELDS: [(&str, Option<RelationshipType>); 14] = [
    ("composer", Some(RelationshipType::Composer)),
    ("lyricist", Some(RelationshipType::Lyricist)),
    ("conductor", Some(RelationshipType::Conductor)),
    ("performer", Some(RelationshipType::Performer)),
    ("arranger", Some(RelationshipType::Arranger)),
    ("remixer", Some(RelationshipType::Remixer)),
    ("producer", Some(RelationshipType::Producer)),
    ("engineer", Some(RelationshipType::Other)),
    ("mixer", Some(RelationshipType::Other)),
    ("dj_mixer", Some(RelationshipType::Other)),
    ("writer", Some(RelationshipType::Other)),
    ("director", Some(RelationshipType::Other)),
    ("work", None),
    ("musicbrainz_work_id", None),
];

/// The first [`ReleaseRelations`](crate::matching::model::ReleaseRelations)
/// version that carries the "Other roles" credits. Older stored credits
/// never do, so with them those fields keep the file's values.
pub const OTHER_ROLES_RELATIONS_VERSION: u32 = 2;

/// Whether a profile field is one of the "Other roles" credit fields.
pub fn other_role_field(field: &str) -> bool {
    CREDIT_FIELDS
        .iter()
        .any(|(name, kind)| *name == field && *kind == Some(RelationshipType::Other))
}

/// Whether the profile writes "Other roles": the Relationships switch is
/// on and Other is ticked.
pub fn other_roles(
    profile: &droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) -> bool {
    let relationships = &profile.metadata.relationships;
    relationships.enabled && relationships.types.contains(&RelationshipType::Other)
}

/// Whether the profile asks for a credit field: `None` when the name is
/// not one, `Some(false)` when its Relationships type or switch is off.
pub fn credit_asked(
    profile: &droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
    field: &str,
) -> Option<bool> {
    let (_, kind) = CREDIT_FIELDS.iter().find(|(name, _)| *name == field)?;
    let relationships = &profile.metadata.relationships;
    Some(kind.is_none_or(|kind| relationships.enabled && relationships.types.contains(&kind)))
}

/// Whether planning with this profile needs the credits: a credit field
/// it asks for is managed and not preserved.
pub fn credits_wanted(
    profile: &droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) -> bool {
    use droppedneedle_kernel::runtime_config::sections::FieldMode;
    let metadata = &profile.metadata;
    metadata.enabled
        && metadata.fields.iter().any(|field| {
            !matches!(field.mode, FieldMode::Disabled | FieldMode::Preserve)
                && credit_asked(profile, &field.field) == Some(true)
                && !metadata.preserve_fields.contains(&field.field)
        })
}

/// The tag fields whose values are artist names from the release's and
/// the track's credits.
pub const ARTIST_FIELDS: [&str; 6] = [
    "artist",
    "artists",
    "artist_sort",
    "album_artist",
    "album_artists",
    "album_artist_sort",
];

/// Whether planning with this profile needs the credited artists' own
/// MusicBrainz names: it writes MusicBrainz or translated names into an
/// artist field it manages and does not preserve.
pub fn names_wanted(
    profile: &droppedneedle_kernel::runtime_config::sections::LibraryManagementProfile,
) -> bool {
    use droppedneedle_kernel::runtime_config::sections::{ArtistStandardization, FieldMode};
    let metadata = &profile.metadata;
    let credits = &metadata.artist_credits;
    metadata.enabled
        && (credits.standardization == ArtistStandardization::Canonical || credits.translate_names)
        && metadata.fields.iter().any(|field| {
            !matches!(field.mode, FieldMode::Disabled | FieldMode::Preserve)
                && ARTIST_FIELDS.contains(&field.field.as_str())
                && !metadata.preserve_fields.contains(&field.field)
        })
}

/// Whether the profile's naming scripts read the artists' MusicBrainz
/// disambiguation, which a release stored before its credits kept it
/// gets from the artist names lookup.
pub fn script_names_wanted(pinned: &super::models::PinnedProfile) -> bool {
    naming_scripts_read(
        pinned,
        &["albumartist_disambiguation", "artist_disambiguation"],
    )
}

/// Whether the profile's naming scripts or conditional path rules read any of `names`.
pub fn naming_scripts_read(pinned: &super::models::PinnedProfile, names: &[&str]) -> bool {
    let segment_reads = |segment: super::script::Segment| match segment {
        super::script::Segment::Literal(_) => false,
        super::script::Segment::Variable { name, .. } => names.contains(&name.as_str()),
        super::script::Segment::Expression(expr) => expr
            .variables()
            .iter()
            .any(|(name, _, _)| names.contains(name)),
    };
    let scripts_read = std::iter::once(&pinned.naming_script)
        .chain(pinned.multi_disc_naming_script.as_ref())
        .filter_map(|script| super::script::compile_naming(&script.source).ok())
        .flatten()
        .any(segment_reads);
    if scripts_read {
        return true;
    }
    pinned.profile.organization.path_rules.iter().any(|rule| {
        super::script::compile_expression(&rule.condition, 1, 1)
            .ok()
            .is_some_and(|expr| {
                expr.variables()
                    .iter()
                    .any(|(name, _, _)| names.contains(name))
            })
            || super::script::compile_naming(&rule.template)
                .ok()
                .is_some_and(|segments| segments.into_iter().any(segment_reads))
            || rule
                .multi_disc_template
                .as_deref()
                .filter(|source| !source.trim().is_empty())
                .and_then(|source| super::script::compile_naming(source).ok())
                .is_some_and(|segments| segments.into_iter().any(segment_reads))
    })
}

/// Make sure the stored document for `release` carries the parts the
/// profile needs (credits, artist names), fresh: when one is missing,
/// older than [`RELEASE_FRESH_SECS`] or parsed under an older version,
/// every wanted part is fetched in one lookup, grafted onto the stored
/// document and put on `release`. Never inside a transaction. A stored
/// part is kept and used when its refetch fails.
///
/// Under [`PlanEnrichmentMode::LocalCacheOnly`], never calls MusicBrainz or
/// writes back to the store; reads only already-stored parts on `release`.
pub fn ensure_release_extras(
    port: &dyn EnrichmentPort,
    store: &SqliteIdentifyStore,
    pinned: &super::models::PinnedProfile,
    release: &mut Release,
    background: bool,
    mode: PlanEnrichmentMode,
    persist_side_effects: bool,
) -> ReleaseParts {
    if super::custom::is_synthetic(release) {
        return ReleaseParts::default();
    }
    let profile = &pinned.profile;
    let wants = ExtrasWanted {
        relations: credits_wanted(profile),
        names: names_wanted(profile) || script_names_wanted(pinned),
    };
    let now_ms = store.clock().now_ms();
    let fresh_ms = (RELEASE_FRESH_SECS * 1000) as i64;
    let relations_fresh = release
        .recording_relations
        .as_ref()
        .is_some_and(|relations| {
            now_ms - relations.fetched_at_ms < fresh_ms && relations.version >= RELATIONS_VERSION
        });
    let names_fresh = release
        .artist_names
        .as_ref()
        .is_some_and(|names| now_ms - names.fetched_at_ms < fresh_ms);
    let state = |wanted: bool, ready: bool| match (wanted, ready) {
        (false, _) => Credits::NotAsked,
        (true, true) => Credits::Ready,
        (true, false) => Credits::Unavailable,
    };
    if (!wants.relations || relations_fresh) && (!wants.names || names_fresh) {
        return ReleaseParts {
            credits: state(wants.relations, true),
            names: state(wants.names, true),
        };
    }
    if mode == PlanEnrichmentMode::LocalCacheOnly {
        let local_part = |wanted: bool, fresh: bool, stored: bool| match (wanted, fresh, stored) {
            (false, _, _) => Credits::NotAsked,
            (true, true, _) => Credits::Ready,
            (true, false, true) => Credits::Stale,
            (true, false, false) => Credits::Unavailable,
        };
        return ReleaseParts {
            credits: local_part(
                wants.relations,
                relations_fresh,
                release.recording_relations.is_some(),
            ),
            names: local_part(wants.names, names_fresh, release.artist_names.is_some()),
        };
    }
    let fetched = wait(port.release_extras(&release.id, wants, background));
    let mut fetched = fetched.unwrap_or_default();
    if !wants.relations {
        fetched.relations = None;
    }
    if !wants.names {
        fetched.names = None;
    }
    if let Some(relations) = fetched.relations.as_mut() {
        relations.fetched_at_ms = now_ms;
    }
    if let Some(names) = fetched.names.as_mut() {
        names.fetched_at_ms = now_ms;
    }
    let got_relations = fetched.relations.is_some();
    let got_names = fetched.names.is_some();
    if got_relations || got_names {
        if persist_side_effects {
            // A stored document that cannot be updated still gets the fetched
            // parts for this run; the next run fetches them again.
            match store.graft_extras(&release.id, &fetched) {
                Ok(Some(grafted)) => *release = grafted,
                Ok(None) => release.graft_extras(&fetched),
                Err(error) => {
                    tracing::warn!(%error, release = release.id, "fetched parts not kept on file");
                    release.graft_extras(&fetched);
                }
            }
        } else {
            release.graft_extras(&fetched);
        }
    }
    let outcome = |wanted: bool, got: bool, fresh: bool, stored: bool, part: &str| match (
        wanted,
        got || fresh,
        stored,
    ) {
        (false, _, _) => Credits::NotAsked,
        (true, true, _) => Credits::Ready,
        (true, false, true) => {
            tracing::info!(
                release = release.id,
                part,
                "could not be refreshed; the stored one is used"
            );
            Credits::Stale
        }
        (true, false, false) => Credits::Unavailable,
    };
    ReleaseParts {
        credits: outcome(
            wants.relations,
            got_relations,
            relations_fresh,
            release.recording_relations.is_some(),
            "credits",
        ),
        names: outcome(
            wants.names,
            got_names,
            names_fresh,
            release.artist_names.is_some(),
            "artist names",
        ),
    }
}

/// Drive one call to completion from the blocking planning thread. `None`
/// when there is no runtime, the call fails, or it runs out of time.
pub fn wait<T>(call: BoxFuture<'_, Result<T, String>>) -> Option<T> {
    let handle = tokio::runtime::Handle::try_current().ok()?;
    // Planning runs on a blocking thread, outside any async context.
    let outcome =
        match droppedneedle_kernel::db::block_on(&handle, "management_enrichment", async {
            tokio::time::timeout(CALL_LIMIT, call).await
        }) {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::error!(%error, "library management enrichment not asked");
                return None;
            }
        };
    match outcome {
        Ok(Ok(value)) => Some(value),
        Ok(Err(error)) => {
            tracing::info!(%error, "library management enrichment deferred");
            None
        }
        Err(_) => {
            tracing::info!("library management enrichment timed out");
            None
        }
    }
}

/// What planning gathered for one album before its files are planned.
#[derive(Debug, Clone, Default)]
pub struct AlbumExtras {
    pub genres: super::genre::RemoteGenres,
    /// Per library track.
    pub files: std::collections::HashMap<String, FileExtras>,
    /// Why ReplayGain was not measured for the album, when it was wanted.
    pub replaygain_note: Option<String>,
    /// Tracks whose ReplayGain analysis ran out of time or was stopped, so
    /// automatic management retries them.
    pub replaygain_deferred: std::collections::HashSet<String>,
    /// Per-track ReplayGain failure notes (e.g. one undecodable file).
    pub replaygain_track_notes: std::collections::HashMap<String, String>,
    /// The album's front cover, when the profile writes art and one was
    /// found.
    pub cover: Option<Cover>,
    /// The cover could not be fetched now.
    pub cover_deferred: bool,
    /// `cover` is the archive's front for the album's accepted exact
    /// release, asked for because the profile uses it: only then may it
    /// replace a cover file already beside the album.
    pub edition_cover: bool,
    /// `cover` was read from the album's own scanned folder cover file
    /// (for an unmatched `local:` album): embedded into tracks, never written
    /// back as a duplicate external `cover.*`.
    pub local_cover: bool,
    /// The library track whose plan carries the album's cover file.
    pub cover_owner: Option<String>,
    /// Whether the recording and work credits are on the release.
    pub credits: Credits,
    /// Whether the credited artists' own names are on the release.
    pub names: Credits,
    /// An automatic run: a file whose credits are missing is blocked
    /// rather than planned with a warning.
    pub automatic: bool,
    /// Why AcoustID values were left out, by the library track whose
    /// plan says so (one of each per album).
    pub acoustid_notes: Vec<(String, String)>,
    /// Library tracks whose AcoustID id could not be looked up now. An
    /// automatic run does not write them.
    pub acoustid_waiting: Vec<String>,
    /// Library tracks whose AcoustID lookup/fingerprinting was deferred in
    /// local-only preview mode (recorded in `deferred_sources` without blocking).
    pub acoustid_deferred: std::collections::HashSet<String>,
    /// The sources this plan did not ask, only read from local caches. One
    /// it finds uncached is deferred, not unanswered: it is listed in
    /// `deferred_sources` without a warning that it could not be reached.
    pub unasked: LiveSources,
}

/// What planning gathered for one file.
#[derive(Debug, Clone, Default)]
pub struct FileExtras {
    pub replaygain: Option<ReplayGainValues>,
    /// The AcoustID print of the file's audio, when the profile writes it.
    pub acoustid_print: Option<String>,
    /// The AcoustID id of the file's audio, when the profile writes it and
    /// AcoustID links it to the file's recording.
    pub acoustid_id: Option<String>,
}

/// Measured ReplayGain tag values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayGainValues {
    pub track_gain: String,
    pub track_peak: String,
    /// Present when the album was measured as a whole.
    pub album_gain: Option<String>,
    pub album_peak: Option<String>,
}

/// Ask the outside sources the profile needs for one album. Credits and
/// artist names the profile writes are fetched onto `release` (and its stored document)
/// first; `automatic` runs ask at background priority. `exact_edition`
/// says the album's match is an accepted exact release nobody marked as
/// looking wrong: only then is the archive asked for that edition's cover.
/// `cover_on_disk` says an external-only profile already has a folder cover,
/// so the archive is not asked.
///
/// A source `live` leaves out is read from local caches only and marked
/// deferred when uncached, without a network call.
#[allow(clippy::too_many_arguments)]
pub fn gather(
    port: &dyn EnrichmentPort,
    store: &SqliteIdentifyStore,
    pinned: &super::models::PinnedProfile,
    release: &mut Release,
    automatic: bool,
    exact_edition: bool,
    cover_on_disk: bool,
    live: LiveSources,
    persist_side_effects: bool,
) -> AlbumExtras {
    use droppedneedle_kernel::runtime_config::sections::GenreSource;
    let profile = &pinned.profile;
    let parts = ensure_release_extras(
        port,
        store,
        pinned,
        release,
        automatic,
        live.mode(Source::Musicbrainz),
        persist_side_effects,
    );
    let mut extras = AlbumExtras {
        credits: parts.credits,
        names: parts.names,
        automatic,
        unasked: live.others(),
        ..AlbumExtras::default()
    };
    let release = &*release;
    let artwork = &profile.artwork;
    if !cover_on_disk
        && !super::custom::is_local(release)
        && (artwork.embedded_enabled || artwork.external_enabled)
    {
        let release_id = if super::custom::is_synthetic(release) {
            ""
        } else {
            release.id.as_str()
        };
        let wants_edition =
            super::planner::uses_edition_cover(profile) && exact_edition && !release_id.is_empty();
        match live.mode(Source::Cover) {
            PlanEnrichmentMode::LiveFetch => {
                // The edition's own cover when the profile uses it.
                let edition = if wants_edition {
                    wait(port.edition_cover(release_id, automatic))
                } else {
                    Some(None)
                };
                match edition {
                    // The archive could not answer: nothing changes.
                    None => extras.cover_deferred = true,
                    Some(Some(cover)) => {
                        extras.cover = Some(cover);
                        extras.edition_cover = true;
                    }
                    // Not asked, or the archive has none: the cover the pages show.
                    Some(None) => match wait(port.front_cover(release, automatic)) {
                        Some(cover) => extras.cover = cover,
                        None => extras.cover_deferred = true,
                    },
                }
            }
            PlanEnrichmentMode::LocalCacheOnly => {
                let edition = if wants_edition {
                    wait_peek(port.peek_edition_cover(release_id))
                } else {
                    CachePeek::Hit(None)
                };
                match edition {
                    CachePeek::Uncached => extras.cover_deferred = true,
                    CachePeek::Hit(Some(cover)) => {
                        extras.cover = Some(cover);
                        extras.edition_cover = true;
                    }
                    CachePeek::Hit(None) | CachePeek::Off => {
                        match wait_peek(port.peek_front_cover(release)) {
                            CachePeek::Hit(cover) => extras.cover = cover,
                            CachePeek::Off => {}
                            CachePeek::Uncached => extras.cover_deferred = true,
                        }
                    }
                }
            }
        }
    }
    if profile.genres.enabled
        && profile.genres.sources.contains(&GenreSource::Listenbrainz)
        && !release.release_group_id.is_empty()
        && !super::custom::is_local(release)
        && !super::profile::genre_kept(profile)
    {
        extras.genres.listenbrainz = match live.mode(Source::Listenbrainz) {
            PlanEnrichmentMode::LiveFetch => source_genres(wait(
                port.listenbrainz_genres(&release.release_group_id, automatic),
            )),
            PlanEnrichmentMode::LocalCacheOnly => {
                match wait_peek(port.peek_listenbrainz_genres(&release.release_group_id)) {
                    CachePeek::Hit(genres) => super::genre::SourceGenres::Answered(genres),
                    CachePeek::Off => super::genre::SourceGenres::Off,
                    CachePeek::Uncached => super::genre::SourceGenres::Unanswered,
                }
            }
        };
    }
    extras
}

/// Drive a cache-only peek future to completion from the blocking planning
/// thread. Never dials out; falls back to `CachePeek::Uncached` when no
/// tokio runtime is present.
fn wait_peek<T>(call: BoxFuture<'_, CachePeek<T>>) -> CachePeek<T> {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return CachePeek::Uncached;
    };
    match droppedneedle_kernel::db::block_on(&handle, "management_enrichment_peek", async {
        tokio::time::timeout(CALL_LIMIT, call).await
    }) {
        Ok(Ok(value)) => value,
        _ => CachePeek::Uncached,
    }
}

/// A genre source's answer as the projection reads it.
fn source_genres(answer: Option<GenreAnswer>) -> super::genre::SourceGenres {
    use super::genre::SourceGenres;
    match answer {
        Some(GenreAnswer::Genres(genres)) => SourceGenres::Answered(genres),
        Some(GenreAnswer::Off) => SourceGenres::Off,
        None => SourceGenres::Unanswered,
    }
}

/// The warning a file carries when LRCLIB was asked and did not answer.
pub const LRCLIB_UNANSWERED: &str = "LRCLIB could not be reached, so no lyrics were looked up.";

/// The warning a file carries when the cover was asked for and did not
/// come.
pub const COVER_UNANSWERED: &str =
    "The cover could not be fetched right now, so the embedded art is left as it is.";

const GENRES_UNANSWERED_KEPT: &str = "genres could not be read, so the file keeps its genres.";
const GENRES_UNANSWERED_OTHER: &str =
    "genres could not be read; the genres come from the other sources.";

/// The warning a file carries when a genre source was asked and did not
/// answer. `kept`: the file keeps the genres it has.
pub fn genres_unanswered(source: &str, kept: bool) -> String {
    let tail = if kept {
        GENRES_UNANSWERED_KEPT
    } else {
        GENRES_UNANSWERED_OTHER
    };
    format!("{source} {tail}")
}

/// How the warning for a ReplayGain value that was not written begins when
/// a reason is known.
const REPLAYGAIN_NOT_WRITTEN: &str = "ReplayGain was not written: ";
const REPLAYGAIN_UNMEASURED: &str =
    "ReplayGain could not be measured for this file, so it was not written.";

/// The warning a file carries when ReplayGain was asked for and could not
/// be measured (`note` says why, when it is known).
pub fn replaygain_unmeasured(note: Option<&str>) -> String {
    match note {
        Some(note) => format!("{REPLAYGAIN_NOT_WRITTEN}{note}"),
        None => REPLAYGAIN_UNMEASURED.to_owned(),
    }
}

/// Whether `warning` says a source that was asked did not answer. An
/// apply that looks such a source up again lets a file carry it
/// (`fill_in.rs`).
pub fn is_unanswered_warning(warning: &str) -> bool {
    warning == LRCLIB_UNANSWERED
        || warning == COVER_UNANSWERED
        || warning == REPLAYGAIN_UNMEASURED
        || warning.starts_with(REPLAYGAIN_NOT_WRITTEN)
        || warning
            .strip_prefix("ListenBrainz ")
            .or_else(|| warning.strip_prefix("Last.fm "))
            .is_some_and(|rest| rest == GENRES_UNANSWERED_KEPT || rest == GENRES_UNANSWERED_OTHER)
}

/// What LRCLIB said about one file's lyrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LyricsAnswer {
    /// The profile does not manage lyrics, or local files already satisfy the rule.
    Off,
    /// LRCLIB could not be asked now.
    Deferred,
    /// No exact match.
    Missing,
    Found(LyricsFound),
}

/// Ask LRCLIB for one track's lyrics by its exact signature (the
/// accuracy gate: title, artist, album and a length within two seconds),
/// at background priority for an automatic run. Under
/// [`PlanEnrichmentMode::LocalCacheOnly`], checks only the local lyrics cache.
pub fn lyrics(
    port: &dyn EnrichmentPort,
    settings: &droppedneedle_kernel::runtime_config::sections::LyricsManagementSettings,
    release: &crate::matching::Release,
    track: &crate::matching::ReleaseTrack,
    automatic: bool,
    mode: PlanEnrichmentMode,
) -> LyricsAnswer {
    if !settings.enabled || (!settings.write_plain && !settings.write_synced) {
        return LyricsAnswer::Off;
    }
    let artist = if track.artists.is_empty() {
        release.artist_text()
    } else {
        crate::matching::model::credit_text(&track.artists)
    };
    let Some(length) = track.length_ms else {
        return LyricsAnswer::Missing;
    };
    let query = LyricsQuery {
        title: track.title.clone(),
        artist,
        album: release.title.clone(),
        duration_seconds: length as f64 / 1000.0,
    };
    match mode {
        PlanEnrichmentMode::LiveFetch => match wait(port.lyrics(&query, automatic)) {
            Some(Some(found)) => LyricsAnswer::Found(found),
            Some(None) => LyricsAnswer::Missing,
            None => LyricsAnswer::Deferred,
        },
        PlanEnrichmentMode::LocalCacheOnly => match wait_peek(port.peek_lyrics(&query)) {
            CachePeek::Hit(Some(found)) => LyricsAnswer::Found(found),
            CachePeek::Hit(None) | CachePeek::Off => LyricsAnswer::Missing,
            CachePeek::Uncached => LyricsAnswer::Deferred,
        },
    }
}

/// A cover ready to write: bytes, MIME type and size in pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedCover {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub width: u32,
    pub height: u32,
}

/// Fit a cover inside `max` pixels (0 keeps its size) and encode it as
/// `format` asks (`Original` keeps its encoding when no resize is
/// needed). `None` for bytes that are not a JPEG, PNG or WebP image, or
/// over 40 megapixels (a decompression-bomb guard).
pub fn render_cover(
    bytes: &[u8],
    max: i64,
    format: droppedneedle_kernel::runtime_config::sections::ArtworkOutputFormat,
) -> Option<RenderedCover> {
    use droppedneedle_kernel::runtime_config::sections::ArtworkOutputFormat;
    use image::{ImageFormat, ImageReader, imageops::FilterType};
    use std::io::Cursor;

    let source = image::guess_format(bytes).ok()?;
    if !matches!(
        source,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
    ) {
        return None;
    }
    let (width, height) = ImageReader::with_format(Cursor::new(bytes), source)
        .into_dimensions()
        .ok()?;
    if u64::from(width) * u64::from(height) > 40_000_000 {
        return None;
    }
    let target = match format {
        ArtworkOutputFormat::Original => source,
        ArtworkOutputFormat::Jpeg => ImageFormat::Jpeg,
        ArtworkOutputFormat::Png => ImageFormat::Png,
        ArtworkOutputFormat::Webp => ImageFormat::WebP,
    };
    let limit = u32::try_from(max).unwrap_or(0);
    let shrink = limit > 0 && width.max(height) > limit;
    let mime = |format: ImageFormat| match format {
        ImageFormat::Png => "image/png",
        ImageFormat::WebP => "image/webp",
        _ => "image/jpeg",
    };
    if !shrink && target == source {
        return Some(RenderedCover {
            bytes: bytes.to_vec(),
            mime: mime(source).to_owned(),
            width,
            height,
        });
    }
    const MAX_DECODE_ALLOC_BYTES: u64 = 160 * 1024 * 1024;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), source);
    reader.limits(limits);
    let mut picture = reader.decode().ok()?;
    if shrink {
        picture = picture.resize(limit, limit, FilterType::Lanczos3);
    }
    let mut out = Vec::new();
    match target {
        ImageFormat::Jpeg => {
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
            if let Some(rgb) = picture.as_rgb8() {
                rgb.write_with_encoder(encoder).ok()?;
            } else {
                picture.to_rgb8().write_with_encoder(encoder).ok()?;
            }
        }
        other => picture
            .to_rgba8()
            .write_to(&mut Cursor::new(&mut out), other)
            .ok()?,
    }
    Some(RenderedCover {
        width: picture.width(),
        height: picture.height(),
        bytes: out,
        mime: mime(target).to_owned(),
    })
}

/// Normalize LRC text: Unix line ends, no blank edges, one final newline.
pub fn normalize_lrc(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let body = lines.join("\n");
    format!("{}\n", body.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Apply tells an unanswered source from any other change by the
    /// warning's text, so every text the planner can word it with has to
    /// be recognised.
    #[test]
    fn every_unanswered_warning_is_recognised() {
        assert!(is_unanswered_warning(&replaygain_unmeasured(None)));
        assert!(is_unanswered_warning(&replaygain_unmeasured(Some(
            "The album has more than 1000 files, too many to measure."
        ))));
        assert!(is_unanswered_warning(&genres_unanswered("Last.fm", true)));
        assert!(is_unanswered_warning(LRCLIB_UNANSWERED));
        assert!(is_unanswered_warning(COVER_UNANSWERED));
        assert!(!is_unanswered_warning("Something else changed."));
    }
}
