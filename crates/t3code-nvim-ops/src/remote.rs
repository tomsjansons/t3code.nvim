//! Files on linked machines: copy there, fetch from there.
use crate::proc::wait_with_timeout;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use t3code_nvim_mcp::{T3Error, R};
use t3code_nvim_model::{Env, Get};

/// The largest file [`RemoteFiles::fetch`] brings back by default: 20 MiB.
pub const MAX_FETCH: u64 = 20 * 1024 * 1024;

/// Moving files to and from another machine.
pub trait RemoteFiles: Send + Sync {
    /// Copy `local` to `remote` on `host` (creating `/tmp/t3code-nvim`). The error's text is the
    /// failure as the remote side put it (its stderr, or "timed out").
    fn copy_to(&self, host: &str, local: &Path, remote: &str) -> R<()>;

    /// Fetch `remote` from `host` into `local` (written atomically), if it is a file of at
    /// most `max_bytes`.
    fn fetch(&self, host: &str, remote: &str, local: &Path, max_bytes: u64) -> R<()>;

    /// Run `sh -c script _ args…` on `host` and return its stdout. The error's text is its
    /// stderr (or "timed out").
    fn run(&self, host: &str, script: &str, args: &[&str], timeout: Duration) -> R<Vec<u8>> {
        let _ = (host, script, args, timeout);
        Err(T3Error::Transport("running commands there isn't supported".into()))
    }

    /// The command (program first) whose stdin and stdout reach `target` (`addr:port`) as
    /// `host` sees it: `ssh -W target host`.
    fn tunnel(&self, host: &str, target: &str) -> R<Vec<OsString>> {
        let _ = (host, target);
        Err(T3Error::Transport("tunnels there aren't supported".into()))
    }
}

/// `sh -c script t3 args…` as one shell command line.
pub fn sh_command(script: &str, args: &[&str]) -> String {
    let mut c = format!("sh -c {} t3", shell_quote(script));
    for a in args {
        c.push(' ');
        c.push_str(&if a.is_empty() { "''".to_string() } else { shell_quote(a) });
    }
    c
}

/// Run `cmd` to completion within `timeout`: its stdout, or its stderr as a transport error.
pub fn output_of(mut cmd: Command, timeout: Duration, what: &str) -> R<Vec<u8>> {
    let child = spawn(cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()))?;
    let Some(out) = wait_with_timeout(child, timeout) else {
        return Err(T3Error::Transport(format!("{what}: timed out")));
    };
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(T3Error::Transport(if why.is_empty() {
            format!("{what} failed ({})", out.status)
        } else {
            format!("{what}: {why}")
        }));
    }
    Ok(out.stdout)
}

/// [`RemoteFiles`] over `ssh`, with a shared connection (ControlMaster) so repeated copies and
/// fetches are quick.
#[derive(Clone, Debug)]
pub struct SshRemoteFiles {
    /// The ssh binary (`ssh`, found on `PATH`).
    pub program: OsString,
    /// Where the control sockets go (`ssh-%C`).
    pub control_dir: PathBuf,
    /// How long one copy or fetch may take.
    pub timeout: Duration,
}

impl SshRemoteFiles {
    /// `ssh` on `PATH`, control sockets in `control_dir`, 120 s per transfer.
    pub fn new(control_dir: impl Into<PathBuf>) -> SshRemoteFiles {
        SshRemoteFiles { program: "ssh".into(), control_dir: control_dir.into(), timeout: Duration::from_secs(120) }
    }

    /// The `ssh` command that runs `remote_cmd` on `host` (after `--`, so a host can never be
    /// read as an option; [`check_host`] refuses ones that look like options anyway).
    pub fn command(&self, host: &str, remote_cmd: &str) -> Command {
        let mut c = Command::new(&self.program);
        c.args(self.options()).args(["--", host, remote_cmd]);
        c
    }

    /// The options every connection takes: never prompt, and share one connection.
    fn options(&self) -> Vec<OsString> {
        let ctl = self.control_dir.join("ssh-%C");
        let _ = std::fs::create_dir_all(&self.control_dir);
        let mut o: Vec<OsString> =
            ["-o", "BatchMode=yes", "-o", "ConnectTimeout=8", "-o", "ControlMaster=auto", "-o"].map(Into::into).into();
        o.push(format!("ControlPath={}", ctl.display()).into());
        o.extend(["-o", "ControlPersist=120"].map(Into::into));
        o
    }
}

/// `ETXTBSY`: the program is open for writing somewhere (another thread forked while it was
/// being written, and the child hasn't exec'd yet).
const ETXTBSY: i32 = 26;

/// Spawn, retrying a few times on `ETXTBSY`; other failures (and a lasting `ETXTBSY`) are a
/// transport error naming the program.
fn spawn(c: &mut Command) -> R<std::process::Child> {
    let mut tries = 0;
    loop {
        match c.spawn() {
            Ok(child) => return Ok(child),
            Err(e) if e.raw_os_error() == Some(ETXTBSY) && tries < 5 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(20 * tries));
            }
            Err(e) => {
                let prog = c.get_program().to_string_lossy().into_owned();
                return Err(T3Error::Transport(format!("could not run {prog}: {e}")));
            }
        }
    }
}

/// A host name ssh can take: not empty, no leading `-` (it would be an option), no
/// whitespace or control characters.
pub fn check_host(host: &str) -> R<()> {
    if host.is_empty() || host.starts_with('-') || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(T3Error::Local(format!("not a usable ssh host: {host:?} (see hosts.json)")));
    }
    Ok(())
}

impl RemoteFiles for SshRemoteFiles {
    fn tunnel(&self, host: &str, target: &str) -> R<Vec<OsString>> {
        check_host(host)?;
        let mut argv = vec![self.program.clone()];
        argv.extend(self.options());
        argv.extend(["-W", target, "--", host].map(Into::into));
        Ok(argv)
    }

    fn run(&self, host: &str, script: &str, args: &[&str], timeout: Duration) -> R<Vec<u8>> {
        check_host(host)?;
        output_of(self.command(host, &sh_command(script, args)), timeout, host)
    }

    fn copy_to(&self, host: &str, local: &Path, remote: &str) -> R<()> {
        check_host(host)?;
        let fh = std::fs::File::open(local).map_err(|e| T3Error::Local(e.to_string()))?;
        let child = spawn(
            self.command(host, &format!("mkdir -p /tmp/t3code-nvim && cat > {}", shell_quote(remote)))
                .stdin(fh)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
        )?;
        let out = wait_with_timeout(child, self.timeout);
        if out.as_ref().map(|o| o.status.success()).unwrap_or(false) {
            return Ok(());
        }
        let stderr = out.map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string()).unwrap_or("timed out".into());
        Err(T3Error::Transport(stderr))
    }

    fn fetch(&self, host: &str, remote: &str, local: &Path, max_bytes: u64) -> R<()> {
        check_host(host)?;
        let q = shell_quote(remote);
        let cmd = format!("test -f {q} && test $(stat -c %s {q}) -le {max_bytes} && cat {q}");
        let child = spawn(self.command(host, &cmd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()))?;
        let out = wait_with_timeout(child, self.timeout);
        let Some(out) = out else {
            return Err(T3Error::Transport(format!("fetching {remote} from {host}: timed out")));
        };
        if !out.status.success() || out.stdout.is_empty() {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(T3Error::Transport(format!("fetching {remote} from {host} failed: {why}")));
        }
        if let Some(dir) = local.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = PathBuf::from(format!("{}.part", local.display()));
        std::fs::write(&tmp, &out.stdout)
            .and_then(|_| std::fs::rename(&tmp, local))
            .map_err(|e| T3Error::Local(format!("{}: {e}", local.display())))
    }
}

/// The SSH host for a machine: `hosts.json` (`{"<env id or label>": "host"}`), else its T3
/// label (fine when that is a hostname, an ssh alias or a tailnet name).
pub fn ssh_host(env: &Env, hosts_file: &Path) -> String {
    let hosts = std::fs::read_to_string(hosts_file)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .unwrap_or(json!({}));
    hosts.s(&env.id).or(hosts.s(&env.label)).unwrap_or(&env.label).to_string()
}

/// The default `hosts.json` (`~/.config/t3code-nvim/hosts.json`).
pub fn hosts_file() -> PathBuf {
    t3code_nvim_mcp::paths::conf_dir().join("hosts.json")
}

/// Quote for a POSIX shell, leaving safe strings bare (as Python's `shlex.quote`).
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}
