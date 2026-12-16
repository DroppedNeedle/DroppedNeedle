//! App Connect signs a client into the native or compatibility API through the browser.
//!
//! The flow is the OAuth 2.0 authorization code grant with PKCE for native
//! apps (RFC 6749, RFC 7636, RFC 8252), so standard app libraries such as
//! AppAuth work with it:
//!
//! 1. The app opens `<base>/connect?response_type=code&client_id=…
//!    &redirect_uri=…&code_challenge=…&code_challenge_method=S256&state=…
//!    &name=<device>` in a browser tab (the authorization endpoint). The page
//!    signs the user in first if needed, then asks
//!    `GET /api/v3/auth/app-connect/request` what is being asked and shows
//!    it: the app's name from the settings (never from the request), the
//!    device name the app reported, and who is signed in.
//! 2. On "Allow" the page calls `POST /api/v3/auth/app-connect/authorize`
//!    with a standard session and sends the browser to the redirect it
//!    answers, `<redirect_uri>?code=…&state=…`. "Cancel" sends it to the
//!    request's `error=access_denied` address.
//! 3. The app trades the code and its verifier at
//!    `POST /api/v3/auth/app-connect/token` (the token endpoint: public, a
//!    form body, the RFC's answers) for the registered credential. App
//!    passwords use the display label for replacement. Native device sessions
//!    replace the same user's session for the same client id and device name.
//!
//! Only the apps in the `app_connect` settings section may ask, each at
//! exactly its listed return addresses; with none listed the page's routes
//! answer 404 and every trade `invalid_client`. The user confirms every
//! time: another app on the device can claim the same private-use scheme
//! and start a flow of its own, and the confirmation (with its warning) is
//! what stops that. PKCE stops a code intercepted from a flow the real app
//! started.
//!
//! Codes are 32 random bytes, held as their SHA-256 for
//! [`CODE_TTL_SECS`] in memory only: the server runs as one process, and a
//! restart costs at most a sign-in started in the last two minutes. A code
//! is gone after its first trade, also a failed one. Codes, verifiers and
//! secrets are never logged.
//!
//! # Device flow
//!
//! An app an admin opted in (`device_authorization`, device sessions only)
//! may sign in by short code instead (RFC 8628), for TVs, consoles and
//! command lines with no browser of their own:
//!
//! 1. The app posts its `client_id` (and a device name) as a form to
//!    `POST /api/v3/auth/app-connect/device` and gets a private
//!    `device_code`, a six-character `user_code` and the approval link
//!    `<public address><base>/connect/device` (the code rides in the
//!    fragment of `verification_uri_complete`, never in a query). The link
//!    is built only from a saved HTTPS public address.
//! 2. The person opens the link or types the code on `/connect/device`,
//!    signed in with a standard session (or, when the admin enabled
//!    `in_app_approval` for the app, from a root device session of that same
//!    app), checks the app, device and code and allows or denies it
//!    (`device/request`, then `device/decision`). Allowing at the
//!    device-session limit is refused, as on `/connect`.
//! 3. The app polls the token endpoint with the device code grant every
//!    5 s and gets the same revocable device session the code flow mints.
//!
//! Grants live 300 s, in memory only (a restart clears them; the app starts
//! again), and a decided grant trades once. Polling early answers
//! `slow_down` and adds 5 s. At most 256 grants wait in all, 64 per app and
//! 8 per client address; a full pool answers `temporarily_unavailable`.
//! Under pressure the oldest start no approver has opened, at least 60 s
//! old, makes room. The accepted limit: a caller holding a dozen or so
//! addresses (IPv4, or IPv6 /64s) can keep one app's pool busy and push out
//! a real start before anyone types its code. A signed-in user's own lookup
//! marks a grant reviewed and so keeps it from reclaim, which lets an
//! account pin its own starts: a slightly cheaper way to the same limit.
//! That denies device sign-in only; the browser flow and existing sessions
//! are untouched.

mod codes;
mod device;
pub mod request;
pub mod routes;
pub mod token;

use std::sync::Arc;

use droppedneedle_kernel::runtime_config::sections::{AppConnect, AppConnectCredentialKind};
use droppedneedle_kernel::runtime_config::{Live, Plain};

use crate::session::tokens;
use crate::users::models::UserRecord;
use crate::users::services::{self, MAX_ACTIVE_APP_PASSWORDS};
use crate::users::{Principal, UsersDeps, UsersError};
use codes::{Grant, PendingCodes};
use request::{Checked, ConnectRequest, Rejection, check};
use routes::{AppConnectRedirect, AppConnectRequestView};
use token::{
    AppConnectTokenErrorCode, AppConnectTokenRequest, AppConnectTokenResponse, AppConnectTokenType,
};

pub use codes::CODE_TTL_SECS;
pub(crate) use codes::Redeemed;

/// A device session to mint: whose it is, its label and its device identity.
/// The fields are private to app connect, and only a traded code
/// ([`PendingCodes::redeem`], through [`Redeemed`]) or a traded device grant
/// builds one, so the session store mints a connected device only for a
/// grant the user approved.
pub(crate) struct ConnectedDevice {
    user_id: String,
    label: String,
    key: String,
    approved_by: Option<String>,
}

impl ConnectedDevice {
    /// The user who approved it.
    pub(crate) fn user_id(&self) -> &str {
        &self.user_id
    }

    /// The session's display label.
    pub(crate) fn label(&self) -> &str {
        &self.label
    }

    /// The app and device identity a new sign-in replaces.
    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// The companion session that approved this device in-app, if any.
    pub(crate) fn approved_by(&self) -> Option<&str> {
        self.approved_by.as_deref()
    }
}

/// Why the page's request or its Allow cannot go on.
#[derive(Debug)]
pub enum AppConnectError {
    /// No app is listed: app connect is off.
    Off,
    /// The device code is unavailable.
    UnknownDevice,
    /// The app or its return address is not listed.
    UnknownClient,
    /// The app is known but the request is malformed; `redirect` hands the
    /// error back to the app.
    Invalid {
        /// What is wrong, for the page.
        reason: &'static str,
        /// The error address for the app.
        redirect: String,
    },
    /// The user holds the most credentials of this kind allowed for other devices.
    AtLimit(AppConnectCredentialKind),
    /// Access changed between displaying the consent page and approving it.
    ConsentChanged,
    /// The section does not read; nothing is allowed until it is saved.
    SettingsUnreadable,
    /// The caller, the account store or the code source failed.
    Users(UsersError),
}

impl From<UsersError> for AppConnectError {
    fn from(error: UsersError) -> Self {
        Self::Users(error)
    }
}

impl From<Rejection> for AppConnectError {
    fn from(rejection: Rejection) -> Self {
        match rejection {
            Rejection::Disabled => Self::Off,
            Rejection::UnknownClient => Self::UnknownClient,
            Rejection::Invalid { reason, redirect } => Self::Invalid { reason, redirect },
        }
    }
}

/// Why a trade did not mint.
#[derive(Debug)]
pub enum TokenStepError {
    /// Refused, with the RFC's code for the app.
    Refused(AppConnectTokenErrorCode),
    /// The section does not read; no code is taken until it is saved.
    SettingsUnreadable,
    /// The account store failed.
    Users(UsersError),
}

impl From<UsersError> for TokenStepError {
    fn from(error: UsersError) -> Self {
        Self::Users(error)
    }
}

/// App connect, built once at boot.
#[derive(Clone)]
pub struct AppConnectService {
    users: UsersDeps,
    codes: Arc<PendingCodes>,
    devices: Arc<device::PendingDevices>,
    settings: Live<AppConnect>,
}

impl AppConnectService {
    /// The service over the account stores and the live section.
    pub fn new(users: UsersDeps, settings: Live<AppConnect>) -> Self {
        Self {
            users,
            codes: Arc::default(),
            devices: Arc::default(),
            settings,
        }
    }

    fn apps(&self) -> Option<Arc<Plain<AppConnect>>> {
        self.settings.read()
    }

    /// Whether allowing replaces a credential and whether the user's pool is full.
    async fn credential_status(
        &self,
        user_id: &str,
        checked: &Checked,
    ) -> Result<(bool, bool), UsersError> {
        match checked.client.credential_kind {
            AppConnectCredentialKind::AppPassword => {
                let passwords = services::list_app_passwords(&self.users, user_id)
                    .await?
                    .app_passwords;
                let others = passwords
                    .iter()
                    .filter(|row| row.name != checked.password_name)
                    .count();
                Ok((
                    others < passwords.len(),
                    u64::try_from(others).unwrap_or(u64::MAX) >= MAX_ACTIVE_APP_PASSWORDS,
                ))
            }
            AppConnectCredentialKind::DeviceSession => self
                .users
                .sessions
                .connected_device_status(
                    user_id,
                    request::device_key(&checked.client.client_id, checked.device_name.as_deref()),
                )
                .await
                .map_err(services::store_internal),
        }
    }

    /// What `request` asks of `caller`, for the confirmation page.
    pub async fn describe(
        &self,
        caller: &Principal,
        request: &ConnectRequest,
    ) -> Result<AppConnectRequestView, AppConnectError> {
        let apps = self.apps().ok_or(AppConnectError::SettingsUnreadable)?;
        let checked = check(&apps, request)?;
        let (replaces_existing, at_limit) =
            self.credential_status(caller.user_id(), &checked).await?;
        Ok(AppConnectRequestView {
            client_id: checked.client.client_id.clone(),
            client_name: checked.client.name.clone(),
            device_name: checked.device_name.clone(),
            password_name: checked.password_name.clone(),
            replaces_existing,
            at_limit,
            credential_kind: checked.client.credential_kind,
            cancel_redirect: checked.cancel_redirect(),
        })
    }

    /// Allow `request` for `caller`: issue its one-time code and answer the
    /// address that hands it to the app. Needs a standard session, as
    /// creating a credential by hand does.
    pub async fn allow(
        &self,
        caller: &Principal,
        request: &ConnectRequest,
        confirmed_kind: AppConnectCredentialKind,
    ) -> Result<AppConnectRedirect, AppConnectError> {
        caller.require_standard_session()?;
        let apps = self.apps().ok_or(AppConnectError::SettingsUnreadable)?;
        let checked = check(&apps, request)?;
        if confirmed_kind != checked.client.credential_kind {
            return Err(AppConnectError::ConsentChanged);
        }
        let (_, at_limit) = self.credential_status(caller.user_id(), &checked).await?;
        if at_limit {
            return Err(AppConnectError::AtLimit(confirmed_kind));
        }
        let code = self
            .codes
            .issue(
                Grant {
                    user_id: caller.user_id().to_owned(),
                    client_id: checked.client.client_id.clone(),
                    redirect_uri: checked.redirect_uri.clone(),
                    code_challenge: checked.code_challenge.clone(),
                    password_name: checked.password_name.clone(),
                    credential_kind: confirmed_kind,
                    device_name: checked.device_name.clone(),
                },
                self.users.clock.now_unix(),
            )
            .map_err(|cause| UsersError::internal(&cause))?;
        tracing::info!(
            user_id = caller.user_id(),
            client_id = %checked.client.client_id,
            "app connect allowed"
        );
        Ok(AppConnectRedirect {
            redirect: checked.code_redirect(&code),
        })
    }

    async fn mint_connected_session(
        &self,
        device: &ConnectedDevice,
    ) -> Result<String, TokenStepError> {
        let token = tokens::mint_token().map_err(|error| UsersError::internal(&error))?;
        let stored = self
            .users
            .sessions
            .replace_connected_device(device, &tokens::hash_token(&token))
            .await
            .map_err(services::store_internal)?;
        if !stored {
            return Err(TokenStepError::Refused(
                AppConnectTokenErrorCode::InvalidGrant,
            ));
        }
        Ok(token)
    }

    /// Trade a code and its verifier for the approved credential of the user who
    /// allowed it. A code the app may hold is taken only once the section
    /// reads and the app is listed; after that it is gone, whatever the
    /// answer.
    pub async fn exchange(
        &self,
        trade: AppConnectTokenRequest,
    ) -> Result<AppConnectTokenResponse, TokenStepError> {
        use AppConnectTokenErrorCode::{InvalidClient, InvalidGrant};

        let apps = self.apps().ok_or(TokenStepError::SettingsUnreadable)?;
        // Answering `invalid_client` before `invalid_grant` tells a caller
        // which client ids are listed; they ship inside the apps anyway.
        if !apps.has_client(&trade.client_id) {
            return Err(TokenStepError::Refused(InvalidClient));
        }
        let Some(redeemed) = self.codes.redeem(
            &trade.code,
            &trade.client_id,
            &trade.redirect_uri,
            &trade.code_verifier,
            self.users.clock.now_unix(),
        ) else {
            tracing::debug!("app connect trade refused: unknown, used, expired or mismatched code");
            return Err(TokenStepError::Refused(InvalidGrant));
        };
        // Registration access and callback may have changed since approval.
        if apps
            .client(&trade.client_id, &trade.redirect_uri)
            .is_none_or(|client| client.credential_kind != redeemed.credential_kind())
        {
            tracing::debug!("app connect trade refused: the registration changed");
            return Err(TokenStepError::Refused(InvalidGrant));
        }
        let user = self
            .users
            .users
            .get_by_id(redeemed.user_id())
            .await
            .map_err(services::store_internal)?;
        let Some(user) = user else {
            tracing::debug!("app connect trade refused: the user is gone");
            return Err(TokenStepError::Refused(InvalidGrant));
        };
        let access_token = match redeemed.credential_kind() {
            AppConnectCredentialKind::AppPassword => {
                let Some(minted) = services::replace_app_password(&self.users, &redeemed).await?
                else {
                    return Err(TokenStepError::Refused(InvalidGrant));
                };
                minted.secret
            }
            AppConnectCredentialKind::DeviceSession => {
                self.mint_connected_session(&redeemed.connected_device())
                    .await?
            }
        };
        Ok(token_response(
            user,
            access_token,
            redeemed.credential_kind(),
        ))
    }
}

/// The token endpoint's answer for a freshly minted credential of `kind`.
fn token_response(
    user: UserRecord,
    access_token: String,
    kind: AppConnectCredentialKind,
) -> AppConnectTokenResponse {
    AppConnectTokenResponse {
        access_token,
        credential_kind: kind,
        expires_in: (kind == AppConnectCredentialKind::DeviceSession)
            .then_some(tokens::SESSION_MAX_AGE_SECS),
        token_type: AppConnectTokenType::Bearer,
        username: user.username_display.or(user.username).unwrap_or(user.id),
    }
}
