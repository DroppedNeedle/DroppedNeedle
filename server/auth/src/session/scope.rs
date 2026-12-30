//! Central API key scope policy.
//!
//! Every request authenticated with an admin-managed API key (`auth_api_keys`)
//! passes through [`check`] inside the session gate, matched against Axum's
//! canonical [`MatchedPath`](axum::extract::MatchedPath) route template.
//! Missing templates fail closed. New credential, security, plugin or mutating
//! `GET` routes join this table so no scope can quietly widen.

use axum::http::Method;

use crate::users::models::ApiKeyScope;

/// Routes denied to ALL API keys, including `full_access`, matched as segment
/// prefixes (`/api/v3/plugins` matches `/api/v3/plugins` and
/// `/api/v3/plugins/...`, never `/api/v3/plugins-extra`).
pub const GLOBAL_DENY_PREFIXES: &[&str] = &[
    "/api/v3/admin/api-keys",
    "/api/v3/auth",
    "/api/v3/me/app-passwords",
    "/api/v3/me/connections",
    "/api/v3/me/shares",
    "/api/v3/jam/guests",
    "/api/v3/admin/users",
    "/api/v3/admin/app-passwords",
    "/api/v3/admin/import",
    "/api/v3/settings/oidc",
    "/api/v3/settings/security",
    "/api/v3/settings/new-accounts",
    "/api/v3/settings/app-connect",
    "/api/v3/settings/public-address",
    "/api/v3/settings/wrapped",
    "/api/v3/settings/jellyfin",
    "/api/v3/settings/plex",
    "/api/v3/settings/navidrome",
    "/api/v3/settings/download-client",
    "/api/v3/settings/download-clients",
    "/api/v3/settings/prowlarr",
    "/api/v3/settings/indexers",
    "/api/v3/settings/appearance",
    "/api/v3/settings/custom-cards",
    "/api/v3/plugins",
    "/api/v3/acquire/lidarr-import",
    "/api/v3/acquire/spotify",
    "/api/v3/custom-cards",
    "/api/v3/admin/custom-cards",
    "/api/v3/admin/card-feeds",
    "/api/v3/admin/layouts",
    "/api/v3/admin/css-themes",
    "/api/v3/admin/backups",
    "/api/v3/admin/scrobble-servers",
    "/api/v3/me/layouts",
    "/api/v3/me/appearance",
    "/api/v3/me/notifications",
    "/api/v3/admin/notifications",
    "/api/v3/settings/notifications",
    "/api/v3/sonos",
    "/api/v3/settings/sonos",
];

/// Exact route templates denied to ALL API keys, including `full_access`.
pub const GLOBAL_DENY_EXACT: &[&str] = &[
    "/api/v3/me/password",
    "/api/v3/me/local-password",
    "/api/v3/me/username",
    "/api/v3/me/email",
    "/api/v3/remotes/{source}/connection",
    "/api/v3/events/stream",
];

/// Strict `GET`/`HEAD` exact route template allowlist for `stats_health` keys.
pub const STATS_HEALTH_ALLOWLIST: &[&str] = &[
    "/api/v3/library/stats",
    "/api/v3/system/health",
    "/api/v3/version",
    "/api/v3/library/activity",
    "/api/v3/downloads/activity-summary",
    "/api/v3/requests/active/count",
    "/api/v3/requests/approvals/count",
    "/api/v3/admin/queue-stats",
    "/api/v3/admin/cache/stats",
    "/api/v3/admin/provider-stats",
    "/api/v3/admin/problems",
    "/api/v3/library/scan/runs/current",
    "/api/v3/cache/sync/status",
];

/// Additional segment prefixes denied to `read_only` keys (sensitive config,
/// setup, backups, or mutating `GET` routes).
pub const READ_ONLY_DENY_PREFIXES: &[&str] = &[
    "/api/v3/settings",
    "/api/v3/acquire/listenbrainz",
    "/api/v3/setup",
];

/// Additional exact route templates denied to `read_only` keys.
pub const READ_ONLY_DENY_EXACT: &[&str] = &[
    "/api/v3/admin/support-bundle",
    "/api/v3/admin/problems/recent",
    "/api/v3/library/management/recovery/diagnostics",
    "/api/v3/library/scan/runs/{id}/diagnostics",
    "/api/v3/library/scan/runs/{id}/failures",
];

/// Whether `scope` allows `method` against canonical route template
/// `matched_path`. Fails closed when `matched_path` is `None`.
#[must_use]
pub fn check(scope: ApiKeyScope, method: &Method, matched_path: Option<&str>) -> bool {
    let Some(path) = matched_path else {
        return false;
    };
    if is_globally_denied(path) {
        return false;
    }
    match scope {
        ApiKeyScope::StatsHealth => {
            is_read_method(method) && STATS_HEALTH_ALLOWLIST.contains(&path)
        }
        ApiKeyScope::ReadOnly => is_read_method(method) && !is_read_only_denied(path),
        ApiKeyScope::FullAccess => true,
    }
}

/// True when `path` is blocked for every API key scope.
#[must_use]
pub fn is_globally_denied(path: &str) -> bool {
    GLOBAL_DENY_EXACT.contains(&path)
        || GLOBAL_DENY_PREFIXES
            .iter()
            .any(|prefix| matches_segment_prefix(path, prefix))
}

/// True when `path` is blocked specifically for `read_only` keys.
#[must_use]
pub fn is_read_only_denied(path: &str) -> bool {
    READ_ONLY_DENY_EXACT.contains(&path)
        || READ_ONLY_DENY_PREFIXES
            .iter()
            .any(|prefix| matches_segment_prefix(path, prefix))
}

fn is_read_method(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD)
}

fn matches_segment_prefix(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_matched_path_fails_closed_for_every_scope() {
        for scope in ApiKeyScope::ALL {
            assert!(!check(scope, &Method::GET, None), "{scope:?}");
            assert!(!check(scope, &Method::POST, None), "{scope:?}");
        }
    }

    #[test]
    fn global_denylist_blocks_all_scopes_including_full_access() {
        let denied = [
            "/api/v3/admin/api-keys",
            "/api/v3/admin/api-keys/{id}",
            "/api/v3/auth/sessions",
            "/api/v3/auth/device-sessions",
            "/api/v3/auth/logout-all",
            "/api/v3/auth/app-connect/authorize",
            "/api/v3/auth/app-connect/device/request",
            "/api/v3/auth/app-connect/device/decision",
            "/api/v3/me/password",
            "/api/v3/me/local-password",
            "/api/v3/me/username",
            "/api/v3/me/email",
            "/api/v3/me/app-passwords",
            "/api/v3/me/app-passwords/{id}",
            "/api/v3/me/connections",
            "/api/v3/me/connections/lastfm",
            "/api/v3/me/shares",
            "/api/v3/me/shares/{share_id}",
            "/api/v3/jam/guests",
            "/api/v3/remotes/{source}/connection",
            "/api/v3/acquire/spotify/auth/url",
            "/api/v3/admin/users",
            "/api/v3/admin/users/{id}/role",
            "/api/v3/admin/app-passwords",
            "/api/v3/admin/import",
            "/api/v3/admin/import/plex",
            "/api/v3/settings/oidc",
            "/api/v3/settings/oidc/verify",
            "/api/v3/settings/security",
            "/api/v3/settings/security/verify-hibp",
            "/api/v3/settings/app-connect",
            "/api/v3/settings/public-address",
            "/api/v3/settings/wrapped",
            "/api/v3/settings/jellyfin",
            "/api/v3/settings/jellyfin/verify",
            "/api/v3/settings/plex",
            "/api/v3/settings/plex/libraries",
            "/api/v3/settings/plex/verify",
            "/api/v3/settings/navidrome",
            "/api/v3/settings/navidrome/verify",
            "/api/v3/settings/download-client/config",
            "/api/v3/settings/download-clients/sabnzbd",
            "/api/v3/settings/prowlarr/config",
            "/api/v3/settings/indexers",
            "/api/v3/settings/appearance",
            "/api/v3/plugins",
            "/api/v3/plugins/install",
            "/api/v3/plugins/ext/{name}/{subpath}",
            "/api/v3/acquire/lidarr-import/config",
            "/api/v3/acquire/spotify/settings",
            "/api/v3/events/stream",
            "/api/v3/settings/custom-cards",
            "/api/v3/custom-cards",
            "/api/v3/custom-cards/{card_id}",
            "/api/v3/custom-cards/feeds",
            "/api/v3/custom-cards/runtime",
            "/api/v3/admin/custom-cards",
            "/api/v3/admin/custom-cards/{card_id}",
            "/api/v3/admin/custom-cards/usage",
            "/api/v3/admin/card-feeds",
            "/api/v3/admin/card-feeds/{slug}",
            "/api/v3/admin/layouts/{page}",
            "/api/v3/admin/layouts/{page}/reset-all",
            "/api/v3/admin/css-themes",
            "/api/v3/admin/css-themes/{theme_id}",
            "/api/v3/admin/backups",
            "/api/v3/admin/backups/{name}/restore-report",
            "/api/v3/admin/scrobble-servers",
            "/api/v3/admin/scrobble-servers/{id}",
            "/api/v3/me/layouts/{page}",
            "/api/v3/me/appearance",
            "/api/v3/me/appearance/css-themes",
            "/api/v3/sonos",
            "/api/v3/sonos/status",
            "/api/v3/settings/sonos",
        ];
        for path in denied {
            for scope in ApiKeyScope::ALL {
                assert!(
                    !check(scope, &Method::GET, Some(path)),
                    "GET {path} must be denied for {scope:?}"
                );
                assert!(
                    !check(scope, &Method::POST, Some(path)),
                    "POST {path} must be denied for {scope:?}"
                );
            }
        }
    }

    #[test]
    fn segment_prefix_does_not_overmatch_sibling_names() {
        assert!(matches_segment_prefix("/api/v3/plugins", "/api/v3/plugins"));
        assert!(matches_segment_prefix(
            "/api/v3/plugins/install",
            "/api/v3/plugins"
        ));
        assert!(!matches_segment_prefix(
            "/api/v3/plugins-extra",
            "/api/v3/plugins"
        ));
        assert!(check(
            ApiKeyScope::FullAccess,
            &Method::GET,
            Some("/api/v3/settings/library")
        ));
        assert!(check(
            ApiKeyScope::FullAccess,
            &Method::PUT,
            Some("/api/v3/settings/library")
        ));
        assert!(check(
            ApiKeyScope::FullAccess,
            &Method::GET,
            Some("/api/v3/library/artists/{id}/appearances")
        ));
        assert!(check(
            ApiKeyScope::ReadOnly,
            &Method::GET,
            Some("/api/v3/library/artists/{id}/appearances")
        ));
    }

    #[test]
    fn stats_health_allows_only_allowlisted_get_and_head() {
        for &path in STATS_HEALTH_ALLOWLIST {
            assert!(check(ApiKeyScope::StatsHealth, &Method::GET, Some(path)));
            assert!(check(ApiKeyScope::StatsHealth, &Method::HEAD, Some(path)));
            assert!(!check(ApiKeyScope::StatsHealth, &Method::POST, Some(path)));
            assert!(!check(
                ApiKeyScope::StatsHealth,
                &Method::DELETE,
                Some(path)
            ));
        }
        for blocked in [
            "/api/v3/library/albums",
            "/api/v3/me",
            "/api/v3/settings/library",
            "/api/v3/admin/problems/recent",
        ] {
            assert!(
                !check(ApiKeyScope::StatsHealth, &Method::GET, Some(blocked)),
                "{blocked}"
            );
        }
    }

    #[test]
    fn read_only_allows_general_reads_and_blocks_mutations_and_sensitive_gets() {
        for allowed in [
            "/api/v3/library/stats",
            "/api/v3/library/albums",
            "/api/v3/me",
            "/api/v3/requests",
            "/api/v3/remotes/{source}/albums",
        ] {
            assert!(check(ApiKeyScope::ReadOnly, &Method::GET, Some(allowed)));
            assert!(check(ApiKeyScope::ReadOnly, &Method::HEAD, Some(allowed)));
            assert!(!check(ApiKeyScope::ReadOnly, &Method::POST, Some(allowed)));
            assert!(!check(ApiKeyScope::ReadOnly, &Method::PUT, Some(allowed)));
            assert!(!check(ApiKeyScope::ReadOnly, &Method::PATCH, Some(allowed)));
            assert!(!check(
                ApiKeyScope::ReadOnly,
                &Method::DELETE,
                Some(allowed)
            ));
        }
        for blocked_get in [
            "/api/v3/settings/library",
            "/api/v3/settings/connect-apps",
            "/api/v3/acquire/lidarr-import/config",
            "/api/v3/acquire/listenbrainz/playlists",
            "/api/v3/acquire/spotify/auth/url",
            "/api/v3/acquire/spotify/settings",
            "/api/v3/admin/backups",
            "/api/v3/admin/backups/{name}/restore-report",
            "/api/v3/admin/css-themes",
            "/api/v3/admin/css-themes/{theme_id}",
            "/api/v3/admin/layouts/{page}",
            "/api/v3/custom-cards",
            "/api/v3/custom-cards/{card_id}",
            "/api/v3/custom-cards/{card_id}/state",
            "/api/v3/admin/support-bundle",
            "/api/v3/admin/problems/recent",
            "/api/v3/setup/found",
            "/api/v3/library/management/recovery/diagnostics",
            "/api/v3/library/scan/runs/{id}/diagnostics",
            "/api/v3/library/scan/runs/{id}/failures",
        ] {
            assert!(
                !check(ApiKeyScope::ReadOnly, &Method::GET, Some(blocked_get)),
                "{blocked_get}"
            );
        }
    }

    #[test]
    fn notifications_routes_denied_to_all_api_key_scopes() {
        for path in [
            "/api/v3/me/notifications",
            "/api/v3/me/notifications/targets/{kind}",
            "/api/v3/me/notifications/events",
            "/api/v3/me/notifications/test",
            "/api/v3/admin/notifications",
            "/api/v3/admin/notifications/{id}",
            "/api/v3/admin/notifications/test/{id}",
            "/api/v3/settings/notifications",
            "/api/v3/settings/notifications/test",
        ] {
            for scope in [
                ApiKeyScope::StatsHealth,
                ApiKeyScope::ReadOnly,
                ApiKeyScope::FullAccess,
            ] {
                for method in [
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::PATCH,
                    Method::DELETE,
                ] {
                    assert!(
                        !check(scope, &method, Some(path)),
                        "{scope:?} {method} {path} must be denied"
                    );
                }
            }
        }
    }
}
