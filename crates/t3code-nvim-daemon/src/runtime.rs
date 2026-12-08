//! The hub thread: owns the [`Hub`], takes every event from one channel, stamps it with the
//! time, and carries out the effects.
//!
//! ```text
//!  accept loop ─► reader per client ─┐
//!  writer per client (ClientDrained) ┤
//!  T3 workers (per env × lane) ──────┤──► channel ──► hub thread ──► Hub::handle ──► effects
//!  op threads ───────────────────────┤                    │
//!  env loader, file watcher ─────────┤                    ├─► writers, pools, ops, inbox sink
//!  signal thread (SIGTERM) ──────────┘                    └─► persist, timer, shutdown
//! ```
//!
//! **Exactly one result per call.** The hub thread keeps every call and op in flight with its
//! deadline (the call's timeout plus a little slack). When one overruns it answers "timed out"
//! itself and drops the late result, if one ever comes.
//!
//! **Shutdown.** The socket is removed at once, so new clients spawn a fresh daemon. A graceful
//! shutdown then waits (up to `drain`, 5 s) for interactive calls and sends in flight, so their
//! replies still go out; finally writers get a moment to flush and every connection is closed.
use crate::conn::{self, LiveWriters, Writer};
use crate::inbox::LifecycleSink;
use crate::ops::OpsCtx;
use crate::pool::{timed_out, Job, Pools};
use crate::socket::Lock;
use crate::term::{NoTerminals, TermSink, Terminals};
use crate::{background, store, DaemonConfig, Factory};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashMap;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use t3code_nvim_hub::op_timeout;
use t3code_nvim_hub::{
    ClientId, Corr, Effect, ErrorInfo, Hub, HubConfig, InboxEvent, Input, InputKind, Lane, Op, Persist,
};
use t3code_nvim_inbox::Inbox;
use t3code_nvim_model::{Env, Obj};
use t3code_nvim_proto::Frame;

/// Slack past a call's own timeout before the watchdog answers for it.
const SLACK: Duration = Duration::from_secs(2);
/// Undecodable frames answered per client before it is disconnected.
const RAW_CAP: u32 = 64;
/// How long writers get to flush at exit.
const FLUSH: Duration = Duration::from_secs(1);

/// Everything the hub thread hears.
pub(crate) enum Msg {
    Connected {
        client: ClientId,
        writer: Writer,
    },
    Frame {
        client: ClientId,
        frame: Frame,
    },
    /// A frame the transport answers by itself (an undecodable line), outside the hub's
    /// queue accounting.
    Raw {
        client: ClientId,
        frame: Frame,
    },
    Drained {
        client: ClientId,
        frames: u64,
        bytes: u64,
    },
    Gone {
        client: ClientId,
    },
    T3Result {
        corr: Corr,
        result: Result<Obj, ErrorInfo>,
    },
    OpsResult {
        corr: Corr,
        result: Result<String, ErrorInfo>,
        files: Vec<String>,
    },
    OpsNote {
        corr: Corr,
        msg: String,
    },
    Envs(Vec<Env>),
    EnvsFailed(ErrorInfo),
    ImageMap(Value),
    Settings(Value),
    /// SIGTERM / SIGINT (or a test's stop): shut down; a second one skips the drain.
    Stop {
        graceful: bool,
    },
    /// Tests: die at once, as a SIGKILL would (no persisting, the socket file left behind).
    Crash,
    /// Our socket file was removed or replaced: nobody can reach us any more.
    SocketLost,
    /// From the inbox.
    Inbox(InboxEvent),
    /// The threads with a terminal session changed.
    TermSessions(Vec<t3code_nvim_model::ThreadKey>),
}

/// Where the inbox, lifecycle and terminal effects go.
pub struct Sinks {
    /// `InboxTrack` / `InboxUpdate` / `InboxContext` / `InboxSignal` / `InboxSeen` /
    /// `InboxRetire`; its events go back to the hub.
    pub inbox: Box<dyn Inbox>,
    /// `Lifecycle`.
    pub lifecycle: Box<dyn LifecycleSink>,
    /// `Op::TermOpen`, and which threads have a session.
    pub terminals: Arc<dyn Terminals>,
}

impl Default for Sinks {
    /// Logging only, no terminals (tests).
    fn default() -> Self {
        Sinks {
            inbox: crate::inbox::logged_null(),
            lifecycle: Box::new(crate::NullInbox),
            terminals: Arc::new(NoTerminals),
        }
    }
}

impl Sinks {
    /// What `cfg` (its `t3code-nvim.toml`) asks for.
    pub fn configured(cfg: &DaemonConfig) -> Sinks {
        let terminals: Arc<dyn Terminals> = Arc::new(crate::term::host(cfg));
        Sinks { inbox: crate::inbox::build(cfg), lifecycle: Box::new(TermSink(terminals.clone())), terminals }
    }

    /// This inbox and lifecycle sink, no terminals (tests).
    pub fn with(inbox: Box<dyn Inbox>, lifecycle: Box<dyn LifecycleSink>) -> Sinks {
        Sinks { inbox, lifecycle, terminals: Arc::new(NoTerminals) }
    }
}

/// How a daemon's run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// It shut down (a `shutdown` request, idle, a signal).
    Shutdown,
    /// A test crashed it.
    Crashed,
}

/// A daemon that holds the lock and its bound socket, ready to run.
pub struct Bound {
    cfg: DaemonConfig,
    lock: Lock,
    listener: UnixListener,
    /// The socket file's inode, to notice it being removed or replaced.
    ino: Option<u64>,
}

/// Take the lock and bind the socket: `Ok(None)` when another daemon holds the lock (the
/// caller exits quietly).
pub fn bind(cfg: DaemonConfig) -> std::io::Result<Option<Bound>> {
    crate::socket::prepare_dir(&cfg.socket)?;
    if let Some(dir) = cfg.lock.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let Some(lock) = crate::socket::try_lock(&cfg.lock)? else { return Ok(None) };
    let listener = crate::socket::bind(&cfg.socket)?;
    let ino = std::fs::metadata(&cfg.socket).map(|m| std::os::unix::fs::MetadataExt::ino(&m)).ok();
    Ok(Some(Bound { cfg, lock, listener, ino }))
}

/// An in-process daemon (tests).
pub struct Handle {
    tx: Sender<Msg>,
    thread: Option<std::thread::JoinHandle<Exit>>,
    /// Its socket.
    pub socket: PathBuf,
}

impl Handle {
    /// Ask it to shut down (as SIGTERM does).
    pub fn stop(&self, graceful: bool) {
        let _ = self.tx.send(Msg::Stop { graceful });
    }

    /// Kill it as SIGKILL would: nothing persisted, the socket file left behind.
    pub fn crash(&self) {
        let _ = self.tx.send(Msg::Crash);
    }

    /// Wait for it to end.
    pub fn join(mut self) -> Exit {
        self.thread.take().map(|t| t.join().unwrap_or(Exit::Crashed)).unwrap_or(Exit::Crashed)
    }
}

impl Bound {
    /// Run on this thread until shutdown.
    pub fn run(self, sinks: Sinks) -> Exit {
        let (tx, rx) = channel();
        if self.cfg.signals {
            crate::process::signal_thread(tx.clone());
        }
        Daemon::start(self, sinks, tx, rx).run()
    }

    /// Run on a new thread (tests).
    pub fn spawn(self, sinks: Sinks) -> Handle {
        let (tx, rx) = channel();
        let socket = self.cfg.socket.clone();
        let tx2 = tx.clone();
        let thread = std::thread::Builder::new()
            .name("t3code-nvim-hub".into())
            .spawn(move || Daemon::start(self, sinks, tx2, rx).run())
            .expect("spawn the hub thread");
        Handle { tx, thread: Some(thread), socket }
    }
}

/// What a call or op in flight is.
#[derive(Clone, Copy, Debug)]
enum Kind {
    T3(Lane),
    Op { send: bool },
}

struct InFlight {
    deadline: Instant,
    kind: Kind,
    what: String,
}

struct Daemon {
    cfg: Arc<DaemonConfig>,
    hub: Hub<chrono::Local>,
    rx: Receiver<Msg>,
    writers: HashMap<ClientId, Writer>,
    live: LiveWriters,
    pools: Pools,
    ops: OpsCtx,
    sinks: Sinks,
    inflight: HashMap<Corr, InFlight>,
    tick_at: Option<DateTime<Utc>>,
    /// Set once shutting down: the drain's deadline.
    draining: Option<Instant>,
    stop_accept: Arc<AtomicBool>,
    /// Our socket file's inode.
    ino: Option<u64>,
    /// Frames the transport answered by itself, per client (a flood of bad lines is cut off).
    raw: HashMap<ClientId, u32>,
    /// The accept loop (joined when it stops, so the listener is closed by then).
    acceptor: Option<std::thread::JoinHandle<()>>,
    /// Released before connections close, so a client that saw us go can start a successor.
    lock: Option<Lock>,
    /// Kept so the background threads stop with the daemon.
    _stop_watch: Sender<()>,
    _envs_nudge: Sender<()>,
}

fn hub_config(cfg: &DaemonConfig) -> HubConfig<chrono::Local> {
    let mut h = HubConfig::new(cfg.version.clone(), std::process::id(), chrono::Local);
    h.done_mode = cfg.done_mode;
    h.exe = crate::client::daemon_program().ok().map(|p| p.to_string_lossy().into_owned());
    h.idle_exit = cfg.idle_exit;
    h.persist_every = cfg.persist_every;
    h.queue = cfg.queue;
    h.remote_cache_dir = cfg.remote_cache().to_string_lossy().into_owned();
    // each thread's notifier pane gets the escapes to write to its terminal
    h.osc = Some(Box::new(t3code_nvim_inbox_zellij::osc::encode));
    // `[lifecycle]` in t3code-nvim.toml tunes the default policy
    h.policy = Box::new(crate::term::lifecycle_policy(cfg));
    h
}

impl Daemon {
    fn start(b: Bound, sinks: Sinks, tx: Sender<Msg>, rx: Receiver<Msg>) -> Daemon {
        let Bound { cfg, lock, listener, ino } = b;
        let cfg = Arc::new(cfg);
        crate::log!("t3code-nvim daemon {} (pid {}) on {}", cfg.version, std::process::id(), cfg.socket.display());
        let factory = Arc::new(Factory { server_url: cfg.server_url.clone(), token_file: cfg.token_file.clone() });
        let (nudge_tx, nudge_rx) = channel();
        let (stop_watch, stop_rx) = channel();
        let mut d = Daemon {
            hub: Hub::new(hub_config(&cfg), Utc::now()),
            pools: Pools::new(factory.clone(), tx.clone(), cfg.poll_workers, cfg.interactive_workers),
            ops: OpsCtx::new(cfg.clone(), factory.clone(), tx.clone(), nudge_tx.clone(), sinks.terminals.clone()),
            rx,
            writers: HashMap::new(),
            live: Default::default(),
            sinks,
            inflight: HashMap::new(),
            tick_at: None,
            draining: None,
            stop_accept: Arc::new(AtomicBool::new(false)),
            acceptor: None,
            ino,
            raw: HashMap::new(),
            lock: Some(lock),
            _stop_watch: stop_watch,
            _envs_nudge: nudge_tx,
            cfg: cfg.clone(),
        };
        // the baseline first: the first listing is judged against it
        let (baseline, journal) = store::restore(&cfg.baseline_file(), &cfg.journal_file());
        d.feed(InputKind::Restore { baseline, journal });
        let itx = std::sync::Mutex::new(tx.clone());
        d.sinks.inbox.start(Arc::new(move |e| {
            if let Ok(t) = itx.lock() {
                let _ = t.send(Msg::Inbox(e));
            }
        }));
        let (t1, t2, t3) = (tx.clone(), tx.clone(), tx);
        let (c1, every) = (cfg.clone(), cfg.envs_every);
        spawn("t3code-nvim-envs", move || background::env_loader(factory, t1, nudge_rx, every));
        let terms = d.sinks.terminals.clone();
        spawn("t3code-nvim-files", move || background::file_watcher(c1, t2, stop_rx, ino, terms));
        let (stop, live, sndbuf) = (d.stop_accept.clone(), d.live.clone(), cfg.sndbuf);
        d.acceptor = std::thread::Builder::new()
            .name("t3code-nvim-accept".into())
            .spawn(move || conn::accept_loop(listener, t3, stop, live, sndbuf))
            .map_err(|e| crate::log!("could not start the accept loop: {e}"))
            .ok();
        d
    }

    fn run(mut self) -> Exit {
        loop {
            let wait = self.next_wake().map(|t| t.saturating_duration_since(Instant::now()));
            let msg = match wait {
                Some(d) => self.rx.recv_timeout(d),
                None => self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match msg {
                Ok(Msg::Crash) => {
                    self.crash();
                    return Exit::Crashed;
                }
                Ok(Msg::Stop { .. }) if self.draining.is_some() => break, // asked twice: stop waiting
                Ok(m) => self.on_msg(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.expire();
            self.pools.reap();
            if self.tick_at.is_some_and(|t| t <= Utc::now()) {
                self.tick_at = None;
                self.feed(InputKind::Tick);
            }
            if let Some(deadline) = self.draining {
                if Instant::now() >= deadline || !self.sends_in_flight() {
                    break;
                }
            }
        }
        self.finish();
        Exit::Shutdown
    }

    /// The earliest of: the hub's tick, a call's deadline, the drain's end.
    fn next_wake(&self) -> Option<Instant> {
        let tick = self.tick_at.map(|t| Instant::now() + (t - Utc::now()).to_std().unwrap_or(Duration::ZERO));
        let call = self.inflight.values().map(|f| f.deadline).min();
        [tick, call, self.draining].into_iter().flatten().min()
    }

    fn on_msg(&mut self, m: Msg) {
        match m {
            Msg::Connected { client, writer } => {
                if self.draining.is_some() {
                    writer.close();
                    return;
                }
                self.writers.insert(client, writer);
                self.feed(InputKind::ClientConnected { client });
            }
            Msg::Frame { client, frame } => self.feed(InputKind::ClientFrame { client, frame }),
            Msg::Raw { client, frame } => {
                let n = self.raw.entry(client).or_insert(0);
                *n += 1;
                if *n > RAW_CAP {
                    if let Some(w) = self.writers.remove(&client) {
                        crate::log!("client {client}: disconnected (too many bad frames)");
                        w.close_after();
                    }
                } else if let Some(w) = self.writers.get(&client) {
                    w.send_raw(frame);
                }
            }
            Msg::Drained { client, frames, bytes } => self.feed(InputKind::ClientDrained { client, frames, bytes }),
            Msg::Gone { client } => {
                self.writers.remove(&client);
                self.raw.remove(&client);
                self.feed(InputKind::ClientGone { client });
            }
            Msg::T3Result { corr, result } => {
                if self.inflight.remove(&corr).is_some() {
                    self.feed(InputKind::T3Result { corr, result });
                }
            }
            Msg::OpsResult { corr, result, files } => {
                if self.inflight.remove(&corr).is_some() {
                    self.feed(InputKind::OpsResult { corr, result, files });
                }
            }
            Msg::OpsNote { corr, msg } => {
                if self.inflight.contains_key(&corr) {
                    self.feed(InputKind::OpsNote { corr, msg });
                }
            }
            Msg::Envs(envs) => {
                self.pools.set_known(envs.iter().map(|e| e.id.clone()));
                self.feed(InputKind::EnvsLoaded { envs })
            }
            Msg::EnvsFailed(error) => self.feed(InputKind::EnvsFailed { error }),
            Msg::ImageMap(map) => self.feed(InputKind::ImageMap { map }),
            Msg::Settings(settings) => self.feed(InputKind::Settings { settings }),
            Msg::Stop { graceful } => {
                crate::log!("stopping ({})", if graceful { "graceful" } else { "now" });
                self.feed(InputKind::Stop { graceful });
            }
            Msg::SocketLost => {
                if self.draining.is_none() {
                    crate::log!("{} was removed or replaced: stopping", self.cfg.socket.display());
                    self.feed(InputKind::Stop { graceful: true });
                }
            }
            Msg::Inbox(ev) => self.feed(InputKind::Inbox(ev)),
            Msg::TermSessions(keys) => self.feed(InputKind::TermSessions { keys }),
            Msg::Crash => unreachable!("handled by run"),
        }
    }

    /// Answer calls and ops past their deadline.
    fn expire(&mut self) {
        let now = Instant::now();
        let overdue: Vec<Corr> = self.inflight.iter().filter(|(_, f)| f.deadline <= now).map(|(c, _)| *c).collect();
        for corr in overdue {
            let Some(f) = self.inflight.remove(&corr) else { continue };
            let e = timed_out(&f.what);
            match f.kind {
                Kind::T3(_) => self.feed(InputKind::T3Result { corr, result: Err(e) }),
                Kind::Op { .. } => self.feed(InputKind::OpsResult { corr, result: Err(e), files: vec![] }),
            }
        }
    }

    fn sends_in_flight(&self) -> bool {
        self.inflight.values().any(|f| matches!(f.kind, Kind::T3(Lane::Interactive) | Kind::Op { send: true }))
    }

    fn feed(&mut self, kind: InputKind) {
        let effects = self.hub.handle(Input::at(Utc::now(), kind));
        for e in effects {
            self.exec(e);
        }
    }

    fn exec(&mut self, e: Effect) {
        match e {
            Effect::CallT3 { corr, env, tool, args, timeout, lane } => {
                let what = tool.clone();
                self.inflight
                    .insert(corr, InFlight { deadline: Instant::now() + timeout + SLACK, kind: Kind::T3(lane), what });
                let job = Job { corr, tool, args, deadline: Instant::now() + timeout };
                self.pools.submit(&env, lane, job);
            }
            Effect::Ops { corr, op } => {
                let (what, send) = match &op {
                    Op::SendWithFiles { .. } => ("send", true),
                    Op::LaunchWithFiles { .. } => ("launch", true),
                    Op::FetchImage { .. } => ("image fetch", false),
                    Op::Login => ("sign-in", false),
                    Op::LoginSecrets { .. } => ("secrets session", false),
                    Op::SecretCard { .. } => ("secret card", false),
                    // like a send: a graceful shutdown lets it finish
                    Op::SecretAnswer { .. } => ("secret answer", true),
                    Op::TermOpen { .. } => ("terminal session", false),
                    Op::Complete { .. } => ("completion", false),
                };
                let what = what.to_string();
                let deadline = Instant::now() + op_timeout(&op) + SLACK;
                self.inflight.insert(corr, InFlight { deadline, kind: Kind::Op { send }, what });
                self.ops.start(corr, op);
            }
            Effect::Send { client, frame } => {
                if let Some(w) = self.writers.get(&client) {
                    w.send(frame);
                }
            }
            Effect::Disconnect { client } => {
                if let Some(w) = self.writers.remove(&client) {
                    crate::log!("client {client}: disconnected (its queue overflowed)");
                    w.close();
                }
            }
            Effect::InboxTrack { key, entry } => self.sinks.inbox.track(&key, &entry),
            Effect::InboxUpdate { key, entry } => self.sinks.inbox.update(&key, &entry),
            Effect::InboxContext(ctx) => self.sinks.inbox.context(&ctx),
            Effect::InboxSignal { key, attention } => self.sinks.inbox.signal(&key, &attention),
            Effect::InboxSeen { key } => self.sinks.inbox.seen(&key),
            Effect::InboxRetire { key } => self.sinks.inbox.retire(&key),
            Effect::Lifecycle { key, actions } => self.sinks.lifecycle.apply(&key, &actions),
            Effect::Persist(p) => {
                let res = match &p {
                    Persist::Baseline(b) => store::save_json(&self.cfg.baseline_file(), b),
                    Persist::Journal(j) => store::save_json(&self.cfg.journal_file(), j),
                };
                if let Err(e) = res {
                    crate::log!("persisting: {e}");
                }
            }
            Effect::ScheduleTick { at } => self.tick_at = Some(at),
            Effect::Shutdown { graceful } => self.begin_shutdown(graceful),
        }
    }

    /// Stop taking clients; drain (graceful) or stop at the next turn of the loop.
    fn begin_shutdown(&mut self, graceful: bool) {
        if self.draining.is_some() {
            return;
        }
        crate::log!("shutting down");
        self.stop_accepting(true);
        self.draining = Some(if graceful { Instant::now() + self.cfg.drain } else { Instant::now() });
    }

    fn stop_accepting(&mut self, remove_socket: bool) {
        self.stop_accept.store(true, Ordering::SeqCst);
        if let Some(t) = self.acceptor.take() {
            let _ = t.join();
        }
        // only our own socket: never one a successor bound in its place
        let ours = std::fs::symlink_metadata(&self.cfg.socket).ok().map(|m| std::os::unix::fs::MetadataExt::ino(&m));
        if remove_socket && ours.is_some() && ours == self.ino {
            let _ = std::fs::remove_file(&self.cfg.socket);
        }
    }

    /// Flush writers (briefly) and close every connection.
    fn finish(&mut self) {
        let streams: Vec<UnixStream> = self.writers.values().filter_map(|w| w.stream()).collect();
        self.writers.clear(); // each writer finishes its queue, then exits
        let until = Instant::now() + FLUSH;
        while self.live.load(Ordering::SeqCst) > 0 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        self.lock = None;
        for s in &streams {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        crate::log!("stopped");
    }

    fn crash(&mut self) {
        crate::log!("crashing (test)");
        self.stop_accepting(false);
        for w in self.writers.values() {
            w.close();
        }
        self.writers.clear();
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        crate::log!("could not start {name}: {e}");
    }
}
