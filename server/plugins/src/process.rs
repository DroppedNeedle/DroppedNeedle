//! One plugin as a supervised subprocess speaking the JSON-RPC protocol
//! over stdin and stdout.
//!
//! [`ProcessLauncher`] runs a supervisor per enabled plugin, as the
//! `plugin-process:{name}` job on the loop supervisor. It spawns the child, runs the `initialize` handshake, serves
//! calls until the child exits or stops answering, and starts it again
//! with a growing backoff (1 s doubling to 5 min, reset after 5 min of
//! healthy running). Stopping (the host's stop, a relaunch, or the server
//! shutting down) asks the plugin to exit, then kills its whole process
//! group.
//!
//! What the child gets, and what that does and does not prevent:
//! - A scrubbed environment: only `PATH`, `HOME`, `TMPDIR`, `LANG`, `TZ`,
//!   proxy and CA variables, `PYTHONPATH` and the plugin's own name and
//!   paths. No server secrets, no config or cache paths.
//! - Its own data directory as the working directory. The config and cache
//!   directories are never passed in.
//! - A memory cap (`RLIMIT_AS`, 1 GiB by default), no core dumps, no new
//!   privileges, its own process group.
//! - A time budget on every call; three timeouts in a row restart it.
//!
//! Each run of the child asks `plugin.health` once it is running, again
//! after every settings save, and when a list read finds the answer stale.
//!
//! This is not a sandbox. The child runs as the server's user, so a plugin
//! that goes looking for the config directory on disk can still read it.
//! The limits stop accidents and keep a crash or a hang from taking the
//! server down; they do not make untrusted code safe.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droppedneedle_kernel::jobs::{CancellationToken, Supervisor, TickError};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, Semaphore, mpsc, oneshot, watch};

use super::host::HostRequests;
use super::manifest::PluginManifest;
use super::models::{PluginHealth, PluginHealthStatus};
use super::protocol::{
    self, HostInfo, Incoming, InitializeParams, InitializeResult, PluginIdentity, RpcError, RpcId,
    codes, methods,
};
use super::runtime::{
    BoxFuture, CallError, LaunchSpec, PluginConnection, PluginLauncher, RuntimeState, RuntimeStatus,
};

/// Default address-space cap for one plugin process (1 GiB).
pub const DEFAULT_MEMORY_LIMIT_BYTES: u64 = 1024 * 1024 * 1024;
/// Time the plugin has to answer `initialize`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// Time the plugin has to exit after `shutdown` before it is killed.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// First restart delay.
const BACKOFF_START: Duration = Duration::from_secs(1);
/// Longest restart delay.
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// Running this long without a crash resets the backoff.
const HEALTHY_UPTIME: Duration = Duration::from_secs(300);
/// Timeouts in a row that count as a hang and restart the plugin.
const HANG_TIMEOUTS: u32 = 3;
/// Messages queued for the plugin's stdin before calls fail fast.
const INPUT_QUEUE: usize = 256;
/// Budget for a health check.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest health message kept.
const HEALTH_MESSAGE_MAX: usize = 500;
/// Plugin-to-host requests one plugin may have in flight.
const HOST_REQUESTS_IN_FLIGHT: usize = 32;
/// Budget for answering one plugin-to-host request.
const HOST_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest stderr line kept in the server log.
const STDERR_LINE_MAX: usize = 2048;

/// Row code of a plugin that cannot run (a protocol mismatch).
const PLUGIN_FATAL: &str = "PLUGIN_CANNOT_RUN";

/// The loop name of one plugin's process supervisor.
pub fn process_job_name(plugin: &str) -> String {
    format!("plugin-process:{plugin}")
}

/// How to run plugins as subprocesses.
#[derive(Debug, Clone)]
pub struct ProcessLauncher {
    /// Interpreter for Python entrypoints (`python3` on `PATH` by default).
    pub python: String,
    /// Directory holding the `droppedneedle_plugin` helper module.
    pub sdk_dir: PathBuf,
    /// Address-space cap per plugin process.
    pub memory_limit_bytes: u64,
    /// Where each plugin's process supervisor runs.
    supervisor: Supervisor,
}

impl ProcessLauncher {
    /// Launcher with the default interpreter and memory cap, running each
    /// plugin's process supervisor on `supervisor`.
    pub fn new(sdk_dir: PathBuf, supervisor: Supervisor) -> Self {
        Self {
            python: "python3".to_owned(),
            sdk_dir,
            memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
            supervisor,
        }
    }
}

/// The program and arguments that run one plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginCommand {
    /// Program path or name looked up on `PATH`.
    pub program: String,
    /// Arguments.
    pub args: Vec<String>,
}

/// Resolve the command for a manifest. A `command` in the manifest runs
/// as given, with a leading `./` resolved inside the plugin directory.
/// Without one, the `module:Class` entrypoint runs under the Python helper.
pub fn plugin_command(
    manifest: &PluginManifest,
    plugin_dir: &Path,
    python: &str,
) -> Result<PluginCommand, String> {
    if let Some((program, args)) = manifest.command.split_first() {
        let program = match program.strip_prefix("./") {
            Some(relative) => {
                if relative
                    .split('/')
                    .any(|part| part == ".." || part.is_empty())
                {
                    return Err(format!("command {program:?} escapes the plugin folder"));
                }
                plugin_dir.join(relative).to_string_lossy().into_owned()
            }
            None => program.clone(),
        };
        return Ok(PluginCommand {
            program,
            args: args.to_vec(),
        });
    }
    if manifest.entrypoint.is_empty() {
        return Err("manifest has neither a command nor an entrypoint".to_owned());
    }
    Ok(PluginCommand {
        program: python.to_owned(),
        args: vec![
            "-m".to_owned(),
            "droppedneedle_plugin".to_owned(),
            manifest.entrypoint.clone(),
        ],
    })
}

/// The child's whole environment. Nothing from the server's own
/// environment passes except the listed harmless variables.
fn plugin_env(spec: &LaunchSpec, sdk_dir: &Path) -> Vec<(String, String)> {
    let mut env = vec![
        (
            "PATH".to_owned(),
            // Passes PATH through to the plugin child process.
            #[allow(clippy::disallowed_methods)]
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".to_owned()),
        ),
        ("HOME".to_owned(), path_text(&spec.data_dir)),
        ("TMPDIR".to_owned(), path_text(&spec.data_dir.join("tmp"))),
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
        ("PYTHONUNBUFFERED".to_owned(), "1".to_owned()),
        ("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned()),
        (
            "PYTHONPATH".to_owned(),
            format!("{}:{}", path_text(sdk_dir), path_text(&spec.plugin_dir)),
        ),
        // glibc reserves 64 MiB of address space per thread arena; two
        // arenas keep a threaded plugin well inside the memory cap.
        ("MALLOC_ARENA_MAX".to_owned(), "2".to_owned()),
        (
            "DROPPEDNEEDLE_PLUGIN_NAME".to_owned(),
            spec.manifest.name.clone(),
        ),
        (
            "DROPPEDNEEDLE_PLUGIN_DIR".to_owned(),
            path_text(&spec.plugin_dir),
        ),
        (
            "DROPPEDNEEDLE_PLUGIN_DATA_DIR".to_owned(),
            path_text(&spec.data_dir),
        ),
    ];
    for key in [
        "TZ",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "REQUESTS_CA_BUNDLE",
    ] {
        // Passes allowlisted timezone/proxy/CA variables through to the plugin child process.
        #[allow(clippy::disallowed_methods)]
        if let Ok(value) = std::env::var(key) {
            env.push((key.to_owned(), value));
        }
    }
    env
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl PluginLauncher for ProcessLauncher {
    fn launch(&self, spec: LaunchSpec) -> Result<Arc<dyn PluginConnection>, String> {
        let command = plugin_command(&spec.manifest, &spec.plugin_dir, &self.python)?;
        std::fs::create_dir_all(spec.data_dir.join("tmp")).map_err(|error| {
            tracing::warn!(plugin = %spec.manifest.name, %error, "cannot create plugin data folder");
            "The plugin data folder could not be created.".to_owned()
        })?;
        tokio::runtime::Handle::try_current()
            .map_err(|_| "plugins start only inside the server runtime".to_owned())?;
        let env = plugin_env(&spec, &self.sdk_dir);
        let (state_tx, _) = watch::channel(0u64);
        let shared = Arc::new(Shared {
            name: spec.manifest.name.clone(),
            status: Mutex::new(RuntimeStatus {
                state: RuntimeState::Starting,
                restarts: 0,
                last_error: None,
                implemented: Vec::new(),
            }),
            live: Mutex::new(LiveState {
                session: None,
                settings: spec.settings.clone(),
                settings_revision: 0,
            }),
            changed: state_tx,
            stop: self.supervisor.token().child_token(),
            health: Mutex::new(None),
        });
        let child = ChildSpec {
            command,
            env,
            data_dir: spec.data_dir.clone(),
            plugin_dir: spec.plugin_dir.clone(),
            memory_limit_bytes: self.memory_limit_bytes,
            manifest: spec.manifest,
            services: spec.services,
        };
        let job = Arc::clone(&shared);
        // A relaunch takes the name over from the run still stopping.
        self.supervisor
            .replace_one_shot(process_job_name(&shared.name), move |ctx| async move {
                let stop = job.stop.clone();
                let supervised = supervise(job, child);
                tokio::pin!(supervised);
                tokio::select! {
                    biased;
                    end = &mut supervised => end,
                    // The job cancelled (the shutdown, or a replacement):
                    // the process stops the way the host stops it.
                    () = ctx.token().cancelled() => {
                        stop.cancel();
                        supervised.await
                    }
                }
            })
            .map_err(|_| "the server is stopping".to_owned())?;
        Ok(Arc::new(ProcessConnection { shared }))
    }
}

/// What the supervisor needs to (re)start the child.
struct ChildSpec {
    command: PluginCommand,
    env: Vec<(String, String)>,
    data_dir: PathBuf,
    plugin_dir: PathBuf,
    memory_limit_bytes: u64,
    manifest: PluginManifest,
    services: Arc<HostRequests>,
}

/// Active session and latest settings, locked together so settings saves
/// during startup handshake cannot be lost or delivered out of order.
struct LiveState {
    session: Option<Arc<Session>>,
    settings: HashMap<String, String>,
    settings_revision: u64,
}

/// State shared by the connection handle and its supervisor.
struct Shared {
    name: String,
    status: Mutex<RuntimeStatus>,
    /// Active session plus latest settings and revision counter.
    live: Mutex<LiveState>,
    /// Bumped on every state change so waiting calls re-check.
    changed: watch::Sender<u64>,
    /// Cancelled to stop the plugin for good: the host's stop, a dropped
    /// handle, a replacement or the server's shutdown.
    stop: CancellationToken,
    /// The current run's last health answer.
    health: Mutex<Option<CheckedHealth>>,
}

/// One health answer and when it came.
struct CheckedHealth {
    health: PluginHealth,
    at: tokio::time::Instant,
}

impl Shared {
    fn set_state(&self, state: RuntimeState, error: Option<String>) {
        if let Ok(mut status) = self.status.lock() {
            status.state = state;
            if error.is_some() {
                status.last_error = error;
            }
            if state != RuntimeState::Running {
                status.implemented.clear();
            }
        }
        if state != RuntimeState::Running
            && let Ok(mut health) = self.health.lock()
        {
            *health = None;
        }
        self.changed.send_modify(|generation| *generation += 1);
    }

    fn state(&self) -> RuntimeState {
        self.status
            .lock()
            .map(|status| status.state)
            .unwrap_or(RuntimeState::Failed)
    }

    fn current_session(&self) -> Option<Arc<Session>> {
        self.live.lock().ok().and_then(|live| live.session.clone())
    }
}

/// One live child: its input queue, the calls waiting on it, and its own
/// hang count. Nothing here outlives the child, so a restart starts clean.
struct Session {
    input: mpsc::Sender<String>,
    pending: Mutex<HashMap<i64, oneshot::Sender<Result<Value, RpcError>>>>,
    next_id: AtomicI64,
    timeouts_in_row: AtomicU32,
    /// Cancelled once this child counts as hung; its run then ends.
    hung: CancellationToken,
    /// Asks the run to check the plugin's health again.
    health_wanted: Notify,
}

impl Session {
    fn new(input: mpsc::Sender<String>) -> Self {
        Self {
            input,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(1),
            timeouts_in_row: AtomicU32::new(0),
            hung: CancellationToken::new(),
            health_wanted: Notify::new(),
        }
    }

    /// Call one method on this child, waiting until `deadline`.
    async fn call(
        self: &Arc<Self>,
        plugin: &str,
        method: &str,
        params: &Value,
        deadline: tokio::time::Instant,
    ) -> Result<Value, CallError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(id, tx);
        }
        let mut guard = PendingGuard {
            session: Arc::clone(self),
            id,
            done: false,
        };
        if !self.send(protocol::request_line(id, method, params)) {
            return Err(CallError::NotRunning(
                "plugin is not reading its input".to_owned(),
            ));
        }
        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(answer)) => {
                guard.done = true;
                self.timeouts_in_row.store(0, Ordering::Relaxed);
                answer.map_err(|error| match error.code {
                    codes::METHOD_NOT_FOUND => CallError::Unsupported(method.to_owned()),
                    _ => CallError::Failed {
                        fault: error.fault(),
                        message: error.message,
                    },
                })
            }
            Ok(Err(_)) => {
                guard.done = true;
                Err(CallError::NotRunning("plugin exited".to_owned()))
            }
            Err(_) => {
                // The guard cancels the call on drop.
                let in_row = self.timeouts_in_row.fetch_add(1, Ordering::Relaxed) + 1;
                if in_row == HANG_TIMEOUTS {
                    tracing::warn!(
                        plugin = %plugin,
                        timeouts = in_row,
                        "plugin stopped answering; restarting it"
                    );
                    self.hung.cancel();
                }
                Err(CallError::Timeout)
            }
        }
    }

    /// Fail every waiting call at once (the child is gone).
    fn fail_pending(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
    }

    fn send(&self, line: String) -> bool {
        self.input.try_send(line).is_ok()
    }

    /// Queue an answer to one of the plugin's own requests, waiting for
    /// room in the input queue for a while. A plugin that never reads its
    /// input loses the answer, which is logged.
    async fn reply(&self, plugin: &str, line: String) {
        let queued = tokio::time::timeout(HOST_REQUEST_TIMEOUT, self.input.send(line)).await;
        if !matches!(queued, Ok(Ok(()))) {
            tracing::warn!(plugin = %plugin, "plugin is not reading its input; a host answer was dropped");
        }
    }
}

/// Removes a call's pending entry if the caller gives up or is dropped,
/// and tells the plugin to stop working on it.
struct PendingGuard {
    session: Arc<Session>,
    id: i64,
    done: bool,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let removed = self
            .session
            .pending
            .lock()
            .map(|mut pending| pending.remove(&self.id).is_some())
            .unwrap_or(false);
        if removed {
            self.session.send(protocol::notification_line(
                methods::CANCEL,
                &serde_json::json!({ "id": self.id }),
            ));
        }
    }
}

/// The handle the host keeps for one plugin process.
pub struct ProcessConnection {
    shared: Arc<Shared>,
}

impl ProcessConnection {
    /// Wait until the plugin is running, failed, or the deadline passes.
    async fn running_session(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<Arc<Session>, CallError> {
        let mut changes = self.shared.changed.subscribe();
        loop {
            match self.shared.state() {
                RuntimeState::Running => {
                    if let Some(session) = self.shared.current_session() {
                        return Ok(session);
                    }
                }
                RuntimeState::Stopped => {
                    return Err(CallError::NotRunning("plugin is stopped".to_owned()));
                }
                RuntimeState::Failed => {
                    let reason = self
                        .shared
                        .status
                        .lock()
                        .ok()
                        .and_then(|status| status.last_error.clone())
                        .unwrap_or_else(|| "plugin failed to start".to_owned());
                    return Err(CallError::NotRunning(reason));
                }
                RuntimeState::Starting | RuntimeState::Restarting => {}
            }
            match tokio::time::timeout_at(deadline, changes.changed()).await {
                Ok(Ok(())) => continue,
                Ok(Err(_)) => {
                    return Err(CallError::NotRunning("plugin supervisor ended".to_owned()));
                }
                Err(_) => {
                    return Err(CallError::NotRunning("plugin is still starting".to_owned()));
                }
            }
        }
    }
}

impl Drop for ProcessConnection {
    fn drop(&mut self) {
        // The host always stops a connection it replaces; this covers a
        // handle dropped any other way so no supervisor outlives it.
        self.shared.stop.cancel();
    }
}

impl PluginConnection for ProcessConnection {
    fn call<'a>(
        &'a self,
        method: &'a str,
        params: Value,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        Box::pin(async move {
            let deadline = tokio::time::Instant::now() + timeout;
            let session = self.running_session(deadline).await?;
            session
                .call(&self.shared.name, method, &params, deadline)
                .await
        })
    }

    fn notify(&self, method: &str, params: Value) {
        if method == methods::SETTINGS_UPDATE {
            let parsed = params.get("settings").and_then(|value| {
                serde_json::from_value::<HashMap<String, String>>(value.clone()).ok()
            });
            let notify_health = if let Ok(mut live) = self.shared.live.lock() {
                if let Some(map) = parsed {
                    live.settings = map;
                    live.settings_revision = live.settings_revision.wrapping_add(1);
                }
                if let Some(session) = &live.session {
                    session.send(protocol::notification_line(method, &params));
                    Some(Arc::clone(session))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(session) = notify_health {
                session.health_wanted.notify_one();
            }
            return;
        }
        if let Some(session) = self.shared.current_session() {
            session.send(protocol::notification_line(method, &params));
        }
    }

    fn health(&self) -> Option<PluginHealth> {
        self.shared
            .health
            .lock()
            .ok()
            .and_then(|health| health.as_ref().map(|checked| checked.health.clone()))
    }

    fn refresh_health(&self, max_age: Duration) {
        let stale = self
            .shared
            .health
            .lock()
            .ok()
            .and_then(|health| {
                health
                    .as_ref()
                    .map(|checked| checked.at.elapsed() >= max_age)
            })
            .unwrap_or(false);
        if stale && let Some(session) = self.shared.current_session() {
            session.health_wanted.notify_one();
        }
    }

    fn status(&self) -> RuntimeStatus {
        self.shared
            .status
            .lock()
            .map(|status| status.clone())
            .unwrap_or(RuntimeStatus {
                state: RuntimeState::Failed,
                restarts: 0,
                last_error: Some("status unreadable".to_owned()),
                implemented: Vec::new(),
            })
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.shared.stop.cancel();
            let mut changes = self.shared.changed.subscribe();
            let wait = async {
                while self.shared.state() != RuntimeState::Stopped
                    && self.shared.state() != RuntimeState::Failed
                {
                    if changes.changed().await.is_err() {
                        break;
                    }
                }
            };
            let _ = tokio::time::timeout(SHUTDOWN_GRACE * 3, wait).await;
        })
    }
}

/// Why one child run ended.
enum RunEnd {
    /// Stop requested; do not restart.
    Stopped,
    /// Something went wrong; restart after the backoff.
    Crashed(String),
    /// Restarting cannot help (protocol mismatch).
    Fatal(String),
}

/// The supervisor loop: start, serve, restart with backoff, until stopped.
/// A plugin that cannot run ends it as a failure.
async fn supervise(shared: Arc<Shared>, spec: ChildSpec) -> Result<(), TickError> {
    let mut backoff = BACKOFF_START;
    loop {
        if shared.stop.is_cancelled() {
            break;
        }
        shared.set_state(RuntimeState::Starting, None);
        let started = Instant::now();
        let end = run_child(&shared, &spec).await;
        if let Some(session) = shared
            .live
            .lock()
            .ok()
            .and_then(|mut live| live.session.take())
        {
            session.fail_pending();
        }
        match end {
            RunEnd::Stopped => break,
            RunEnd::Fatal(reason) => {
                tracing::error!(plugin = %shared.name, %reason, "plugin cannot run");
                shared.set_state(RuntimeState::Failed, Some(reason.clone()));
                return Err(TickError::new(PLUGIN_FATAL, reason));
            }
            RunEnd::Crashed(reason) => {
                if shared.stop.is_cancelled() {
                    break;
                }
                if started.elapsed() >= HEALTHY_UPTIME {
                    backoff = BACKOFF_START;
                }
                tracing::warn!(
                    plugin = %shared.name,
                    %reason,
                    retry_in_seconds = backoff.as_secs(),
                    "plugin stopped; restarting"
                );
                if let Ok(mut status) = shared.status.lock() {
                    status.restarts += 1;
                }
                shared.set_state(RuntimeState::Restarting, Some(reason));
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    () = shared.stop.cancelled() => {}
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
    shared.set_state(RuntimeState::Stopped, None);
    Ok(())
}

/// Spawn one child, handshake, serve until it ends.
async fn run_child(shared: &Arc<Shared>, spec: &ChildSpec) -> RunEnd {
    let mut command = tokio::process::Command::new(&spec.command.program);
    command
        .args(&spec.command.args)
        .current_dir(&spec.data_dir)
        .env_clear()
        .envs(
            spec.env
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        )
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let memory_limit = spec.memory_limit_bytes;
    // SAFETY: the closure runs in the forked child before exec and only
    // makes async-signal-safe system calls (setsid, setrlimit, prctl). It
    // allocates nothing and touches no locks.
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            let memory = libc::rlimit {
                rlim_cur: memory_limit as libc::rlim_t,
                rlim_max: memory_limit as libc::rlim_t,
            };
            if libc::setrlimit(libc::RLIMIT_AS, &memory) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let no_core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            libc::setrlimit(libc::RLIMIT_CORE, &no_core);
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0);
            Ok(())
        });
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            tracing::warn!(
                plugin = %shared.name,
                program = %spec.command.program,
                %error,
                "plugin process could not be started"
            );
            return RunEnd::Crashed("The plugin process could not be started.".to_owned());
        }
    };
    // Kills the group if this run is dropped before it reaps the child (the
    // job aborted past the shutdown bound).
    let mut group = GroupGuard(child.id().and_then(|pid| i32::try_from(pid).ok()));
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        kill_group(&mut child, &mut group).await;
        return RunEnd::Crashed("child pipes were not available".to_owned());
    };
    tokio::spawn(pump_stderr(shared.name.clone(), stderr));

    let (input_tx, input_rx) = mpsc::channel::<String>(INPUT_QUEUE);
    tokio::spawn(write_input(stdin, input_rx));
    let session = Arc::new(Session::new(input_tx));
    let mut reader = tokio::spawn(read_output(
        shared.name.clone(),
        stdout,
        Arc::clone(&session),
        Arc::clone(&spec.services),
    ));

    let handshake = tokio::select! {
        answer = handshake(shared, spec, &session) => answer,
        ended = &mut reader => {
            tracing::warn!(plugin = %shared.name, ?ended, "plugin exited during startup handshake");
            Err(RunEnd::Crashed("The plugin exited during startup.".to_owned()))
        }
        () = shared.stop.cancelled() => Err(RunEnd::Stopped),
    };
    let (implemented, sent_rev) = match handshake {
        Ok(result) => result,
        Err(end) => {
            reader.abort();
            kill_group(&mut child, &mut group).await;
            return end;
        }
    };
    let undeclared: Vec<&String> = implemented
        .iter()
        .filter(|capability| {
            !spec
                .manifest
                .capabilities
                .iter()
                .any(|declared| declared.as_str() == capability.as_str())
        })
        .collect();
    if !undeclared.is_empty() {
        tracing::info!(
            plugin = %shared.name,
            ?undeclared,
            "plugin implements capabilities its manifest does not declare; they stay off"
        );
    }
    for declared in &spec.manifest.capabilities {
        if !implemented.iter().any(|id| id == declared.as_str()) {
            tracing::warn!(
                plugin = %shared.name,
                capability = %declared,
                "capability declared but not implemented"
            );
        }
    }
    if let Ok(mut live) = shared.live.lock() {
        live.session = Some(Arc::clone(&session));
        if live.settings_revision != sent_rev {
            let line = protocol::notification_line(
                methods::SETTINGS_UPDATE,
                &serde_json::json!({ "settings": &live.settings }),
            );
            session.send(line);
        }
    }
    if let Ok(mut status) = shared.status.lock() {
        status.implemented = implemented;
    }
    shared.set_state(RuntimeState::Running, None);
    tracing::info!(plugin = %shared.name, pid = child.id(), "plugin running");

    // Health is asked once now, then whenever a save or a stale read asks
    // again. A request made while a check runs waits for the next one.
    let mut check: BoxFuture<'_, ()> = Box::pin(ask_health(shared, &session));
    let mut checking = true;
    let end = loop {
        tokio::select! {
            ended = &mut reader => {
                // The output is gone (exit, closed stdout, or a line over the
                // cap): the child cannot be talked to any more, so it goes now.
                // Never wait on it unbounded; a child that closed stdout but
                // keeps running would wedge the supervisor.
                let reason = match ended {
                    Ok(reason) => reason,
                    Err(error) => {
                        tracing::warn!(plugin = %shared.name, %error, "plugin output reader task failed");
                        "The plugin stopped unexpectedly.".to_owned()
                    }
                };
                let status = match tokio::time::timeout(SHUTDOWN_GRACE, child.wait()).await {
                    Ok(Ok(exit)) => {
                        tracing::warn!(plugin = %shared.name, %exit, "plugin process exited");
                        "exited"
                    }
                    _ => {
                        kill_group(&mut child, &mut group).await;
                        "killed"
                    }
                };
                let reason = reason.trim_end_matches('.');
                break RunEnd::Crashed(format!("{reason} ({status})."));
            }
            () = session.hung.cancelled() => {
                break RunEnd::Crashed("plugin stopped answering".to_owned());
            }
            () = shared.stop.cancelled() => {
                session.send(protocol::request_line(0, methods::SHUTDOWN, &Value::Null));
                let _ = tokio::time::timeout(SHUTDOWN_GRACE, child.wait()).await;
                break RunEnd::Stopped;
            }
            () = &mut check, if checking => checking = false,
            () = session.health_wanted.notified(), if !checking => {
                check = Box::pin(ask_health(shared, &session));
                checking = true;
            }
        }
    };
    drop(check);
    reader.abort();
    kill_group(&mut child, &mut group).await;
    end
}

/// A plugin's `plugin.health` answer as it comes over the wire.
#[derive(serde::Deserialize)]
struct HealthAnswer {
    status: String,
    #[serde(default)]
    message: String,
    #[serde(default = "answer_configured")]
    configured: bool,
}

fn answer_configured() -> bool {
    true
}

/// Ask the running child for its health and keep the answer. A plugin
/// without a health check reads as working; a failed check as an error.
async fn ask_health(shared: &Shared, session: &Arc<Session>) {
    let deadline = tokio::time::Instant::now() + HEALTH_TIMEOUT;
    let failed = |message: String| PluginHealth {
        status: PluginHealthStatus::Error,
        message,
        configured: false,
    };
    let health = match session
        .call(&shared.name, methods::HEALTH, &Value::Null, deadline)
        .await
    {
        Ok(value) => match serde_json::from_value::<HealthAnswer>(value) {
            Ok(answer) => PluginHealth {
                status: if answer.status == "ok" {
                    PluginHealthStatus::Ok
                } else {
                    PluginHealthStatus::Error
                },
                message: truncate(&answer.message, HEALTH_MESSAGE_MAX).to_owned(),
                configured: answer.configured,
            },
            Err(error) => {
                tracing::warn!(plugin = %shared.name, %error, "plugin health answer has the wrong shape");
                failed("health answer was malformed".to_owned())
            }
        },
        Err(CallError::Unsupported(_)) => PluginHealth {
            status: PluginHealthStatus::Ok,
            message: String::new(),
            configured: true,
        },
        Err(error) => {
            tracing::warn!(plugin = %shared.name, %error, "plugin health check failed");
            let message = match error {
                CallError::Timeout => "Health check timed out.",
                CallError::NotRunning(_) => "Plugin is not running.",
                CallError::Failed { .. } | CallError::Malformed(_) | CallError::Unsupported(_) => {
                    "Health check failed."
                }
            };
            failed(message.to_owned())
        }
    };
    if let Ok(mut slot) = shared.health.lock() {
        *slot = Some(CheckedHealth {
            health,
            at: tokio::time::Instant::now(),
        });
    }
}

/// Send `initialize` and check the answer. Returns the implemented
/// capabilities and the settings revision sent in `initialize`.
async fn handshake(
    shared: &Arc<Shared>,
    spec: &ChildSpec,
    session: &Arc<Session>,
) -> Result<(Vec<String>, u64), RunEnd> {
    let (settings, sent_rev) = shared
        .live
        .lock()
        .map(|live| (live.settings.clone(), live.settings_revision))
        .unwrap_or_default();
    let params = InitializeParams {
        protocol_version: protocol::PROTOCOL_VERSION,
        host: HostInfo {
            name: "droppedneedle".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        },
        plugin: PluginIdentity {
            name: spec.manifest.name.clone(),
            version: spec.manifest.version.clone(),
            api_version: spec.manifest.api_version,
            entrypoint: spec.manifest.entrypoint.clone(),
            capabilities: spec.manifest.capabilities.clone(),
        },
        settings,
        plugin_dir: path_text(&spec.plugin_dir),
        data_dir: path_text(&spec.data_dir),
    };
    let params = serde_json::to_value(&params).map_err(|error| {
        tracing::warn!(plugin = %shared.name, %error, "cannot encode plugin initialize payload");
        RunEnd::Fatal("The plugin startup handshake could not be prepared.".to_owned())
    })?;
    let id = session.next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    if let Ok(mut pending) = session.pending.lock() {
        pending.insert(id, tx);
    }
    if !session.send(protocol::request_line(id, methods::INITIALIZE, &params)) {
        return Err(RunEnd::Crashed("plugin input closed".to_owned()));
    }
    let answer = match tokio::time::timeout(HANDSHAKE_TIMEOUT, rx).await {
        Ok(Ok(Ok(value))) => value,
        Ok(Ok(Err(error))) => {
            tracing::warn!(
                plugin = %shared.name,
                message = %error.message,
                "plugin refused initialize"
            );
            return Err(RunEnd::Fatal(
                "The plugin refused to initialize.".to_owned(),
            ));
        }
        Ok(Err(_)) => {
            return Err(RunEnd::Crashed(
                "plugin exited during the handshake".to_owned(),
            ));
        }
        Err(_) => {
            return Err(RunEnd::Crashed(
                "plugin did not answer initialize".to_owned(),
            ));
        }
    };
    let result: InitializeResult = serde_json::from_value(answer).map_err(|error| {
        tracing::warn!(plugin = %shared.name, %error, "plugin returned invalid initialize response");
        RunEnd::Fatal("The plugin returned an invalid initialize response.".to_owned())
    })?;
    if result.protocol_version != protocol::PROTOCOL_VERSION {
        return Err(RunEnd::Fatal(format!(
            "plugin speaks protocol {}; this server speaks {}",
            result.protocol_version,
            protocol::PROTOCOL_VERSION
        )));
    }
    Ok((result.capabilities, sent_rev))
}

/// Kill the child's whole process group, then reap it.
async fn kill_group(child: &mut tokio::process::Child, group: &mut GroupGuard) {
    if let Some(pid) = child.id()
        && let Ok(pid) = i32::try_from(pid)
    {
        kill_process_group(pid);
    }
    let _ = child.kill().await;
    // Reaped: the id may be reused, so the guard must not signal it again.
    group.0 = None;
}

/// The child's process group, killed on drop unless the child was reaped.
struct GroupGuard(Option<i32>);

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            kill_process_group(pid);
        }
    }
}

fn kill_process_group(pid: i32) {
    // SAFETY: killpg only sends a signal. The group id is the child's pid
    // because the child called setsid before exec.
    unsafe {
        libc::killpg(pid, libc::SIGKILL);
    }
}

/// Feed queued lines to the child's stdin until the queue or pipe closes.
async fn write_input(mut stdin: tokio::process::ChildStdin, mut lines: mpsc::Receiver<String>) {
    while let Some(line) = lines.recv().await {
        if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
            break;
        }
    }
}

/// Copy the child's stderr into the server log, one line per entry, with
/// the plugin's name. A leading `ERROR`/`WARNING`/`DEBUG` level word (the
/// Python helper's log format) picks the log level.
async fn pump_stderr(name: String, stderr: tokio::process::ChildStderr) {
    let mut reader = BufReader::new(stderr);
    let mut buf = Vec::new();
    // Drain to the end whatever arrives: a blocked stderr would block the
    // plugin itself.
    while let Ok(true) = read_log_line(&mut reader, &mut buf, STDERR_LINE_MAX).await {
        let text = String::from_utf8_lossy(&buf);
        let line = text.trim_end_matches('\r');
        let (level, text) = match line.split_once(' ') {
            Some(("ERROR" | "CRITICAL", rest)) => (tracing::Level::ERROR, rest),
            Some(("WARNING", rest)) => (tracing::Level::WARN, rest),
            Some(("DEBUG", rest)) => (tracing::Level::DEBUG, rest),
            Some(("INFO", rest)) => (tracing::Level::INFO, rest),
            _ => (tracing::Level::INFO, line),
        };
        log_line(&name, level, text);
    }
}

fn log_line(name: &str, level: tracing::Level, text: &str) {
    match level {
        tracing::Level::ERROR => tracing::error!(plugin = %name, "{text}"),
        tracing::Level::WARN => tracing::warn!(plugin = %name, "{text}"),
        tracing::Level::DEBUG | tracing::Level::TRACE => tracing::debug!(plugin = %name, "{text}"),
        tracing::Level::INFO => tracing::info!(plugin = %name, "{text}"),
    }
}

fn truncate(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Read one `\n`-terminated log line, keeping at most `max` bytes and
/// dropping the rest of a longer line. `Ok(false)` at end of stream.
async fn read_log_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<bool> {
    buf.clear();
    let mut seen_any = false;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(seen_any);
        }
        seen_any = true;
        let (chunk, found) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (&available[..index], Some(index + 1)),
            None => (available, None),
        };
        let room = max.saturating_sub(buf.len());
        buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
        let used = found.unwrap_or(available.len());
        reader.consume(used);
        if found.is_some() {
            return Ok(true);
        }
    }
}

/// Read one `\n`-terminated line of at most `max` bytes. `Ok(false)` at
/// end of stream; an over-long line is an error.
async fn read_capped_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<bool> {
    buf.clear();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(!buf.is_empty());
        }
        let (chunk, found) = match available.iter().position(|byte| *byte == b'\n') {
            Some(index) => (&available[..index], Some(index + 1)),
            None => (available, None),
        };
        if buf.len() + chunk.len() > max {
            return Err(std::io::Error::other(format!(
                "plugin sent a message over {max} bytes"
            )));
        }
        buf.extend_from_slice(chunk);
        let used = found.unwrap_or(available.len());
        reader.consume(used);
        if found.is_some() {
            return Ok(true);
        }
    }
}

/// Read the child's stdout: route responses to waiting calls, answer the
/// plugin's own requests. Returns why reading stopped.
async fn read_output(
    name: String,
    stdout: tokio::process::ChildStdout,
    session: Arc<Session>,
    services: Arc<HostRequests>,
) -> String {
    let mut reader = BufReader::new(stdout);
    let mut buf = Vec::new();
    let limit = Arc::new(Semaphore::new(HOST_REQUESTS_IN_FLIGHT));
    loop {
        match read_capped_line(&mut reader, &mut buf, protocol::MAX_MESSAGE_BYTES).await {
            Ok(true) => {}
            Ok(false) => return "plugin closed its output".to_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::Other => {
                tracing::warn!(plugin = %name, %error, "plugin sent an oversized message");
                return "The plugin sent an oversized message.".to_owned();
            }
            Err(error) => {
                tracing::warn!(plugin = %name, %error, "plugin output stream failed");
                return "The plugin output stream failed.".to_owned();
            }
        }
        if buf.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let message = match protocol::parse_line(&buf) {
            Ok(message) => message,
            Err(reason) => {
                // Usually a stray print() to stdout. Say so plainly; the
                // line itself goes to the log, cut short.
                let text = String::from_utf8_lossy(&buf);
                tracing::warn!(
                    plugin = %name,
                    %reason,
                    line = %truncate(&text, 200),
                    "plugin wrote something that is not a protocol message to stdout"
                );
                continue;
            }
        };
        match message {
            Incoming::Response { id, outcome } => {
                let RpcId::Num(id) = id else {
                    continue;
                };
                let waiter = session
                    .pending
                    .lock()
                    .ok()
                    .and_then(|mut pending| pending.remove(&id));
                if let Some(waiter) = waiter {
                    let _ = waiter.send(outcome);
                }
            }
            Incoming::Notification { method, params } => {
                if method == methods::HOST_LOG {
                    let level = match params.get("level").and_then(Value::as_str) {
                        Some("error") => tracing::Level::ERROR,
                        Some("warning") => tracing::Level::WARN,
                        Some("debug") => tracing::Level::DEBUG,
                        _ => tracing::Level::INFO,
                    };
                    let text = params.get("message").and_then(Value::as_str).unwrap_or("");
                    log_line(&name, level, truncate(text, STDERR_LINE_MAX));
                }
            }
            Incoming::Request { id, method, params } => {
                let Ok(permit) = Arc::clone(&limit).try_acquire_owned() else {
                    let session = Arc::clone(&session);
                    let name = name.clone();
                    tokio::spawn(async move {
                        let refused = Err(RpcError::new(
                            codes::HOST_REFUSED,
                            "too many host requests in flight",
                        ));
                        session
                            .reply(&name, protocol::response_line(&id, &refused))
                            .await;
                    });
                    continue;
                };
                let session = Arc::clone(&session);
                let services = Arc::clone(&services);
                let name = name.clone();
                tokio::spawn(async move {
                    let outcome = match tokio::time::timeout(
                        HOST_REQUEST_TIMEOUT,
                        services.handle(&name, &method, params),
                    )
                    .await
                    {
                        Ok(outcome) => outcome,
                        Err(_) => Err(RpcError::new(
                            codes::INTERNAL_ERROR,
                            "host request timed out",
                        )),
                    };
                    session
                        .reply(&name, protocol::response_line(&id, &outcome))
                        .await;
                    drop(permit);
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn capped_reader_splits_lines_and_refuses_floods() {
        let input: &[u8] = b"{\"a\":1}\n{\"b\":2}\npartial";
        let mut reader = BufReader::new(input);
        let mut buf = Vec::new();
        assert!(read_capped_line(&mut reader, &mut buf, 64).await.unwrap());
        assert_eq!(buf, b"{\"a\":1}");
        assert!(read_capped_line(&mut reader, &mut buf, 64).await.unwrap());
        assert_eq!(buf, b"{\"b\":2}");
        assert!(read_capped_line(&mut reader, &mut buf, 64).await.unwrap());
        assert_eq!(buf, b"partial");
        assert!(!read_capped_line(&mut reader, &mut buf, 64).await.unwrap());

        let flood = vec![b'x'; 100];
        let mut reader = BufReader::new(flood.as_slice());
        assert!(read_capped_line(&mut reader, &mut buf, 64).await.is_err());
    }

    #[tokio::test]
    async fn log_lines_are_capped_lossy_and_keep_draining() {
        let mut input = vec![b'x'; 100];
        input.extend_from_slice(b"\n\xff\xfe ok\nlast");
        let mut reader = BufReader::new(input.as_slice());
        let mut buf = Vec::new();
        assert!(read_log_line(&mut reader, &mut buf, 10).await.unwrap());
        assert_eq!(buf.len(), 10);
        assert!(read_log_line(&mut reader, &mut buf, 10).await.unwrap());
        assert!(String::from_utf8_lossy(&buf).ends_with(" ok"));
        assert!(read_log_line(&mut reader, &mut buf, 10).await.unwrap());
        assert_eq!(buf, b"last");
        assert!(!read_log_line(&mut reader, &mut buf, 10).await.unwrap());
    }

    #[test]
    fn command_defaults_to_the_python_helper_and_keeps_custom_ones_inside() {
        let mut manifest = PluginManifest {
            entrypoint: "plugin:Toy".to_owned(),
            ..PluginManifest::default()
        };
        let dir = Path::new("/plugins/toy");
        let python = plugin_command(&manifest, dir, "python3").unwrap();
        assert_eq!(python.program, "python3");
        assert_eq!(python.args, ["-m", "droppedneedle_plugin", "plugin:Toy"]);

        manifest.command = vec!["./bin/toy".to_owned(), "--serve".to_owned()];
        let custom = plugin_command(&manifest, dir, "python3").unwrap();
        assert_eq!(custom.program, "/plugins/toy/bin/toy");
        manifest.command = vec!["./../escape".to_owned()];
        assert!(plugin_command(&manifest, dir, "python3").is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn settings_saved_during_handshake_reaches_child() {
        use std::sync::atomic::AtomicU64;
        use tokio::io::AsyncWriteExt as _;
        use tokio::net::UnixListener;

        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let root =
            TempDir(std::env::temp_dir().join(format!("dn-hs-{}-{seq}", std::process::id())));
        std::fs::create_dir_all(&root.0).unwrap();

        let script = r#"
import json, socket, sys

barrier = sys.argv[1]
init_token = None
settings = {}
updates = 0

for raw in sys.stdin:
    msg = json.loads(raw)
    method = msg.get("method")
    req_id = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        settings = dict(params.get("settings") or {})
        init_token = settings.get("token")
        if barrier:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.connect(barrier)
            sock.recv(1)
            sock.close()
        out = {"jsonrpc": "2.0", "id": req_id, "result": {"protocol_version": 1, "capabilities": ["publisher"]}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif method == "settings.update":
        updates += 1
        settings = dict(params.get("settings") or {})
    elif method == "plugin.health":
        out = {"jsonrpc": "2.0", "id": req_id, "result": {"status": "ok", "message": "", "configured": True}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif method == "echo":
        out = {"jsonrpc": "2.0", "id": req_id, "result": {"init_token": init_token, "settings": settings, "updates": updates}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
    elif method == "shutdown":
        out = {"jsonrpc": "2.0", "id": req_id, "result": {}}
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()
        break
"#;

        let supervisor = Supervisor::new(
            Arc::new(droppedneedle_kernel::clock::SystemClock),
            CancellationToken::new(),
        );
        let launcher = ProcessLauncher::new(root.0.clone(), supervisor.clone());

        // Case 1: two settings saves arrive mid-handshake; child must receive one coalesced update with v2.
        let barrier_path = root.0.join("b.sock");
        let listener = UnixListener::bind(&barrier_path).unwrap();
        let mut manifest = PluginManifest {
            name: "hs-race".to_owned(),
            version: "1.0.0".to_owned(),
            api_version: crate::manifest::PLUGIN_API_VERSION,
            command: vec![
                "python3".to_owned(),
                "-u".to_owned(),
                "-c".to_owned(),
                script.to_owned(),
                barrier_path.to_string_lossy().into_owned(),
            ],
            capabilities: vec![crate::manifest::Capability::Publisher],
            ..PluginManifest::default()
        };
        let conn = launcher
            .launch(LaunchSpec {
                manifest: manifest.clone(),
                plugin_dir: root.0.clone(),
                data_dir: root.0.join("data-race"),
                settings: HashMap::from([("token".to_owned(), "v0".to_owned())]),
                services: Arc::new(HostRequests::detached()),
            })
            .unwrap();

        let (mut peer, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .expect("child reached initialize barrier")
            .unwrap();
        conn.notify(
            methods::SETTINGS_UPDATE,
            serde_json::json!({ "settings": { "token": "v1" } }),
        );
        conn.notify(
            methods::SETTINGS_UPDATE,
            serde_json::json!({ "settings": { "token": "v2" } }),
        );
        peer.write_all(b"g").await.unwrap();
        drop(peer);

        let reply = conn
            .call("echo", Value::Null, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(reply["init_token"], "v0");
        assert_eq!(reply["settings"]["token"], "v2");
        assert_eq!(
            reply["updates"], 1,
            "expected one coalesced catch-up update"
        );

        // Post-handshake save arrives in order as update #2.
        conn.notify(
            methods::SETTINGS_UPDATE,
            serde_json::json!({ "settings": { "token": "v3" } }),
        );
        let after = conn
            .call("echo", Value::Null, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(after["settings"]["token"], "v3");
        assert_eq!(after["updates"], 2);
        conn.stop().await;

        // Case 2: clean startup with no mid-handshake save sends zero extra settings.update.
        manifest.name = "hs-clean".to_owned();
        manifest.command[4] = String::new();
        let clean = launcher
            .launch(LaunchSpec {
                manifest,
                plugin_dir: root.0.clone(),
                data_dir: root.0.join("data-clean"),
                settings: HashMap::from([("token".to_owned(), "clean".to_owned())]),
                services: Arc::new(HostRequests::detached()),
            })
            .unwrap();
        let clean_reply = clean
            .call("echo", Value::Null, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(clean_reply["init_token"], "clean");
        assert_eq!(clean_reply["settings"]["token"], "clean");
        assert_eq!(clean_reply["updates"], 0);
        clean.stop().await;
    }
}
