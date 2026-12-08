//! Client → daemon calls: [`Request`], one variant per method, params typed.
use crate::error::ProtoError;
use crate::frame::{Frame, Id};
use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use t3code_nvim_model::ThreadKey;

/// Who is connecting. Decides which events a client gets (`focus` goes to `main`, `osc` to the
/// key's notifier pane, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The Neovim in the T3 tab.
    Main,
    /// Any other Neovim.
    Aux,
    /// A per-thread notifier pane.
    Pane,
    /// The inbox home pane (the session's keep-alive client).
    Inbox,
    /// A one-shot command line client.
    Cli,
}

/// Where in Zellij a client runs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Zellij {
    /// `ZELLIJ_SESSION_NAME`.
    pub session: String,
    /// `ZELLIJ_PANE_ID`.
    pub pane_id: u32,
}

/// `hello`: the first frame on every connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Hello {
    /// What kind of client this is.
    pub role: Role,
    /// The client's t3code-nvim version (the binary's, or the plugin's matching one).
    pub version: String,
    /// [`crate::PROTOCOL_VERSION`] as the client knows it.
    pub protocol: u32,
    /// The client's process id.
    pub pid: u32,
    /// Its Zellij pane, when it runs in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zellij: Option<Zellij>,
    /// For `pane` clients: the thread the pane signals for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub key: Option<ThreadKey>,
}

/// Params naming one thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct KeyParams {
    /// `"<env>:<thread>"`.
    #[schemars(with = "String")]
    pub key: ThreadKey,
}

/// Params naming one environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EnvParams {
    /// T3's environment id.
    pub env: String,
}

/// `term.open`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TermOpen {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// The client's `SSH_AUTH_SOCK`, for the session's shells (ssh to linked machines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_auth_sock: Option<String>,
}

/// What `complete` lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompleteWhat {
    /// Files in the thread's worktree (else its project root), relative to it.
    Files,
    /// The skills and slash commands the thread's provider offers there.
    Commands,
}

/// `complete`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Complete {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// What to list.
    pub what: CompleteWhat,
}

/// No params.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoParams {}

/// `login`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Login {
    /// Instead of T3's OAuth for MCP: create t3code-nvim's own T3 session
    /// (`t3 auth session issue`), which answering secret requests needs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub secrets: bool,
    /// With `secrets`: the environment whose T3 gets the session. A linked machine's is
    /// issued there over SSH. Absent (or this machine's id): this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
}

/// `list.sub`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListSub {
    /// Include settled threads.
    #[serde(default)]
    pub all: bool,
}

/// `thread.open`: follow a thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadOpen {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// How many items of history to show first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history: Option<u32>,
    /// Resume after this `seq` instead of replaying everything (after a reconnect).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<u64>,
}

/// `thread.more`: scroll back past the initial history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadMore {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Load items before this T3 transcript position: the previous result's `first`, or `0`
    /// for "before what this client shows".
    pub before: u64,
}

/// A file to send: a path the daemon can read, or the bytes themselves (remote clients).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum FileRef {
    /// A path on the daemon's machine (`~/` is expanded).
    Path {
        /// The file.
        path: String,
        /// Its name as sent, when not the file's own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// The bytes, base64-encoded.
    Data {
        /// Standard base64.
        data_b64: String,
        /// Its file name.
        name: String,
    },
}

/// `send`: a reply, with optional attachments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Send {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// The message.
    pub text: String,
    /// Attachments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileRef>,
}

/// When a snooze ends: an instant, one of `snooze.presets`' choices, or a custom span.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SnoozeWhen {
    /// Until this instant.
    Until {
        /// RFC 3339.
        until: DateTime<Utc>,
    },
    /// A choice from `snooze.presets`.
    Preset {
        /// The choice's `id`.
        preset_id: String,
    },
    /// A span such as `"3h"` or `"90m"` (t3code-nvim-model's `parse_span`).
    Span {
        /// The span text.
        span: String,
    },
}

/// `snooze`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Snooze {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// Until when.
    #[serde(flatten)]
    pub when: SnoozeWhen,
}

/// `answer`: respond to a pending request (an agent's question).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Answer {
    /// The thread.
    #[schemars(with = "String")]
    pub key: ThreadKey,
    /// The pending request.
    pub request_id: String,
    /// Question id (or text) → answer.
    pub answers: Map<String, Value>,
}

/// `launch`: start a new thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Launch {
    /// Where.
    pub env: String,
    /// The project id.
    pub project: String,
    /// The first message.
    pub message: String,
    /// Attachments (at most [`MAX_FILES`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileRef>,
    /// The client's id for this launch, passed to T3 as `clientRequestId`: a retry with the same
    /// id (after a timeout or a lost answer) starts the thread only once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_request_id: Option<String>,
}

/// The most attachments one message (a send or a launch) carries: T3's limit.
pub const MAX_FILES: usize = 8;

/// `viewing`: what this client shows, for the inbox's "seen" logic.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Viewing {
    /// The thread on screen, or none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub key: Option<ThreadKey>,
    /// Whether that window has focus.
    #[serde(default)]
    pub focused: bool,
}

/// `shutdown`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Shutdown {
    /// Let in-flight sends finish (up to 5 s) first.
    #[serde(default)]
    pub graceful: bool,
}

/// Every call a client can make. Serialized adjacently tagged: `{"method": …, "params": …}`,
/// which is exactly the JSON-RPC request shape minus `jsonrpc` and `id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "method", content = "params")]
pub enum Request {
    /// Must be first.
    #[serde(rename = "hello")]
    Hello(Hello),
    /// Subscribe to the thread list (`threads` and `envs` events).
    #[serde(rename = "list.sub")]
    ListSub(ListSub),
    /// Stop the list events.
    #[serde(rename = "list.unsub")]
    ListUnsub(NoParams),
    /// Follow a thread (chat events).
    #[serde(rename = "thread.open")]
    ThreadOpen(ThreadOpen),
    /// Stop following it.
    #[serde(rename = "thread.close")]
    ThreadClose(KeyParams),
    /// Older items.
    #[serde(rename = "thread.more")]
    ThreadMore(ThreadMore),
    /// Reply.
    #[serde(rename = "send")]
    Send(Send),
    /// Interrupt the running turn.
    #[serde(rename = "stop")]
    Stop(KeyParams),
    /// Settle.
    #[serde(rename = "settle")]
    Settle(KeyParams),
    /// Unsettle.
    #[serde(rename = "unsettle")]
    Unsettle(KeyParams),
    /// T3's snooze presets resolved now, plus Unsnooze when snoozed, plus Custom.
    #[serde(rename = "snooze.presets")]
    SnoozePresets(KeyParams),
    /// Snooze.
    #[serde(rename = "snooze")]
    Snooze(Snooze),
    /// Unsnooze.
    #[serde(rename = "unsnooze")]
    Unsnooze(KeyParams),
    /// The thread's pending questions (answered with a `questions` event).
    #[serde(rename = "questions")]
    Questions(KeyParams),
    /// Answer one.
    #[serde(rename = "answer")]
    Answer(Answer),
    /// An environment's projects.
    #[serde(rename = "projects")]
    Projects(EnvParams),
    /// Start a thread.
    #[serde(rename = "launch")]
    Launch(Launch),
    /// What this client shows.
    #[serde(rename = "viewing")]
    Viewing(Viewing),
    /// The thread's terminal session (a Zellij session whose every pane is a shell on the
    /// thread's machine, in its worktree). Terminals always belong to a thread (plan §9.5).
    #[serde(rename = "term.open")]
    TermOpen(TermOpen),
    /// Have T3 generate the thread's title again (from its conversation).
    #[serde(rename = "retitle")]
    Retitle(KeyParams),
    /// What the reply can complete for the thread: files in its worktree, or its provider's
    /// skills and slash commands (read on the thread's machine).
    #[serde(rename = "complete")]
    Complete(Complete),
    /// Run T3's OAuth; the URL comes back as an `info` event. With `secrets`: create the
    /// session secret requests are answered with instead.
    #[serde(rename = "login")]
    Login(Login),
    /// Daemon status.
    #[serde(rename = "status")]
    Status(NoParams),
    /// Read one of the thread's secret cards (`questions` lists them).
    #[serde(rename = "secret.card")]
    SecretCard(crate::secret::SecretCardParams),
    /// Answer a secret card: save the value(s) in T3's secret store, or decline.
    #[serde(rename = "secret.answer")]
    SecretAnswer(crate::secret::SecretAnswerParams),
    /// Stop the daemon.
    #[serde(rename = "shutdown")]
    Shutdown(Shutdown),
}

impl Request {
    /// Every method name, in declaration order.
    pub const METHODS: [&'static str; 26] = [
        "hello",
        "list.sub",
        "list.unsub",
        "thread.open",
        "thread.close",
        "thread.more",
        "send",
        "stop",
        "settle",
        "unsettle",
        "snooze.presets",
        "snooze",
        "unsnooze",
        "questions",
        "answer",
        "projects",
        "launch",
        "viewing",
        "term.open",
        "retitle",
        "complete",
        "login",
        "status",
        "shutdown",
        "secret.card",
        "secret.answer",
    ];

    /// This request's method name.
    pub fn method(&self) -> &'static str {
        let i = match self {
            Request::Hello(_) => 0,
            Request::ListSub(_) => 1,
            Request::ListUnsub(_) => 2,
            Request::ThreadOpen(_) => 3,
            Request::ThreadClose(_) => 4,
            Request::ThreadMore(_) => 5,
            Request::Send(_) => 6,
            Request::Stop(_) => 7,
            Request::Settle(_) => 8,
            Request::Unsettle(_) => 9,
            Request::SnoozePresets(_) => 10,
            Request::Snooze(_) => 11,
            Request::Unsnooze(_) => 12,
            Request::Questions(_) => 13,
            Request::Answer(_) => 14,
            Request::Projects(_) => 15,
            Request::Launch(_) => 16,
            Request::Viewing(_) => 17,
            Request::TermOpen(_) => 18,
            Request::Retitle(_) => 19,
            Request::Complete(_) => 20,
            Request::Login(_) => 21,
            Request::Status(_) => 22,
            Request::Shutdown(_) => 23,
            Request::SecretCard(_) => 24,
            Request::SecretAnswer(_) => 25,
        };
        Request::METHODS[i]
    }

    /// The thread this request is about, if any.
    pub fn key(&self) -> Option<&ThreadKey> {
        match self {
            Request::ThreadOpen(p) => Some(&p.key),
            Request::ThreadMore(p) => Some(&p.key),
            Request::Send(p) => Some(&p.key),
            Request::Snooze(p) => Some(&p.key),
            Request::Answer(p) => Some(&p.key),
            Request::ThreadClose(p)
            | Request::Stop(p)
            | Request::Settle(p)
            | Request::Unsettle(p)
            | Request::SnoozePresets(p)
            | Request::Unsnooze(p)
            | Request::Questions(p)
            | Request::Retitle(p) => Some(&p.key),
            Request::TermOpen(p) => Some(&p.key),
            Request::Complete(p) => Some(&p.key),
            Request::SecretCard(p) => Some(&p.key),
            Request::SecretAnswer(p) => Some(&p.key),
            Request::Viewing(p) => p.key.as_ref(),
            Request::Hello(h) => h.key.as_ref(),
            _ => None,
        }
    }

    /// Parse a method and its params. An unknown method is a `bad_request` with the JSON-RPC
    /// "method not found" code; params that don't fit are "invalid params". Absent params read
    /// as `{}`.
    pub fn parse(method: &str, params: Option<Value>) -> Result<Request, ProtoError> {
        if !Request::METHODS.contains(&method) {
            return Err(ProtoError::unknown_method(method));
        }
        let params = match params {
            None | Some(Value::Null) => Value::Object(Map::new()),
            Some(p) => p,
        };
        let mut m = Map::new();
        m.insert("method".into(), method.into());
        m.insert("params".into(), params);
        serde_json::from_value(Value::Object(m)).map_err(|e| ProtoError::invalid_params(method, e))
    }

    /// Parse a request frame's method and params.
    pub fn from_frame(f: &Frame) -> Result<(Id, Request), ProtoError> {
        match f {
            Frame::Request { id, method, params } => Ok((id.clone(), Request::parse(method, params.clone())?)),
            _ => Err(ProtoError::bad_request("expected a request")),
        }
    }

    /// As a request frame with this id.
    pub fn to_frame(&self, id: Id) -> Frame {
        let (method, params) = split(serde_json::to_value(self).expect("requests serialize"));
        Frame::Request { id, method, params }
    }
}

/// `{"method": m, "params": p}` → (m, p).
pub(crate) fn split(v: Value) -> (String, Option<Value>) {
    let Value::Object(mut m) = v else { unreachable!("adjacently tagged enums serialize to objects") };
    let method = m.remove("method").and_then(|v| v.as_str().map(String::from)).expect("tag");
    (method, m.remove("params"))
}
