//! [`DaemonConfig`]: every path and knob the daemon uses, so tests can point it at temp dirs
//! and a fake server instead of `~/.config`, `~/.cache` and the real T3.
//!
//! [`DaemonConfig::from_env`] builds the real one, honouring these overrides:
//!
//! | variable | default | what |
//! |---|---|---|
//! | `T3CODE_NVIM_SOCKET` | `$XDG_RUNTIME_DIR/t3code-nvim/sock` (else `/tmp/t3code-nvim-$UID/sock`) | the socket |
//! | `T3CODE_NVIM_SERVER_URL` | from T3's `server-runtime.json` | the T3 server's origin |
//! | `T3CODE_NVIM_TOKEN_FILE` | `~/.config/t3code-nvim/token` | the MCP token |
//! | `T3CODE_NVIM_RPC_TOKEN_FILE` | `~/.config/t3code-nvim/rpc-token` | t3code-nvim's own T3 session (secret requests) |
//! | `T3CODE_NVIM_T3_CLI` | `~/.t3/bin/t3`, else `t3` | the `t3` CLI (`login{secrets}` runs `t3 auth session issue`) |
//! | `T3CODE_NVIM_CACHE_DIR` | `~/.cache/t3code-nvim` | baseline, journal, image map, remote image cache, log |
//! | `T3CODE_NVIM_T3_SETTINGS` | `~/.t3/userdata/settings.json` | T3's user settings (`snoozePresets`) |
//! | `T3CODE_NVIM_CONFIG` | `~/.config/t3code-nvim/t3code-nvim.toml` | t3code-nvim's settings (`inbox`, `[term]`, `[lifecycle]`) |
//! | `T3CODE_NVIM_TERM_PREFIX` | `[term] prefix`, else `t3@` | terminal session name prefix (tests: `t3nt-`) |
//! | `T3CODE_NVIM_HOSTS_FILE` | `~/.config/t3code-nvim/hosts.json` | SSH hosts of linked machines |
//! | `T3CODE_NVIM_SPOOL_DIR` | `$XDG_RUNTIME_DIR/t3code-nvim/spool` (else `<cache>/spool`) | where `data_b64` attachments are written |
//! | `T3CODE_NVIM_DONE` | `needs-you` | `done`: finished turns are reported as done |
//! | `T3CODE_NVIM_IDLE_EXIT_SECS` | 600 | exit this long after the last client left |
//! | `T3CODE_NVIM_PERSIST_SECS` | 5 | save the signal baseline at most this often |
//! | `T3CODE_NVIM_QUEUE_FRAMES` | 4096 | a client's outgoing queue (frames) before it is reset; only with `T3CODE_NVIM_TEST=1` |
//! | `T3CODE_NVIM_SERVE_VERSION` | the build's | the version the daemon claims; only with `T3CODE_NVIM_TEST=1` (tests of the upgrade path) |
use crate::socket;
use std::path::{Path, PathBuf};
use std::time::Duration;
use t3code_nvim_hub::QueueLimits;
use t3code_nvim_signals::DoneMode;

/// The daemon's configuration.
#[derive(Clone, Debug)]
pub struct DaemonConfig {
    /// The Unix socket to listen on.
    pub socket: PathBuf,
    /// The lock file held for the daemon's life (single instance).
    pub lock: PathBuf,
    /// t3code-nvim's cache directory: `signals.json`, `journal.json`, `images.json`, `remote/`.
    pub cache_dir: PathBuf,
    /// The MCP token file.
    pub token_file: PathBuf,
    /// t3code-nvim's own T3 session (a standard bearer token): T3's WebSocket RPC, which
    /// secret requests are answered over, refuses the MCP one.
    pub rpc_token_file: PathBuf,
    /// The `t3` CLI that issues that session.
    pub t3_cli: PathBuf,
    /// Where T3's WebSocket RPC is, when not at [`DaemonConfig::server_url`]'s origin (tests,
    /// whose fake MCP and fake RPC servers listen apart).
    pub rpc_url: Option<String>,
    /// The T3 server's origin; `None` reads it from T3's `server-runtime.json` on every new
    /// client (the port changes when T3 restarts).
    pub server_url: Option<String>,
    /// T3's user settings.
    pub t3_settings: PathBuf,
    /// `hosts.json`.
    pub hosts_file: PathBuf,
    /// The `ssh` that reaches linked machines (image fetches, completions, secret requests).
    pub ssh: std::ffi::OsString,
    /// `t3code-nvim.toml` (`inbox = [...]`, `[term]`, `[lifecycle]`).
    pub config_file: PathBuf,
    /// `T3CODE_NVIM_TERM_PREFIX`: overrides `[term] prefix` (tests keep their sessions `t3nt-*`).
    pub term_prefix: Option<String>,
    /// Where `data_b64` attachments are spooled (mode 700, files 600).
    pub spool_dir: PathBuf,
    /// The version the daemon speaks (hellos must match it).
    pub version: String,
    /// Workers per environment for list and follower polls.
    pub poll_workers: usize,
    /// Workers per environment for users' requests (they never queue behind polls).
    pub interactive_workers: usize,
    /// How often the image map and T3's settings are checked for changes.
    pub watch_every: Duration,
    /// How often the environment list is read again.
    pub envs_every: Duration,
    /// How long a graceful shutdown waits for in-flight sends.
    pub drain: Duration,
    /// Exit this long after the last client left.
    pub idle_exit: Duration,
    /// Save the baseline at most this often.
    pub persist_every: Duration,
    /// Per-client outgoing queue limits.
    pub queue: QueueLimits,
    /// How finished turns are reported.
    pub done_mode: DoneMode,
    /// Handle SIGTERM / SIGINT (block them in every thread, `sigwait` in one). Off for
    /// in-process tests.
    pub signals: bool,
    /// Shrink each client socket's send buffer to this (tests of slow clients).
    pub sndbuf: Option<usize>,
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn env_secs(var: &str) -> Option<Duration> {
    std::env::var(var).ok()?.trim().parse::<f64>().ok().filter(|s| *s >= 0.0).map(Duration::from_secs_f64)
}

/// The version this build speaks: the package version plus the executable's mtime, so a
/// rebuilt client replaces a daemon still running the old binary. Computed once per process
/// from `/proc/self/exe`, which keeps pointing at the binary this process runs even after it
/// was replaced on disk.
pub fn build_version() -> String {
    static V: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    V.get_or_init(|| {
        let mtime = std::fs::metadata("/proc/self/exe")
            .or_else(|_| std::env::current_exe().and_then(std::fs::metadata))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("{}+{mtime}", env!("CARGO_PKG_VERSION"))
    })
    .clone()
}

/// A version's order: the package version's numbers, then the build's mtime. `None` when it
/// isn't of [`build_version`]'s form.
pub fn version_order(v: &str) -> Option<(Vec<u64>, u64)> {
    let (pkg, mtime) = v.split_once('+')?;
    let pkg = pkg.split(['.', '-']).map(|p| p.parse::<u64>().unwrap_or(0)).collect();
    Some((pkg, mtime.parse().ok()?))
}

/// Whether a client of version `client` should replace a daemon of version `daemon`: only a
/// newer build does (an older client is told to restart instead).
pub fn replaces(client: &str, daemon: &str) -> bool {
    match (version_order(client), version_order(daemon)) {
        (Some(c), Some(d)) => c > d,
        (Some(_), None) => true, // a daemon of no known build
        _ => false,
    }
}

/// Test-only overrides are honoured only with `T3CODE_NVIM_TEST=1`.
fn testing() -> bool {
    std::env::var("T3CODE_NVIM_TEST").is_ok_and(|v| v == "1")
}

/// The socket path clients and the daemon agree on: `$T3CODE_NVIM_SOCKET`, else the default.
pub fn socket_path() -> PathBuf {
    env_path("T3CODE_NVIM_SOCKET").unwrap_or_else(socket::default_socket)
}

/// The lock file for a socket: `lock` next to the default socket, else `<socket>.lock`.
pub fn lock_for(sock: &Path) -> PathBuf {
    if sock == socket::default_socket() {
        sock.with_file_name("lock")
    } else {
        let mut s = sock.as_os_str().to_owned();
        s.push(".lock");
        PathBuf::from(s)
    }
}

/// The default spool: `$XDG_RUNTIME_DIR/t3code-nvim/spool` (private, in memory), else `cache/spool`.
pub fn default_spool(cache: &Path) -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d).join("t3code-nvim/spool"),
        None => cache.join("spool"),
    }
}

impl DaemonConfig {
    /// Everything under `cache_dir` and `socket`, with defaults for the rest; no environment
    /// variables read (tests).
    pub fn with_paths(socket: impl Into<PathBuf>, cache_dir: impl Into<PathBuf>) -> DaemonConfig {
        let socket = socket.into();
        let cache_dir = cache_dir.into();
        DaemonConfig {
            lock: lock_for(&socket),
            socket,
            token_file: cache_dir.join("token"),
            rpc_token_file: cache_dir.join("rpc-token"),
            t3_cli: PathBuf::from("t3"),
            rpc_url: None,
            server_url: None,
            t3_settings: cache_dir.join("t3-settings.json"),
            hosts_file: cache_dir.join("hosts.json"),
            ssh: "ssh".into(),
            config_file: cache_dir.join("t3code-nvim.toml"),
            term_prefix: None,
            spool_dir: cache_dir.join("spool"),
            cache_dir,
            version: build_version(),
            poll_workers: 2,
            interactive_workers: 2,
            watch_every: Duration::from_secs(2),
            envs_every: Duration::from_secs(300),
            drain: Duration::from_secs(5),
            idle_exit: Duration::from_secs(600),
            persist_every: Duration::from_secs(5),
            queue: QueueLimits::default(),
            done_mode: DoneMode::NeedsYou,
            signals: false,
            sndbuf: None,
        }
    }

    /// The real configuration: defaults, then the `T3CODE_NVIM_*` overrides (see the module docs),
    /// then `socket` if given (`t3code-nvim serve --socket`).
    pub fn from_env(socket: Option<PathBuf>) -> DaemonConfig {
        let socket = socket.unwrap_or_else(socket_path);
        let cache = env_path("T3CODE_NVIM_CACHE_DIR").unwrap_or_else(t3code_nvim_mcp::paths::cache_dir);
        let mut c = DaemonConfig::with_paths(socket, cache);
        c.token_file = env_path("T3CODE_NVIM_TOKEN_FILE").unwrap_or_else(t3code_nvim_mcp::paths::token_file);
        c.rpc_token_file =
            env_path("T3CODE_NVIM_RPC_TOKEN_FILE").unwrap_or_else(t3code_nvim_mcp::paths::rpc_token_file);
        c.t3_cli = env_path("T3CODE_NVIM_T3_CLI")
            .unwrap_or_else(|| t3code_nvim_t3rpc::t3_cli(&t3code_nvim_mcp::paths::t3_home()));
        c.server_url = std::env::var("T3CODE_NVIM_SERVER_URL").ok().filter(|s| !s.is_empty());
        c.t3_settings = env_path("T3CODE_NVIM_T3_SETTINGS")
            .unwrap_or_else(|| t3code_nvim_mcp::paths::t3_home().join("userdata/settings.json"));
        c.hosts_file = env_path("T3CODE_NVIM_HOSTS_FILE").unwrap_or_else(t3code_nvim_ops::remote::hosts_file);
        c.config_file = env_path("T3CODE_NVIM_CONFIG")
            .unwrap_or_else(|| t3code_nvim_mcp::paths::conf_dir().join("t3code-nvim.toml"));
        c.term_prefix = std::env::var("T3CODE_NVIM_TERM_PREFIX").ok().filter(|s| !s.is_empty());
        c.spool_dir = env_path("T3CODE_NVIM_SPOOL_DIR").unwrap_or_else(|| default_spool(&c.cache_dir));
        if let (true, Ok(v)) = (testing(), std::env::var("T3CODE_NVIM_SERVE_VERSION")) {
            c.version = v;
        }
        c.done_mode = DoneMode::parse(&std::env::var("T3CODE_NVIM_DONE").unwrap_or_default());
        if let Some(d) = env_secs("T3CODE_NVIM_IDLE_EXIT_SECS") {
            c.idle_exit = d;
        }
        if let Some(d) = env_secs("T3CODE_NVIM_PERSIST_SECS") {
            c.persist_every = d;
        }
        if let Some(n) =
            std::env::var("T3CODE_NVIM_QUEUE_FRAMES").ok().filter(|_| testing()).and_then(|s| s.parse::<u64>().ok())
        {
            c.queue.frames = n.max(1);
        }
        c.signals = true;
        c
    }

    /// `signals.json`.
    pub fn baseline_file(&self) -> PathBuf {
        self.cache_dir.join("signals.json")
    }

    /// `journal.json`.
    pub fn journal_file(&self) -> PathBuf {
        self.cache_dir.join("journal.json")
    }

    /// `images.json`.
    pub fn images_file(&self) -> PathBuf {
        self.cache_dir.join("images.json")
    }

    /// The remote image cache.
    pub fn remote_cache(&self) -> PathBuf {
        self.cache_dir.join("remote")
    }

    /// `daemon.log` (where a detached daemon's stderr goes).
    pub fn log_file(&self) -> PathBuf {
        self.cache_dir.join("daemon.log")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_newer_clients_replace_daemons() {
        assert!(replaces("0.2.0+200", "0.2.0+100"));
        assert!(!replaces("0.2.0+100", "0.2.0+200"));
        assert!(!replaces("0.2.0+100", "0.2.0+100"));
        assert!(replaces("0.3.0+1", "0.2.0+100"));
        assert!(replaces("0.2.0+1", "0.0.0-old"), "a daemon of no known build");
        assert!(!replaces("weird", "0.2.0+1"));
        assert_eq!(build_version(), build_version());
    }

    #[test]
    fn lock_files_sit_next_to_the_socket() {
        assert_eq!(lock_for(Path::new("/x/y/sock")), PathBuf::from("/x/y/sock.lock"));
        assert_eq!(lock_for(&socket::default_socket()), socket::default_socket().with_file_name("lock"));
    }
}
