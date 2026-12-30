//! OIDC login: authorize URL (PKCE S256 plus nonce), callback, exchange-code
//! hand-off.
//!
//! v2 parity: discovery is cached by the production adapter, the PKCE
//! verifier is persisted against the state row, the callback mints the
//! session and returns a 60-second single-use exchange code, and claims
//! normalisation keeps the v2 fallback chain (`name`, `preferred_username`,
//! `nickname`, email local-part, `"OIDC User"`).
//!
//! Tighter than v2: the `id_token` is required and verified (signature
//! against the provider's JWKS, issuer, audience, expiry, nonce) before
//! anything in it is trusted. Userinfo, when the provider has it, fills in
//! profile fields, but only when its `sub` matches the verified token.

use base64::{
    Engine as _,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use droppedneedle_kernel::clock::Clock;
use droppedneedle_kernel::events::{
    EventHub, LibraryChangeReason, LibraryChanged, UserNotice, new_event_id,
};
use droppedneedle_kernel::runtime_config::secret_sections::{
    MAX_OIDC_ROLE_CLAIM_SEGMENTS, is_valid_oidc_role_claim,
};

use super::jwt::{IdTokenError, IdTokenRules, verify_id_token};
use super::oidc_http::{OidcHttp, UserinfoOutcome};
use super::users::{
    FederatedProfile, OidcRoleDirective, RoleSyncPolicy, StoredUser, find_or_create_oidc_user,
};
use super::{FederatedError, json_string};
use crate::sqlite::{FederatedUsers, OidcStates, Sessions};
use crate::users::roles::Role;

/// Discovery document path appended to the issuer.
pub const DISCOVERY_SUFFIX: &str = "/.well-known/openid-configuration";
/// State row lifetime, seconds (v2 `_STATE_TTL`).
pub const STATE_TTL_SECS: u64 = 600;
/// Exchange-code lifetime, seconds (v2 `_CODE_TTL`).
pub const EXCHANGE_TTL_SECS: u64 = 60;
/// Random bytes for states, exchange codes, and PKCE verifiers.
pub const RANDOM_BYTES: usize = 32;

/// OIDC connection settings (typed-config owned; this is the read view).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct OidcConfig {
    /// Master switch.
    pub enabled: bool,
    /// Issuer base URL.
    pub issuer: String,
    /// OAuth client id.
    pub client_id: String,
    /// OAuth client secret; `None` for public clients.
    pub client_secret: Option<String>,
    /// Registered callback URL.
    pub redirect_uri: String,
    /// Space-separated scopes.
    pub scopes: String,
    /// Map OIDC claims/groups to DroppedNeedle roles.
    pub role_mapping_enabled: bool,
    /// Claim name or dot-separated path holding group/role values.
    pub role_claim: String,
    /// Exact group/role values mapped to `trusted`.
    pub trusted_groups: Vec<String>,
    /// Exact group/role values mapped to `admin` (takes precedence over trusted).
    pub admin_groups: Vec<String>,
    /// Sync mapped roles on every sign-in for existing bindings.
    pub role_sync_on_login: bool,
}

impl std::fmt::Debug for OidcConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcConfig")
            .field("enabled", &self.enabled)
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("redirect_uri", &self.redirect_uri)
            .field("scopes", &self.scopes)
            .field("role_mapping_enabled", &self.role_mapping_enabled)
            .field("role_claim", &self.role_claim)
            .field("trusted_groups", &self.trusted_groups)
            .field("admin_groups", &self.admin_groups)
            .field("role_sync_on_login", &self.role_sync_on_login)
            .finish()
    }
}

impl OidcConfig {
    /// Enabled with an issuer and client id: the login page's `oidc` flag.
    pub fn is_usable(&self) -> bool {
        self.enabled && !self.issuer.is_empty() && !self.client_id.is_empty()
    }
}

/// Cached discovery document (production adapter caches per issuer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryDoc {
    /// `issuer` from the document.
    pub issuer: String,
    /// Where browsers are sent.
    pub authorization_endpoint: String,
    /// Where codes are exchanged.
    pub token_endpoint: String,
    /// Where profiles are fetched; `None` means id_token only.
    pub userinfo_endpoint: Option<String>,
    /// Where the provider publishes its signing keys.
    pub jwks_uri: String,
    /// `id_token` algorithms the provider lists; empty means unlisted.
    pub id_token_algs: Vec<String>,
}

/// Tokens from the token endpoint.
#[derive(Clone, PartialEq, Eq)]
pub struct OidcTokens {
    /// Bearer token for userinfo calls.
    pub access_token: String,
    /// Stored for later refresh; may be empty.
    pub refresh_token: String,
    /// Signed identity token; empty when the provider sent none.
    pub id_token: String,
}

impl std::fmt::Debug for OidcTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcTokens")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("id_token", &"[REDACTED]")
            .finish()
    }
}

/// Code-exchange request. The production adapter POSTs this as a form to
/// the token endpoint: `grant_type=authorization_code` plus these fields,
/// `client_secret` only for confidential clients, `code_verifier` always
/// (PKCE was used to start the flow).
#[derive(Clone, PartialEq, Eq)]
pub struct TokenRequest {
    /// Token endpoint URL.
    pub token_endpoint: String,
    /// The authorization code.
    pub code: String,
    /// Must match the authorize call.
    pub redirect_uri: String,
    /// OAuth client id.
    pub client_id: String,
    /// Confidential clients only.
    pub client_secret: Option<String>,
    /// The verifier stored against the state row.
    pub code_verifier: Option<String>,
}

impl std::fmt::Debug for TokenRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenRequest")
            .field("token_endpoint", &self.token_endpoint)
            .field("code", &"[REDACTED]")
            .field("redirect_uri", &self.redirect_uri)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "code_verifier",
                &self.code_verifier.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Raw claim fields before normalisation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawClaims {
    /// Subject; required.
    pub sub: Option<String>,
    /// Email; optional.
    pub email: Option<String>,
    /// The IdP's `email_verified` claim; absent reads as unverified.
    pub email_verified: Option<bool>,
    /// Display name candidates, tried in order.
    pub name: Option<String>,
    /// Display name candidates, tried in order.
    pub preferred_username: Option<String>,
    /// Display name candidates, tried in order.
    pub nickname: Option<String>,
    /// Avatar candidates, tried in order.
    pub picture: Option<String>,
    /// Avatar candidates, tried in order.
    pub avatar: Option<String>,
}

/// Normalised profile: every field resolved, `sub` enforced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcClaims {
    /// Subject; the provider uid.
    pub sub: String,
    /// Lowercased email, or `None` when absent/blank.
    pub email: Option<String>,
    /// True only when the IdP sent `email_verified: true`.
    pub email_verified: bool,
    /// Resolved display name.
    pub name: String,
    /// Avatar URL, or `None` when absent/blank.
    pub thumb: Option<String>,
}

/// One stored exchange code: owning user, raw session token, expiry in
/// unix milliseconds.
type StoredExchange = (String, String, i64);

/// Insert count past which storing a code also sweeps expired ones.
const EXCHANGE_PURGE_THRESHOLD: usize = 1024;

/// Single-use exchange codes bridging the callback and the SPA, held in
/// process. There is no table for these 60-second codes: a restart drops
/// in-flight logins and the SPA restarts the flow cleanly.
///
/// Inserts past [`EXCHANGE_PURGE_THRESHOLD`] entries sweep expired codes so
/// abandoned logins cannot grow the map without bound.
#[derive(Clone)]
pub struct OidcExchangeCodes {
    codes: Arc<Mutex<HashMap<String, StoredExchange>>>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for OidcExchangeCodes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcExchangeCodes").finish_non_exhaustive()
    }
}

impl OidcExchangeCodes {
    /// No codes yet; they expire by `clock`.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            codes: Arc::default(),
            clock,
        }
    }

    /// Keep an exchange code for [`EXCHANGE_TTL_SECS`].
    pub fn store(&self, code: &str, user_id: &str, raw_token: &str) -> Result<(), FederatedError> {
        let now = self.clock.now_ms();
        let expires =
            now.saturating_add(i64::try_from(EXCHANGE_TTL_SECS * 1000).unwrap_or(i64::MAX));
        let mut codes = self
            .codes
            .lock()
            .map_err(|_| FederatedError::StoreUnavailable("exchange store lock".to_owned()))?;
        codes.insert(
            code.to_owned(),
            (user_id.to_owned(), raw_token.to_owned(), expires),
        );
        if codes.len() > EXCHANGE_PURGE_THRESHOLD {
            codes.retain(|_, (_, _, expires)| *expires > now);
        }
        Ok(())
    }

    /// Take and delete an exchange code; `None` means unknown or expired.
    pub fn take(&self, code: &str) -> Result<Option<(String, String)>, FederatedError> {
        let mut codes = self
            .codes
            .lock()
            .map_err(|_| FederatedError::StoreUnavailable("exchange store lock".to_owned()))?;
        let Some((user_id, raw_token, expires)) = codes.remove(code) else {
            return Ok(None);
        };
        if self.clock.now_ms() > expires {
            return Ok(None);
        }
        Ok(Some((user_id, raw_token)))
    }
}

/// The OIDC login service.
#[derive(Clone)]
pub struct OidcLogin {
    users: FederatedUsers,
    idp: OidcHttp,
    states: OidcStates,
    exchanges: OidcExchangeCodes,
    sessions: Sessions,
    clock: Arc<dyn Clock>,
    events: EventHub,
}

impl std::fmt::Debug for OidcLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OidcLogin").finish_non_exhaustive()
    }
}

impl OidcLogin {
    /// Build the service; `clock` dates the id token checks and expires
    /// the exchange codes, and `events` notifies a user when OIDC role sync
    /// changes their role.
    pub fn new(
        users: FederatedUsers,
        idp: OidcHttp,
        states: OidcStates,
        sessions: Sessions,
        clock: Arc<dyn Clock>,
        events: EventHub,
    ) -> Self {
        Self {
            users,
            idp,
            states,
            exchanges: OidcExchangeCodes::new(clock.clone()),
            sessions,
            clock,
            events,
        }
    }

    /// Start a login: discover, mint PKCE + state, return the browser URL.
    /// The nonce is derived from the verifier, so the state row holds
    /// everything the callback needs.
    /// Returns the URL and the state, which the route binds to the browser.
    pub async fn build_authorize_url(
        &self,
        config: &OidcConfig,
    ) -> Result<(String, String), FederatedError> {
        let config = require_config(config)?;
        // A start that would end as the first admin waits for setup's code;
        // it must not reach discovery or keep a state.
        self.users.ensure_first_admin_allowed().await?;
        let doc = self.idp.discover(&config.issuer).await?;
        let verifier = generate_verifier()?;
        let state = generate_state()?;
        self.states.store_state(&state, &verifier).await?;
        let url = authorize_url(
            &doc.authorization_endpoint,
            &config,
            &AuthorizeParams {
                state: &state,
                challenge: &pkce_challenge(&verifier),
                nonce: &nonce_for(&verifier),
            },
        );
        Ok((url, state))
    }

    /// Finish a login: consume state, exchange the code, import the user,
    /// mint a session, and return a single-use exchange code for the SPA.
    pub async fn handle_callback(
        &self,
        config: &OidcConfig,
        code: &str,
        state: &str,
        user_agent: Option<&str>,
    ) -> Result<String, FederatedError> {
        // A paced callback stops before it spends the state: the browser
        // goes back to the sign-in page and the login can be started again.
        self.idp.room_for_callback()?;
        let verifier = self.states.consume_state(state).await?.ok_or_else(|| {
            FederatedError::Authentication("Invalid or expired OIDC state".to_owned())
        })?;
        let config = require_config(config)?;
        let doc = self.idp.discover(&config.issuer).await?;
        let nonce = nonce_for(&verifier);
        let tokens = self
            .idp
            .exchange_code(&TokenRequest {
                token_endpoint: doc.token_endpoint.clone(),
                code: code.to_owned(),
                redirect_uri: config.redirect_uri.clone(),
                client_id: config.client_id.clone(),
                client_secret: config.client_secret.clone(),
                code_verifier: Some(verifier),
            })
            .await?;
        let (mut raw, id_token_map) = self.verified_claims(&config, &doc, &tokens, &nonce).await?;
        let role_directive = if config.role_mapping_enabled {
            let userinfo_map = if let Some(endpoint) = doc.userinfo_endpoint.as_deref() {
                if tokens.access_token.is_empty() {
                    tracing::warn!(
                        "OIDC provider returned an empty access_token while role mapping is enabled"
                    );
                    return Err(FederatedError::ProviderUnavailable(
                        "OIDC userinfo requires an access token".to_owned(),
                    ));
                }
                match self
                    .idp
                    .userinfo(endpoint, &tokens.access_token, true)
                    .await
                {
                    UserinfoOutcome::Failed => {
                        return Err(FederatedError::ProviderUnavailable(
                            "Could not fetch OIDC userinfo for role mapping".to_owned(),
                        ));
                    }
                    UserinfoOutcome::Ok(map) => {
                        let userinfo_raw = raw_claims(&map);
                        if raw.sub.is_none() || userinfo_raw.sub != raw.sub {
                            tracing::warn!(
                                "OIDC userinfo subject differs from id_token while role mapping is enabled"
                            );
                            return Err(FederatedError::Authentication(
                                "OIDC userinfo subject mismatch".to_owned(),
                            ));
                        }
                        raw = merge_userinfo(raw, userinfo_raw);
                        Some(map)
                    }
                }
            } else {
                None
            };
            Some(resolve_role_directive(
                &config,
                userinfo_map.as_ref(),
                &id_token_map,
            ))
        } else {
            if let Some(endpoint) = doc.userinfo_endpoint.as_deref()
                && !tokens.access_token.is_empty()
                && let UserinfoOutcome::Ok(map) = self
                    .idp
                    .userinfo(endpoint, &tokens.access_token, false)
                    .await
            {
                raw = merge_userinfo(raw, raw_claims(&map));
            }
            None
        };
        let claims = normalise_claims(&raw)?;
        let (user, role_changed) = find_or_create_oidc_user(
            &self.users,
            &FederatedProfile {
                provider_uid: claims.sub,
                display_name: claims.name,
                email: claims.email,
                email_verified: claims.email_verified,
                avatar_url: claims.thumb,
                token_json: sealed_token_json(&tokens.access_token, &tokens.refresh_token),
            },
            role_directive,
        )
        .await?;
        if role_changed {
            self.events.notify(
                &user.id,
                UserNotice::LibraryChanged(LibraryChanged {
                    event_id: new_event_id(),
                    reason: LibraryChangeReason::SettingChanged,
                    added: 0,
                    declined: 0,
                    album_id: None,
                    album_title: None,
                }),
            );
        }
        let raw_token = self.sessions.issue_session(&user.id, user_agent).await?;
        let exchange_code = generate_state()?;
        self.exchanges.store(&exchange_code, &user.id, &raw_token)?;
        Ok(exchange_code)
    }

    /// Verify the `id_token` and return both its extracted profile claims and
    /// raw verified JSON payload. A token naming a key the cached set lacks
    /// refreshes the set once (key rotation).
    async fn verified_claims(
        &self,
        config: &OidcConfig,
        doc: &DiscoveryDoc,
        tokens: &OidcTokens,
        nonce: &str,
    ) -> Result<(RawClaims, Map<String, Value>), FederatedError> {
        if tokens.id_token.is_empty() {
            return Err(FederatedError::Authentication(
                "OIDC provider returned no id_token; check that the scopes include openid"
                    .to_owned(),
            ));
        }
        let rules = IdTokenRules {
            issuer: &doc.issuer,
            client_id: &config.client_id,
            client_secret: config.client_secret.as_deref(),
            nonce,
            now_unix: self.clock.now_unix(),
            allowed_algs: &doc.id_token_algs,
        };
        let keys = self.idp.signing_keys(&doc.jwks_uri, false).await?;
        let verified = match verify_id_token(&tokens.id_token, &keys, &rules) {
            Err(IdTokenError::UnknownKey) => {
                let keys = self.idp.signing_keys(&doc.jwks_uri, true).await?;
                verify_id_token(&tokens.id_token, &keys, &rules)
            }
            other => other,
        };
        match verified {
            Ok(claims) => Ok((raw_claims(&claims), claims)),
            Err(error) => {
                tracing::warn!(%error, "OIDC id_token rejected");
                Err(FederatedError::Authentication(error.to_string()))
            }
        }
    }

    /// Swap a single-use exchange code for the user and raw token.
    pub async fn exchange_code(
        &self,
        exchange_code: &str,
    ) -> Result<(StoredUser, String), FederatedError> {
        let (user_id, raw_token) = self.exchanges.take(exchange_code)?.ok_or_else(|| {
            FederatedError::Authentication("Invalid or expired exchange code".to_owned())
        })?;
        let user = self
            .users
            .get_user_by_id(&user_id)
            .await?
            .ok_or_else(|| FederatedError::Authentication("User not found".to_owned()))?;
        Ok((user, raw_token))
    }
}

/// Reject a disabled or half-configured provider.
fn require_config(config: &OidcConfig) -> Result<OidcConfig, FederatedError> {
    if !config.enabled {
        return Err(FederatedError::NotConfigured(
            "OIDC login is not enabled".to_owned(),
        ));
    }
    if config.issuer.is_empty() || config.client_id.is_empty() || config.redirect_uri.is_empty() {
        return Err(FederatedError::NotConfigured(
            "OIDC configuration is incomplete".to_owned(),
        ));
    }
    if config.role_mapping_enabled
        && (!is_valid_oidc_role_claim(&config.role_claim)
            || (config.trusted_groups.is_empty() && config.admin_groups.is_empty()))
    {
        return Err(FederatedError::NotConfigured(
            "OIDC role mapping configuration is incomplete".to_owned(),
        ));
    }
    Ok(config.clone())
}

/// Extract string group/role values from `map` at `path`.
///
/// Checks `path` verbatim first (handling flat names like `"groups"` and
/// literal colon/dotted keys like Zitadel's
/// `"urn:zitadel:iam:org:project:roles"`), then falls back to walking
/// dot-separated nested JSON objects (like Keycloak's `"realm_access.roles"`,
/// up to [`MAX_OIDC_ROLE_CLAIM_SEGMENTS`] segments).
///
/// Returns `None` when the claim is absent, and `Some(values)` when present.
pub fn extract_claim_values(map: &Map<String, Value>, path: &str) -> Option<Vec<String>> {
    let value = lookup_claim(map, path)?;
    Some(match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect(),
        Value::String(s) => vec![s.clone()],
        Value::Object(obj) => obj.keys().cloned().collect(),
        other => {
            tracing::debug!(
                claim = path,
                kind = json_value_kind(other),
                "OIDC role claim has unsupported JSON type"
            );
            Vec::new()
        }
    })
}

fn lookup_claim<'a>(map: &'a Map<String, Value>, path: &str) -> Option<&'a Value> {
    if let Some(direct) = map.get(path) {
        return Some(direct);
    }
    if !path.contains('.') {
        return None;
    }
    let mut segments = path.split('.');
    let first = segments.next()?;
    if first.is_empty() {
        return None;
    }
    let mut current = map.get(first)?;
    let mut count = 1usize;
    for segment in segments {
        count += 1;
        if segment.is_empty() || count > MAX_OIDC_ROLE_CLAIM_SEGMENTS {
            return None;
        }
        current = current.as_object()?.get(segment)?;
    }
    Some(current)
}

fn json_value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Resolve the role directive from verified `userinfo` (preferred when the
/// claim is present) or verified `id_token` claims, using exact case-sensitive
/// matching with `admin > trusted > user` precedence.
fn resolve_role_directive(
    config: &OidcConfig,
    userinfo: Option<&Map<String, Value>>,
    id_token: &Map<String, Value>,
) -> OidcRoleDirective {
    let claim_path = config.role_claim.trim();
    let values = userinfo
        .and_then(|map| extract_claim_values(map, claim_path))
        .or_else(|| extract_claim_values(id_token, claim_path))
        .unwrap_or_default();
    let mapped_role = if values
        .iter()
        .any(|value| config.admin_groups.iter().any(|group| group == value))
    {
        Role::Admin
    } else if values
        .iter()
        .any(|value| config.trusted_groups.iter().any(|group| group == value))
    {
        Role::Trusted
    } else {
        Role::User
    };
    OidcRoleDirective {
        initial_role: mapped_role,
        sync: config.role_sync_on_login.then_some(RoleSyncPolicy {
            target: mapped_role,
            manage_admin: !config.admin_groups.is_empty(),
            manage_trusted: !config.trusted_groups.is_empty(),
        }),
    }
}

/// Per-login values baked into the authorize URL.
#[derive(Debug, Clone, Copy)]
pub struct AuthorizeParams<'a> {
    /// CSRF state, echoed back on the callback.
    pub state: &'a str,
    /// PKCE S256 challenge.
    pub challenge: &'a str,
    /// Replay guard the `id_token` must echo.
    pub nonce: &'a str,
}

/// Build the browser redirect URL. Param order and `+` for spaces match
/// v2 (`urllib.parse.urlencode` insertion order); `nonce` is new and last.
pub fn authorize_url(
    authorization_endpoint: &str,
    config: &OidcConfig,
    params: &AuthorizeParams<'_>,
) -> String {
    let separator = if authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let query = form_query(&[
        ("response_type", "code"),
        ("client_id", &config.client_id),
        ("redirect_uri", &config.redirect_uri),
        ("scope", &config.scopes),
        ("state", params.state),
        ("code_challenge", params.challenge),
        ("code_challenge_method", "S256"),
        ("nonce", params.nonce),
    ]);
    format!("{authorization_endpoint}{separator}{query}")
}

/// The nonce for a login, derived from its PKCE verifier: unpadded
/// base64url of SHA-256 over a fixed label plus the verifier. The verifier
/// never leaves the server, so the nonce cannot be predicted, and the
/// label keeps it distinct from the PKCE challenge.
pub fn nonce_for(verifier: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"droppedneedle-oidc-nonce:");
    digest.update(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest.finalize())
}

/// The pairs as a form-encoded query string, in the order given.
pub fn form_query(pairs: &[(&str, &str)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish()
}

/// S256 challenge for a verifier: unpadded base64url of its SHA-256.
pub fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Fresh PKCE verifier: 32 random bytes, unpadded base64url (43 chars).
pub fn generate_verifier() -> Result<String, FederatedError> {
    let mut bytes = [0u8; RANDOM_BYTES];
    getrandom::fill(&mut bytes).map_err(|_| FederatedError::RngUnavailable)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// Fresh state/exchange code: 32 random bytes, padded base64url (v2
/// `_random_state` parity, 44 chars).
pub fn generate_state() -> Result<String, FederatedError> {
    let mut bytes = [0u8; RANDOM_BYTES];
    getrandom::fill(&mut bytes).map_err(|_| FederatedError::RngUnavailable)?;
    Ok(URL_SAFE.encode(bytes))
}

/// Plaintext token JSON for the store to seal (v2 field names kept).
pub fn sealed_token_json(access_token: &str, refresh_token: &str) -> String {
    format!(
        "{{\"access_token\":{},\"refresh_token\":{}}}",
        json_string(access_token),
        json_string(refresh_token),
    )
}

/// Normalise raw claims. `sub` is required; email is lowercased (blank
/// becomes `None`); the name falls back through `name`,
/// `preferred_username`, `nickname`, the raw email local-part, then
/// `"OIDC User"`; the avatar falls back through `picture`, `avatar`.
pub fn normalise_claims(raw: &RawClaims) -> Result<OidcClaims, FederatedError> {
    let sub = raw.sub.as_deref().unwrap_or("");
    if sub.is_empty() {
        return Err(FederatedError::Authentication(
            "OIDC token missing 'sub' claim".to_owned(),
        ));
    }
    let email_raw = raw.email.as_deref().unwrap_or("");
    let email = email_raw.to_lowercase().trim().to_owned();
    let email = if email.is_empty() { None } else { Some(email) };
    let local_part = email_raw.split('@').next().unwrap_or("");
    let name = [
        raw.name.as_deref(),
        raw.preferred_username.as_deref(),
        raw.nickname.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find(|candidate| !candidate.is_empty())
    .unwrap_or(if local_part.is_empty() {
        "OIDC User"
    } else {
        local_part
    })
    .to_owned();
    let thumb = [raw.picture.as_deref(), raw.avatar.as_deref()]
        .into_iter()
        .flatten()
        .find(|candidate| !candidate.is_empty())
        .map(str::to_owned);
    Ok(OidcClaims {
        sub: sub.to_owned(),
        email,
        email_verified: raw.email_verified == Some(true),
        name,
        thumb,
    })
}

/// Read the claim fields we use from a JSON object (verified `id_token`
/// payload or userinfo answer).
pub fn raw_claims(obj: &Map<String, Value>) -> RawClaims {
    RawClaims {
        sub: str_field(obj, "sub"),
        email: str_field(obj, "email"),
        email_verified: bool_field(obj, "email_verified"),
        name: str_field(obj, "name"),
        preferred_username: str_field(obj, "preferred_username"),
        nickname: str_field(obj, "nickname"),
        picture: str_field(obj, "picture"),
        avatar: str_field(obj, "avatar"),
    }
}

/// Lay userinfo over the verified token claims, field by field. Userinfo
/// for another subject is ignored (OIDC Core 5.3.2). The email and its
/// verified flag always come as a pair from one source, so a verified flag
/// from one never vouches for an address from the other.
fn merge_userinfo(verified: RawClaims, userinfo: RawClaims) -> RawClaims {
    if userinfo.sub != verified.sub {
        tracing::warn!("OIDC userinfo subject differs from the id_token; ignoring userinfo");
        return verified;
    }
    let (email, email_verified) = if userinfo.email.is_some() {
        (userinfo.email, userinfo.email_verified)
    } else {
        (verified.email, verified.email_verified)
    };
    RawClaims {
        sub: verified.sub,
        email,
        email_verified,
        name: userinfo.name.or(verified.name),
        preferred_username: userinfo.preferred_username.or(verified.preferred_username),
        nickname: userinfo.nickname.or(verified.nickname),
        picture: userinfo.picture.or(verified.picture),
        avatar: userinfo.avatar.or(verified.avatar),
    }
}

fn str_field(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)?.as_str().map(str::to_owned)
}

/// A boolean claim; some IdPs send `"true"`/`"false"` strings instead.
fn bool_field(obj: &Map<String, Value>, key: &str) -> Option<bool> {
    match obj.get(key)? {
        Value::Bool(flag) => Some(*flag),
        Value::String(text) => text.parse().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_matches_rfc7636_appendix_b() {
        let challenge = pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn generated_values_match_v2_shapes() {
        let verifier = generate_verifier().unwrap();
        assert_eq!(verifier.len(), 43);
        assert!(
            verifier
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        let state = generate_state().unwrap();
        assert_eq!(state.len(), 44);
        assert!(state.ends_with('='));
    }

    #[test]
    fn exchange_inserts_past_threshold_keep_every_code() {
        let codes = OidcExchangeCodes::new(Arc::new(droppedneedle_kernel::clock::SystemClock));
        for n in 0..EXCHANGE_PURGE_THRESHOLD + 50 {
            codes.store(&format!("code-{n}"), "user-1", "raw").unwrap();
        }
        for n in 0..EXCHANGE_PURGE_THRESHOLD + 50 {
            let taken = codes.take(&format!("code-{n}")).unwrap();
            assert_eq!(taken, Some(("user-1".to_owned(), "raw".to_owned())));
        }
    }
}
