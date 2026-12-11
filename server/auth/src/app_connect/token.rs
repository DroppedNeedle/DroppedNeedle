//! The token step's wire shapes: the OAuth 2.0 access token request and its
//! answers (RFC 6749 sections 4.1.3, 5.1 and 5.2, RFC 7636 section 4.5,
//! RFC 8628 section 3.4).
//!
//! The token endpoint and the device authorization endpoint are the two
//! native routes that speak a protocol of their own: app libraries send a
//! form body and read the RFC's error shape, so neither goes through
//! `ValidJson` or the native error envelope. Both read their form with
//! [`form_params`].

use axum::http::HeaderValue;
use droppedneedle_kernel::runtime_config::sections::AppConnectCredentialKind;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// The one grant type the token step trades.
const GRANT_TYPE: &str = "authorization_code";
const DEVICE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// The one body type it reads.
const FORM: &str = "application/x-www-form-urlencoded";

/// The app's code trade, sent form-encoded.
#[derive(Clone, PartialEq, Eq, Deserialize, ToSchema)]
pub struct AppConnectTokenRequest {
    /// Must be `authorization_code`.
    pub grant_type: String,
    /// The one-time code the browser handed back.
    pub code: String,
    /// The return address, exactly as in the authorization request.
    pub redirect_uri: String,
    /// The app's id, as in the authorization request.
    pub client_id: String,
    /// The PKCE verifier the challenge was made from.
    pub code_verifier: String,
}

// The code and verifier are a credential: never printed.
impl std::fmt::Debug for AppConnectTokenRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppConnectTokenRequest")
            .field("grant_type", &self.grant_type)
            .field("redirect_uri", &self.redirect_uri)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

/// The device code grant's `grant_type`: its one value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, ToSchema)]
pub enum DeviceGrantType {
    /// `urn:ietf:params:oauth:grant-type:device_code`.
    #[serde(rename = "urn:ietf:params:oauth:grant-type:device_code")]
    DeviceCode,
}

/// A poll for an RFC 8628 device grant.
#[derive(Deserialize, ToSchema)]
pub struct DeviceTokenRequest {
    /// Always the device code grant; it holds no data, it names the wire field.
    pub grant_type: DeviceGrantType,
    /// The private device code returned at initiation.
    pub device_code: String,
    /// The app's registered client ID.
    pub client_id: String,
}

/// The two supported token trades.
#[derive(Deserialize, ToSchema)]
#[serde(untagged)]
pub enum TokenRequest {
    /// Existing authorization-code exchange with PKCE.
    AuthorizationCode(AppConnectTokenRequest),
    /// Poll a device authorization.
    DeviceCode(DeviceTokenRequest),
}

/// Why a trade was refused, as OAuth names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AppConnectTokenErrorCode {
    /// The body is not a form, or a parameter is missing or repeated.
    InvalidRequest,
    /// No app with this `client_id` is listed.
    InvalidClient,
    /// The code is unknown, used or expired, or does not fit the app,
    /// address or verifier. Every such refusal is this one answer.
    InvalidGrant,
    /// The grant type is neither `authorization_code` nor the device code grant.
    UnsupportedGrantType,
    /// The browser has not decided yet.
    AuthorizationPending,
    /// Increase the time between device polls by five seconds.
    SlowDown,
    /// The listener denied the device.
    AccessDenied,
    /// The device code is no longer available.
    ExpiredToken,
    /// Too many device sign-ins are waiting; start again shortly. Only the
    /// device authorization endpoint answers this, never the token endpoint.
    TemporarilyUnavailable,
}

/// A refused trade (400).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AppConnectTokenError {
    /// What was wrong.
    pub error: AppConnectTokenErrorCode,
}

/// The token type returned by the OAuth token endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum AppConnectTokenType {
    /// The only kind.
    Bearer,
}

/// The credential a trade mints.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AppConnectTokenResponse {
    /// The credential, shown once. A device session authenticates native API requests with Bearer.
    pub access_token: String,
    /// What the credential is: an app password or a native device session.
    pub credential_kind: AppConnectCredentialKind,
    /// Lifetime in seconds for a native device session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<i64>,
    /// Always `Bearer`.
    pub token_type: AppConnectTokenType,
    /// The login name of the user who allowed it.
    pub username: String,
}

impl std::fmt::Debug for AppConnectTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppConnectTokenResponse")
            .field("token_type", &self.token_type)
            .field("credential_kind", &self.credential_kind)
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

impl TokenRequest {
    /// Read a trade from its body. Only a form body is read; a parameter
    /// sent twice is refused and one sent empty counts as missing (RFC 6749
    /// section 3.2). Parameters the step does not use are ignored.
    pub fn from_form(
        content_type: Option<&HeaderValue>,
        body: &[u8],
    ) -> Result<Self, AppConnectTokenErrorCode> {
        use AppConnectTokenErrorCode::{InvalidRequest, UnsupportedGrantType};

        if !is_form(content_type) {
            return Err(InvalidRequest);
        }
        let [
            grant_type,
            code,
            device_code,
            redirect_uri,
            client_id,
            code_verifier,
        ] = form_params(
            body,
            [
                "grant_type",
                "code",
                "device_code",
                "redirect_uri",
                "client_id",
                "code_verifier",
            ],
        )?;
        match grant_type.as_deref() {
            None => return Err(InvalidRequest),
            Some(DEVICE_GRANT_TYPE) => {
                let (Some(device_code), Some(client_id)) = (device_code, client_id) else {
                    return Err(InvalidRequest);
                };
                return Ok(Self::DeviceCode(DeviceTokenRequest {
                    grant_type: DeviceGrantType::DeviceCode,
                    device_code,
                    client_id,
                }));
            }
            Some(GRANT_TYPE) => {}
            Some(_) => return Err(UnsupportedGrantType),
        }
        let (Some(code), Some(redirect_uri), Some(client_id), Some(code_verifier)) =
            (code, redirect_uri, client_id, code_verifier)
        else {
            return Err(InvalidRequest);
        };
        Ok(Self::AuthorizationCode(AppConnectTokenRequest {
            grant_type: GRANT_TYPE.to_owned(),
            code,
            redirect_uri,
            client_id,
            code_verifier,
        }))
    }
}

/// The values of `names` in a form body, in that order. A parameter sent
/// twice is refused, one sent empty counts as missing (RFC 6749 section
/// 3.2), and parameters not named are ignored.
pub(super) fn form_params<const N: usize>(
    body: &[u8],
    names: [&str; N],
) -> Result<[Option<String>; N], AppConnectTokenErrorCode> {
    let mut values: [Option<String>; N] = std::array::from_fn(|_| None);
    for (name, value) in url::form_urlencoded::parse(body) {
        let Some(slot) = names
            .iter()
            .position(|known| *known == name)
            .and_then(|at| values.get_mut(at))
        else {
            continue;
        };
        if slot.is_some() {
            return Err(AppConnectTokenErrorCode::InvalidRequest);
        }
        *slot = Some(value.into_owned());
    }
    Ok(values.map(|value| value.filter(|value| !value.is_empty())))
}

pub(super) fn is_form(content_type: Option<&HeaderValue>) -> bool {
    content_type
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case(FORM))
}
