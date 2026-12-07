//! Short-lived RFC 8628 grants. Only the device can trade the private code.

use std::collections::HashMap;
use std::sync::Mutex;

use droppedneedle_kernel::runtime_config::sections::{AppConnectClient, AppConnectCredentialKind};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use super::request::{credential_label, device_key, device_name};
use super::token::{
    AppConnectTokenErrorCode, AppConnectTokenResponse, AppConnectTokenType, DeviceTokenRequest,
};
use super::{AppConnectError, AppConnectService, TokenStepError};
use crate::session::tokens::{self, TokenError, hash_token, secret_eq};
use crate::users::services::MAX_DEVICE_LABEL_LEN;
use crate::users::{Principal, UsersError, services};

const CODE_ALPHABET: &[u8; 32] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const CODE_LEN: usize = 6;
const EXPIRES_IN: i64 = 300;
const INTERVAL: i64 = 5;
const MAX_PENDING: usize = 256;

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
    Approved(String),
    Denied,
}

struct PendingDevice {
    device: Device,
    user_code_hash: String,
    request_id: String,
    expires_at: i64,
    interval: i64,
    next_poll: i64,
    decision: Decision,
}

#[derive(Default)]
pub(super) struct PendingDevices(Mutex<HashMap<String, PendingDevice>>);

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
        now: i64,
    ) -> Result<DeviceAuthorizationResponse, TokenStepError> {
        let secret = tokens::mint_token().map_err(|error| UsersError::internal(&error))?;
        let request_id = tokens::mint_token().map_err(|error| UsersError::internal(&error))?;
        let mut pending = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        pending.retain(|_, row| row.expires_at > now);
        if pending.len() >= MAX_PENDING {
            return Err(TokenStepError::DeviceUnavailable);
        }
        let code = user_code().map_err(|error| UsersError::internal(&error))?;
        let user_code_hash = hash_token(&code);
        if pending
            .values()
            .any(|row| row.user_code_hash == user_code_hash)
        {
            return Err(TokenStepError::DeviceUnavailable);
        }
        pending.insert(
            hash_token(&secret),
            PendingDevice {
                device,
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

    fn lookup(&self, raw: &str, now: i64) -> Option<(String, Device, String)> {
        let code = normalize(raw)?;
        let hash = hash_token(&code);
        let pending = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        let row = pending.values().find(|row| {
            row.user_code_hash == hash
                && row.expires_at > now
                && matches!(row.decision, Decision::Pending)
        })?;
        Some((
            row.request_id.clone(),
            row.device.clone(),
            display_code(&code),
        ))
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

    fn poll(
        &self,
        trade: &DeviceTokenRequest,
        now: i64,
    ) -> Result<(Device, String), AppConnectTokenErrorCode> {
        use AppConnectTokenErrorCode::*;

        let hash = hash_token(&trade.device_code);
        let mut pending = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        let row = pending.get_mut(&hash).ok_or(ExpiredToken)?;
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
        let row = pending.remove(&hash).ok_or(ExpiredToken)?;
        match row.decision {
            Decision::Approved(user_id) => Ok((row.device, user_id)),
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

    pub(super) async fn device_request(
        &self,
        caller: &Principal,
        body: &DeviceCodeLookup,
    ) -> Result<DeviceConsentView, AppConnectError> {
        caller.require_standard_session()?;
        let (request_id, device, user_code) = self
            .devices
            .lookup(&body.user_code, self.users.clock.now_unix())
            .ok_or(AppConnectError::UnknownDevice)?;
        self.confirm_registration(&device)?;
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

    pub(super) fn decide_device(
        &self,
        caller: &Principal,
        body: &DeviceConsentDecision,
    ) -> Result<(), AppConnectError> {
        caller.require_standard_session()?;
        let now = self.users.clock.now_unix();
        let (request_id, device, _) = self
            .devices
            .lookup(&body.user_code, now)
            .ok_or(AppConnectError::UnknownDevice)?;
        if !secret_eq(&consent_id(&request_id, caller), &body.request_id) {
            return Err(AppConnectError::UnknownDevice);
        }
        self.confirm_registration(&device)?;
        let decision = if body.approved {
            Decision::Approved(caller.user_id().to_owned())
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
        let (device, user_id) = self
            .devices
            .poll(&trade, self.users.clock.now_unix())
            .map_err(TokenStepError::Refused)?;
        if &device.client != client {
            return Err(TokenStepError::Refused(InvalidGrant));
        }
        let user = self
            .users
            .users
            .get_by_id(&user_id)
            .await
            .map_err(services::store_internal)?
            .ok_or(TokenStepError::Refused(InvalidGrant))?;
        if !self
            .apps()
            .is_some_and(|apps| apps.device_client(&trade.client_id) == Some(client))
        {
            return Err(TokenStepError::Refused(InvalidGrant));
        }
        let access_token = self
            .mint_connected_session(&user_id, &device.label(), device.key())
            .await?;
        Ok(AppConnectTokenResponse {
            access_token,
            credential_kind: AppConnectCredentialKind::DeviceSession,
            expires_in: Some(tokens::SESSION_MAX_AGE_SECS),
            token_type: AppConnectTokenType::Bearer,
            username: user.username_display.or(user.username).unwrap_or(user.id),
        })
    }
}
