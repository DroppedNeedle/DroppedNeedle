//! Per-user section visibility prefs (`/me/section-prefs`).
//!
//! The home and discover entries come from the catalog's section list,
//! with Home's page cards and the sidebar's entries listed here. Only per-user disabled sets
//! persist, in
//! `app_section_prefs`. Reads overlay the disabled set on the catalog and
//! compute `available` from service requirements plus per-user link state
//! (ListenBrainz row, Last.fm session behind the master switch; the
//! native library is always present). Writes replace one page's disabled
//! set per call and reject unknown keys, so a stale client learns its
//! catalog drifted instead of silently dropping toggles.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rusqlite::OptionalExtension as _;

use super::models::{SectionPage, SectionPrefItem, SectionPrefsResponse, SectionPrefsUpdate};
use super::sql;
use droppedneedle_catalog::discover::sections::{self, Page};
use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::db::time::Millis;
use droppedneedle_kernel::db::{Db, DbError, Lane};
use droppedneedle_kernel::jobs::queue::JobError;
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;

/// One entry of the section settings.
pub struct CatalogEntry {
    /// Section key.
    pub key: String,
    /// Display title.
    pub title: &'static str,
    /// Description.
    pub description: &'static str,
    /// Layout zone.
    pub zone: &'static str,
    /// Service requirement (`listenbrainz`, `lastfm`, `library` or
    /// `sound_analysis`).
    pub requires: Option<&'static str>,
}

/// The sidebar's service entries: key, title and description.
const SIDEBAR: &[(&str, &str, &str)] = &[
    ("youtube", "YouTube", "The YouTube entry in the sidebar."),
    ("jellyfin", "Jellyfin", "The Jellyfin entry in the sidebar."),
    (
        "navidrome",
        "Navidrome",
        "The Navidrome entry in the sidebar.",
    ),
    ("plex", "Plex", "The Plex entry in the sidebar."),
    (
        "localfiles",
        "Local Files",
        "The Local Files entry in the sidebar.",
    ),
];

/// Cards in Home's page shell, outside the catalog's generated shelves.
const HOME_CARDS: &[(&str, &str, &str)] = &[
    (
        "your_music_card",
        "Your Music",
        "Library totals and a shortcut to your music.",
    ),
    (
        "import_card",
        "Import music",
        "The upload area and import history shortcut.",
    ),
    (
        "now_playing_card",
        "Now Playing",
        "The current playback card on Home.",
    ),
    (
        "discover_preview_card",
        "Discover preview",
        "A preview of your weekly picks.",
    ),
    (
        "year_in_review_card",
        "Year in Review",
        "The seasonal link to your listening recap.",
    ),
    (
        "setup_cards",
        "Setup and connection tips",
        "Cards that help you set up the library and integrations.",
    ),
];

/// The entries of one page, in page order.
pub fn catalog(page: SectionPage) -> Vec<CatalogEntry> {
    let sections_of = |page: Page| -> Vec<CatalogEntry> {
        sections::of(page)
            .map(|def| CatalogEntry {
                key: def.key.name(),
                title: def.title,
                description: def.description,
                zone: def.zone.label(),
                requires: def.requires.map(sections::Requires::as_str),
            })
            .collect()
    };
    match page {
        SectionPage::Home => {
            let mut entries = sections_of(Page::Home);
            entries.extend(
                HOME_CARDS
                    .iter()
                    .map(|(key, title, description)| CatalogEntry {
                        key: (*key).to_owned(),
                        title,
                        description,
                        zone: "Home cards",
                        requires: None,
                    }),
            );
            entries
        }
        SectionPage::Discover => sections_of(Page::Discover),
        SectionPage::Sidebar => SIDEBAR
            .iter()
            .map(|(key, title, description)| CatalogEntry {
                key: (*key).to_owned(),
                title,
                description,
                zone: "Services",
                requires: None,
            })
            .collect(),
    }
}

/// Known keys for one page.
pub fn valid_keys(page: SectionPage) -> HashSet<String> {
    catalog(page).into_iter().map(|entry| entry.key).collect()
}

/// Per-user section prefs over `app_section_prefs`, and the link state
/// behind section availability: ListenBrainz rows from `user_connections`.
pub struct SectionPrefs {
    db: Db,
    clock: Arc<dyn Clock>,
    app_lists: QueueAppLists,
}

/// Queues a person's Discover app playlists' refresh inside the caller's
/// write: production's is Discover's [`Due::queue_now`] for
/// [`app_lists::KIND`]. A function rather than the `Due` itself, so the
/// settings rigs need no Discover of their own.
///
/// [`Due::queue_now`]: droppedneedle_catalog::discover::due::Due::queue_now
/// [`app_lists::KIND`]: droppedneedle_catalog::discover::engine::app_lists::KIND
pub type QueueAppLists =
    Arc<dyn Fn(&rusqlite::Transaction, &str) -> Result<(), JobError> + Send + Sync>;

/// Production's [`QueueAppLists`]: through `due`.
pub fn queue_through(due: Arc<droppedneedle_catalog::discover::due::Due>) -> QueueAppLists {
    Arc::new(move |tx, user_id| {
        due.queue_now(
            tx,
            droppedneedle_catalog::discover::engine::app_lists::KIND,
            user_id,
        )
    })
}

impl SectionPrefs {
    /// The prefs over the database; `clock` stamps each change, and a save
    /// queues the person's Discover app playlists' refresh through
    /// `app_lists`, which follows their sections.
    pub fn new(db: Db, clock: Arc<dyn Clock>, app_lists: QueueAppLists) -> Self {
        Self {
            db,
            clock,
            app_lists,
        }
    }

    /// The disabled keys for one user page.
    async fn disabled(&self, user_id: &str, page: SectionPage) -> Result<HashSet<String>, DbError> {
        let (user_id, page) = (user_id.to_owned(), page.as_str().to_owned());
        self.db
            .read("settings.section_prefs.read", move |conn| {
                conn.prepare_cached(sql::DISABLED_SECTIONS.text())?
                    .query_map([user_id, page], |row| row.get(0))?
                    .collect::<rusqlite::Result<HashSet<String>>>()
                    .map_err(DbError::from)
            })
            .await
    }

    /// Replace one user page's disabled set, and queue their app playlists'
    /// refresh in the same write.
    async fn set_disabled(
        &self,
        user_id: &str,
        page: SectionPage,
        disabled: &HashSet<String>,
    ) -> Result<(), JobError> {
        let (user_id, page) = (user_id.to_owned(), page.as_str().to_owned());
        let mut disabled: Vec<String> = disabled.iter().cloned().collect();
        disabled.sort();
        let now = Millis(self.clock.now_ms());
        let app_lists = Arc::clone(&self.app_lists);
        self.db
            .write(
                Lane::Foreground,
                "settings.section_prefs.replace",
                move |tx| {
                    tx.execute(
                        sql::CLEAR_SECTION_PREFS.text(),
                        rusqlite::params![user_id, page],
                    )?;
                    for key in &disabled {
                        tx.execute(
                            sql::DISABLE_SECTION.text(),
                            rusqlite::params![user_id, page, key, now],
                        )?;
                    }
                    app_lists(tx, &user_id)?;
                    Ok(())
                },
            )
            .await
    }

    /// Whether the user linked ListenBrainz (an enabled row exists). A
    /// read that fails counts as not linked and is logged.
    async fn is_listenbrainz_linked(&self, user_id: &str) -> bool {
        let user_id = user_id.to_owned();
        let linked = self
            .db
            .read("settings.section_prefs.listenbrainz", move |conn| {
                conn.prepare_cached(sql::LISTENBRAINZ_LINKED.text())?
                    .query_row([user_id], |_| Ok(()))
                    .optional()
                    .map_err(DbError::from)
            })
            .await;
        match linked {
            Ok(found) => found.is_some(),
            Err(error) => {
                tracing::warn!(%error, "ListenBrainz link read failed; its sections show as unavailable");
                false
            }
        }
    }
}

/// The admin switches that gate a service's sections.
#[derive(Debug, Clone, Copy)]
pub struct Masters {
    /// ListenBrainz reads are switched on.
    pub listenbrainz: bool,
    /// Sound analysis is switched on.
    pub sound_analysis: bool,
}

/// Build one page: catalog entries overlaid with the disabled set,
/// `available` from requirements plus link state. The ListenBrainz reads
/// switch gates `listenbrainz` sections and the sound analysis switch
/// `sound_analysis` ones; the library is always present.
pub async fn page(
    prefs: &SectionPrefs,
    user_id: &str,
    page: SectionPage,
    masters: Masters,
) -> Result<Vec<SectionPrefItem>, SettingsError> {
    let disabled = prefs
        .disabled(user_id, page)
        .await
        .map_err(|cause| store_failure("section prefs read", cause))?;
    let listenbrainz = masters.listenbrainz && prefs.is_listenbrainz_linked(user_id).await;
    let availability: HashMap<&str, bool> = HashMap::from([
        ("listenbrainz", listenbrainz),
        ("library", true),
        ("sound_analysis", masters.sound_analysis),
    ]);
    let switched_on: HashMap<&str, bool> = HashMap::from([
        ("listenbrainz", masters.listenbrainz),
        ("sound_analysis", masters.sound_analysis),
    ]);
    Ok(catalog(page)
        .into_iter()
        .map(|entry| SectionPrefItem {
            enabled: !disabled.contains(&entry.key),
            key: entry.key,
            title: entry.title.to_owned(),
            description: entry.description.to_owned(),
            zone: entry.zone.to_owned(),
            available: entry
                .requires
                .and_then(|requirement| availability.get(requirement).copied())
                .unwrap_or(true),
            turned_off: entry
                .requires
                .and_then(|requirement| switched_on.get(requirement))
                .is_some_and(|on| !on),
            requires: entry.requires.map(str::to_owned),
        })
        .collect())
}

/// Build the full GET view (all three pages).
pub async fn full_response(
    prefs: &SectionPrefs,
    user_id: &str,
    masters: Masters,
) -> Result<SectionPrefsResponse, SettingsError> {
    let mut pages = BTreeMap::new();
    for page_key in SectionPage::ALL {
        pages.insert(
            page_key.as_str().to_owned(),
            page(prefs, user_id, page_key, masters).await?,
        );
    }
    Ok(SectionPrefsResponse { pages })
}

/// Replace one page's disabled set from a PUT body. Every key must belong
/// to that page's catalog; unknown keys are a 400 naming the offenders, so
/// a stale client learns its catalog drifted instead of silently dropping
/// toggles. Returns the rebuilt page.
pub async fn save_page(
    prefs: &SectionPrefs,
    user_id: &str,
    update: &SectionPrefsUpdate,
    masters: Masters,
) -> Result<Vec<SectionPrefItem>, SettingsError> {
    let known = valid_keys(update.page);
    let mut unknown: Vec<&str> = update
        .sections
        .iter()
        .map(|section| section.key.as_str())
        .filter(|key| !known.contains(*key))
        .collect();
    unknown.sort_unstable();
    unknown.dedup();
    if !unknown.is_empty() {
        return Err(SettingsError::InvalidInput {
            message: format!("Unknown section keys: {}.", unknown.join(", ")),
        });
    }
    let disabled: HashSet<String> = update
        .sections
        .iter()
        .filter(|section| !section.enabled)
        .map(|section| section.key.clone())
        .collect();
    prefs
        .set_disabled(user_id, update.page, &disabled)
        .await
        .map_err(|error| match error {
            JobError::Db(cause) => store_failure("section prefs write", cause),
            other => SettingsError::internal(&format_args!("section prefs write: {other}")),
        })?;
    page(prefs, user_id, update.page, masters).await
}

/// A busy database answers `SERVER_BUSY`; anything else is a 500.
fn store_failure(operation: &str, cause: DbError) -> SettingsError {
    match cause {
        DbError::Busy { .. } => SettingsError::Busy {
            cause: format!("{operation}: database busy"),
        },
        other => SettingsError::internal(&format_args!("{operation}: {other}")),
    }
}
