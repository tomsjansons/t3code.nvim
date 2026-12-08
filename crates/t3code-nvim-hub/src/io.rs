//! What goes into the hub ([`Input`]) and what comes out ([`Effect`]).
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::time::Duration;
use t3code_nvim_lifecycle::{Action, ActionJournal};
use t3code_nvim_model::{Env, Obj, ThreadKey};
use t3code_nvim_proto::{ErrorKind, FileRef, Frame, ProtoError};
pub use t3code_nvim_signals::inbox::{InboxContext, InboxEntry, InboxEvent};
use t3code_nvim_signals::{Attention, Baseline};

/// One connection, as the daemon numbers them. Never reused within a daemon's life.
pub type ClientId = u64;

/// Correlates an effect (a T3 call, an op) with its result input.
pub type Corr = u64;

/// One input, observed at `now`. Pure code never reads a clock: every input says when it
/// happened.
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    /// When the daemon saw it.
    pub now: DateTime<Utc>,
    /// What happened.
    pub kind: InputKind,
}

impl Input {
    /// `kind` at `now`.
    pub fn at(now: DateTime<Utc>, kind: InputKind) -> Input {
        Input { now, kind }
    }
}

/// Everything the daemon can tell the hub.
#[derive(Clone, Debug, PartialEq)]
pub enum InputKind {
    /// A connection was accepted. Its first frame must be `hello`.
    ClientConnected {
        /// The new connection.
        client: ClientId,
    },
    /// A frame arrived on a connection.
    ClientFrame {
        /// From.
        client: ClientId,
        /// The frame.
        frame: Frame,
    },
    /// The daemon wrote frames of a client's queue to its socket: the hub's per-client queue
    /// accounting goes down by this much.
    ClientDrained {
        /// The connection.
        client: ClientId,
        /// Frames written.
        frames: u64,
        /// Bytes written (as the hub counts them: the frame's JSON without the newline).
        bytes: u64,
    },
    /// A connection closed. Nothing is sent to it afterwards.
    ClientGone {
        /// The connection.
        client: ClientId,
    },
    /// A [`Effect::CallT3`] finished.
    T3Result {
        /// The call's correlation id.
        corr: Corr,
        /// The tool's `structuredContent`, or why it failed.
        result: Result<Obj, ErrorInfo>,
    },
    /// An [`Effect::Ops`] finished: the note to show (`send_with_files`), the local path
    /// (`fetch_image`), the new thread's id
    /// (`launch_with_files`), or the sign-in result (`login`).
    OpsResult {
        /// The op's correlation id.
        corr: Corr,
        /// The outcome.
        result: Result<String, ErrorInfo>,
        /// For `send_with_files` / `launch_with_files`: the local paths of the files sent, in order, with `data_b64`
        /// ones as the files the daemon spooled them to (`~/` expanded). Empty otherwise.
        files: Vec<String>,
    },
    /// Something an op wants the user to see while it is still running (the OAuth URL).
    OpsNote {
        /// The op's correlation id.
        corr: Corr,
        /// The text.
        msg: String,
    },
    /// From the inbox implementation.
    Inbox(InboxEvent),
    /// A timer the hub asked for ([`Effect::ScheduleTick`]) fired, or any wake-up.
    Tick,
    /// The environments to poll (this machine first). Replaces the previous list.
    EnvsLoaded {
        /// The machines.
        envs: Vec<Env>,
    },
    /// The persisted signal baseline and action journal, read at startup. Send it before
    /// [`InputKind::EnvsLoaded`]: the first listing is compared against it (a later restore
    /// replaces the tracker, and transitions already observed are judged again).
    Restore {
        /// The last signal snapshots.
        baseline: Baseline,
        /// What t3code-nvim did.
        journal: ActionJournal,
    },
    /// The image map (`~/.cache/t3code-nvim/images.json`) as the daemon last read it. The daemon
    /// sends it at startup and whenever it changes (after a send with files); it should leave
    /// out `by_text` paths that no longer exist, since the hub can't check files.
    ImageMap {
        /// `{"by_text": {...}, "by_remote": {...}}`.
        map: Value,
    },
    /// T3's user settings (`~/.t3/userdata/settings.json`), for `snoozePresets`.
    Settings {
        /// The settings object.
        settings: Value,
    },
    /// The daemon couldn't read the environment list (not signed in, T3 not running, …).
    /// Requests waiting for the list are answered with this error, and `main` / `inbox` / `cli`
    /// clients are told (an `error` event with code `need_login` or `transport`). The next
    /// [`InputKind::EnvsLoaded`] clears it.
    EnvsFailed {
        /// Why.
        error: ErrorInfo,
    },
    /// The threads that have a terminal session (t3code-nvim-term's session files), sent at startup
    /// and whenever that changes. Lifecycle decisions about terminal sessions are only made
    /// for these threads.
    TermSessions {
        /// The threads.
        keys: Vec<ThreadKey>,
    },
    /// The daemon was told to stop from outside the protocol (SIGTERM): persist and answer
    /// with [`Effect::Shutdown`], as a `shutdown` request would.
    Stop {
        /// Let in-flight sends finish first.
        graceful: bool,
    },
}

/// A failed call or op, as the daemon classifies it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorInfo {
    /// The protocol kind (t3code-nvim-mcp's `T3Error::kind`).
    pub kind: ErrorKind,
    /// The T3 tool that failed, if one did.
    pub tool: Option<String>,
    /// The text to show.
    pub message: String,
    /// An older linked server couldn't decode the request or a row (t3code-nvim-mcp's
    /// `T3Error::VersionMismatch`): the list falls back to reading project by project.
    pub mismatch: bool,
}

impl ErrorInfo {
    /// An error of `kind`.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> ErrorInfo {
        ErrorInfo { kind, tool: None, message: message.into(), mismatch: false }
    }

    /// As a protocol error.
    pub fn to_proto(&self) -> ProtoError {
        let mut e = ProtoError::new(self.kind, self.message.clone());
        e.tool = self.tool.clone();
        e
    }
}

/// Which of an environment's T3 clients runs a call. Interactive calls (a user's request)
/// never queue behind polls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lane {
    /// List polls, tails, follower polls.
    Poll,
    /// Sends, settles, questions, launches, … and the first read of a newly opened chat.
    Interactive,
}

/// A side effect the daemon performs outside T3's MCP (t3code-nvim-ops, OAuth).
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// `t3code_nvim_ops::send_with_files`: T3 attachments locally, SSH copies to linked machines.
    /// Answers with the note to show.
    SendWithFiles {
        /// The thread's machine.
        env: Env,
        /// The thread.
        thread_id: String,
        /// The message.
        text: String,
        /// The attachments (the daemon spools `data_b64` ones to files first).
        files: Vec<FileRef>,
    },
    /// `t3code_nvim_ops::launch_with_files`: start a thread whose first message carries files (T3
    /// attachments on this machine, SSH copies named in the message on linked ones). Answers
    /// with `{"threadId": …, "note": …}` as JSON text (the note says where the files went);
    /// `files` as for `SendWithFiles`.
    LaunchWithFiles {
        /// Where.
        env: Env,
        /// `t3_thread_launch`'s arguments as the hub built them (`message` included).
        args: Value,
        /// The attachments (the daemon spools `data_b64` ones to files first).
        files: Vec<FileRef>,
    },
    /// Copy an image from a linked machine into the local cache (skip it when `local` is
    /// already there, answering at once). Answers with `local`. A fetched image counts as
    /// there for 10 minutes; a chat that shows it after that asks again, so a cache file that
    /// was deleted comes back.
    FetchImage {
        /// The machine.
        env: Env,
        /// The path there.
        remote: String,
        /// Where to put it (the path the chat already shows).
        local: String,
    },
    /// Run T3's OAuth sign-in. The URL comes back as an [`InputKind::OpsNote`], the outcome
    /// as the result.
    Login,
    /// Create t3code-nvim's own T3 session (`t3 auth session issue`), which answering secret
    /// requests needs, and save it: on this machine, or over SSH on the linked machine `env`.
    /// Answers with the note to show.
    LoginSecrets {
        /// The linked machine; `None` for this one.
        env: Option<Env>,
    },
    /// Read a secret card over T3's RPC (`orchestration.getTurnItem`). Answers with a
    /// `t3code_nvim_proto::secret::SecretCard` as JSON text.
    SecretCard {
        /// The machine whose T3 has it (a linked one is reached over SSH).
        env: Env,
        /// The card's thread.
        thread_id: String,
        /// The card's item.
        item_id: String,
    },
    /// Answer a secret card over T3's RPC (`secrets.answerRequest`). Answers with `""`.
    /// The value is a `Secret`: it never prints, so this op can be logged like any other.
    SecretAnswer {
        /// The machine whose T3 has it.
        env: Env,
        /// The card's thread.
        thread_id: String,
        /// The card's item.
        item_id: String,
        /// The answer.
        answer: t3code_nvim_proto::secret::SecretAnswer,
    },
    /// Make sure the thread's terminal session (`t3@<machine>-<tag>`, `t3code-nvim-term`'s
    /// `ZellijSessionHost`) is running: regenerate its config and wrapper, create it in the
    /// background if needed. Answers with `{"session": …, "created": bool}` as JSON text.
    TermOpen {
        /// The thread.
        key: ThreadKey,
        /// Its machine.
        env: Env,
        /// Where its shells start (worktree, else project root).
        cwd: Option<String>,
        /// Its title.
        title: String,
        /// The requesting client's `SSH_AUTH_SOCK`, for the session's shells.
        ssh_auth_sock: Option<String>,
    },
    /// List what the thread's reply can complete, on the thread's machine (locally, or over
    /// SSH for a linked one). Answers with a `t3code_nvim_proto::response::Completions` as
    /// JSON text.
    Complete {
        /// The thread's machine.
        env: Env,
        /// Its worktree, else its project root (no files without one).
        cwd: Option<String>,
        /// Its provider instance (`claudeAgent`, `codex`, …), which decides where skills and
        /// commands are looked for.
        provider: Option<String>,
        /// Files, or skills and commands.
        what: t3code_nvim_proto::request::CompleteWhat,
    },
}

/// What the daemon should persist (to `~/.cache/t3code-nvim/`).
#[derive(Clone, Debug, PartialEq)]
pub enum Persist {
    /// The signal baseline (`signals.json`).
    Baseline(Baseline),
    /// The action journal.
    Journal(ActionJournal),
}

/// Something for the daemon to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Run a T3 tool on `env`'s client pool and answer with [`InputKind::T3Result`]:
    /// exactly one result per `corr`. A call the daemon never answers is given up on
    /// `timeout` plus a grace period later (a `transport` "timed out" result, after which a
    /// late answer is ignored).
    CallT3 {
        /// Correlation id.
        corr: Corr,
        /// The environment whose pool runs it.
        env: String,
        /// The tool.
        tool: String,
        /// Its arguments (null members are dropped by the client).
        args: Value,
        /// How long to wait.
        timeout: Duration,
        /// Which lane.
        lane: Lane,
    },
    /// Run an op and answer with [`InputKind::OpsResult`]: exactly one result per `corr`
    /// (unanswered ops time out like calls, with per-op timeouts).
    Ops {
        /// Correlation id.
        corr: Corr,
        /// The op.
        op: Op,
    },
    /// Write a frame to a client (a response or a notification).
    Send {
        /// To.
        client: ClientId,
        /// The frame.
        frame: Frame,
    },
    /// Close a client's connection (its queue blew past the hard cap).
    Disconnect {
        /// The connection.
        client: ClientId,
    },
    /// The thread may need attention: the inbox prepares an entry (a notifier pane).
    InboxTrack {
        /// The thread.
        key: ThreadKey,
        /// What its entry shows.
        entry: InboxEntry,
    },
    /// A tracked thread's title or state changed: the entry shows the new one.
    InboxUpdate {
        /// The thread.
        key: ThreadKey,
        /// What its entry shows now.
        entry: InboxEntry,
    },
    /// Where the inbox lives changed (a `main`, `inbox`, `pane` or viewing client came or
    /// went). Sent whole each time.
    InboxContext(InboxContext),
    /// Raise an attention on the thread's entry.
    InboxSignal {
        /// The thread.
        key: ThreadKey,
        /// What.
        attention: Attention,
    },
    /// The user is looking at the thread: clear its entry.
    InboxSeen {
        /// The thread.
        key: ThreadKey,
    },
    /// Remove the thread's entry.
    InboxRetire {
        /// The thread.
        key: ThreadKey,
    },
    /// Lifecycle decisions for resources the hub doesn't own (today: the terminal session,
    /// which the daemon's lifecycle sink kills on `Kill` or `Close`). The hub carries out its
    /// own (the notifier pane becomes [`Effect::InboxRetire`]).
    Lifecycle {
        /// The thread.
        key: ThreadKey,
        /// The decisions, merged with `t3code_nvim_lifecycle::merge_actions`.
        actions: Vec<Action>,
    },
    /// Save state.
    Persist(Persist),
    /// Send [`InputKind::Tick`] at `at` (replaces any earlier request).
    ScheduleTick {
        /// When.
        at: DateTime<Utc>,
    },
    /// Stop the daemon.
    Shutdown {
        /// Let in-flight sends finish first (up to 5 s).
        graceful: bool,
    },
}

/// An empty JSON object.
pub(crate) fn empty() -> Value {
    Value::Object(Map::new())
}
