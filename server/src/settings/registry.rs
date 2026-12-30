//! The section registry: every settings section served as itself by a
//! get/put pair, listed once. A row names the section, its path, who may
//! read it and who may save it, and each operation's document text; the
//! routes and their document entries come from the row. Save effects are
//! declared on the section, and the stored keys come from the kernel's
//! section list. Sections with their own wire shapes or checks keep
//! hand-written routes in [`handlers`](super::handlers).
//!
//! A plain section crosses the wire as itself, a secret section as
//! [`Masked`], so a decrypted value cannot be returned and a masked secret
//! sent back keeps the stored one.

use axum::{Json, extract::State};

use super::models::VerifyConnectionResponse;
use super::wiring::SettingsSetup;
use droppedneedle_acquire::import_folder::site::Unusable;
use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::ValidJson;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::runtime_config::secret_sections::{
    AdvancedSettings, EventsSettings, JellyfinConnection, LastFmSettings, NavidromeConnection,
    OidcConnection, PlexConnection, ProwlarrConnection, SlskdConnection, SonosSettings,
    WrappedSettings, YouTubeConnection,
};
use droppedneedle_kernel::runtime_config::sections::{
    AppConnect, Backups, ConnectApps, CustomCards, DeemixConnection, EditionPreferences,
    FilesystemWatcher, GetIt, ImportFolder, ListenBrainzSettings, LyricsSettings, NewAccounts,
    Personalization, PlainSection, PublicAddress, SecuritySettings, SoundAnalysisSettings,
    UserPreferences, WantedWatcher,
};
use droppedneedle_kernel::runtime_config::settings_error::SettingsError;
use droppedneedle_kernel::runtime_config::{Masked, SecretSection, Section};

type JsonResult<T> = Result<Json<T>, ApiError>;

/// Read a plain section.
fn read_plain<S: PlainSection>(settings: &SettingsSetup) -> JsonResult<S> {
    settings.service().get().map(Json).map_err(ApiError::from)
}

/// Validate and save a plain section, then run its effects.
async fn save_plain<S: PlainSection + Send + 'static>(
    settings: &SettingsSetup,
    body: S,
) -> JsonResult<S> {
    settings
        .service()
        .save(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Save the backups section. A second folder that changed is checked
/// first and marked as the app's ([`SecondFolderSite::accept`]); a refusal
/// names the field and nothing is saved. An unchanged one is checked where
/// it is used, so a folder that is away for a while never stops a save.
///
/// [`SecondFolderSite::accept`]: crate::admin::backups::SecondFolderSite::accept
async fn save_backups(settings: &SettingsSetup, body: Backups) -> JsonResult<Backups> {
    body.validate()
        .map_err(|error| ApiError::from(SettingsError::from_config(error)))?;
    let configured = body.second_folder.trim().to_owned();
    // A stored section that does not read counts as a change, so saving it
    // again is how it heals.
    let unchanged = settings
        .service()
        .get::<Backups>()
        .is_ok_and(|stored| stored.second_folder.trim() == configured);
    if !configured.is_empty() && !unchanged {
        let site = settings.second_folder().clone();
        let accepted = tokio::task::spawn_blocking(move || site.accept(&configured))
            .await
            .map_err(|error| {
                ApiError::internal(format_args!("second folder check failed: {error}"))
            })?;
        match accepted {
            Ok(free) => {
                tracing::info!(
                    free_mb = free / (1024 * 1024),
                    "second backups folder accepted"
                );
            }
            Err(refusal) => {
                return Err(ApiError::from(SettingsError::InvalidField {
                    field: "second_folder".to_owned(),
                    reason: refusal.reason(),
                }));
            }
        }
    }
    save_plain(settings, body).await
}

/// Save the import folder section, rejecting any path overlapping a library
/// folder, recycle bin, download folder, or app data folder.
async fn save_import_folder(
    settings: &SettingsSetup,
    body: ImportFolder,
) -> JsonResult<ImportFolder> {
    body.validate()
        .map_err(|error| ApiError::from(SettingsError::from_config(error)))?;
    let configured = body.path.trim().to_owned();
    if !configured.is_empty() {
        let check = settings.import_folder_check().clone();
        let checked = tokio::task::spawn_blocking(move || check.check_save(&configured))
            .await
            .map_err(|error| {
                ApiError::internal(format_args!("import folder check failed: {error}"))
            })?;
        match checked {
            Ok(()) => {}
            Err(Unusable::Overlaps(kind, _)) => {
                return Err(ApiError::from(SettingsError::InvalidField {
                    field: "path".to_owned(),
                    reason: format!("That folder is, holds or sits inside a {}.", kind.label()),
                }));
            }
            Err(Unusable::SettingsUnreadable) => {
                return Err(ApiError::from(SettingsError::InvalidField {
                    field: "path".to_owned(),
                    reason: "A setting this folder is checked against cannot be read; save that setting again first.".to_owned(),
                }));
            }
            Err(_) => {}
        }
    }
    save_plain(settings, body).await
}

/// Read a secret section with its secrets masked.
fn read_secret<S: SecretSection>(settings: &SettingsSetup) -> JsonResult<Masked<S>> {
    settings
        .service()
        .get_masked()
        .map(Json)
        .map_err(ApiError::from)
}

/// Save a secret section (a masked secret keeps the stored one), then run
/// its effects.
async fn save_secret<S: SecretSection + Send + 'static>(
    settings: &SettingsSetup,
    body: Masked<S>,
) -> JsonResult<Masked<S>> {
    settings
        .service()
        .save_masked(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Save the advanced settings section. When `unheld_songs_auto_recycle_enabled`
/// flips in either direction (`true -> false` or `false -> true`), clear any
/// tracked unheld-song clocks so turning off drops state immediately and
/// turning on starts a fresh grace period. Unrelated saves while already off
/// perform zero database reads.
async fn save_advanced(
    settings: &SettingsSetup,
    body: Masked<AdvancedSettings>,
) -> JsonResult<Masked<AdvancedSettings>> {
    let was_enabled = settings
        .service()
        .get_masked::<AdvancedSettings>()
        .map(|stored| stored.unheld_songs_auto_recycle_enabled)
        .unwrap_or(false);
    let saved = save_secret(settings, body).await?;
    let now_enabled = saved.0.unheld_songs_auto_recycle_enabled;
    if was_enabled != now_enabled {
        let cancel = droppedneedle_kernel::jobs::CancellationToken::new();
        if let Err(error) =
            droppedneedle_acquire::flows::unheld::clear_tracked_if_any(settings.db(), &cancel).await
        {
            tracing::warn!(%error, "could not clear tracked unheld songs after settings change");
        }
    }
    Ok(saved)
}

/// Expands each row into an annotated get and put handler at its path,
/// [`routes`], which mounts each in the group the row names, and
/// [`ROUTED_KEYS`]. An operation id is its handler's name; summaries and
/// 200 descriptions are the row's text, and a put may list more responses.
/// utoipa annotations are static, so each row gets its own handlers over
/// the generic reads and saves above.
macro_rules! section_routes {
    ($(
        $kind:ident $ty:ident at $path:tt, read $read:ident, write $write:ident {
            get $get:ident: $get_summary:tt => $get_description:tt;
            put $put:ident: $put_summary:tt => $put_description:tt $(, $extra:tt)*;
        }
    )*) => {
        $(
            #[utoipa::path(
                get,
                tag = "settings",
                path = $path,
                summary = $get_summary,
                responses((status = 200, description = $get_description, body = $ty))
            )]
            async fn $get(
                State(settings): State<SettingsSetup>,
                _caller: section_routes!(@caller $read),
            ) -> JsonResult<section_routes!(@wire $kind $ty)> {
                section_routes!(@read $kind settings)
            }

            #[utoipa::path(
                put,
                tag = "settings",
                path = $path,
                summary = $put_summary,
                request_body = $ty,
                responses(
                    (status = 200, description = $put_description, body = $ty)
                    $(, $extra)*
                )
            )]
            async fn $put(
                State(settings): State<SettingsSetup>,
                _caller: section_routes!(@caller $write),
                ValidJson(body): ValidJson<section_routes!(@wire $kind $ty)>,
            ) -> JsonResult<section_routes!(@wire $kind $ty)> {
                section_routes!(@save $kind settings body)
            }
        )*

        /// Every registry route, each in the group its row names.
        fn section_routes() -> Routes<SettingsSetup> {
            Routes::new()
                $(
                    .$read(routes!($get))
                    .$write(routes!($put))
                )*
        }

        /// The key of every section the registry serves.
        pub const ROUTED_KEYS: &[&str] = &[$(<$ty as Section>::KEY,)*];
    };
    (@caller admin) => { Admin };
    (@caller user) => { User };
    (@wire plain $ty:ident) => { $ty };
    (@wire checked $ty:ident) => { $ty };
    (@wire checked_import_folder $ty:ident) => { $ty };
    (@wire checked_advanced $ty:ident) => { Masked<$ty> };
    (@wire secret $ty:ident) => { Masked<$ty> };
    (@read plain $settings:ident) => { read_plain(&$settings) };
    (@read checked $settings:ident) => { read_plain(&$settings) };
    (@read checked_import_folder $settings:ident) => { read_plain(&$settings) };
    (@read checked_advanced $settings:ident) => { read_secret(&$settings) };
    (@read secret $settings:ident) => { read_secret(&$settings) };
    (@save plain $settings:ident $body:ident) => { save_plain(&$settings, $body).await };
    (@save checked $settings:ident $body:ident) => { save_backups(&$settings, $body).await };
    (@save checked_import_folder $settings:ident $body:ident) => { save_import_folder(&$settings, $body).await };
    (@save checked_advanced $settings:ident $body:ident) => { save_advanced(&$settings, $body).await };
    (@save secret $settings:ident $body:ident) => { save_secret(&$settings, $body).await };
}

section_routes! {
    plain UserPreferences at "/api/v3/settings/preferences", read admin, write admin {
        get get_preferences: "Read the release-type filters."
            => "Release-type filters";
        put put_preferences: "Save the release-type filters."
            => "Saved filters";
    }
    plain FilesystemWatcher at "/api/v3/settings/library/watcher", read admin, write admin {
        get get_watcher: "Read the filesystem poller knobs."
            => "Filesystem poller knobs";
        put put_watcher: "Save the filesystem poller knobs."
            => "Saved poller knobs";
    }
    checked_import_folder ImportFolder at "/api/v3/settings/library/import-folder", read admin, write admin {
        get get_import_folder: "Read the import folder setting."
            => "Import folder";
        put put_import_folder: "Save the import folder. Music copied there is imported, then\nremoved from it."
            => "Saved import folder";
    }
    plain SoundAnalysisSettings at "/api/v3/settings/library/sound-analysis", read admin, write admin {
        get get_sound_analysis: "Read the sound analysis switch and pause."
            => "Sound analysis switch and pause";
        put put_sound_analysis: "Turn sound analysis on or off, or pause it. It reads only the\nlibrary's own files, in the background, and never writes them."
            => "Saved switch and pause";
    }
    checked Backups at "/api/v3/settings/backups", read admin, write admin {
        get get_backup_settings: "Read the nightly backups switch and the second backups folder."
            => "Backup settings";
        put put_backup_settings: "Save the nightly backups switch and the second backups folder. A new\nfolder must be empty, writable and on another disk, and is marked as the\napp's."
            => "Saved settings",
            (status = 400, description = "The second folder is not there, not empty, not writable, on the backups' disk, or inside a folder it must stay clear of");
    }
    plain ListenBrainzSettings at "/api/v3/settings/listenbrainz", read admin, write admin {
        get get_listenbrainz: "Read the ListenBrainz reads switch."
            => "ListenBrainz reads switch";
        put put_listenbrainz: "Save the ListenBrainz reads switch."
            => "Saved switch";
    }
    plain LyricsSettings at "/api/v3/settings/lyrics", read admin, write admin {
        get get_lyrics_settings: "Read the online lyrics lookup switch and optional server address."
            => "Lyrics lookup settings";
        put put_lyrics_settings: "Save the online lyrics lookup switch and optional server address."
            => "Saved settings",
            (status = 400, description = "Invalid or blocked LRCLIB server address");
    }
    plain PublicAddress at "/api/v3/settings/public-address", read admin, write admin {
        get get_public_address: "Read the addresses stated as this server's own."
            => "Stated public addresses";
        put put_public_address: "Replace the addresses stated as this server's own. The session origin\ncheck accepts a change from a page at one of them."
            => "The list as stored",
            (status = 400, description = "An entry is not an address, or there are more than eight");
    }
    plain SecuritySettings at "/api/v3/settings/security", read admin, write admin {
        get get_security: "Read the security posture settings."
            => "Security settings";
        put put_security: "Save the security posture settings."
            => "Saved settings";
    }
    plain NewAccounts at "/api/v3/settings/new-accounts", read admin, write admin {
        get get_new_accounts: "Read what a new account starts with: its library and whether its adds\nwait for approval."
            => "New account defaults";
        put put_new_accounts: "Save what a new account starts with. Applies when an account is made;\nexisting accounts keep their own setting."
            => "Saved defaults";
    }
    // Any signed-in user reads it: the Profile page shows which protocols
    // are on. Nothing in it is secret.
    plain ConnectApps at "/api/v3/settings/connect-apps", read user, write admin {
        get get_connect_apps: "Read the inbound Connect Apps config."
            => "Connect Apps config";
        put put_connect_apps: "Save the inbound Connect Apps config."
            => "Saved config";
    }
    plain AppConnect at "/api/v3/settings/app-connect", read admin, write admin {
        get get_app_connect: "Read the apps that may sign in through the browser and get an app password."
            => "App connect apps";
        put put_app_connect: "Replace the apps that may sign in through the browser. An empty list turns\nnative app sign-in off."
            => "The list as stored",
            (status = 400, description = "An app's id, name or return address is not allowed, or there are more than eight");
    }
    plain GetIt at "/api/v3/settings/get-it", read admin, write admin {
        get get_get_it: "Read the store-region settings."
            => "Store-region settings";
        put put_get_it: "Save the store-region settings."
            => "Saved settings";
    }
    plain EditionPreferences at "/api/v3/settings/edition-preferences", read admin, write admin {
        get get_edition_preferences: "Read the edition preferences."
            => "Edition preferences";
        put put_edition_preferences: "Save the edition preferences."
            => "Saved settings";
    }
    plain WantedWatcher at "/api/v3/settings/download-clients/wanted", read admin, write admin {
        get get_wanted: "Read the wanted watcher toggles."
            => "Wanted watcher toggles";
        put put_wanted: "Save the wanted watcher toggles."
            => "Saved toggles";
    }
    plain DeemixConnection at "/api/v3/settings/download-clients/deemix", read admin, write admin {
        get get_deemix: "Read the Deemix connection."
            => "Deemix connection";
        put put_deemix: "Save the Deemix connection."
            => "Saved connection";
    }
    plain Personalization at "/api/v3/settings/personalization", read admin, write admin {
        get get_personalization: "Read the page personalization policy."
            => "Personalization policy";
        put put_personalization: "Save the page personalization policy and notify connected tabs."
            => "Saved personalization policy";
    }
    plain CustomCards at "/api/v3/settings/custom-cards", read admin, write admin {
        get get_custom_cards_settings: "Read the custom cards policy."
            => "Custom cards policy";
        put put_custom_cards_settings: "Save the custom cards policy and notify connected tabs."
            => "Saved custom cards policy";
    }
    checked_advanced AdvancedSettings at "/api/v3/settings/advanced", read admin, write admin {
        get get_advanced: "Read the advanced tunables (AudioDB key masked unless unset)."
            => "Advanced tunables";
        put put_advanced: "Save the advanced tunables (a masked AudioDB key keeps the stored one,\na blank one stores the free default)."
            => "Saved tunables";
    }
    secret SlskdConnection at "/api/v3/settings/download-client/config", read admin, write admin {
        get get_slskd: "Read the slskd connection (key masked unless unset)."
            => "slskd connection";
        put put_slskd: "Save the slskd connection (a masked key keeps the stored one)."
            => "Saved connection";
    }
    secret EventsSettings at "/api/v3/settings/events", read admin, write admin {
        get get_events: "Read the events sources (keys masked unless unset)."
            => "Events sources";
        put put_events: "Save the events sources (masked keys keep the stored ones) and kick\nthe sweep."
            => "Saved sources";
    }
    secret JellyfinConnection at "/api/v3/settings/jellyfin", read admin, write admin {
        get get_jellyfin: "Read the Jellyfin connection (key masked unless unset)."
            => "Jellyfin connection";
        put put_jellyfin: "Save the Jellyfin connection (a masked key keeps the stored one)."
            => "Saved connection";
    }
    secret LastFmSettings at "/api/v3/settings/lastfm", read admin, write admin {
        get get_lastfm: "Read the Last.fm switch and the instance app key pair (masked unless\nunset)."
            => "Last.fm settings";
        put put_lastfm: "Save the Last.fm switch and the instance app key pair (a masked value\nkeeps the stored one)."
            => "Saved settings";
    }
    secret NavidromeConnection at "/api/v3/settings/navidrome", read admin, write admin {
        get get_navidrome: "Read the Navidrome connection (password masked unless unset)."
            => "Navidrome connection";
        put put_navidrome: "Save the Navidrome connection (a masked password keeps the stored one)."
            => "Saved connection";
    }
    secret OidcConnection at "/api/v3/settings/oidc", read admin, write admin {
        get get_oidc: "Read the OIDC connection (secret masked unless unset)."
            => "OIDC connection";
        put put_oidc: "Save the OIDC connection (a masked secret keeps the stored one)."
            => "Saved connection",
            (status = 400, description = "Invalid OIDC sign-in text");
    }
    secret PlexConnection at "/api/v3/settings/plex", read admin, write admin {
        get get_plex: "Read the Plex connection (token masked unless unset)."
            => "Plex connection";
        put put_plex: "Save the Plex connection (a masked token keeps the stored one)."
            => "Saved connection",
            (status = 400, description = "Invalid Plex URL or missing token while login is enabled");
    }
    secret ProwlarrConnection at "/api/v3/settings/prowlarr/config", read admin, write admin {
        get get_prowlarr: "Read the Prowlarr connection (key masked unless unset)."
            => "Prowlarr connection";
        put put_prowlarr: "Save the Prowlarr connection (a masked key keeps the stored one)."
            => "Saved connection";
    }
    secret SonosSettings at "/api/v3/settings/sonos", read admin, write admin {
        get get_sonos: "Read the Sonos speaker settings (client secret masked unless unset)."
            => "Sonos speaker settings";
        put put_sonos: "Save the Sonos speaker settings (a masked client secret keeps the stored one)."
            => "Saved settings",
            (status = 400, description = "Invalid Sonos seed IP address or local server address");
    }
    secret WrappedSettings at "/api/v3/settings/wrapped", read admin, write admin {
        get get_wrapped: "Read the wrapped settings (key masked unless unset)."
            => "Wrapped settings";
        put put_wrapped: "Save the wrapped settings (a masked key keeps the stored one)."
            => "Saved settings";
    }
    secret YouTubeConnection at "/api/v3/settings/youtube", read admin, write admin {
        get get_youtube: "Read the YouTube connection (key masked unless unset)."
            => "YouTube connection";
        put put_youtube: "Save the YouTube connection (a masked key keeps the stored one)."
            => "Saved connection";
    }
}

/// Test the submitted LRCLIB server address (blank checks lrclib.net).
#[utoipa::path(
    post,
    tag = "settings",
    path = "/api/v3/settings/lyrics/test",
    request_body = LyricsSettings,
    responses(
        (status = 200, description = "Verify verdict", body = VerifyConnectionResponse),
        (status = 400, description = "Invalid or blocked LRCLIB server address")
    )
)]
async fn test_lyrics_settings(
    State(settings): State<SettingsSetup>,
    _caller: Admin,
    ValidJson(body): ValidJson<LyricsSettings>,
) -> JsonResult<VerifyConnectionResponse> {
    settings
        .service()
        .verify_lyrics(body)
        .await
        .map(Json)
        .map_err(ApiError::from)
}

/// Every registry route, each in the group its row names, plus the LRCLIB
/// connection test.
pub fn routes() -> Routes<SettingsSetup> {
    section_routes().admin(routes!(test_lyrics_settings))
}

#[cfg(test)]
mod tests {
    use super::ROUTED_KEYS;
    use droppedneedle_kernel::runtime_config::registry::SECTION_KEYS;

    /// Sections on the kernel's list that the registry does not serve, and
    /// what serves them instead.
    const ELSEWHERE: &[(&str, &str)] = &[
        (
            "library_scan_schedule",
            "the schedule routes add the last scan",
        ),
        ("library_settings", "the library routes check a revision"),
        ("download_policy", "the policy routes send a view"),
        ("source_priority", "the source order routes"),
        ("usenet_search_backend", "the search backend routes"),
        ("download_clients", "the SABnzbd and NZBGet routes"),
        ("musicbrainz_settings", "the MusicBrainz lifecycle routes"),
        ("library_management", "the Library Management routes"),
        ("spotify_settings", "the Spotify import routes"),
        ("lidarr_import", "the Lidarr import routes"),
        ("indexers", "the indexer routes"),
        ("plugins", "the plugin routes"),
        ("appearance", "the appearance routes check the sheet"),
        (
            "notifications",
            "the notifications routes handle ntfy server switches",
        ),
        ("_internal", "server state, never edited"),
    ];

    /// Every section on the kernel's list is served by the registry or
    /// named above, never both, so a new section needs a decision.
    #[test]
    fn every_listed_section_has_its_routes() {
        for key in SECTION_KEYS {
            let routed = ROUTED_KEYS.contains(key);
            let elsewhere = ELSEWHERE.iter().any(|(other, _)| other == key);
            assert!(
                routed != elsewhere,
                "{key}: routed {routed}, elsewhere {elsewhere}"
            );
        }
        for (key, _) in ELSEWHERE {
            assert!(
                SECTION_KEYS.contains(key),
                "{key} is not on the section list"
            );
        }
    }
}
