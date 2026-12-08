//! Calls in flight: what each correlation id was for, and where its result goes.
use crate::io::{Effect, ErrorInfo, Lane, Op};
use crate::{ClientId, Corr, Hub};
use chrono::TimeZone;
use serde_json::Value;
use std::time::Duration;
use t3code_nvim_follow::ReadRequest;
use t3code_nvim_model::{Env, Obj, ThreadKey};
use t3code_nvim_proto::Id;

/// The default T3 call timeout.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(60);
/// `t3_thread_launch` can take a while (worktrees).
pub(crate) const LAUNCH_TIMEOUT: Duration = Duration::from_secs(120);
/// How long past its own timeout a call may stay unanswered before the hub gives up on it.
pub const GRACE: Duration = Duration::from_secs(10);
/// How long an op may take before the hub gives up on it: sends with files (uploads, SSH
/// copies), image fetches, a sign-in (the user has to finish it in a browser).
pub fn op_timeout(op: &Op) -> Duration {
    match op {
        Op::SendWithFiles { .. } | Op::LaunchWithFiles { .. } => Duration::from_secs(300),
        Op::FetchImage { .. } => Duration::from_secs(120),
        Op::Login => Duration::from_secs(900),
        Op::LoginSecrets { .. } => Duration::from_secs(60),
        // a linked machine's: the SSH round trip that finds its T3 first
        Op::SecretCard { .. } | Op::SecretAnswer { .. } => Duration::from_secs(45),
        Op::TermOpen { .. } => Duration::from_secs(30),
        Op::Complete { .. } => Duration::from_secs(20),
    }
}

/// A call or op in flight and when the hub stops waiting for it.
#[derive(Clone, Debug)]
pub(crate) struct InFlight {
    pub call: Call,
    pub due: chrono::DateTime<chrono::Utc>,
}

/// One step of an environment's list fetch.
#[derive(Clone, Debug)]
pub(crate) enum EnvStep {
    /// A page of `t3_project_list`.
    Projects,
    /// `t3_thread_list` with `allProjects`.
    List,
    /// An older server: one project's page.
    Legacy { n: i64 },
    /// An older server's thread: its last items, for `tail_state`.
    Tail { idx: usize },
    /// A running thread the listing gave no `pendingRequestCount` for: its count.
    Pending { idx: usize },
}

/// A request waiting on T3: the client and request id to answer, and what to do next.
#[derive(Clone, Debug)]
pub(crate) struct Reply {
    pub client: ClientId,
    pub id: Id,
}

/// What a request's T3 call leads to.
#[derive(Clone, Debug)]
pub(crate) enum Then {
    /// Answer `{}`; optionally tell the client `info` about the key, refetch the env's list
    /// and poll the key's follower soon.
    Ack { key: Option<ThreadKey>, info: Option<String>, refetch: Option<String>, bump: bool },
    /// `questions`: the list came back; read each request in turn.
    QuestionsList { key: ThreadKey },
    /// `questions`: one request read; more to go.
    QuestionsRead {
        key: ThreadKey,
        current: String,
        rest: Vec<String>,
        done: Vec<t3code_nvim_proto::event::PendingRequest>,
    },
    /// `answer`: as `Ack` (bump, "answered"); a failure forgets the key's read-ahead requests.
    Answered { key: ThreadKey },
    /// `projects`: pages so far.
    Projects { env: String, acc: Vec<Obj> },
    /// `launch`: answer with the new key.
    Launch { env: String },
    /// `term.open` for a thread whose worktree the hub doesn't know: its row came back.
    TermRow { key: ThreadKey, ssh_auth_sock: Option<String> },
    /// `complete` for a thread whose worktree the hub doesn't know: its row came back.
    CompleteRow { key: ThreadKey, what: t3code_nvim_proto::request::CompleteWhat },
    /// settle / unsettle / snooze / unsnooze: answer `{}`, show the row changed at once, fetch
    /// the list again. A settle's journal entry (`journaled`) is taken back if it fails.
    Organized {
        key: ThreadKey,
        action: String,
        until: Option<String>,
        info: String,
        journaled: Option<chrono::DateTime<chrono::Utc>>,
    },
}

/// What a correlation id was for.
#[derive(Clone, Debug)]
pub(crate) enum Call {
    /// A follower's read.
    FollowRead { key: ThreadKey, gen: u64, req: ReadRequest, lane: Lane },
    /// `thread.more`.
    More { reply: Reply, key: ThreadKey, after: i64, before: i64 },
    /// A step of an environment's list fetch.
    Env { env: String, job: u64, step: EnvStep },
    /// A row missing from a listing: is it settled, or gone?
    Confirm { env: String, key: ThreadKey },
    /// A background read of a listed thread's worktree, for its listed `updatedAt` (`crate::cwds`).
    Cwd { env: String, thread: String, at: String },
    /// A read-ahead of a thread's pending requests (`crate::questions`).
    Questions { key: ThreadKey, gen: u64, step: crate::questions::QStep },
    /// A request's call.
    Request { reply: Reply, tool: String, then: Then },
    /// `send` with files.
    SendFiles { reply: Reply, key: ThreadKey, text: String },
    /// `launch` with files.
    LaunchFiles { reply: Reply, env: String, message: String },
    /// An image fetch.
    Fetch { env: String, remote: String },
    /// `login`.
    Login { reply: Reply },
    /// `secret.card` (`answer: false`) or `secret.answer`.
    Secret { reply: Reply, key: ThreadKey, item_id: String, answer: Option<&'static str> },
    /// `term.open`.
    Term { reply: Reply, key: ThreadKey },
    /// `complete`.
    Complete { reply: Reply },
}

impl Call {
    /// Answered by an [`crate::InputKind::OpsResult`], not a T3 result.
    fn is_op(&self) -> bool {
        matches!(
            self,
            Call::SendFiles { .. }
                | Call::LaunchFiles { .. }
                | Call::Fetch { .. }
                | Call::Login { .. }
                | Call::Term { .. }
                | Call::Complete { .. }
                | Call::Secret { .. }
        )
    }
}

impl<Tz: TimeZone> Hub<Tz> {
    /// Emit a T3 call and remember what it was for.
    pub(crate) fn call_t3(
        &mut self,
        env: &str,
        tool: &str,
        args: Value,
        timeout: Duration,
        lane: Lane,
        call: Call,
    ) -> Corr {
        let corr = self.corr();
        if self.timers.shutting_down && !matches!(call, Call::Request { .. }) {
            return corr; // no new polls once shutting down; this id is never answered
        }
        let due = self.now + crate::dur(timeout + GRACE);
        self.calls.insert(corr, InFlight { call, due });
        self.out.push(Effect::CallT3 { corr, env: env.to_string(), tool: tool.to_string(), args, timeout, lane });
        corr
    }

    /// Emit an op and remember what it was for.
    pub(crate) fn op(&mut self, op: Op, call: Call) -> Corr {
        let corr = self.corr();
        if self.timers.shutting_down && matches!(call, Call::Fetch { .. }) {
            return corr;
        }
        let due = self.now + crate::dur(op_timeout(&op) + GRACE);
        self.calls.insert(corr, InFlight { call, due });
        self.out.push(Effect::Ops { corr, op });
        corr
    }

    /// A request's T3 call, on the interactive lane.
    pub(crate) fn request_call(
        &mut self,
        reply: Reply,
        env: &str,
        tool: &str,
        args: Value,
        timeout: Duration,
        then: Then,
    ) {
        let call = Call::Request { reply, tool: tool.to_string(), then };
        self.call_t3(env, tool, args, timeout, Lane::Interactive, call);
    }

    pub(crate) fn t3_result(&mut self, corr: Corr, result: Result<Obj, ErrorInfo>) {
        // unknown ids: answered twice, timed out, or an op's id answered as a T3 call
        if self.calls.get(&corr).is_none_or(|f| f.call.is_op()) {
            return;
        }
        let Some(InFlight { call, .. }) = self.calls.remove(&corr) else { return };
        match call {
            Call::FollowRead { key, gen, req, lane } => self.follow_result(corr, key, gen, req, lane, result),
            Call::More { reply, key, after, before } => self.more_result(reply, key, after, before, result),
            Call::Env { env, job, step } => self.env_result(&env, job, step, result),
            Call::Confirm { env, key } => self.confirm_result(&env, key, result),
            Call::Cwd { env, thread, at } => self.cwd_result(&env, thread, at, result),
            Call::Request { reply, tool, then } => self.request_result(reply, tool, then, result),
            Call::Questions { key, gen, step } => self.questions_result(key, gen, step, result),
            Call::SendFiles { .. }
            | Call::LaunchFiles { .. }
            | Call::Fetch { .. }
            | Call::Login { .. }
            | Call::Term { .. }
            | Call::Complete { .. }
            | Call::Secret { .. } => {
                unreachable!("checked above")
            }
        }
    }

    pub(crate) fn ops_result(&mut self, corr: Corr, result: Result<String, ErrorInfo>, files: Vec<String>) {
        // the same rules as t3_result: unknown ids, and a T3 call's id answered as an op, are dropped
        if !self.calls.get(&corr).is_some_and(|f| f.call.is_op()) {
            return;
        }
        let Some(InFlight { call, .. }) = self.calls.remove(&corr) else { return };
        match call {
            Call::SendFiles { reply, key, text } => match result {
                Ok(msg) => {
                    self.remember_sent(&key, &text, &files);
                    self.bump(&key);
                    self.info(reply.client, Some(&key), msg);
                    self.reply_ok(&reply, crate::io::empty());
                }
                Err(e) => self.reply_err(&reply, e.to_proto()),
            },
            Call::LaunchFiles { reply, env, message } => match result {
                Ok(out) => {
                    // `{"threadId", "note"}` (see Op::LaunchWithFiles)
                    let v: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
                    let tid = v.get("threadId").and_then(Value::as_str).unwrap_or(&out).to_string();
                    let note = v
                        .get("note")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .unwrap_or_else(|| format!("started with {} file(s)", files.len()));
                    self.launched(reply, env, tid, Some((message, files, note)))
                }
                Err(e) => self.reply_err(&reply, e.to_proto()),
            },
            Call::Fetch { env, remote } => self.fetch_done(&env, &remote, result),
            Call::Login { reply } => match result {
                Ok(msg) => {
                    self.info(reply.client, None, msg);
                    self.reply_ok(&reply, crate::io::empty());
                }
                Err(e) => self.reply_err(&reply, e.to_proto()),
            },
            Call::Term { reply, key } => self.term_opened(reply, key, result),
            Call::Complete { reply } => self.completed(reply, result),
            Call::Secret { reply, key, item_id, answer } => self.secret_done(reply, key, item_id, answer, result),
            _ => unreachable!("checked above"),
        }
    }

    pub(crate) fn ops_note(&mut self, corr: Corr, msg: String) {
        if let Some(InFlight { call: Call::Login { reply }, .. }) = self.calls.get(&corr) {
            let client = reply.client;
            self.info(client, None, msg);
        }
    }
}

/// `environmentId` for list-level calls: none for this machine (as the board sent it).
pub(crate) fn list_env_arg(env: &Env) -> Value {
    if env.local {
        Value::Null
    } else {
        Value::from(env.id.clone())
    }
}

impl<Tz: TimeZone> Hub<Tz> {
    /// Give up on calls and ops past their deadline: each gets a `transport` "timed out"
    /// result through its normal path, so whatever waits on it (a follower, a list fetch, a
    /// request) recovers.
    pub(crate) fn expire_calls(&mut self) {
        let now = self.now;
        let mut overdue: Vec<(Corr, bool)> =
            self.calls.iter().filter(|(_, f)| f.due <= now).map(|(c, f)| (*c, f.call.is_op())).collect();
        overdue.sort();
        for (corr, is_op) in overdue {
            let e = ErrorInfo::new(t3code_nvim_proto::ErrorKind::Transport, "timed out");
            if is_op {
                self.ops_result(corr, Err(e), vec![]);
            } else {
                self.t3_result(corr, Err(e));
            }
        }
    }

    /// When the next call or op runs out of time.
    pub(crate) fn calls_deadline(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.calls.values().map(|f| f.due).min()
    }
}

impl<Tz: TimeZone> Hub<Tz> {
    /// Reads in flight for the key's current follower (for checks: at most one).
    #[doc(hidden)]
    pub fn follower_reads_in_flight(&self, key: &ThreadKey) -> usize {
        let Some(gen) = self.follows.get(key).map(|f| f.gen) else { return 0 };
        self.calls
            .values()
            .filter(|f| matches!(&f.call, Call::FollowRead { key: k, gen: g, .. } if k == key && *g == gen))
            .count()
    }
}
