//! The guarded gateway to a plugin's own HTTP routes under `/ext/`.
//!
//! One call: match a declared route, check its auth and pacing, cap the
//! body, hand it to the plugin and pass its answer back.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
};

use droppedneedle_auth::{Admin, Principal};
use droppedneedle_kernel::runtime_config::Live;
use droppedneedle_kernel::runtime_config::sections::{CodeCardsPolicy, CustomCards};

use super::capabilities::routes::ROUTE_BODY_MAX_BYTES;
use super::error::PluginError;
use super::host::PluginHost;
use super::manifest::{Capability, RouteAuth, RouteMethod};
use super::runtime::PluginRouteBody;

/// One pacing bucket: (plugin, caller, method, subpath).
type ExtRateKey = (String, String, String, String);

/// Per-route request pacing: one sliding minute window per key, capped so
/// the map cannot grow without bound.
#[derive(Debug, Default)]
pub struct ExtRateLimiter {
    hits: Mutex<HashMap<ExtRateKey, Vec<Instant>>>,
}

impl ExtRateLimiter {
    /// Empty limiter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a call; `None` when allowed, else Retry-After seconds.
    pub fn check(
        &self,
        plugin: &str,
        principal: &str,
        method: &str,
        subpath: &str,
        limit_per_minute: i64,
    ) -> Option<u64> {
        const WINDOW: Duration = Duration::from_secs(60);
        const CAP: usize = 10_000;
        let now = Instant::now();
        let mut guard = self.hits.lock().ok()?;
        let key = (
            plugin.to_owned(),
            principal.to_owned(),
            method.to_owned(),
            subpath.to_owned(),
        );
        if !guard.contains_key(&key) && guard.len() >= CAP {
            guard.retain(|_, hits| hits.iter().any(|hit| now.duration_since(*hit) < WINDOW));
            while guard.len() >= CAP {
                if let Some(first) = guard.keys().next().cloned() {
                    guard.remove(&first);
                } else {
                    break;
                }
            }
        }
        let hits = guard.entry(key).or_default();
        hits.retain(|hit| now.duration_since(*hit) < WINDOW);
        let limit = limit_per_minute.max(1) as usize;
        if hits.len() >= limit {
            let retry_after = hits
                .first()
                .and_then(|oldest| oldest.checked_add(WINDOW))
                .and_then(|reset| reset.checked_duration_since(now))
                .map(|wait| wait.as_secs() + 1)
                .unwrap_or(1)
                .max(1);
            return Some(retry_after);
        }
        hits.push(now);
        None
    }
}

/// What a plugin's route answered.
#[derive(Debug)]
pub struct ExtAnswer {
    /// The plugin's status, never 404 or 502 (those are errors).
    pub status: StatusCode,
    /// The plugin's JSON body.
    pub body: serde_json::Value,
}

/// One call to a plugin's declared route.
pub struct ExtCall<'a> {
    /// Who is calling.
    pub caller: &'a Principal,
    /// The plugin's name.
    pub plugin: &'a str,
    /// The declared route path.
    pub subpath: &'a str,
    /// The request method.
    pub method: RouteMethod,
    /// The decoded query string.
    pub query: HashMap<String, String>,
    /// The request headers.
    pub headers: &'a HeaderMap,
    /// The request body, not yet read.
    pub body: Body,
}

/// Header sent by the Code Card host bridge when calling `/api/v3/plugins/ext/...`.
pub const CARD_REQUEST_HEADER: &str = "x-dn-card-request";

/// Whether `settings` allow Code Cards to invoke `plugin_name:method:subpath`.
fn card_route_allowed(
    settings: &CustomCards,
    plugin_name: &str,
    method: RouteMethod,
    subpath: &str,
) -> bool {
    if settings.code_cards_policy == CodeCardsPolicy::Off {
        return false;
    }
    let key = format!("{plugin_name}:{}:{subpath}", method.as_str());
    settings
        .allowed_plugin_card_routes
        .iter()
        .any(|allowed| allowed == &key)
}

/// Serve one call to a plugin's declared route.
pub async fn serve(
    host: &PluginHost,
    limiter: &ExtRateLimiter,
    custom_cards: &Live<CustomCards>,
    call: ExtCall<'_>,
) -> Result<ExtAnswer, PluginError> {
    let ExtCall {
        caller,
        plugin: plugin_name,
        subpath,
        method,
        query,
        headers,
        body,
    } = call;
    if plugin_name.is_empty()
        || subpath.is_empty()
        || subpath.starts_with('/')
        || subpath.split('/').any(|part| part == "..")
    {
        return Err(PluginError::InvalidInput {
            message: "Invalid plugin route".to_owned(),
        });
    }
    let is_card_request = headers.contains_key(CARD_REQUEST_HEADER);
    if is_card_request {
        let allowed = custom_cards
            .read()
            .is_some_and(|settings| card_route_allowed(&settings, plugin_name, method, subpath));
        if !allowed {
            return Err(PluginError::Forbidden {
                message: "This plugin route is not enabled for custom cards.".to_owned(),
            });
        }
    }
    let plugin = match host.get(plugin_name) {
        Some(plugin) if plugin.serves(Capability::Publisher) => plugin,
        _ => return Err(PluginError::NotFound),
    };
    let spec = plugin
        .manifest
        .routes
        .iter()
        .find(|route| route.path == subpath && route.method == method);
    let Some(spec) = spec else {
        return Err(PluginError::NotFound);
    };
    if is_card_request && !spec.cards {
        return Err(PluginError::Forbidden {
            message: "This plugin route is not enabled for custom cards.".to_owned(),
        });
    }
    if spec.auth == RouteAuth::Admin {
        Admin::try_from(caller.clone()).map_err(|refused| PluginError::Forbidden {
            message: refused.to_string(),
        })?;
    }
    if let Some(retry_after) = limiter.check(
        plugin_name,
        caller.user_id(),
        method.as_str(),
        subpath,
        spec.rate_limit_per_minute,
    ) {
        return Err(PluginError::RateLimited { retry_after });
    }
    if let Some(declared) = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.trim().parse::<usize>().ok())
        && declared > ROUTE_BODY_MAX_BYTES
    {
        return Err(PluginError::PayloadTooLarge);
    }
    let raw = axum::body::to_bytes(body, ROUTE_BODY_MAX_BYTES + 1)
        .await
        .map_err(|_| PluginError::PayloadTooLarge)?;
    let route_body = if raw.is_empty() {
        PluginRouteBody::Empty
    } else if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&raw) {
        PluginRouteBody::Json(json)
    } else if let Ok(text) = std::str::from_utf8(&raw) {
        PluginRouteBody::Text(text.to_owned())
    } else {
        PluginRouteBody::Empty
    };
    let result = host
        .handle_plugin_route(plugin_name, method.as_str(), subpath, &query, &route_body)
        .await;
    let status =
        StatusCode::from_u16(result.status.max(100) as u16).unwrap_or(StatusCode::BAD_GATEWAY);
    if status == StatusCode::BAD_GATEWAY {
        return Err(PluginError::RouteFailed);
    }
    if status == StatusCode::NOT_FOUND {
        return Err(PluginError::NotFound);
    }
    Ok(ExtAnswer {
        status,
        body: result.body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limiter_opens_after_the_first_call_over_budget() {
        let limiter = ExtRateLimiter::new();
        assert_eq!(limiter.check("p", "u", "GET", "s", 1), None);
        assert!(limiter.check("p", "u", "GET", "s", 1).is_some());
        assert_eq!(limiter.check("p", "u", "GET", "other", 1), None);
    }

    #[test]
    fn card_route_gate_enforces_policy_and_allowlist() {
        let off = CustomCards {
            code_cards_policy: CodeCardsPolicy::Off,
            allowed_plugin_card_routes: vec!["toy:GET:stats".to_owned()],
        };
        assert!(!card_route_allowed(&off, "toy", RouteMethod::Get, "stats"));

        let admins_only = CustomCards {
            code_cards_policy: CodeCardsPolicy::AdminsOnly,
            allowed_plugin_card_routes: vec!["toy:GET:stats".to_owned()],
        };
        assert!(card_route_allowed(
            &admins_only,
            "toy",
            RouteMethod::Get,
            "stats"
        ));
        assert!(!card_route_allowed(
            &admins_only,
            "toy",
            RouteMethod::Post,
            "stats"
        ));
        assert!(!card_route_allowed(
            &admins_only,
            "toy",
            RouteMethod::Get,
            "other"
        ));
    }
}
