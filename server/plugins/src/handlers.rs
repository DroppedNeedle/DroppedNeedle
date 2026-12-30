//! Thin Axum handlers and route assembly.
//!
//! Every handler answers one route: extract the caller, call the host or
//! service, render. Status mapping lives in the `From<PluginError>` impl
//! for [`ApiError`]. Bodies parse through the kernel's [`ValidJson`].
//!
//! Blocking host mutations (install, update, uninstall) run on the
//! blocking pool; dispatches and ticks stay on the async runtime.

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    Json,
    body::Body,
    extract::{FromRef, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};

use droppedneedle_auth::{Admin, User};
use droppedneedle_kernel::error::{ApiError, Unavailable};
use droppedneedle_kernel::extract::{ValidJson, ValidQuery};
use droppedneedle_kernel::mount::{Routes, routes};
use droppedneedle_kernel::runtime_config::sections::{CodeCardsPolicy, CustomCards};
use droppedneedle_kernel::runtime_config::{ConfigStore, Live};

use super::error::{PluginError, SourceFault};
use super::ext::ExtCall;
pub use super::ext::ExtRateLimiter;
use super::host::{LoadedPlugin, PluginHost, UninstallError, UpdateError};
use super::install::{
    InstallError, StagedPlugin, TRUST_WARNING, parse_source, resolve, resolve_pinned, stage,
};
use super::manifest::{Capability, RouteAuth, RouteMethod};
use super::models::{
    PluginCardRouteView, PluginCardRoutesResponse, PluginInfo, PluginInstallInfo,
    PluginInstallPreview, PluginInstallRequest, PluginListResponse, PluginRuntimeInfo,
    PluginSettingFieldInfo, PluginSourceUpdateRequest, PluginSourceUpdateResponse,
    PluginSourcesResponse, PluginUpdateRequest, StatusMessage,
};
use super::ticks::PluginTickLoops;
use super::{ext, panel};

/// Plugin-route dependencies.
#[derive(Clone)]
pub struct PluginsDeps {
    /// The plugin host.
    pub host: Arc<PluginHost>,
    /// Config store for masked settings reads.
    pub config: Arc<ConfigStore>,
    /// What installs and updates read GitHub through.
    pub github: droppedneedle_providers::github::GitHubRepos,
    /// Tick-loop rebuilds, synced after every mutation.
    pub tick_sync: Arc<PluginTickLoops>,
    /// `/ext/` rate limiter.
    pub ext_limiter: Arc<ExtRateLimiter>,
    /// Live custom-card policy and plugin card-route allowlist.
    pub custom_cards: Live<CustomCards>,
    /// Wall time, stamped on install records.
    pub clock: Arc<dyn droppedneedle_kernel::clock::Clock>,
}

fn map_install(error: InstallError) -> PluginError {
    match error {
        InstallError::Io(reason) => PluginError::internal(reason),
        InstallError::Denied => PluginError::Source(SourceFault::Refused),
        InstallError::RateLimited { retry_after } => {
            PluginError::Source(SourceFault::RateLimited { retry_after })
        }
        InstallError::Download => PluginError::Source(SourceFault::Unreachable),
        InstallError::Unreadable => PluginError::Source(SourceFault::Unreadable),
        refused @ (InstallError::NoReleasesNow
        | InstallError::RepositoryReplaced
        | InstallError::PreviewStale) => PluginError::Conflict {
            message: refused.to_string(),
        },
        other => PluginError::InvalidInput {
            message: other.to_string(),
        },
    }
}

/// One plugin as the admin UI sees it, secrets masked.
fn plugin_info_from(
    host: &PluginHost,
    config: &ConfigStore,
    plugin: &LoadedPlugin,
    dropped_events: &HashMap<String, u64>,
) -> Result<PluginInfo, PluginError> {
    let manifest = &plugin.manifest;
    let stored = config
        .get_plugin_masked(&manifest.name, &manifest.secret_keys())
        .map_err(|error| PluginError::internal(&error))?;
    let mut values = HashMap::new();
    for field in &manifest.settings {
        values.insert(
            field.key.clone(),
            stored.settings.get(&field.key).cloned().unwrap_or_default(),
        );
    }
    let mut sources = Vec::new();
    let mut targets = Vec::new();
    for cap in &manifest.capability_configs {
        if !cap.source.is_empty() && !sources.contains(&cap.source) {
            sources.push(cap.source.clone());
        }
        if !cap.target_source.is_empty() && !targets.contains(&cap.target_source) {
            targets.push(cap.target_source.clone());
        }
    }
    let runtime = plugin.runtime_status().map(|status| PluginRuntimeInfo {
        state: status.state,
        restarts: status.restarts,
        last_error: status.last_error,
        implemented_capabilities: status.implemented,
        dropped_events: dropped_events.get(&manifest.name).copied().unwrap_or(0),
        health: plugin.health(),
        library_refusal: host.library_refusal(&manifest.name),
    });
    let install = plugin
        .install_record
        .as_ref()
        .map(|record| PluginInstallInfo {
            repository_url: record.repository_url.clone(),
            repository: record.repository.clone(),
            ref_kind: record.ref_kind,
            reference: record.reference.clone(),
            commit: record.commit.clone(),
            installed_at: record.installed_at,
        });
    Ok(PluginInfo {
        name: manifest.name.clone(),
        display_name: manifest.display_name.clone(),
        version: manifest.version.clone(),
        enabled: plugin.enabled,
        capabilities: manifest.capabilities.clone(),
        active_capabilities: plugin.active_capabilities.clone(),
        description: manifest.description.clone(),
        author: manifest.author.clone(),
        homepage: manifest.homepage.clone(),
        error: plugin.error.clone(),
        settings_fields: manifest
            .settings
            .iter()
            .map(|field| PluginSettingFieldInfo {
                key: field.key.clone(),
                label: field.label.clone(),
                help: field.help.clone(),
                secret: field.secret,
            })
            .collect(),
        settings_values: values,
        ui_entry: manifest.ui_entry.clone(),
        ui_pages: manifest.ui_pages.clone(),
        ui_external_url: manifest.ui_external_url.clone(),
        sources,
        targets,
        permissions: manifest.permissions(),
        runtime,
        install,
    })
}

/// One plugin looked up by name, secrets masked.
fn plugin_info(
    host: &PluginHost,
    config: &ConfigStore,
    name: &str,
) -> Result<PluginInfo, PluginError> {
    let plugin = host.get(name).ok_or(PluginError::NotFound)?;
    let dropped = host.dropped_event_counts();
    plugin_info_from(host, config, &plugin, &dropped)
}

// ---------------------------------------------------------------------------
// Admin plugin routes
// ---------------------------------------------------------------------------

/// List every discovered plugin, secrets masked.
#[utoipa::path(
    get,
    tag = "plugins",
    path = "/api/v3/plugins",
    responses(
        (status = 200, description = "Plugin listing", body = PluginListResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
    )
)]
pub async fn list_plugins(
    State(deps): State<PluginsDeps>,
    _admin: Admin,
) -> Result<Json<PluginListResponse>, ApiError> {
    let loaded = deps.host.list_plugins().await;
    let dropped = deps.host.dropped_event_counts();
    let mut plugins = Vec::with_capacity(loaded.len());
    for plugin in &loaded {
        plugins.push(plugin_info_from(
            deps.host.as_ref(),
            deps.config.as_ref(),
            plugin,
            &dropped,
        )?);
    }
    Ok(Json(PluginListResponse { plugins }))
}

/// Resolve and download one install request without installing it,
/// pinned to the commit when a preview named it.
async fn stage_request(
    deps: &PluginsDeps,
    request: &PluginInstallRequest,
) -> Result<StagedPlugin, PluginError> {
    let url = &request.repository_url;
    let reference = request.reference.as_deref();
    let pin = request
        .commit
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let resolved = match (pin, request.ref_kind, reference) {
        // The reference a preview showed says what the URL resolved to; it
        // does not override the URL.
        (Some(pin), Some(kind), Some(reference)) => {
            let source = parse_source(url, None).map_err(map_install)?;
            resolve_pinned(&deps.github, source, pin, Some((kind, reference))).await
        }
        (Some(pin), ..) => {
            let source = parse_source(url, reference).map_err(map_install)?;
            resolve_pinned(&deps.github, source, pin, None).await
        }
        (None, ..) => {
            let source = parse_source(url, reference).map_err(map_install)?;
            resolve(&deps.github, source).await
        }
    }
    .map_err(map_install)?;
    stage(&deps.github, resolved).await.map_err(map_install)
}

/// Write a staged plugin to disk off the async workers, then re-sync ticks.
async fn install_staged(deps: &PluginsDeps, staged: StagedPlugin) -> Result<String, PluginError> {
    let host = Arc::clone(&deps.host);
    let installed_at = deps.clock.now_unix();
    let name = tokio::task::spawn_blocking(move || host.install_staged(&staged, installed_at))
        .await
        .map_err(|error| PluginError::internal(&error))?
        .map_err(map_install)?;
    deps.tick_sync.sync_host(&deps.host).await;
    Ok(name)
}

/// Show what installing a repository would bring in: the manifest, the
/// permissions it asks for, the exact commit, and the trust warning.
/// Downloads and validates; writes nothing.
#[utoipa::path(
    post,
    tag = "plugins",
    path = "/api/v3/plugins/install/preview",
    request_body = PluginInstallRequest,
    responses(
        (status = 200, description = "What would be installed", body = PluginInstallPreview),
        (status = 400, description = "Not a usable plugin repository"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 502, description = "GitHub refused the request, could not be reached, or sent an unreadable answer"),
        (status = 503, description = "GitHub is rate limiting this server"),
    )
)]
pub async fn preview_plugin_install(
    State(deps): State<PluginsDeps>,
    _admin: Admin,
    ValidJson(body): ValidJson<PluginInstallRequest>,
) -> Result<Json<PluginInstallPreview>, ApiError> {
    let unpinned = PluginInstallRequest {
        commit: None,
        ..body
    };
    let staged = stage_request(&deps, &unpinned).await?;
    let manifest = &staged.manifest;
    let installed_version = deps
        .host
        .get(&manifest.name)
        .filter(|plugin| plugin.error.is_none() || !plugin.manifest.version.is_empty())
        .map(|plugin| plugin.manifest.version);
    Ok(Json(PluginInstallPreview {
        name: manifest.name.clone(),
        display_name: manifest.display_name.clone(),
        version: manifest.version.clone(),
        description: manifest.description.clone(),
        author: manifest.author.clone(),
        homepage: manifest.homepage.clone(),
        capabilities: manifest.capabilities.clone(),
        permissions: manifest.permissions(),
        repository: format!(
            "{}/{}",
            staged.resolved.source.owner, staged.resolved.source.repo
        ),
        ref_kind: staged.resolved.ref_kind,
        reference: staged.resolved.reference.clone(),
        commit: staged.resolved.commit.clone(),
        installed_version,
        warning: TRUST_WARNING.to_owned(),
    }))
}

/// Install a plugin from a public GitHub repository, pinned to an exact
/// commit. The code is stored, never run: the plugin arrives disabled and
/// an admin must enable it. Reinstalling over an installed plugin replaces
/// its code and keeps its settings.
#[utoipa::path(
    post,
    tag = "plugins",
    path = "/api/v3/plugins/install",
    request_body = PluginInstallRequest,
    responses(
        (status = 201, description = "Installed plugin", body = PluginInfo),
        (status = 400, description = "Not a usable plugin repository"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 409, description = "The repository moved since the preview"),
        (status = 502, description = "GitHub refused the request, could not be reached, or sent an unreadable answer"),
        (status = 503, description = "GitHub is rate limiting this server"),
    )
)]
pub async fn install_plugin(
    State(deps): State<PluginsDeps>,
    _admin: Admin,
    ValidJson(body): ValidJson<PluginInstallRequest>,
) -> Result<(StatusCode, Json<PluginInfo>), ApiError> {
    let staged = stage_request(&deps, &body).await?;
    let name = install_staged(&deps, staged).await?;
    let info = plugin_info(deps.host.as_ref(), deps.config.as_ref(), &name)?;
    Ok((StatusCode::CREATED, Json(info)))
}

/// Update one installed plugin from the GitHub repository it came from.
/// A plugin installed from releases moves to the latest release, a branch
/// to its tip; a pinned one moves only when a new ref is given. An update
/// never switches the kind of install by itself, and never installs from a
/// repository GitHub knows by another id. Settings and data stay.
#[utoipa::path(
    post,
    tag = "plugins",
    path = "/api/v3/plugins/{name}/update",
    request_body = PluginSourceUpdateRequest,
    params(("name" = String, Path, description = "Plugin name")),
    responses(
        (status = 200, description = "Update outcome", body = PluginSourceUpdateResponse),
        (status = 400, description = "No GitHub source, or not a usable plugin"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown plugin"),
        (status = 409, description = "The repository moved since the preview, was replaced, or has no releases now"),
        (status = 502, description = "GitHub refused the request, could not be reached, or sent an unreadable answer"),
        (status = 503, description = "GitHub is rate limiting this server"),
    )
)]
pub async fn update_plugin_from_source(
    State(deps): State<PluginsDeps>,
    _admin: Admin,
    Path(name): Path<String>,
    ValidJson(body): ValidJson<PluginSourceUpdateRequest>,
) -> Result<Json<PluginSourceUpdateResponse>, ApiError> {
    deps.host.get(&name).ok_or(PluginError::NotFound)?;
    let record = deps
        .host
        .install_record(&name)
        .ok_or_else(|| map_install(InstallError::NoSource))?;
    let source = record
        .update_source(body.reference.as_deref())
        .map_err(map_install)?;
    let resolved = resolve(&deps.github, source).await.map_err(map_install)?;
    record.same_repository(&resolved).map_err(map_install)?;
    if let Some(expected) = body
        .commit
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        && !expected.eq_ignore_ascii_case(&resolved.commit)
    {
        return Err(ApiError::conflict(
            "The repository changed since the preview. Preview it again to see what would be installed",
        ));
    }
    let repository_id = resolved.repository_id;
    let updated = resolved.commit != record.commit;
    // The same commit holds the same code, so its archive is not fetched.
    if updated {
        let staged = stage(&deps.github, resolved).await.map_err(map_install)?;
        if staged.manifest.name != name {
            return Err(ApiError::invalid_input(format!(
                "That repository now holds a plugin named '{}', not '{name}'",
                staged.manifest.name
            )));
        }
        install_staged(&deps, staged).await?;
    } else if record.repository_id.is_none() {
        let host = Arc::clone(&deps.host);
        let plugin_name = name.clone();
        tokio::task::spawn_blocking(move || host.keep_repository_id(&plugin_name, repository_id))
            .await
            .map_err(|error| PluginError::internal(&error))?
            .map_err(map_install)?;
    }
    let plugin = plugin_info(deps.host.as_ref(), deps.config.as_ref(), &name)?;
    Ok(Json(PluginSourceUpdateResponse { updated, plugin }))
}

/// Save one plugin's enable switch plus its settings.
#[utoipa::path(
    put,
    tag = "plugins",
    path = "/api/v3/plugins/{name}",
    request_body = PluginUpdateRequest,
    params(("name" = String, Path, description = "Plugin name")),
    responses(
        (status = 200, description = "Updated plugin", body = PluginInfo),
        (status = 400, description = "Bad request body"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown plugin"),
    )
)]
pub async fn update_plugin(
    State(deps): State<PluginsDeps>,
    _admin: Admin,
    Path(name): Path<String>,
    ValidJson(body): ValidJson<PluginUpdateRequest>,
) -> Result<Json<PluginInfo>, ApiError> {
    let host = Arc::clone(&deps.host);
    let saved = tokio::task::spawn_blocking(move || {
        host.update_settings(&name, body.enabled, body.settings)
    })
    .await
    .map_err(|error| PluginError::internal(&error))?;
    match saved {
        Ok(plugin) => {
            deps.tick_sync.sync_host(&deps.host).await;
            Ok(Json(plugin_info(
                deps.host.as_ref(),
                deps.config.as_ref(),
                &plugin.manifest.name,
            )?))
        }
        Err(UpdateError::NotFound) => Err(ApiError::not_found()),
        Err(UpdateError::InvalidInput(message)) => Err(ApiError::invalid_input(message)),
        Err(UpdateError::StoreFailed(reason)) => Err(ApiError::internal(reason)),
        Err(UpdateError::Busy(reason)) => {
            Err(ApiError::unavailable(Unavailable::ServerBusy, reason))
        }
    }
}

/// Remove one plugin's folder. Its saved settings stay in config, so a
/// reinstall picks them back up.
#[utoipa::path(
    delete,
    tag = "plugins",
    path = "/api/v3/plugins/{name}",
    params(("name" = String, Path, description = "Plugin name")),
    responses(
        (status = 200, description = "Uninstall receipt", body = StatusMessage),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown plugin"),
    )
)]
pub async fn uninstall_plugin(
    State(deps): State<PluginsDeps>,
    _admin: Admin,
    Path(name): Path<String>,
) -> Result<Json<StatusMessage>, ApiError> {
    let host = Arc::clone(&deps.host);
    let removed = tokio::task::spawn_blocking({
        let name = name.clone();
        move || host.uninstall(&name)
    })
    .await
    .map_err(|error| PluginError::internal(&error))?;
    match removed {
        Ok(()) => {
            deps.tick_sync.sync_host(&deps.host).await;
            Ok(Json(StatusMessage {
                status: "ok".to_owned(),
                message: format!("Removed {name}"),
            }))
        }
        Err(UninstallError::NotFound) => Err(ApiError::not_found()),
    }
}

/// List enabled plugin acquisition sources. Any authenticated user may
/// read this; only admins manage plugins.
#[utoipa::path(
    get,
    tag = "plugins",
    path = "/api/v3/plugins/sources",
    responses(
        (status = 200, description = "Plugin sources", body = PluginSourcesResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_plugin_sources(
    State(deps): State<PluginsDeps>,
    _user: User,
) -> Json<PluginSourcesResponse> {
    Json(PluginSourcesResponse {
        sources: deps.host.plugin_sources(),
    })
}

/// List enabled publisher plugin routes that opted in with `cards = true`.
///
/// Admins see every `cards = true` route across enabled publisher plugins with
/// its current `allowed` flag for Settings toggles. Non-admins see only routes
/// with `auth = "user"` that are also enabled in
/// `custom_cards.allowed_plugin_card_routes` while `code_cards_policy != off`.
#[utoipa::path(
    get,
    tag = "plugins",
    path = "/api/v3/plugins/card-routes",
    responses(
        (status = 200, description = "Plugin routes visible to custom cards", body = PluginCardRoutesResponse),
        (status = 401, description = "Not authenticated"),
    )
)]
pub async fn list_plugin_card_routes(
    State(deps): State<PluginsDeps>,
    User(caller): User,
) -> Json<PluginCardRoutesResponse> {
    let Some(settings) = deps.custom_cards.read() else {
        return Json(PluginCardRoutesResponse { routes: Vec::new() });
    };
    let is_admin = caller.is_admin();
    if !is_admin && settings.code_cards_policy == CodeCardsPolicy::Off {
        return Json(PluginCardRoutesResponse { routes: Vec::new() });
    }
    let mut routes = Vec::new();
    for plugin in deps.host.serving(Capability::Publisher) {
        let manifest = &plugin.manifest;
        for spec in &manifest.routes {
            if !spec.cards {
                continue;
            }
            let key = format!("{}:{}:{}", manifest.name, spec.method.as_str(), spec.path);
            let allowed = settings
                .allowed_plugin_card_routes
                .iter()
                .any(|entry| entry == &key);
            if !is_admin && (spec.auth != RouteAuth::User || !allowed) {
                continue;
            }
            routes.push(PluginCardRouteView {
                key,
                plugin: manifest.name.clone(),
                display_name: manifest.display_name.clone(),
                method: spec.method,
                path: spec.path.clone(),
                description: spec.description.clone(),
                auth: spec.auth,
                rate_limit_per_minute: spec.rate_limit_per_minute,
                allowed,
            });
        }
    }
    routes.sort_by(|left, right| left.key.cmp(&right.key));
    Json(PluginCardRoutesResponse { routes })
}

// ---------------------------------------------------------------------------
// Guarded plugin HTTP under /ext/
// ---------------------------------------------------------------------------

/// Serve one declared plugin GET route.
#[utoipa::path(
    get,
    tag = "plugins",
    path = "/api/v3/plugins/ext/{name}/{subpath}",
    params(
        ("name" = String, Path, description = "Plugin name"),
        ("subpath" = String, Path, description = "Declared route subpath"),
    ),
    responses(
        (status = 200, description = "Plugin answer"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown plugin or route"),
        (status = 429, description = "Too many requests"),
    )
)]
pub async fn plugin_ext_get(
    State(deps): State<PluginsDeps>,
    User(caller): User,
    Path((name, subpath)): Path<(String, String)>,
    ValidQuery(query): ValidQuery<HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let call = ExtCall {
        caller: &caller,
        plugin: &name,
        subpath: &subpath,
        method: RouteMethod::Get,
        query,
        headers: &headers,
        body,
    };
    let answer = ext::serve(&deps.host, &deps.ext_limiter, &deps.custom_cards, call).await?;
    Ok((answer.status, Json(answer.body)).into_response())
}

/// Serve one declared plugin POST route.
#[utoipa::path(
    post,
    tag = "plugins",
    path = "/api/v3/plugins/ext/{name}/{subpath}",
    params(
        ("name" = String, Path, description = "Plugin name"),
        ("subpath" = String, Path, description = "Declared route subpath"),
    ),
    responses(
        (status = 200, description = "Plugin answer"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown plugin or route"),
        (status = 413, description = "Request body too large"),
        (status = 429, description = "Too many requests"),
    )
)]
pub async fn plugin_ext_post(
    State(deps): State<PluginsDeps>,
    User(caller): User,
    Path((name, subpath)): Path<(String, String)>,
    ValidQuery(query): ValidQuery<HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let call = ExtCall {
        caller: &caller,
        plugin: &name,
        subpath: &subpath,
        method: RouteMethod::Post,
        query,
        headers: &headers,
        body,
    };
    let answer = ext::serve(&deps.host, &deps.ext_limiter, &deps.custom_cards, call).await?;
    Ok((answer.status, Json(answer.body)).into_response())
}

/// Serve one declared plugin DELETE route.
#[utoipa::path(
    delete,
    tag = "plugins",
    path = "/api/v3/plugins/ext/{name}/{subpath}",
    params(
        ("name" = String, Path, description = "Plugin name"),
        ("subpath" = String, Path, description = "Declared route subpath"),
    ),
    responses(
        (status = 200, description = "Plugin answer"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown plugin or route"),
        (status = 429, description = "Too many requests"),
    )
)]
pub async fn plugin_ext_delete(
    State(deps): State<PluginsDeps>,
    User(caller): User,
    Path((name, subpath)): Path<(String, String)>,
    ValidQuery(query): ValidQuery<HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let call = ExtCall {
        caller: &caller,
        plugin: &name,
        subpath: &subpath,
        method: RouteMethod::Delete,
        query,
        headers: &headers,
        body,
    };
    let answer = ext::serve(&deps.host, &deps.ext_limiter, &deps.custom_cards, call).await?;
    Ok((answer.status, Json(answer.body)).into_response())
}

// ---------------------------------------------------------------------------
// Plugin panel page
// ---------------------------------------------------------------------------

/// Serve one enabled plugin's settings panel as a page for the admin UI to
/// frame: a fixed wrapper with the plugin's panel script inlined. Admin-only.
/// The entry path resolves inside the plugin's own directory; anything
/// escaping it reads as missing.
#[utoipa::path(
    get,
    tag = "plugins",
    path = "/api/v3/plugins/{name}/ui/panel",
    params(("name" = String, Path, description = "Plugin name")),
    responses(
        (status = 200, description = "Panel page", content_type = "text/html"),
        (status = 304, description = "Not modified"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Admin role required"),
        (status = 404, description = "Unknown plugin or panel"),
    )
)]
pub async fn plugin_panel_page(
    State(deps): State<PluginsDeps>,
    _admin: Admin,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let if_none_match = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let answer = panel::serve(&deps.host, &deps.config, &name, if_none_match).await?;
    let builder = Response::builder()
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_SECURITY_POLICY, answer.policy)
        .header(
            header::CACHE_CONTROL,
            "private, max-age=60, must-revalidate",
        )
        .header(header::ETAG, answer.etag)
        .header(header::LAST_MODIFIED, answer.last_modified);
    let rendered = match answer.page {
        Some(page) => builder.status(StatusCode::OK).body(Body::from(page)),
        None => builder.status(StatusCode::NOT_MODIFIED).body(Body::empty()),
    };
    Ok(rendered.map_err(|error| PluginError::internal(&error))?)
}

// ---------------------------------------------------------------------------
// Routers
// ---------------------------------------------------------------------------

/// Every plugin route. Installing and managing plugins takes an admin;
/// listing sources and calling a plugin's own routes takes any user. A
/// plugin route's subpath may hold slashes.
pub fn plugin_routes<S>() -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
    PluginsDeps: FromRef<S>,
{
    Routes::new()
        .admin(routes!(list_plugins))
        .admin(routes!(install_plugin))
        .admin(routes!(preview_plugin_install))
        .admin(routes!(update_plugin_from_source))
        .user(routes!(list_plugin_sources))
        .user(routes!(list_plugin_card_routes))
        .admin(routes!(update_plugin, uninstall_plugin))
        .admin(routes!(plugin_panel_page))
        .user_at(routes!(plugin_ext_get, plugin_ext_post, plugin_ext_delete))
}
