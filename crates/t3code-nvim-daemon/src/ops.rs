//! Ops: the hub's side effects outside MCP, each on its own thread (they are rare and slow:
//! uploads, SSH copies, image fetches, a browser sign-in).
use crate::pool::error_info;
use crate::runtime::Msg;
use crate::{DaemonConfig, Factory};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use t3code_nvim_hub::{Corr, ErrorInfo, Op};
use t3code_nvim_mcp::{T3Error, R};
use t3code_nvim_ops::{
    expand_user, launch_with_files, send_with_files, FileSpec, ImageMap, RemoteFiles, SendCtx, SshRemoteFiles,
    T3Uploads,
};
use t3code_nvim_proto::request::CompleteWhat;
use t3code_nvim_proto::{ErrorKind, FileRef};

/// What every op needs.
#[derive(Clone)]
pub(crate) struct OpsCtx {
    pub cfg: Arc<DaemonConfig>,
    pub factory: Arc<Factory>,
    pub results: Sender<Msg>,
    /// Re-read the environments now (after a sign-in).
    pub envs_nudge: Sender<()>,
    pub remote: Arc<dyn RemoteFiles>,
    /// `TermOpen`.
    pub terminals: Arc<dyn crate::term::Terminals>,
    /// Image fetches go to a small pool ([`FETCHERS`] threads): a chat full of remote images
    /// must not start a thread (and an SSH transfer) per image.
    /// (`None` in the fetchers' own copies, so the pool ends with the daemon's.)
    fetches: Option<Sender<(Corr, Op)>>,
}

/// Threads fetching images.
pub const FETCHERS: usize = 4;

impl OpsCtx {
    pub fn new(
        cfg: Arc<DaemonConfig>,
        factory: Arc<Factory>,
        results: Sender<Msg>,
        envs_nudge: Sender<()>,
        terminals: Arc<dyn crate::term::Terminals>,
    ) -> OpsCtx {
        let remote: Arc<dyn RemoteFiles> =
            Arc::new(SshRemoteFiles { program: cfg.ssh.clone(), ..SshRemoteFiles::new(cfg.cache_dir.clone()) });
        let (fetches, rx) = std::sync::mpsc::channel::<(Corr, Op)>();
        let rx = Arc::new(std::sync::Mutex::new(rx));
        let ctx = OpsCtx { cfg, factory, results, envs_nudge, remote, terminals, fetches: None };
        for i in 0..FETCHERS {
            let (rx, ctx) = (rx.clone(), ctx.clone());
            let spawned = std::thread::Builder::new().name(format!("t3code-nvim-fetch-{i}")).spawn(move || loop {
                let job = rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                let Ok((corr, op)) = job else { return };
                let (result, files) = ctx.run(corr, op);
                if ctx.results.send(Msg::OpsResult { corr, result, files }).is_err() {
                    return;
                }
            });
            if let Err(e) = spawned {
                crate::log!("could not start an image fetcher: {e}");
            }
        }
        OpsCtx { fetches: Some(fetches), ..ctx }
    }

    /// Run an op in the background; its result comes back as [`Msg::OpsResult`].
    pub fn start(&self, corr: Corr, op: Op) {
        // an image already in the cache needs no thread
        if let Op::FetchImage { local, .. } = &op {
            if Path::new(local).is_file() {
                let _ = self.results.send(Msg::OpsResult { corr, result: Ok(local.clone()), files: vec![] });
                return;
            }
            if self.fetches.as_ref().is_none_or(|f| f.send((corr, op)).is_err()) {
                let result = Err(ErrorInfo::new(ErrorKind::Transport, "no image fetcher"));
                let _ = self.results.send(Msg::OpsResult { corr, result, files: vec![] });
            }
            return;
        }
        let ctx = self.clone();
        let spawned = std::thread::Builder::new().name(format!("t3code-nvim-op-{corr}")).spawn(move || {
            let (result, files) = ctx.run(corr, op);
            let _ = ctx.results.send(Msg::OpsResult { corr, result, files });
        });
        if let Err(e) = spawned {
            let result = Err(ErrorInfo::new(ErrorKind::Transport, format!("could not start the op: {e}")));
            let _ = self.results.send(Msg::OpsResult { corr, result, files: vec![] });
        }
    }

    fn run(&self, corr: Corr, op: Op) -> (Result<String, ErrorInfo>, Vec<String>) {
        match op {
            Op::SendWithFiles { env, thread_id, text, files } => match self.send(&env, &thread_id, &text, &files) {
                Ok((note, paths)) => (Ok(note), paths),
                Err(e) => (Err(error_info(&e)), vec![]),
            },
            Op::LaunchWithFiles { env, args, files } => match self.launch(&env, args, &files) {
                Ok((tid, paths)) => (Ok(tid), paths),
                Err(e) => (Err(error_info(&e)), vec![]),
            },
            Op::FetchImage { env, remote, local } => {
                let host = t3code_nvim_ops::ssh_host(&env, &self.cfg.hosts_file);
                let r = self.remote.fetch(&host, &remote, Path::new(&local), t3code_nvim_ops::MAX_FETCH);
                (r.map(|()| local).map_err(|e| error_info(&e)), vec![])
            }
            Op::Login => (self.login(corr).map_err(|e| error_info(&e)), vec![]),
            Op::LoginSecrets { env } => (self.login_secrets(env.as_ref()), vec![]),
            Op::SecretCard { env, thread_id, item_id } => {
                let r = self.rpc(&env).and_then(|rpc| {
                    t3code_nvim_t3rpc::secrets::card(&rpc, &thread_id, &item_id, SECRET_TIMEOUT)
                        .map_err(|e| rpc_error(t3code_nvim_t3rpc::secrets::GET_TURN_ITEM, e, &env))
                });
                (r.map(|card| serde_json::to_string(&card).unwrap_or_default()), vec![])
            }
            Op::SecretAnswer { env, thread_id, item_id, answer } => {
                let r = self.rpc(&env).and_then(|rpc| {
                    t3code_nvim_t3rpc::secrets::answer(&rpc, &thread_id, &item_id, &answer, SECRET_TIMEOUT)
                        .map_err(|e| rpc_error(t3code_nvim_t3rpc::secrets::ANSWER, e, &env))
                });
                // the value goes with `answer`, dropped (and zeroed) here
                drop(answer);
                (r.map(|()| String::new()), vec![])
            }
            Op::TermOpen { key, env, cwd, title, ssh_auth_sock } => {
                let vars = t3code_nvim_term::TermTarget::passed_vars(|k| {
                    if k == "SSH_AUTH_SOCK" {
                        ssh_auth_sock.clone()
                    } else {
                        None
                    }
                });
                let target = t3code_nvim_term::TermTarget { key, env, cwd, label: title, vars };
                let r = self.terminals.open(&target).map(|o| {
                    for w in &o.warnings {
                        crate::log!("term.open {}: {w}", target.key);
                    }
                    serde_json::json!({"session": o.session, "created": o.created}).to_string()
                });
                if let Ok(s) = &r {
                    crate::log!("term.open {}: {s}", target.key);
                }
                (r.map_err(|e| ErrorInfo::new(ErrorKind::Transport, e.0)), vec![])
            }
            Op::Complete { env, cwd, provider, what } => {
                (self.complete(&env, cwd, provider.as_deref(), what).map_err(|e| error_info(&e)), vec![])
            }
        }
    }

    /// `Op::Complete`: the listing script, here or over SSH, parsed into `Completions` (JSON).
    fn complete(
        &self,
        env: &t3code_nvim_model::Env,
        cwd: Option<String>,
        provider: Option<&str>,
        what: CompleteWhat,
    ) -> R<String> {
        use t3code_nvim_ops::complete as c;
        let timeout = std::time::Duration::from_secs(15);
        let family = c::family(provider);
        let (script, args): (String, Vec<&str>) = match what {
            CompleteWhat::Files => {
                let Some(dir) = cwd.as_deref() else {
                    return Err(T3Error::Local("the thread has no worktree or project folder".into()));
                };
                (c::files_script(), vec![dir])
            }
            CompleteWhat::Commands => (c::commands_script(), vec![cwd.as_deref().unwrap_or(""), family]),
        };
        let out = if env.local {
            let mut cmd = std::process::Command::new("sh");
            cmd.arg("-c").arg(&script).arg("t3").args(&args);
            t3code_nvim_ops::output_of(cmd, timeout, "listing")?
        } else {
            let host = t3code_nvim_ops::ssh_host(env, &self.cfg.hosts_file);
            self.remote.run(&host, &script, &args, timeout)?
        };
        let out = String::from_utf8_lossy(&out);
        let list = match what {
            CompleteWhat::Files => c::parse_files(cwd, &out),
            CompleteWhat::Commands => c::parse_commands(cwd, family, &out),
        };
        serde_json::to_string(&list).map_err(|e| T3Error::Local(e.to_string()))
    }

    /// `send_with_files`, after spooling inline bytes. Returns the note and the local paths.
    fn send(
        &self,
        env: &t3code_nvim_model::Env,
        thread_id: &str,
        text: &str,
        files: &[FileRef],
    ) -> R<(String, Vec<String>)> {
        self.with_files(env, thread_id, files, |ctx, specs| send_with_files(ctx, text, specs))
    }

    /// `launch_with_files`, after spooling inline bytes. Returns `{"threadId", "note"}` as JSON
    /// text and the local paths.
    fn launch(
        &self,
        env: &t3code_nvim_model::Env,
        args: serde_json::Value,
        files: &[FileRef],
    ) -> R<(String, Vec<String>)> {
        self.with_files(env, "", files, |ctx, specs| {
            launch_with_files(ctx, args, specs)
                .map(|(tid, note)| serde_json::json!({"threadId": tid, "note": note}).to_string())
        })
    }

    /// Spool `files`, build the send context, run `f`; the image map is re-read afterwards.
    fn with_files<T>(
        &self,
        env: &t3code_nvim_model::Env,
        thread_id: &str,
        files: &[FileRef],
        f: impl FnOnce(&SendCtx, &[FileSpec]) -> R<T>,
    ) -> R<(T, Vec<String>)> {
        let mut specs = vec![];
        for f in files {
            specs.push(match f {
                FileRef::Path { path, name } => {
                    FileSpec { path: expand_user(path).to_string_lossy().into_owned(), name: name.clone() }
                }
                FileRef::Data { data_b64, name } => {
                    let p = spool(&self.cfg.spool_dir, name, data_b64)?;
                    FileSpec { path: p.to_string_lossy().into_owned(), name: Some(name.clone()) }
                }
            });
        }
        let api = self.factory.client()?;
        let uploads = T3Uploads { origin: api.origin().to_string(), token: api.token.clone(), api };
        let images = ImageMap::new(self.cfg.images_file());
        let ctx = SendCtx {
            env,
            thread_id,
            uploads: &uploads,
            remote: self.remote.as_ref(),
            images: &images,
            hosts_file: &self.cfg.hosts_file,
        };
        let out = f(&ctx, &specs)?;
        // the image map changed: the hub's copy should follow at once
        let _ = self.results.send(Msg::ImageMap(crate::store::image_map(&self.cfg.images_file())));
        Ok((out, specs.into_iter().map(|s| s.path).collect()))
    }

    /// The RPC client for `env`'s T3 with t3code-nvim's own session there: this machine's
    /// directly, a linked one's through `ssh -W` to where its `server-runtime.json` says it is.
    fn rpc(&self, env: &t3code_nvim_model::Env) -> Result<t3code_nvim_t3rpc::Rpc, ErrorInfo> {
        let file = crate::linked::token_file(&self.cfg, env);
        let token = std::fs::read_to_string(&file).map(|s| s.trim().to_string()).unwrap_or_default();
        if token.is_empty() {
            return Err(ErrorInfo::new(ErrorKind::NeedSecretsLogin, no_session(env)));
        }
        if env.local {
            let origin = match &self.cfg.rpc_url {
                Some(u) => u.clone(),
                None => self.factory.origin().map_err(|e| error_info(&e))?,
            };
            return Ok(t3code_nvim_t3rpc::Rpc::new(origin, token));
        }
        let host = t3code_nvim_ops::ssh_host(env, &self.cfg.hosts_file);
        let unreachable =
            |why: String| ErrorInfo::new(ErrorKind::Transport, format!("{}'s T3 (ssh {host}): {why}", env.label));
        let runtime = self
            .remote
            .run(&host, crate::linked::RUNTIME_SCRIPT, &[], FIND_TIMEOUT)
            .map_err(|e| unreachable(e.to_string()))?;
        let (origin, target) = crate::linked::target_of(&runtime).map_err(unreachable)?;
        let argv = self.remote.tunnel(&host, &target).map_err(|e| unreachable(e.to_string()))?;
        Ok(t3code_nvim_t3rpc::Rpc::through(origin, token, t3code_nvim_t3rpc::Tunnel { argv }))
    }

    /// `login{secrets}`: a standard session from `t3 auth session issue`, on this machine or
    /// over SSH on the linked machine `env`, saved here (mode 600).
    fn login_secrets(&self, env: Option<&t3code_nvim_model::Env>) -> Result<String, ErrorInfo> {
        let failed = |e: String| ErrorInfo::new(ErrorKind::Transport, e);
        let (tok, file, label, there) = match env {
            None => {
                let tok = t3code_nvim_t3rpc::issue_token(&self.cfg.t3_cli).map_err(failed)?;
                (tok, self.cfg.rpc_token_file.clone(), t3code_nvim_t3rpc::LABEL.to_string(), "T3".to_string())
            }
            Some(env) => {
                let host = t3code_nvim_ops::ssh_host(env, &self.cfg.hosts_file);
                let label = crate::linked::label();
                let args = t3code_nvim_t3rpc::issue_args(&label);
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                let out = self
                    .remote
                    .run(&host, crate::linked::T3_SCRIPT, &args, ISSUE_TIMEOUT)
                    .map_err(|e| failed(format!("`t3 auth session issue` on {} (ssh {host}): {e}", env.label)))?;
                let tok = t3code_nvim_t3rpc::token_in(&out).map_err(|e| failed(format!("{e} on {}", env.label)))?;
                (tok, crate::linked::token_file(&self.cfg, env), label, format!("{}'s T3", env.label))
            }
        };
        crate::store::write_atomic(&file, format!("{tok}\n").as_bytes())
            .map_err(|e| failed(format!("saving the session to {}: {e}", file.display())))?;
        crate::log!("login: created a session on {there} for secret requests ({})", file.display());
        Ok(format!(
            "created t3code-nvim's session on {there} for secret requests (Settings → Access: \"{label}\", {}); saved to {}",
            t3code_nvim_t3rpc::TTL,
            file.display()
        ))
    }

    /// T3's OAuth: the URL goes out as a note, the token is saved, the environments reread.
    fn login(&self, corr: Corr) -> R<String> {
        let origin = self.factory.origin()?;
        let results = self.results.clone();
        let tok = t3code_nvim_mcp::login_flow(&origin, t3code_nvim_mcp::login::LOGIN_WAIT, move |url| {
            let msg =
                format!("Approve t3code-nvim in T3 (choose Full access so it can message full-access threads): {url}");
            let _ = results.send(Msg::OpsNote { corr, msg });
        })?;
        self.factory.save_token(&tok)?;
        let _ = self.envs_nudge.send(());
        Ok(format!("signed in; token saved to {}", self.cfg.token_file.display()))
    }
}

/// How long a secret card read or answer may take.
const SECRET_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// How long finding a linked machine's T3 (over SSH) may take.
const FIND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// How long issuing a session on a linked machine (over SSH) may take.
const ISSUE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

/// What to say when there is no session for secret requests on `env`.
fn no_session(env: &t3code_nvim_model::Env) -> String {
    match env.local {
        true => "answering secret requests needs t3code-nvim's own T3 session (T3 accepts the MCP sign-in only for MCP)".into(),
        false => format!(
            "answering secret requests on {} needs t3code-nvim's own session on that machine's T3 (issued there over ssh)",
            env.label
        ),
    }
}

/// An RPC failure as the hub wants it: a refused or missing session asks for `login{secrets}`.
fn rpc_error(method: &str, e: t3code_nvim_t3rpc::RpcError, env: &t3code_nvim_model::Env) -> ErrorInfo {
    use t3code_nvim_t3rpc::RpcError as E;
    match e {
        E::Unauthorized(m) => ErrorInfo::new(ErrorKind::NeedSecretsLogin, format!("{}: {m}", no_session(env))),
        E::Transport(m) => ErrorInfo::new(ErrorKind::Transport, format!("{method}: {m}")),
        E::Failed { message, .. } => {
            ErrorInfo { kind: ErrorKind::T3, tool: Some(method.to_string()), message, mismatch: false }
        }
        E::Protocol(m) => {
            ErrorInfo { kind: ErrorKind::T3, tool: Some(method.to_string()), message: m, mismatch: false }
        }
    }
}

/// Write an inline attachment to `dir` (ours, mode 700: checked) as a fresh file of mode 600,
/// never following a symlink.
pub fn spool(dir: &Path, name: &str, data_b64: &str) -> R<PathBuf> {
    use base64::Engine;
    let data = base64::engine::general_purpose::STANDARD
        .decode(data_b64.trim())
        .map_err(|e| T3Error::Local(format!("{name}: bad base64: {e}")))?;
    let local = |e: std::io::Error| T3Error::Local(format!("spooling {name}: {e}"));
    crate::socket::ensure_dir(dir).map_err(local)?;
    let path = dir.join(format!(
        "{}-{}",
        t3code_nvim_model::text::take(&t3code_nvim_ops::proc::random_hex(), 12),
        safe_name(name)
    ));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(local)?;
    f.write_all(&data).map_err(local)?;
    Ok(path)
}

/// A file name safe to use as-is: path separators and odd characters become `_`.
fn safe_name(name: &str) -> String {
    let s: String =
        name.chars().map(|c| if c.is_alphanumeric() || "._-".contains(c) { c } else { '_' }).take(80).collect();
    let s = s.trim_start_matches('.').to_string();
    if s.is_empty() {
        "file".into()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spooled_files_are_private_and_named_safely() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("spool");
        let p = spool(&dir, "../../etc/pass wd.png", "aGVsbG8=").unwrap();
        assert_eq!(p.parent().unwrap(), dir);
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with("_etc_pass_wd.png") && !name.contains('/'), "{name}");
        assert_eq!(std::fs::read(&p).unwrap(), b"hello");
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        assert!(spool(&dir, "x", "not base64!").is_err());
    }
}

#[cfg(test)]
mod spool_tests {
    #[test]
    fn a_spool_dir_that_is_a_symlink_is_refused() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("real")).unwrap();
        std::os::unix::fs::symlink(d.path().join("real"), d.path().join("link")).unwrap();
        assert!(super::spool(&d.path().join("link"), "a.png", "aGk=").is_err());
    }
}
