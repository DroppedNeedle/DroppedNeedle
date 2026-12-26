//! Production auth wiring: live sign-in clients, config bridges, one bundle.
//!
//! This module binds the live parts for serving traffic: the Jellyfin
//! client over the shared HTTP client, the OIDC, breach-check, plex.tv and
//! Last.fm clients of the providers crate, the live settings sections auth
//! reads, and [`AuthSetup`], the single bundle `create_app`
//! builds its routers from. The sign-in media
//! links and the configured Plex server come in through the
//! [`MediaLinks`] and [`PlexServerIdentity`] ports.

use std::sync::Arc;

use super::app_connect::{AppConnectService, routes::DeviceVerificationAddress};
use super::federated::MediaLinks;
use super::federated::jellyfin_http::JellyfinHttp;
use super::federated::oidc::OidcLogin;
use super::federated::oidc_http::OidcHttp;
use super::federated::plex::PlexServerIdentity;
use super::federated::plex_http::PlexTv;
use super::federated::settings::SignInSettings;
use super::prod::ProdAuth;
use super::routes::federated::{JellyfinRouteState, OidcRouteState, PlexRouteState};
use super::routes::native::NativeAuthState;
use super::session::middleware::{CallerChecks, SessionAuth};
use super::session::one_time_code::OneTimeCode;
use super::session::rate_limit::RateLimiter;
use super::session::stated::StatedAddresses;
use super::users::UsersDeps;
use super::users::lastfm_http::LastFmAuthHttp;
use super::users::stores::LastFmSwitch;
use axum::extract::FromRef;
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::platform::Platform;
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::SecuritySettings;
use droppedneedle_providers::Providers;

/// Everything `create_app` needs to mount the auth routes and the session
/// gate, built once at boot.
#[derive(Clone)]
pub struct AuthSetup {
    /// Account, device, recovery, and app-password routes.
    pub users: UsersDeps,
    /// Session gate state for the middleware layer.
    pub session_auth: SessionAuth,
    /// Request limiter, mounted inside the session gate.
    pub limits: Arc<RateLimiter>,
    /// Login/logout/setup routes.
    pub native: NativeAuthState,
    /// OIDC routes.
    pub oidc: OidcRouteState,
    /// Jellyfin login route.
    pub jellyfin: JellyfinRouteState,
    /// Plex journey routes.
    pub plex: PlexRouteState,
    /// Native app sign-in routes.
    pub app_connect: AppConnectService,
    /// Allowed HTTPS approval links for native app device sign-in.
    pub device_verification: DeviceVerificationAddress,
    /// The sign-in sections, read by the provider list.
    pub sign_in: SignInSettings,
    /// The security section, read by the response security headers.
    pub security: Live<SecuritySettings>,
}

/// Warn at boot when OIDC is on with a plain-http issuer on a public
/// address: v2 accepted that, v3 refuses it at login.
fn warn_on_public_http_oidc(sign_in: &SignInSettings) {
    let config = sign_in.oidc_config();
    if config.enabled && super::federated::transport::looks_public_http(&config.issuer) {
        tracing::warn!(
            issuer = %config.issuer,
            concat!(
                "OIDC sign-in uses plain http on what looks like a public host; logins will be ",
                "refused unless it resolves to this machine or your local network. Switch the ",
                "provider to https.",
            )
        );
    }
}

/// Warn at boot when stored Plex settings have login switched on without a
/// valid server URL and token: Plex sign-in stays off until both are set.
fn warn_on_incomplete_plex_login(sign_in: &SignInSettings) {
    if sign_in.plex_login_incomplete() {
        tracing::warn!(concat!(
            "Plex login is enabled without a valid Plex server URL and token; ",
            "Plex sign-in stays off until both are set under Settings > Services, Plex.",
        ));
    }
}

/// Say at boot that password sign-in is off, and warn louder when no other
/// sign-in is on yet, since then only sessions already open get in.
fn warn_on_password_login_off(sign_in: &SignInSettings, password_login: bool) {
    if password_login {
        return;
    }
    let providers = sign_in.enabled_providers();
    if providers.plex || providers.jellyfin || providers.oidc {
        tracing::info!("password sign-in is off (ALLOW_PASSWORD_LOGIN=false)");
    } else {
        tracing::warn!(concat!(
            "password sign-in is off (ALLOW_PASSWORD_LOGIN=false) and no Plex, Jellyfin or ",
            "OIDC sign-in is set up, so nobody can sign in. Set ALLOW_PASSWORD_LOGIN=true and ",
            "restart to get back in.",
        ));
    }
}

impl AuthSetup {
    /// Build the bundle over `platform`: the Jellyfin client uses its
    /// shared HTTP client, and every forwarded header is read through its
    /// trusted proxies. `providers` holds the one client each for OIDC, the
    /// breach check, Last.fm account linking and plex.tv (the Plex sign-in
    /// and user import); `plex_server` reads
    /// the configured Plex server's machine id for the membership gate;
    /// `links` saves the media link a Plex or Jellyfin sign-in hands back.
    /// `setup_code`, when set, is the code first-admin setup asks for.
    pub fn build(
        platform: &Platform,
        auth: ProdAuth,
        providers: &Providers,
        plex_server: Arc<dyn PlexServerIdentity>,
        links: MediaLinks,
        setup_code: Option<OneTimeCode>,
    ) -> Self {
        use super::users::hibp::{HibpScreen, PwnedPasswordsHttp};

        let config_store = &platform.settings;
        let base_path = platform.config.base_path.as_str();
        let (clock, ids, crypto) = (&platform.clock, &platform.ids, &platform.crypto);
        let password_login = platform.config.allow_password_login;
        let sign_in = SignInSettings::with_password_login(config_store, password_login);
        warn_on_public_http_oidc(&sign_in);
        warn_on_incomplete_plex_login(&sign_in);
        warn_on_password_login_off(&sign_in, password_login);
        let plex_tv = PlexTv::new(providers.plextv.clone(), config_store.clone(), plex_server);
        // The sign-in password rides in the body, which a 307 or 308 would
        // carry to wherever it points: only a same-host hop is followed.
        let jellyfin_http = JellyfinHttp::new(
            platform.http.same_host_redirects().clone(),
            config_store.clone(),
        );
        let security: Live<SecuritySettings> = config_store.live();
        let users = UsersDeps {
            users: auth.users.clone(),
            sessions: auth.sessions.clone(),
            app_passwords: auth.app_passwords.clone(),
            api_keys: auth.api_keys.clone(),
            lastfm: auth.lastfm.clone(),
            recovery: auth.recovery.clone(),
            avatars: auth.avatars.clone(),
            passwords: auth.passwords.clone(),
            screen: HibpScreen::new(
                Arc::new(PwnedPasswordsHttp(providers.hibp.clone())),
                security.clone(),
            ),
            security: security.clone(),
            new_accounts: config_store.live(),
            clock: clock.clone(),
            ids: ids.clone(),
            crypto: crypto.clone(),
            lastfm_client: Arc::new(LastFmAuthHttp::new(providers.lastfm.clone())),
            lastfm_switch: LastFmSwitch::new(config_store.live()),
            lastfm_pending: Arc::default(),
            jellyfin_directory: Arc::new(jellyfin_http.clone()),
            plex_directory: Arc::new(plex_tv.clone()),
            password_login,
            events: platform.events.clone(),
        };
        // Every forwarded header is read through the trusted proxies (the
        // session gate's origin check, the login `Secure` cookie flag, and
        // the client address the limiter keys on). One stated-addresses
        // handle for the gate and every sign-in route: they read the same
        // saved list and share its one warning.
        let trusted = platform.config.trusted_proxies.clone();
        let checks = CallerChecks {
            limits: Arc::new(RateLimiter::new(clock.clone()).with_trusted_proxies(trusted.clone())),
            trusted_proxies: trusted,
            stated: StatedAddresses::new(config_store.live()),
        };
        let federated = auth
            .federated
            .clone()
            .with_first_admin_setup_required(setup_code.is_some());
        let native = NativeAuthState::new(
            auth.sessions.clone(),
            auth.passwords.clone(),
            users.clone(),
            base_path,
            setup_code,
            &checks,
        );
        let oidc = OidcRouteState::new(
            OidcLogin::new(
                federated.clone(),
                OidcHttp::new(providers.oidc.clone()),
                auth.oidc_states.clone(),
                auth.sessions.clone(),
                clock.clone(),
                platform.events.clone(),
            ),
            sign_in.clone(),
            auth.users.clone(),
            base_path,
            &checks,
        );
        let jellyfin = JellyfinRouteState::new(
            federated.clone(),
            jellyfin_http,
            links.clone(),
            auth.sessions.clone(),
            auth.users.clone(),
            base_path,
            &checks,
        );
        let plex = PlexRouteState::new(
            federated,
            plex_tv,
            links,
            auth.sessions.clone(),
            auth.users.clone(),
            base_path,
            &checks,
        );
        let app_connect = AppConnectService::new(users.clone(), config_store.live());
        Self {
            users,
            session_auth: SessionAuth::new(
                auth.sessions.clone(),
                auth.api_keys.clone(),
                clock.clone(),
                &checks,
            ),
            device_verification: DeviceVerificationAddress::new(base_path, &checks),
            limits: checks.limits,
            native,
            oidc,
            jellyfin,
            plex,
            app_connect,
            sign_in,
            security,
        }
    }
}

/// Every auth route under `/api/v3`, in the group its handler's extractor
/// implies. The sign-in steps are public: they run before there is a
/// session. Linking a Plex account needs one, and connecting Plex for the
/// server settings needs an admin.
pub fn routes() -> Routes<AuthSetup> {
    use super::app_connect::routes::*;
    use super::routes::federated::*;
    use super::routes::native::*;

    super::users::routes()
        .public(routes!(login_handler))
        .public(routes!(logout_handler))
        .public(routes!(setup_handler))
        .public(routes!(setup_status_handler))
        .public(routes!(providers_handler))
        .public(routes!(oidc_authorize_handler))
        .public(routes!(oidc_callback_handler))
        .public(routes!(oidc_exchange_handler))
        .public(routes!(jellyfin_login_handler))
        .public(routes!(plex_start_handler))
        .user(routes!(plex_start_link_handler))
        .admin(routes!(plex_start_connect_handler))
        .public(routes!(plex_poll_login_handler))
        .user(routes!(plex_poll_link_handler))
        .admin(routes!(plex_poll_connect_handler))
        .user(routes!(app_connect_request_handler))
        .user(routes!(app_connect_authorize_handler))
        .public(routes!(app_connect_token_handler))
        .public(routes!(app_connect_device_handler))
        .user(routes!(app_connect_device_request_handler))
        .user(routes!(app_connect_device_decision_handler))
}

impl FromRef<AuthSetup> for UsersDeps {
    fn from_ref(setup: &AuthSetup) -> Self {
        setup.users.clone()
    }
}

impl FromRef<AuthSetup> for NativeAuthState {
    fn from_ref(setup: &AuthSetup) -> Self {
        setup.native.clone()
    }
}

impl FromRef<AuthSetup> for SignInSettings {
    fn from_ref(setup: &AuthSetup) -> Self {
        setup.sign_in.clone()
    }
}

impl FromRef<AuthSetup> for OidcRouteState {
    fn from_ref(setup: &AuthSetup) -> Self {
        setup.oidc.clone()
    }
}

impl FromRef<AuthSetup> for JellyfinRouteState {
    fn from_ref(setup: &AuthSetup) -> Self {
        setup.jellyfin.clone()
    }
}

impl FromRef<AuthSetup> for PlexRouteState {
    fn from_ref(setup: &AuthSetup) -> Self {
        setup.plex.clone()
    }
}

impl FromRef<AuthSetup> for AppConnectService {
    fn from_ref(setup: &AuthSetup) -> Self {
        setup.app_connect.clone()
    }
}

impl FromRef<AuthSetup> for DeviceVerificationAddress {
    fn from_ref(setup: &AuthSetup) -> Self {
        setup.device_verification.clone()
    }
}
