//! The app connect routes: what is asked, allow, the device grant and the
//! code trade.
//!
//! ```text
//! GET  /api/v3/auth/app-connect/request          (user)
//! POST /api/v3/auth/app-connect/authorize        (user, standard session)
//! POST /api/v3/auth/app-connect/device           (public: starts a device grant)
//! POST /api/v3/auth/app-connect/device/request   (user: standard session, or eligible same-app device session)
//! POST /api/v3/auth/app-connect/device/decision  (user: standard session, or eligible same-app device session)
//! POST /api/v3/auth/app-connect/token            (public: the code and verifier, or the device code, are the credential)
//! ```
//!
//! The token step is the OAuth 2.0 token endpoint and `device` the RFC 8628
//! device authorization endpoint: both read a form body and answer refusals
//! with the RFC's `{"error"}` 400 rather than the native error envelope. The
//! one native answer there is `device`'s 409 for a server with no HTTPS
//! public address, which only its admin can fix. 5xx still go through the
//! request boundary.

use axum::{
    Json,
    body::{Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::device::{
    DeviceAuthorizationRequest, DeviceAuthorizationResponse, DeviceCodeLookup,
    DeviceConsentDecision, DeviceConsentView,
};
use super::request::ConnectRequest;
use super::token::{
    AppConnectTokenError, AppConnectTokenErrorCode, AppConnectTokenResponse, TokenRequest,
    form_params, is_form,
};
use super::{AppConnectError, AppConnectService, TokenStepError};
use crate::session::login::NO_STORE;
use crate::session::middleware::{CallerChecks, effective_origin};
use crate::session::rate_limit::client_key;
use crate::session::stated::StatedAddresses;
use crate::users::User;
use droppedneedle_kernel::config::TrustedProxies;
use droppedneedle_kernel::error::ApiError;
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::runtime_config::sections::AppConnectCredentialKind;

/// What the confirmation page shows.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct AppConnectRequestView {
    /// The app's id.
    pub client_id: String,
    /// The app's name from the settings.
    pub client_name: String,
    /// The device name the app reported, cleaned up; absent when it sent
    /// none.
    pub device_name: Option<String>,
    /// The kind of credential the user is being asked to approve.
    pub credential_kind: AppConnectCredentialKind,
    /// The label the new credential will carry.
    pub password_name: String,
    /// Allowing replaces an active credential for this user.
    pub replaces_existing: bool,
    /// The user must revoke another credential of this kind before connecting.
    pub at_limit: bool,
    /// Where "Cancel" sends the browser: the app's address with
    /// `error=access_denied`.
    pub cancel_redirect: String,
}

/// The request and the kind of credential displayed by the consent page.
#[derive(Debug, Deserialize, ToSchema)]
pub struct AppConnectAuthorization {
    /// The checked app request.
    #[serde(flatten)]
    pub request: ConnectRequest,
    /// The kind the consent page showed; it must still be the app's.
    pub confirmed_credential_kind: AppConnectCredentialKind,
}

/// Where "Allow" sends the browser.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema, PartialEq, Eq)]
pub struct AppConnectRedirect {
    /// The app's address with the one-time `code` and the `state`.
    pub redirect: String,
}

fn page_error(error: AppConnectError) -> ApiError {
    match error {
        AppConnectError::Off | AppConnectError::UnknownDevice => ApiError::not_found(),
        AppConnectError::UnknownClient => {
            ApiError::invalid_input("This app is not allowed to sign in to this server.")
        }
        AppConnectError::Invalid { reason, redirect } => {
            ApiError::invalid_input(reason).with_details(json!({ "redirect": redirect }))
        }
        AppConnectError::AtLimit(kind) => {
            let credential = match kind {
                AppConnectCredentialKind::AppPassword => "App-password",
                AppConnectCredentialKind::DeviceSession => "Connected device session",
            };
            // `details.at_limit` tells this 409 from a changed registration.
            ApiError::conflict(format!(
                "{credential} limit reached. Revoke one before connecting another app."
            ))
            .with_details(json!({ "at_limit": true }))
        }
        AppConnectError::ConsentChanged => {
            ApiError::conflict("The app's access changed. Review the sign-in request again.")
        }
        AppConnectError::SettingsUnreadable => {
            ApiError::internal("the app_connect settings section does not read")
        }
        AppConnectError::Users(error) => ApiError::from(error),
    }
}

/// Keep the account-specific consent view, one-time codes and credentials out of caches.
fn no_store(status: StatusCode, body: impl Serialize) -> Response {
    let mut response = (status, Json(body)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(NO_STORE));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    response
}

/// What an app connect request asks for, for the confirmation page.
#[utoipa::path(
    get,
    tag = "auth",
    path = "/api/v3/auth/app-connect/request",
    params(ConnectRequest),
    responses(
        (status = 200, description = "The request, checked", body = AppConnectRequestView),
        (status = 400, description = "The app or its address is not listed, or the request is malformed (then `details.redirect` hands the error back to the app)"),
        (status = 404, description = "App connect is off: no app is listed")
    )
)]
pub async fn app_connect_request_handler(
    State(service): State<AppConnectService>,
    User(caller): User,
    ValidQuery(request): ValidQuery<ConnectRequest>,
) -> Result<Response, ApiError> {
    let view = service
        .describe(&caller, &request)
        .await
        .map_err(page_error)?;
    Ok(no_store(StatusCode::OK, view))
}

/// Allow an app connect request: issue its one-time code and answer the
/// address that hands it to the app. Needs a standard session, as creating
/// a credential by hand does.
#[utoipa::path(
    post,
    tag = "auth",
    path = "/api/v3/auth/app-connect/authorize",
    request_body = AppConnectAuthorization,
    responses(
        (status = 200, description = "Where to send the browser; never stored", body = AppConnectRedirect),
        (status = 400, description = "The app or its address is not listed, or the request is malformed"),
        (status = 403, description = "A device session cannot allow this"),
        (status = 404, description = "App connect is off: no app is listed"),
        (status = 409, description = "The account has reached the credential limit or the registered access changed")
    )
)]
pub async fn app_connect_authorize_handler(
    State(service): State<AppConnectService>,
    User(caller): User,
    ValidJson(body): ValidJson<AppConnectAuthorization>,
) -> Result<Response, ApiError> {
    let redirect = service
        .allow(&caller, &body.request, body.confirmed_credential_kind)
        .await
        .map_err(page_error)?;
    Ok(no_store(StatusCode::OK, redirect))
}

/// The OAuth 2.0 token endpoint: trade an app connect code and its PKCE
/// verifier for the credential the user approved. The code is
/// gone after this call, whatever it answers.
#[utoipa::path(
    post,
    tag = "auth",
    path = "/api/v3/auth/app-connect/token",
    request_body(
        content = TokenRequest,
        content_type = "application/x-www-form-urlencoded"
    ),
    responses(
        (status = 200, description = "The new credential, shown once", body = AppConnectTokenResponse),
        (status = 400, description = "The trade is refused, as RFC 6749 section 5.2 names it", body = AppConnectTokenError),
        (status = 429, description = "Too many trades from this address; see `Retry-After`")
    )
)]
pub async fn app_connect_token_handler(
    State(service): State<AppConnectService>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let answer = match TokenRequest::from_form(headers.get(header::CONTENT_TYPE), &body) {
        Ok(TokenRequest::AuthorizationCode(trade)) => service.exchange(trade).await,
        Ok(TokenRequest::DeviceCode(trade)) => service.exchange_device(trade).await,
        Err(error) => Err(TokenStepError::Refused(error)),
    };
    oauth_answer(answer)
}

fn oauth_answer<T: Serialize>(answer: Result<T, TokenStepError>) -> Result<Response, ApiError> {
    match answer {
        Ok(minted) => Ok(no_store(StatusCode::OK, minted)),
        Err(TokenStepError::Refused(error)) => Ok(no_store(
            StatusCode::BAD_REQUEST,
            AppConnectTokenError { error },
        )),
        Err(TokenStepError::SettingsUnreadable) => Err(ApiError::internal(
            "the app_connect settings section does not read",
        )),
        Err(TokenStepError::Users(error)) => Err(ApiError::from(error)),
    }
}

/// The advertised device approval address for this instance.
#[derive(Clone)]
pub struct DeviceVerificationAddress {
    base_path: String,
    stated: StatedAddresses,
    trusted: TrustedProxies,
}

impl DeviceVerificationAddress {
    pub(crate) fn new(base_path: &str, checks: &CallerChecks) -> Self {
        Self {
            base_path: base_path.to_owned(),
            stated: checks.stated.clone(),
            trusted: checks.trusted_proxies.clone(),
        }
    }

    pub(crate) fn verification_uri(&self, request: &Request) -> Option<String> {
        let origin = effective_origin(request, &self.trusted)?;
        // Never turn a caller-selected Host into a link for another device.
        if !origin.is_https() || !self.stated.origins().contains(&origin) {
            return None;
        }
        Some(format!(
            "{prop}{base}/connect/device",
            prop = origin.serialized(),
            base = self.base_path
        ))
    }
}

/// The RFC 8628 device authorization endpoint: start a device grant for an
/// app an admin opted in. Answers the private device code, the short code
/// to show and the approval link on this server's HTTPS public address.
#[utoipa::path(
    post,
    tag = "auth",
    path = "/api/v3/auth/app-connect/device",
    request_body(content = DeviceAuthorizationRequest, content_type = "application/x-www-form-urlencoded"),
    responses(
        (status = 200, description = "Short code and private polling credential", body = DeviceAuthorizationResponse),
        (status = 400, description = "Refused as RFC 6749 section 5.2 names it: a malformed request, an app not opted in (`invalid_client`), or every pending slot taken (`temporarily_unavailable`; start again shortly)", body = AppConnectTokenError),
        (status = 409, description = "The server has no HTTPS public address for this origin; an admin adds it under Settings, Security"),
        (status = 429, description = "Too many starts from this address; see Retry-After")
    )
)]
pub async fn app_connect_device_handler(
    State(service): State<AppConnectService>,
    State(address): State<DeviceVerificationAddress>,
    request: Request,
) -> Result<Response, ApiError> {
    let refused =
        |error| oauth_answer::<DeviceAuthorizationResponse>(Err(TokenStepError::Refused(error)));
    if !is_form(request.headers().get(header::CONTENT_TYPE)) {
        return refused(AppConnectTokenErrorCode::InvalidRequest);
    }
    let Some(verification_uri) = address.verification_uri(&request) else {
        return Err(ApiError::conflict(
            "Add this HTTPS origin under Settings, Security, Public address before linking devices.",
        ));
    };
    let client_address = client_key(&request, &address.trusted);
    let Ok(body) = to_bytes(request.into_body(), 2048).await else {
        return refused(AppConnectTokenErrorCode::InvalidRequest);
    };
    let (client_id, name) = match form_params(&body, ["client_id", "name"]) {
        Ok([Some(client_id), name]) => (client_id, name),
        Ok(_) => return refused(AppConnectTokenErrorCode::InvalidRequest),
        Err(error) => return refused(error),
    };
    oauth_answer(service.start_device(
        DeviceAuthorizationRequest { client_id, name },
        verification_uri,
        client_address,
    ))
}

/// Look up a displayed code in a signed-in approval page.
#[utoipa::path(
    post,
    tag = "auth",
    path = "/api/v3/auth/app-connect/device/request",
    request_body = DeviceCodeLookup,
    responses(
        (status = 200, description = "The app and device to approve", body = DeviceConsentView),
        (status = 401, description = "Sign in to review a device"),
        (status = 403, description = "This session may not approve devices here; open the approval link in a browser"),
        (status = 404, description = "The code is unavailable"),
        (status = 409, description = "The app registration changed"),
        (status = 429, description = "Too many code attempts")
    )
)]
pub async fn app_connect_device_request_handler(
    State(service): State<AppConnectService>,
    User(caller): User,
    ValidJson(body): ValidJson<DeviceCodeLookup>,
) -> Result<Response, ApiError> {
    let view = service
        .device_request(&caller, &body)
        .await
        .map_err(page_error)?;
    Ok(no_store(StatusCode::OK, view))
}

/// Approve or deny the displayed device. No credential is sent to the browser.
#[utoipa::path(
    post,
    tag = "auth",
    path = "/api/v3/auth/app-connect/device/decision",
    request_body = DeviceConsentDecision,
    responses(
        (status = 204, description = "Decision recorded"),
        (status = 401, description = "Sign in to decide a device request"),
        (status = 403, description = "This session may not approve devices here; open the approval link in a browser"),
        (status = 404, description = "The request is unavailable"),
        (status = 409, description = "The app registration changed, or approving would pass the account's device-session limit"),
        (status = 429, description = "Too many code attempts")
    )
)]
pub async fn app_connect_device_decision_handler(
    State(service): State<AppConnectService>,
    User(caller): User,
    ValidJson(body): ValidJson<DeviceConsentDecision>,
) -> Result<Response, ApiError> {
    service
        .decide_device(&caller, &body)
        .await
        .map_err(page_error)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
