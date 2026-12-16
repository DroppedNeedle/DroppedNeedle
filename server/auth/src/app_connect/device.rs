//! Device grants (RFC 8628): the pending pool, the approval page's lookup
//! and decision, and the device's poll.
//!
//! A grant pairs a private `device_code` (32 random bytes, held as its
//! SHA-256, only ever in the device's hands) with a six-character
//! `user_code` from a 32-letter alphabet (30 bits, held as its SHA-256)
//! that a person types or opens from a link. The approval binds to the
//! approver's own account and session (`request_id` is hashed with the
//! session id). A standard session may always decide; a root App Connect
//! device session may decide for another device of its own app when the app's
//! `in_app_approval` setting is on, and the minted session records
//! `approved_by` so it cannot approve further devices. A decided grant leaves
//! the pool on the device's first poll after it, so it trades once.
//!
//! The pool's limits, reclaim rule and the denial-of-service limit it
//! accepts are in the [`super`] module doc.

use std::collections::HashMap;
use std::sync::Mutex;

use droppedneedle_kernel::runtime_config::sections::{AppConnectClient, AppConnectCredentialKind};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::request::{credential_label, device_key, device_name};
use super::token::{AppConnectTokenErrorCode, AppConnectTokenResponse, DeviceTokenRequest};
use super::{AppConnectError, AppConnectService, ConnectedDevice, TokenStepError, token_response};
use crate::session::store::SessionKind;
use crate::session::tokens::{self, TokenError, hash_token, secret_eq};
use crate::users::services::MAX_DEVICE_LABEL_LEN;
use crate::users::{Principal, UsersError, services};

const CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const CODE_LEN: usize = 6;
const EXPIRES_IN: i64 = 300;
const INTERVAL: i64 = 5;
const MAX_PENDING: usize = 256;
const MAX_PENDING_PER_ADDRESS: usize = 8;
const MAX_PENDING_PER_CLIENT: usize = 64;
const RECLAIM_AFTER: i64 = 60;
const CODE_ATTEMPTS: usize = 4;

/// Client registration and optional label at the device authorization endpoint.
#[derive(Deserialize, ToSchema)]
pub struct DeviceAuthorizationRequest {
    /// A client registered by the server administrator.
    pub client_id: String,
    /// Optional human-readable device label.
    pub name: Option<String>,
}

/// A new authorization. Only `user_code` is displayed to the listener.
#[derive(Serialize, ToSchema)]
pub struct DeviceAuthorizationResponse {
    /// Credential held by the requesting device.
    pub device_code: String,
    /// Six characters, formatted for manual entry.
    pub user_code: String,
    /// Page where the person can type the code.
    pub verification_uri: String,
    /// The same page with the code prefilled, suitable for a QR code.
    pub verification_uri_complete: String,
    /// Lifetime in seconds.
    pub expires_in: i64,
    /// Minimum seconds between polls.
    pub interval: i64,
}

/// Find the device the listener sees on their screen.
#[derive(Deserialize, ToSchema)]
pub struct DeviceCodeLookup {
    /// The displayed code, case-insensitive and with optional spacing.
    pub user_code: String,
}

/// The information shown before the listener can approve or deny.
#[derive(Serialize, ToSchema)]
pub struct DeviceConsentView {
    /// Binds the decision to this grant even if a display code is reused.
    pub request_id: String,
    /// The code as shown by the app.
    pub user_code: String,
    /// Configured registration name.
    pub client_name: String,
    /// The optional label provided by the device.
    pub device_name: Option<String>,
    /// Whether this device replaces an existing session.
    pub replaces_existing: bool,
    /// Whether the account must revoke a session before approving.
    pub at_limit: bool,
}

/// A decision made after reviewing the named device.
#[derive(Deserialize, ToSchema)]
pub struct DeviceConsentDecision {
    /// The displayed code.
    pub user_code: String,
    /// The grant displayed on the approval screen.
    pub request_id: String,
    /// Whether the listener explicitly allowed the device.
    pub approved: bool,
}

#[derive(Clone)]
struct Device {
    client: AppConnectClient,
    name: Option<String>,
}

impl Device {
    fn key(&self) -> String {
        device_key(&self.client.client_id, self.name.as_deref())
    }

    fn label(&self) -> String {
        credential_label(
            &self.client.name,
            self.name.as_deref(),
            MAX_DEVICE_LABEL_LEN,
        )
    }
}

enum Decision {
    Pending,
    Approved {
        user_id: String,
        approved_by: Option<String>,
    },
    Denied,
}

enum Approver {
    Standard,
    Companion {
        session_id: String,
        client_id: String,
        device_key: String,
    },
}

impl Approver {
    fn session_id(&self) -> Option<&str> {
        match self {
            Self::Standard => None,
            Self::Companion { session_id, .. } => Some(session_id.as_str()),
        }
    }
}

fn forbidden_device_approver() -> AppConnectError {
    AppConnectError::Users(UsersError::Forbidden {
        message: "This session may not approve this code; open the link in a browser.".to_owned(),
    })
}

fn check_approver_target(approver: &Approver, device: &Device) -> Result<(), AppConnectError> {
    let Approver::Companion {
        client_id,
        device_key,
        ..
    } = approver
    else {
        return Ok(());
    };
    if client_id != &device.client.client_id
        || !device.client.in_app_approval
        || device_key == &device.key()
    {
        return Err(forbidden_device_approver());
    }
    Ok(())
}

struct PendingDevice {
    device: Device,
    address: String,
    reviewed: bool,
    user_code_hash: String,
    request_id: String,
    expires_at: i64,
    interval: i64,
    next_poll: i64,
    decision: Decision,
}

#[derive(Default)]
pub(super) struct PendingDevices(Mutex<HashMap<String, PendingDevice>>);

/// Every pending slot is taken: the device starts again shortly.
const POOL_FULL: TokenStepError =
    TokenStepError::Refused(AppConnectTokenErrorCode::TemporarilyUnavailable);

fn user_code() -> Result<String, TokenError> {
    let mut bytes = [0; CODE_LEN];
    getrandom::fill(&mut bytes).map_err(|_| TokenError::RngUnavailable)?;
    Ok(bytes
        .into_iter()
        .map(|byte| char::from(CODE_ALPHABET[usize::from(byte & 31)]))
        .collect())
}

fn normalize(code: &str) -> Option<String> {
    if code.len() > 16 {
        return None;
    }
    let clean: Vec<u8> = code
        .bytes()
        .filter(|byte| *byte != b'-' && !byte.is_ascii_whitespace())
        .map(|byte| byte.to_ascii_uppercase())
        .collect();
    (clean.len() == CODE_LEN && clean.iter().all(|byte| CODE_ALPHABET.contains(byte)))
        .then(|| clean.into_iter().map(char::from).collect())
}

fn consent_id(request_id: &str, caller: &Principal) -> String {
    hash_token(&format!("{request_id}:{}", caller.session_id()))
}

fn display_code(code: &str) -> String {
    let (left, right) = code.split_at(3);
    format!("{left}-{right}")
}

impl PendingDevices {
    fn issue(
        &self,
        device: Device,
        verification_uri: String,
        address: String,
        now: i64,
    ) -> Result<DeviceAuthorizationResponse, TokenStepError> {
        let mut pending = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        pending.retain(|_, row| row.expires_at > now);
        if pending
            .values()
            .filter(|row| row.address == address)
            .count()
            >= MAX_PENDING_PER_ADDRESS
        {
            return Err(POOL_FULL);
        }
        let same_client =
            |row: &PendingDevice| row.device.client.client_id == device.client.client_id;
        let client_full =
            pending.values().filter(|row| same_client(row)).count() >= MAX_PENDING_PER_CLIENT;
        let reclaim = if client_full || pending.len() >= MAX_PENDING {
            // Keep recently displayed codes usable and preserve any grant already
            // seen by a signed-in approver. Only reclaim an abandoned start.
            let key = pending
                .iter()
                .filter(|(_, row)| {
                    !row.reviewed
                        && matches!(row.decision, Decision::Pending)
                        && row.expires_at <= now.saturating_add(EXPIRES_IN - RECLAIM_AFTER)
                        && (!client_full || same_client(row))
                })
                .min_by_key(|(_, row)| row.expires_at)
                .map(|(key, _)| key.clone())
                .ok_or(POOL_FULL)?;
            Some(key)
        } else {
            None
        };
        let secret = tokens::mint_token().map_err(|error| UsersError::internal(&error))?;
        let request_id = tokens::mint_token().map_err(|error| UsersError::internal(&error))?;
        let (code, user_code_hash) = (0..CODE_ATTEMPTS)
            .map(|_| {
                let code = user_code().map_err(|error| UsersError::internal(&error))?;
                let hash = hash_token(&code);
                Ok::<_, TokenStepError>((code, hash))
            })
            .find(|candidate| match candidate {
                Ok((_, hash)) => !pending.values().any(|row| &row.user_code_hash == hash),
                Err(_) => true,
            })
            .ok_or(POOL_FULL)??;
        if let Some(key) = reclaim {
            pending.remove(&key);
        }
        pending.insert(
            hash_token(&secret),
            PendingDevice {
                device,
                address,
                reviewed: false,
                user_code_hash,
                request_id,
                expires_at: now.saturating_add(EXPIRES_IN),
                interval: INTERVAL,
                next_poll: now.saturating_add(INTERVAL),
                decision: Decision::Pending,
            },
        );
        let user_code = display_code(&code);
        Ok(DeviceAuthorizationResponse {
            device_code: secret,
            verification_uri_complete: format!("{verification_uri}#code={user_code}"),
            verification_uri,
            user_code,
            expires_in: EXPIRES_IN,
            interval: INTERVAL,
        })
    }

    fn peek(&self, raw: &str, now: i64) -> Option<(String, String, Device, String)> {
        let code = normalize(raw)?;
        let hash = hash_token(&code);
        let pending = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        let (key, row) = pending.iter().find(|(_, row)| {
            row.user_code_hash == hash
                && row.expires_at > now
                && matches!(row.decision, Decision::Pending)
        })?;
        Some((
            key.clone(),
            row.request_id.clone(),
            row.device.clone(),
            display_code(&code),
        ))
    }

    fn mark_reviewed(&self, key: &str) {
        let mut pending = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(row) = pending.get_mut(key) {
            row.reviewed = true;
        }
    }

    fn decide(&self, user_code: &str, request_id: &str, decision: Decision, now: i64) -> bool {
        let Some(code) = normalize(user_code) else {
            return false;
        };
        let hash = hash_token(&code);
        let mut pending = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        let Some(row) = pending.values_mut().find(|row| {
            row.user_code_hash == hash
                && row.request_id == request_id
                && row.expires_at > now
                && matches!(row.decision, Decision::Pending)
        }) else {
            return false;
        };
        row.decision = decision;
        true
    }

    /// Answer a poll for `trade` from the app registered as `client` now.
    /// A decided grant leaves the pool here, whatever the answer; it mints
    /// only when the registration is still the one the person approved.
    fn poll(
        &self,
        trade: &DeviceTokenRequest,
        client: &AppConnectClient,
        now: i64,
    ) -> Result<ConnectedDevice, AppConnectTokenErrorCode> {
        use AppConnectTokenErrorCode::*;

        let hash = hash_token(&trade.device_code);
        let mut pending = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        let row = pending.get_mut(&hash).ok_or(InvalidGrant)?;
        if row.expires_at <= now {
            pending.remove(&hash);
            return Err(ExpiredToken);
        }
        if row.device.client.client_id != trade.client_id {
            return Err(InvalidGrant);
        }
        if now < row.next_poll {
            row.interval = row.interval.saturating_add(INTERVAL);
            row.next_poll = now.saturating_add(row.interval);
            return Err(SlowDown);
        }
        row.next_poll = now.saturating_add(row.interval);
        if matches!(row.decision, Decision::Pending) {
            return Err(AuthorizationPending);
        }
        let row = pending.remove(&hash).ok_or(InvalidGrant)?;
        match row.decision {
            Decision::Approved { .. } if &row.device.client != client => Err(InvalidGrant),
            Decision::Approved {
                user_id,
                approved_by,
            } => Ok(ConnectedDevice {
                user_id,
                label: row.device.label(),
                key: row.device.key(),
                approved_by,
            }),
            Decision::Denied => Err(AccessDenied),
            Decision::Pending => Err(AuthorizationPending),
        }
    }
}

impl AppConnectService {
    /// Whether this registration can use a device code.
    pub fn device_authorization(&self, client_id: &str) -> bool {
        self.apps()
            .is_some_and(|apps| apps.device_client(client_id).is_some())
    }

    pub(super) fn start_device(
        &self,
        request: DeviceAuthorizationRequest,
        verification_uri: String,
        address: String,
    ) -> Result<DeviceAuthorizationResponse, TokenStepError> {
        let apps = self.apps().ok_or(TokenStepError::SettingsUnreadable)?;
        let client = apps
            .device_client(&request.client_id)
            .ok_or(TokenStepError::Refused(
                AppConnectTokenErrorCode::InvalidClient,
            ))?;
        let name = request
            .name
            .as_deref()
            .and_then(|name| device_name(name, MAX_DEVICE_LABEL_LEN));
        self.devices.issue(
            Device {
                client: client.clone(),
                name,
            },
            verification_uri,
            address,
            self.users.clock.now_unix(),
        )
    }

    fn confirm_registration(&self, device: &Device) -> Result<(), AppConnectError> {
        let apps = self.apps().ok_or(AppConnectError::SettingsUnreadable)?;
        if apps.device_client(&device.client.client_id) != Some(&device.client) {
            return Err(AppConnectError::ConsentChanged);
        }
        Ok(())
    }

    async fn approver(&self, caller: &Principal) -> Result<Approver, AppConnectError> {
        if caller.session_kind() == SessionKind::Standard {
            return Ok(Approver::Standard);
        }
        if caller.api_key_id().is_some() || caller.session_id().is_empty() {
            return Err(forbidden_device_approver());
        }
        let Some(device_key) = self
            .users
            .sessions
            .companion_approver_key(caller.user_id(), caller.session_id())
            .await
            .map_err(services::store_internal)?
        else {
            return Err(forbidden_device_approver());
        };
        let Some((client_id, _)) = device_key.split_once('/') else {
            return Err(forbidden_device_approver());
        };
        let apps = self.apps().ok_or(AppConnectError::SettingsUnreadable)?;
        if !apps
            .device_client(client_id)
            .is_some_and(|client| client.in_app_approval)
        {
            return Err(forbidden_device_approver());
        }
        Ok(Approver::Companion {
            session_id: caller.session_id().to_owned(),
            client_id: client_id.to_owned(),
            device_key,
        })
    }

    pub(super) async fn device_request(
        &self,
        caller: &Principal,
        body: &DeviceCodeLookup,
    ) -> Result<DeviceConsentView, AppConnectError> {
        let approver = self.approver(caller).await?;
        let now = self.users.clock.now_unix();
        let (key, request_id, device, user_code) = self
            .devices
            .peek(&body.user_code, now)
            .ok_or(AppConnectError::UnknownDevice)?;
        check_approver_target(&approver, &device)?;
        self.confirm_registration(&device)?;
        self.devices.mark_reviewed(&key);
        let (replaces_existing, at_limit) = self
            .users
            .sessions
            .connected_device_status(caller.user_id(), device.key())
            .await
            .map_err(services::store_internal)?;
        Ok(DeviceConsentView {
            request_id: consent_id(&request_id, caller),
            user_code,
            client_name: device.client.name,
            device_name: device.name,
            replaces_existing,
            at_limit,
        })
    }

    pub(super) async fn decide_device(
        &self,
        caller: &Principal,
        body: &DeviceConsentDecision,
    ) -> Result<(), AppConnectError> {
        let approver = self.approver(caller).await?;
        let now = self.users.clock.now_unix();
        let (key, request_id, device, _) = self
            .devices
            .peek(&body.user_code, now)
            .ok_or(AppConnectError::UnknownDevice)?;
        check_approver_target(&approver, &device)?;
        if !secret_eq(&consent_id(&request_id, caller), &body.request_id) {
            return Err(AppConnectError::UnknownDevice);
        }
        self.confirm_registration(&device)?;
        self.devices.mark_reviewed(&key);
        let decision = if body.approved {
            // As on `/connect`: a full allowance refuses here, not at the
            // device's poll, so the grant stays for after a revoke.
            let (_, at_limit) = self
                .users
                .sessions
                .connected_device_status(caller.user_id(), device.key())
                .await
                .map_err(services::store_internal)?;
            if at_limit {
                return Err(AppConnectError::AtLimit(
                    AppConnectCredentialKind::DeviceSession,
                ));
            }
            Decision::Approved {
                user_id: caller.user_id().to_owned(),
                approved_by: approver.session_id().map(str::to_owned),
            }
        } else {
            Decision::Denied
        };
        if self
            .devices
            .decide(&body.user_code, &request_id, decision, now)
        {
            tracing::info!(
                user_id = caller.user_id(), client_id = %device.client.client_id,
                approved = body.approved, "app connect device decision"
            );
            Ok(())
        } else {
            Err(AppConnectError::UnknownDevice)
        }
    }

    pub(super) async fn exchange_device(
        &self,
        trade: DeviceTokenRequest,
    ) -> Result<AppConnectTokenResponse, TokenStepError> {
        use AppConnectTokenErrorCode::{InvalidClient, InvalidGrant};

        let apps = self.apps().ok_or(TokenStepError::SettingsUnreadable)?;
        let client = apps
            .device_client(&trade.client_id)
            .ok_or(TokenStepError::Refused(InvalidClient))?;
        let device = self
            .devices
            .poll(&trade, client, self.users.clock.now_unix())
            .map_err(TokenStepError::Refused)?;
        let user = self
            .users
            .users
            .get_by_id(device.user_id())
            .await
            .map_err(services::store_internal)?
            .ok_or(TokenStepError::Refused(InvalidGrant))?;
        let access_token = self.mint_connected_session(&device).await?;
        Ok(token_response(
            user,
            access_token,
            AppConnectCredentialKind::DeviceSession,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::super::token::DeviceGrantType;
    use super::*;

    const URI: &str = "https://music.example/connect/device";

    fn device(client_id: &str) -> Device {
        Device {
            client: AppConnectClient {
                client_id: client_id.to_owned(),
                ..Default::default()
            },
            name: None,
        }
    }

    #[test]
    fn saturated_pools_reclaim_older_unreviewed_grants_and_keep_reviewed_codes() {
        let full = |result: Result<DeviceAuthorizationResponse, TokenStepError>| {
            matches!(
                result,
                Err(TokenStepError::Refused(
                    AppConnectTokenErrorCode::TemporarilyUnavailable
                ))
            )
        };

        // One address shares its slots across registrations until they expire.
        let grants = PendingDevices::default();
        for n in 0..MAX_PENDING_PER_ADDRESS {
            grants
                .issue(
                    device(&format!("app-{n}")),
                    URI.to_owned(),
                    "a".to_owned(),
                    0,
                )
                .expect("an available address slot");
        }
        assert!(full(grants.issue(
            device("another"),
            URI.to_owned(),
            "a".to_owned(),
            0
        )));
        assert!(
            grants
                .issue(device("another"), URI.to_owned(), "b".to_owned(), 0)
                .is_ok()
        );
        assert!(
            grants
                .issue(
                    device("another"),
                    URI.to_owned(),
                    "a".to_owned(),
                    EXPIRES_IN
                )
                .is_ok()
        );

        let grants = PendingDevices::default();
        let mut issued = Vec::new();
        for n in 0..MAX_PENDING_PER_CLIENT {
            issued.push(
                grants
                    .issue(device("player"), URI.to_owned(), format!("address-{n}"), 0)
                    .expect("an available client slot"),
            );
        }

        let reviewing = &issued[0];
        let (review_key, review_id, _, _) = grants
            .peek(&reviewing.user_code, 1)
            .expect("reviewable code");
        grants.mark_reviewed(&review_key);
        let approved = &issued[1];
        let (_, approval_id, _, _) = grants
            .peek(&approved.user_code, 1)
            .expect("approvable code");
        // Peeking without mark_reviewed leaves a grant reclaimable.
        assert!(grants.peek(&issued[2].user_code, 1).is_some());
        assert!(grants.decide(
            &approved.user_code,
            &approval_id,
            Decision::Approved {
                user_id: "listener".into(),
                approved_by: None,
            },
            1
        ));

        assert!(full(grants.issue(
            device("player"),
            URI.to_owned(),
            "new-address".to_owned(),
            RECLAIM_AFTER - 1
        )));
        grants
            .issue(
                device("other-player"),
                URI.to_owned(),
                "another-address".to_owned(),
                1,
            )
            .expect("the first client cannot reserve the whole pool");
        grants
            .issue(
                device("player"),
                URI.to_owned(),
                "new-address".to_owned(),
                RECLAIM_AFTER,
            )
            .expect("an older code has not been viewed");
        assert!(grants.decide(
            &reviewing.user_code,
            &review_id,
            Decision::Denied,
            RECLAIM_AFTER
        ));
        let trade = DeviceTokenRequest {
            grant_type: DeviceGrantType::DeviceCode,
            device_code: approved.device_code.clone(),
            client_id: "player".into(),
        };
        let client = device("player").client;
        assert_eq!(
            grants
                .poll(&trade, &client, RECLAIM_AFTER)
                .expect("approved code retained")
                .user_id(),
            "listener"
        );
        assert!(matches!(
            grants.poll(&trade, &client, RECLAIM_AFTER),
            Err(AppConnectTokenErrorCode::InvalidGrant)
        ));
    }
}
