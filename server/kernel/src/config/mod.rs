//! Deployment-tier configuration, read once at boot.
//!
//! Only deployment and infrastructure values live here (ports, paths, proxy
//! trust, timeouts). Anything user-editable at runtime belongs in a typed
//! config section, never in a new environment variable. [`AppConfig::load`]
//! is the single environment accessor; use sites take `AppConfig` by
//! constructor instead of reading the environment. Every variable it reads
//! is listed in [`deployment::DEPLOYMENT_VARS`].

pub mod base_path;
pub mod deployment;
pub mod trusted_proxies;

use std::{
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::ToSchema;

use crate::http_client::HttpSettings;

pub use base_path::{BasePathError, normalize_base_path};
pub use trusted_proxies::TrustedProxies;

/// Default HTTP port, carried over from v2.
pub const DEFAULT_PORT: u16 = 8688;

/// Default app root, matching the v2 container layout.
pub const DEFAULT_ROOT_APP_DIR: &str = "/app";

/// Default slskd completed-downloads mount, the v2 default.
pub const DEFAULT_SLSKD_DOWNLOADS_PATH: &str = "/data/downloads/slskd";

/// Default seconds to wait for connections and background work on shutdown.
pub const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// Default trusted proxies: the loopbacks, the v2 default.
pub const DEFAULT_TRUSTED_PROXY_IPS: &str = "127.0.0.1,::1";

/// Where the listener binds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindHost {
    /// Dual-stack `[::]` when the host has IPv6, else `0.0.0.0`.
    Auto,
    /// One address, exactly as given (`0.0.0.0`, `::`, or an interface IP).
    Fixed(IpAddr),
}

/// How log lines are written (`LOG_FORMAT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFormat {
    /// One readable line per event.
    Text,
    /// One JSON object per line, for a log collector.
    Json,
}

/// Update channel the running image tracks (`RELEASE_CHANNEL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseChannel {
    /// Latest stable release only.
    #[default]
    Stable,
    /// Latest release overall, including pre-releases.
    Beta,
}

/// Deployment configuration for one process.
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// TCP port to listen on.
    pub port: u16,
    /// Listener address.
    pub bind_host: BindHost,
    /// App root. Derives cache, db, config, plugin and web UI paths.
    pub root_app_dir: PathBuf,
    /// Directory for covers, backups, the stamped web UI and disk caches.
    pub cache_dir: PathBuf,
    /// Fixed bound on the cover image cache under `<cache_dir>/covers`, in
    /// bytes (`COVER_CACHE_MAX_SIZE_MB`). `None` sizes the cache to the
    /// library.
    pub cover_cache_max_bytes: Option<u64>,
    /// The single SQLite WAL file.
    pub library_db_path: PathBuf,
    /// Holds `data_enc.key`, the key that seals stored secrets.
    pub config_dir: PathBuf,
    /// Reverse-proxy mount prefix: `""` at the domain root, else a
    /// canonical `/seg[/seg...]` checked by [`normalize_base_path`].
    pub base_path: String,
    /// The pristine web UI build shipped in the image. Boot copies it into
    /// `<cache_dir>/static` with the base path stamped in.
    pub static_dir: PathBuf,
    /// Proxies whose `X-Forwarded-*` headers are honored.
    pub trusted_proxies: TrustedProxies,
    /// slskd's completed-downloads directory as mounted in this container.
    pub slskd_downloads_path: PathBuf,
    /// Tracing filter directive (`RUST_LOG` when set, else from `LOG_LEVEL`).
    pub log_filter: String,
    /// How log lines are written (`LOG_FORMAT`, text by default).
    pub log_format: LogFormat,
    /// Never colour the log, even on a terminal (`NO_COLOR` set).
    pub no_color: bool,
    /// IANA timezone name from `TZ`, shown next to scan schedules.
    pub timezone: Option<String>,
    /// Folder for plugin stream spools (`TMPDIR`, else `/tmp`).
    pub temp_dir: PathBuf,
    /// Outbound HTTP timeouts, pool size and User-Agent contact.
    pub http: HttpSettings,
    /// Bound on draining connections and stopping background work.
    pub shutdown_grace: Duration,
    /// Keep each user's discover page and queue deck warm in the
    /// background while they use them (`DISCOVER_WARMER_ENABLED`, on by
    /// default). Off, pages still build when someone opens them.
    pub discover_warmer: bool,
    /// Accept username and password sign-in (`ALLOW_PASSWORD_LOGIN`, on by
    /// default). Off, people sign in only through Plex, Jellyfin or OIDC.
    /// An environment switch, not a setting, so a host can turn it back on
    /// when the identity provider is down.
    pub allow_password_login: bool,
    /// The image's tag (`COMMIT_TAG`), set by the image build; `dev` when
    /// unset. The version answer and the provider cache's stamp read it.
    pub commit_tag: String,
    /// When the image was built (`BUILD_DATE`), when it records that.
    pub build_date: Option<String>,
    /// Update channel the image tracks (`RELEASE_CHANNEL`, `stable` by default).
    pub release_channel: ReleaseChannel,
    /// Mounts the `__test__` failure hooks. Constructor-only on purpose: no
    /// environment variable can switch these on in a production binary.
    #[cfg(any(test, feature = "test-support"))]
    pub test_hooks: bool,
    /// Mounts the debug-only localhost CORS layer. Constructor-only, and
    /// `main` only enables it in debug builds: release binaries never
    /// serve CORS.
    pub debug_cors: bool,
    /// Mounts the dev-only tooling routes (covers-debug). Constructor-only
    /// with no environment variable, and `create_app` additionally gates
    /// the mount on debug builds: release binaries never serve tooling.
    pub tooling_routes: bool,
}

impl AppConfig {
    /// Defaults for every value, as if the environment were empty, except
    /// the port. Tests and tooling start here.
    pub fn new(port: u16) -> Self {
        let root = PathBuf::from(DEFAULT_ROOT_APP_DIR);
        Self::with_root(port, &root)
    }

    /// Defaults with every derived path under `root`.
    pub fn with_root(port: u16, root: &Path) -> Self {
        let cache_dir = root.join("cache");
        Self {
            port,
            bind_host: BindHost::Auto,
            root_app_dir: root.to_owned(),
            library_db_path: cache_dir.join("library.db"),
            cache_dir,
            cover_cache_max_bytes: None,
            config_dir: root.join("config"),
            base_path: String::new(),
            static_dir: root.join("static"),
            trusted_proxies: TrustedProxies::loopback(),
            slskd_downloads_path: PathBuf::from(DEFAULT_SLSKD_DOWNLOADS_PATH),
            log_filter: "info".to_owned(),
            log_format: LogFormat::Text,
            no_color: false,
            timezone: None,
            temp_dir: PathBuf::from("/tmp"),
            http: HttpSettings::default(),
            shutdown_grace: DEFAULT_SHUTDOWN_GRACE,
            discover_warmer: true,
            allow_password_login: true,
            commit_tag: "dev".to_owned(),
            build_date: None,
            release_channel: ReleaseChannel::Stable,
            #[cfg(any(test, feature = "test-support"))]
            test_hooks: false,
            debug_cors: false,
            tooling_routes: false,
        }
    }

    /// Test configuration with the failure hooks mounted.
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_test_hooks(mut self) -> Self {
        self.test_hooks = true;
        self
    }

    /// Debug configuration with the dev-only tooling routes mounted.
    /// Tests and debug servers only; release builds cannot mount them.
    pub fn with_tooling_routes(mut self) -> Self {
        self.tooling_routes = true;
        self
    }

    /// Read the deployment tier from the process environment.
    #[allow(clippy::disallowed_methods)] // Sole authorized AppConfig environment reader.
    pub fn load() -> Result<Self, ConfigError> {
        Self::from_env(|name| std::env::var(name).ok())
    }

    /// Read the deployment tier through `lookup`. Blank values count as
    /// unset. Every name passed to `lookup` is in
    /// [`deployment::DEPLOYMENT_VARS`]; a test holds the two in step.
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let env = |name: &str| {
            lookup(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let path = |name: &str| env(name).map(PathBuf::from);

        let port = parse_port(env("PORT").as_deref())?;
        let root = path("ROOT_APP_DIR").unwrap_or_else(|| PathBuf::from(DEFAULT_ROOT_APP_DIR));
        let mut config = Self::with_root(port, &root);
        config.bind_host = parse_bind_host(env("BIND_HOST").as_deref())?;
        if let Some(cache_dir) = path("CACHE_DIR") {
            config.library_db_path = cache_dir.join("library.db");
            config.cache_dir = cache_dir;
        }
        if let Some(megabytes) = env("COVER_CACHE_MAX_SIZE_MB") {
            let parsed: u64 = megabytes.parse().map_err(|_| ConfigError::InvalidNumber {
                name: "COVER_CACHE_MAX_SIZE_MB",
                value: megabytes.clone(),
            })?;
            config.cover_cache_max_bytes = Some(parsed.saturating_mul(1024 * 1024));
        }
        if let Some(db) = path("LIBRARY_DB_PATH") {
            config.library_db_path = db;
        }
        if let Some(file) = path(deployment::REMOVED_CONFIG_FILE_VAR) {
            return Err(ConfigError::ConfigFilePathRemoved {
                file,
                config_dir: path("CONFIG_DIR").unwrap_or_else(|| root.join("config")),
            });
        }
        if let Some(dir) = path("CONFIG_DIR") {
            config.config_dir = dir;
        }
        // Not trimmed: a stray space in BASE_PATH is refused, not fixed up.
        let base = lookup("BASE_PATH").unwrap_or_default();
        config.base_path =
            normalize_base_path(&base).map_err(|reason| ConfigError::InvalidBasePath {
                value: base.clone(),
                reason,
            })?;
        if let Some(dir) = path("DROPPEDNEEDLE_STATIC_DIR") {
            config.static_dir = dir;
        }
        let proxies = env("TRUSTED_PROXY_IPS").unwrap_or_else(|| DEFAULT_TRUSTED_PROXY_IPS.into());
        config.trusted_proxies = TrustedProxies::parse(&proxies)
            .map_err(|error| ConfigError::InvalidTrustedProxies(error.to_string()))?;
        if let Some(downloads) = path("SLSKD_DOWNLOADS_PATH") {
            config.slskd_downloads_path = downloads;
        }
        let level = log_filter_for(env("LOG_LEVEL").as_deref())?;
        config.log_filter = env("RUST_LOG").unwrap_or(level);
        config.log_format = parse_log_format(env("LOG_FORMAT").as_deref())?;
        config.no_color = env("NO_COLOR").is_some();
        config.timezone = env("TZ");
        if let Some(dir) = path("TMPDIR") {
            config.temp_dir = dir;
        }
        if let Some(seconds) = env("HTTP_TIMEOUT") {
            config.http.timeout = parse_seconds("HTTP_TIMEOUT", &seconds)?;
        }
        if let Some(seconds) = env("HTTP_CONNECT_TIMEOUT") {
            config.http.connect_timeout = parse_seconds("HTTP_CONNECT_TIMEOUT", &seconds)?;
        }
        if let Some(count) = env("HTTP_MAX_KEEPALIVE") {
            config.http.max_idle_per_host =
                count.parse().map_err(|_| ConfigError::InvalidNumber {
                    name: "HTTP_MAX_KEEPALIVE",
                    value: count.clone(),
                })?;
        }
        if let Some(email) = env("CONTACT_EMAIL") {
            if !email.chars().all(|ch| ch.is_ascii_graphic()) {
                return Err(ConfigError::InvalidContactEmail(email));
            }
            config.http.contact_email = email;
        }
        if let Some(seconds) = env("SHUTDOWN_GRACE_PERIOD") {
            config.shutdown_grace = parse_seconds("SHUTDOWN_GRACE_PERIOD", &seconds)?;
        }
        if let Some(value) = env("DISCOVER_WARMER_ENABLED") {
            config.discover_warmer = parse_switch("DISCOVER_WARMER_ENABLED", value)?;
        }
        if let Some(value) = env("ALLOW_PASSWORD_LOGIN") {
            config.allow_password_login = parse_switch("ALLOW_PASSWORD_LOGIN", value)?;
        }
        if let Some(tag) = env("COMMIT_TAG") {
            config.commit_tag = tag;
        }
        config.build_date = env("BUILD_DATE");
        config.release_channel = parse_release_channel(env("RELEASE_CHANNEL").as_deref())?;
        Ok(config)
    }

    /// Directory holding the data-encryption key.
    pub fn config_dir(&self) -> PathBuf {
        self.config_dir.clone()
    }

    /// Installed plugins.
    pub fn plugins_dir(&self) -> PathBuf {
        self.root_app_dir.join("plugins")
    }

    /// Download and drop-import staging (`/app/imports`, as in v2).
    pub fn imports_dir(&self) -> PathBuf {
        self.root_app_dir.join("imports")
    }

    /// The folder of undo copies, beside the database file.
    pub fn undo_dir(&self) -> PathBuf {
        crate::db::undo_dir::beside(&self.library_db_path)
    }

    /// The folder of manually chosen album covers, beside the database file.
    pub fn manual_covers_dir(&self) -> PathBuf {
        crate::db::manual_covers::beside(&self.library_db_path)
    }

    /// The web UI as served, rebuilt from [`AppConfig::static_dir`] on boot.
    pub fn served_static_dir(&self) -> PathBuf {
        self.cache_dir.join("static")
    }
}

/// Parse an optional raw port value, defaulting when absent.
pub fn parse_port(raw: Option<&str>) -> Result<u16, ConfigError> {
    match raw {
        None => Ok(DEFAULT_PORT),
        Some(text) => text
            .trim()
            .parse::<u16>()
            .map_err(|_| ConfigError::InvalidPort(text.to_owned())),
    }
}

/// `auto` (or unset) picks the dual-stack wildcard; anything else must be
/// one IP literal, brackets allowed around IPv6.
fn parse_bind_host(raw: Option<&str>) -> Result<BindHost, ConfigError> {
    let Some(text) = raw else {
        return Ok(BindHost::Auto);
    };
    if text.eq_ignore_ascii_case("auto") {
        return Ok(BindHost::Auto);
    }
    let bare = text
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(text);
    bare.parse()
        .map(BindHost::Fixed)
        .map_err(|_| ConfigError::InvalidBindHost(text.to_owned()))
}

/// Audio decoders log a line per damaged frame or odd tag at info and warn
/// (symphonia's "count1 overrun, malformed bitstream" and "invalid language
/// code", lofty's bitrate and duration estimates): tens of thousands of lines
/// an hour while a library is analysed, none a person can act on. `LOG_LEVEL`
/// keeps them at error, and so does Recent problems; `RUST_LOG` replaces the
/// log's whole filter as before.
pub(crate) const QUIET_DECODERS: [&str; 2] = ["symphonia", "lofty"];

/// [`QUIET_DECODERS`] as filter directives, each after a comma.
fn quiet_decoders() -> String {
    QUIET_DECODERS
        .iter()
        .map(|target| format!(",{target}=error"))
        .collect()
}

/// Map v2's `LOG_LEVEL` names onto a tracing filter. `CRITICAL` has no
/// tracing level of its own and maps to `error`.
fn log_filter_for(raw: Option<&str>) -> Result<String, ConfigError> {
    let Some(text) = raw else {
        return Ok(format!("info{}", quiet_decoders()));
    };
    let level = match text.to_ascii_uppercase().as_str() {
        "TRACE" => "trace",
        "DEBUG" => "debug",
        "INFO" => "info",
        "WARNING" | "WARN" => "warn",
        "ERROR" | "CRITICAL" => "error",
        _ => return Err(ConfigError::InvalidLogLevel(text.to_owned())),
    };
    Ok(format!("{level}{}", quiet_decoders()))
}

/// `text` (or unset) or `json`, any case.
fn parse_log_format(raw: Option<&str>) -> Result<LogFormat, ConfigError> {
    let Some(text) = raw else {
        return Ok(LogFormat::Text);
    };
    match text.to_ascii_lowercase().as_str() {
        "text" => Ok(LogFormat::Text),
        "json" => Ok(LogFormat::Json),
        _ => Err(ConfigError::InvalidLogFormat(text.to_owned())),
    }
}

/// `stable` (or unset) or `beta`, any case.
fn parse_release_channel(raw: Option<&str>) -> Result<ReleaseChannel, ConfigError> {
    let Some(text) = raw else {
        return Ok(ReleaseChannel::Stable);
    };
    match text.to_ascii_lowercase().as_str() {
        "stable" => Ok(ReleaseChannel::Stable),
        "beta" => Ok(ReleaseChannel::Beta),
        _ => Err(ConfigError::InvalidReleaseChannel(text.to_owned())),
    }
}

/// An on/off switch: `1`, `true`, `yes`, `on` or their opposites, any case.
fn parse_switch(name: &'static str, value: String) -> Result<bool, ConfigError> {
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(ConfigError::InvalidSwitch { name, value }),
    }
}

/// Seconds as a decimal number (`10`, `2.5`), above zero.
fn parse_seconds(name: &'static str, text: &str) -> Result<Duration, ConfigError> {
    text.parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0 && *seconds <= 86_400.0)
        .map(Duration::from_secs_f64)
        .ok_or_else(|| ConfigError::InvalidSeconds {
            name,
            value: text.to_owned(),
        })
}

/// Typed boot-configuration failure.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ConfigError {
    /// The `PORT` value is not a valid TCP port number.
    #[error("invalid PORT value {0:?}: expected a number from 0 to 65535")]
    InvalidPort(String),
    /// `BIND_HOST` is neither `auto` nor an IP address.
    #[error("invalid BIND_HOST value {0:?}: expected auto or an IP address")]
    InvalidBindHost(String),
    /// `BASE_PATH` is not canonical.
    #[error("invalid BASE_PATH value {value:?}: {reason}")]
    InvalidBasePath {
        /// The value as given.
        value: String,
        /// What is wrong with it.
        reason: BasePathError,
    },
    /// `TRUSTED_PROXY_IPS` has an entry that is not an IP, CIDR or `*`.
    #[error("invalid TRUSTED_PROXY_IPS: {0}")]
    InvalidTrustedProxies(String),
    /// `LOG_LEVEL` is not a known level.
    #[error(
        "invalid LOG_LEVEL value {0:?}: expected TRACE, DEBUG, INFO, WARNING, WARN, ERROR or CRITICAL"
    )]
    InvalidLogLevel(String),
    /// `LOG_FORMAT` is neither `text` nor `json`.
    #[error("invalid LOG_FORMAT value {0:?}: expected text or json")]
    InvalidLogFormat(String),
    /// `RELEASE_CHANNEL` is neither `stable` nor `beta`.
    #[error("invalid RELEASE_CHANNEL value {0:?}: expected stable or beta")]
    InvalidReleaseChannel(String),
    /// A seconds value is not a positive number of at most one day.
    #[error("invalid {name} value {value:?}: expected seconds above zero")]
    InvalidSeconds {
        /// Variable name.
        name: &'static str,
        /// The value as given.
        value: String,
    },
    /// An on/off variable holds something other than true or false.
    #[error("invalid {name} value {value:?}: expected true or false")]
    InvalidSwitch {
        /// Variable name.
        name: &'static str,
        /// The value as given.
        value: String,
    },
    /// A count is not a whole number.
    #[error("invalid {name} value {value:?}: expected a whole number")]
    InvalidNumber {
        /// Variable name.
        name: &'static str,
        /// The value as given.
        value: String,
    },
    /// `CONTACT_EMAIL` cannot go into a User-Agent header.
    #[error("invalid CONTACT_EMAIL value {0:?}: spaces and control characters are not allowed")]
    InvalidContactEmail(String),
    /// `CONFIG_FILE_PATH` is set. Settings live in the database now, and
    /// the upgrade reads v2's `config.json` from the folder beside v2's
    /// key file, so a file kept elsewhere has to move there first.
    #[error("{}", config_file_path_removed(.file, .config_dir))]
    ConfigFilePathRemoved {
        /// The file the variable names.
        file: PathBuf,
        /// The folder the upgrade reads v2's key file and settings from:
        /// `CONFIG_DIR`, else `ROOT_APP_DIR/config`, where v2 kept `.env`.
        config_dir: PathBuf,
    },
}

/// [`ConfigError::ConfigFilePathRemoved`]'s message.
fn config_file_path_removed(file: &Path, config_dir: &Path) -> String {
    let start = "CONFIG_FILE_PATH is no longer read: settings live in the database. Remove it";
    let keep = "Keep the key file where it is: without it the stored secrets cannot be read";
    let dir = config_dir.display();
    if file.parent() == Some(config_dir) {
        format!("{start}, and keep {dir} as it is. {keep}")
    } else if file.is_absolute() {
        format!(
            "{start}, and move {} into {dir} first, beside v2's key file .env: the upgrade \
             reads both from there. {keep}",
            file.display()
        )
    } else {
        format!(
            "{start}. It names {}, which is not a full path: find that config.json by its full \
             path and move it into {dir} first, beside v2's key file .env, where the upgrade \
             reads both. {keep}",
            file.display()
        )
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::BTreeSet};

    use super::*;

    fn load(vars: &[(&str, &str)]) -> Result<AppConfig, ConfigError> {
        AppConfig::from_env(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn every_registry_entry_is_read_and_nothing_else() {
        let asked = RefCell::new(BTreeSet::new());
        AppConfig::from_env(|name| {
            asked.borrow_mut().insert(name.to_owned());
            None
        })
        .unwrap();
        let mut registry: BTreeSet<String> = deployment::DEPLOYMENT_VARS
            .iter()
            .map(|var| var.env_name.to_owned())
            .collect();
        registry.insert(deployment::REMOVED_CONFIG_FILE_VAR.to_owned());
        assert_eq!(asked.into_inner(), registry);
    }

    /// `CONFIG_FILE_PATH` refuses the start. A `config.json` kept outside
    /// the folder the upgrade reads (`CONFIG_DIR`, else where v2 kept its
    /// key file) is to move there, so the upgrade finds the two together.
    #[test]
    fn config_file_path_refuses_and_config_dir_sets_the_folder() {
        let message = |vars: &[(&str, &str)]| load(vars).unwrap_err().to_string();
        let moved = message(&[("CONFIG_FILE_PATH", "/data/conf/config.json")]);
        assert!(
            moved.contains(
                "move /data/conf/config.json into /app/config first, beside v2's key file .env"
            ),
            "{moved}"
        );
        assert!(!moved.contains("CONFIG_DIR"), "{moved}");
        let in_place = message(&[
            ("ROOT_APP_DIR", "/srv/dn"),
            ("CONFIG_FILE_PATH", "/srv/dn/config/config.json"),
        ]);
        assert!(
            in_place.contains("keep /srv/dn/config as it is"),
            "{in_place}"
        );
        let config_dir = ("CONFIG_DIR", "/data/conf");
        let beside = message(&[config_dir, ("CONFIG_FILE_PATH", "/data/conf/config.json")]);
        assert!(beside.contains("keep /data/conf as it is"), "{beside}");
        let elsewhere = message(&[config_dir, ("CONFIG_FILE_PATH", "/opt/config.json")]);
        assert!(
            elsewhere.contains("move /opt/config.json into /data/conf first"),
            "{elsewhere}"
        );
        let relative = message(&[("CONFIG_FILE_PATH", "config.json")]);
        assert!(
            relative.contains("not a full path") && relative.contains("into /app/config first"),
            "{relative}"
        );

        assert_eq!(
            load(&[("CONFIG_FILE_PATH", "  ")]).unwrap().config_dir,
            PathBuf::from(DEFAULT_ROOT_APP_DIR).join("config")
        );
        assert_eq!(
            load(&[("ROOT_APP_DIR", "/srv/dn")]).unwrap().config_dir,
            PathBuf::from("/srv/dn/config")
        );
        assert_eq!(
            load(&[("CONFIG_DIR", "/data/conf")]).unwrap().config_dir,
            PathBuf::from("/data/conf")
        );
    }

    #[test]
    fn values_parse_and_bad_ones_fail_the_boot() {
        let config = load(&[
            ("PORT", "9000"),
            ("BIND_HOST", "[::1]"),
            ("ROOT_APP_DIR", "/srv/dn"),
            ("BASE_PATH", "/music"),
            ("TRUSTED_PROXY_IPS", "10.0.0.0/8"),
            ("LOG_LEVEL", "warning"),
            ("HTTP_TIMEOUT", "2.5"),
            ("SHUTDOWN_GRACE_PERIOD", "3"),
            ("COMMIT_TAG", "v3.1.0"),
            ("BUILD_DATE", "2026-11-02T10:00:00Z"),
            ("RELEASE_CHANNEL", "BETA"),
        ])
        .unwrap();
        assert_eq!(config.commit_tag, "v3.1.0");
        assert_eq!(config.build_date.as_deref(), Some("2026-11-02T10:00:00Z"));
        assert_eq!(config.release_channel, ReleaseChannel::Beta);
        let unset = load(&[("COMMIT_TAG", " "), ("RELEASE_CHANNEL", " ")]).unwrap();
        assert_eq!(unset.commit_tag, "dev");
        assert_eq!(unset.build_date, None);
        assert_eq!(unset.release_channel, ReleaseChannel::Stable);
        assert_eq!(
            load(&[("RELEASE_CHANNEL", "nightly")]).unwrap_err(),
            ConfigError::InvalidReleaseChannel("nightly".to_owned())
        );
        assert_eq!(config.port, 9000);
        assert_eq!(config.bind_host, BindHost::Fixed("::1".parse().unwrap()));
        assert_eq!(
            config.library_db_path,
            Path::new("/srv/dn/cache/library.db")
        );
        assert_eq!(config.static_dir, Path::new("/srv/dn/static"));
        assert_eq!(config.base_path, "/music");
        assert_eq!(config.log_filter, "warn,symphonia=error,lofty=error");
        assert_eq!(config.log_format, LogFormat::Text);
        assert!(!config.no_color);
        let json = load(&[("LOG_FORMAT", "JSON"), ("NO_COLOR", "1")]).unwrap();
        assert_eq!(json.log_format, LogFormat::Json);
        assert!(json.no_color);
        assert!(!load(&[("NO_COLOR", " ")]).unwrap().no_color);
        assert_eq!(config.http.timeout, Duration::from_millis(2500));
        assert_eq!(config.shutdown_grace, Duration::from_secs(3));
        assert!(
            config
                .trusted_proxies
                .is_trusted(Some("10.1.2.3:1".parse().unwrap()))
        );
        assert!(
            !config
                .trusted_proxies
                .is_trusted(Some("127.0.0.1:1".parse().unwrap()))
        );
        assert_eq!(
            load(&[("RUST_LOG", "debug,hyper=info")])
                .unwrap()
                .log_filter,
            "debug,hyper=info"
        );

        for bad in [
            ("PORT", "99999"),
            ("BIND_HOST", "example.com"),
            ("BASE_PATH", "/api"),
            ("BASE_PATH", "music/"),
            ("TRUSTED_PROXY_IPS", "proxy"),
            ("LOG_LEVEL", "LOUD"),
            ("LOG_FORMAT", "xml"),
            ("HTTP_TIMEOUT", "0"),
            ("HTTP_MAX_KEEPALIVE", "-1"),
            ("CONTACT_EMAIL", "a b@c"),
        ] {
            assert!(load(&[bad]).is_err(), "{bad:?} should fail");
        }
    }
}
