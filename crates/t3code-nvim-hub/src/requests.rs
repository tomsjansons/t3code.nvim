//! Client requests: one handler per method. Calls to T3 go on the interactive lane; their
//! answers come back through [`Hub::request_result`]. Failures answer with the protocol's
//! error kinds (and the T3 tool).
use crate::calls::{list_env_arg, Reply, Then, LAUNCH_TIMEOUT, TIMEOUT};
use crate::io::{ErrorInfo, Op};
use crate::Hub;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use t3code_nvim_model::list::is_snoozed;
use t3code_nvim_model::requests::{request_ids, request_questions};
use t3code_nvim_model::snooze::{parse_span, resolve_all};
use t3code_nvim_model::text::one_line;
use t3code_nvim_model::{obj, Get, Obj, State, ThreadKey};
use t3code_nvim_proto::event::PendingRequest;
use t3code_nvim_proto::request::MAX_FILES;
use t3code_nvim_proto::request::{Launch, Role, Send, Snooze, SnoozeWhen, Viewing};
use t3code_nvim_proto::response::{Launched, Projects, SnoozeChoice, SnoozeChoices, Status, Welcome, CUSTOM, UNSNOOZE};
use t3code_nvim_proto::{ErrorKind, FileRef, ProtoError, Request, PROTOCOL_VERSION};

pub(crate) fn shutting_down() -> ProtoError {
    ProtoError::new(ErrorKind::Transport, "the daemon is shutting down")
}

fn bad(msg: impl Into<String>) -> ProtoError {
    ProtoError::bad_request(msg)
}

fn too_many(n: usize) -> ProtoError {
    bad(format!("{n} attachments: T3 takes at most {MAX_FILES} per message"))
}

fn iso(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// What a mode refusal means for the user.
const MODE_HINT: &str =
    " (t3code-nvim's sign-in allows less than this thread's mode: run `t3code-nvim login`, pick Full access)";

impl<Tz: TimeZone> Hub<Tz> {
    pub(crate) fn request(&mut self, reply: Reply, req: Request) {
        if self.timers.shutting_down {
            return self.reply_err(&reply, shutting_down());
        }
        if !self.envs_ready && crate::park::needs_envs(&req) {
            return self.park(reply, req);
        }
        match req {
            Request::Hello(h) => {
                let w = Welcome {
                    version: self.cfg.version.clone(),
                    protocol: PROTOCOL_VERSION,
                    pid: self.cfg.pid,
                    exe: self.cfg.exe.clone(),
                };
                self.reply_with(&reply, &w);
                let pane_key = h.key.clone().filter(|_| h.role == Role::Pane);
                if let Some(k) = &pane_key {
                    // a notifier pane (re)connecting: it is the key's entry and its OSC recipient
                    self.pane_hello(k, reply.client);
                }
                // the inbox learns of the pane before what was waiting for it
                self.refresh_context();
                if let Some(k) = &pane_key {
                    self.flush_pending(k);
                }
                if crate::park::wants_alerts(Some(h.role)) {
                    self.envs_alert(reply.client);
                }
                self.refresh_seen();
                self.update_idle();
            }
            Request::ListSub(p) => self.list_sub(reply, p.all),
            Request::ListUnsub(_) => self.list_unsub(reply),
            Request::ThreadOpen(p) => self.thread_open(reply, p),
            Request::ThreadClose(p) => self.thread_close(reply, p.key),
            Request::ThreadMore(p) => self.thread_more(reply, p),
            Request::Send(p) => self.send(reply, p),
            Request::Stop(p) => {
                let args = json!({"environmentId": p.key.env(), "threadId": p.key.thread()});
                let then = Then::Ack { key: Some(p.key.clone()), info: None, refetch: None, bump: true };
                self.request_call(reply, p.key.env(), "t3_thread_interrupt", args, TIMEOUT, then);
            }
            Request::Retitle(p) => {
                let args =
                    json!({"action": "regenerate_title", "environmentId": p.key.env(), "threadId": p.key.thread()});
                let env = p.key.env().to_string();
                let then = Then::Ack {
                    key: Some(p.key.clone()),
                    info: Some("regenerating the title".into()),
                    refetch: Some(env),
                    bump: false,
                };
                self.request_call(reply, p.key.env(), "t3_thread_update", args, TIMEOUT, then);
            }
            Request::Settle(p) => {
                // journal first: the listing that shows the settle classifies it as ours
                let at = self.journal_settle(&p.key);
                self.organize_with(reply, &p.key, "settle", None, "settled".into(), Some(at));
            }
            Request::Unsettle(p) => self.organize(reply, &p.key, "unsettle", None, "unsettled".into()),
            Request::SnoozePresets(p) => self.snooze_presets(reply, &p.key),
            Request::Snooze(p) => self.snooze(reply, p),
            Request::Unsnooze(p) => self.organize(reply, &p.key, "unsnooze", None, "unsnoozed".into()),
            Request::Questions(p) => self.questions(reply, p.key),
            Request::Answer(p) => {
                let args = json!({"action": "respond", "environmentId": p.key.env(), "threadId": p.key.thread(),
                                  "requestId": p.request_id, "answers": Value::Object(p.answers)});
                self.questions_answered(&p.key, &p.request_id);
                let then = Then::Answered { key: p.key.clone() };
                self.request_call(reply, p.key.env(), "t3_pending_request", args, TIMEOUT, then);
            }
            Request::Projects(p) => self.projects(reply, p.env),
            Request::Launch(p) => self.launch(reply, p),
            Request::Viewing(p) => self.viewing(reply, p),
            Request::TermOpen(p) => self.term_open(reply, p.key, p.ssh_auth_sock),
            Request::Complete(p) => self.complete(reply, p.key, p.what),
            Request::Login(p) => {
                let op = match p.secrets {
                    true => Op::LoginSecrets { env: p.env.map(|id| self.env_of(&id)).filter(|e| !e.local) },
                    false => Op::Login,
                };
                self.op(op, crate::calls::Call::Login { reply });
            }
            Request::SecretCard(p) => self.secret_card(reply, p),
            Request::SecretAnswer(p) => self.secret_answer(reply, p),
            Request::Status(_) => {
                let s = Status {
                    version: self.cfg.version.clone(),
                    protocol: PROTOCOL_VERSION,
                    pid: self.cfg.pid,
                    clients: self.clients.len() as u32,
                    followed: self.follows.len() as u32,
                    uptime_secs: (self.now - self.started).num_seconds().max(0) as u64,
                    envs: self.env_statuses(),
                    signed_in: self.signed_in(),
                    exe: self.cfg.exe.clone(),
                };
                self.reply_with(&reply, &s);
            }
            Request::Shutdown(p) => {
                self.reply_ok(&reply, crate::io::empty());
                self.shutdown(p.graceful);
            }
        }
    }

    fn send(&mut self, reply: Reply, p: Send) {
        if p.files.len() > MAX_FILES {
            return self.reply_err(&reply, too_many(p.files.len()));
        }
        let key = p.key;
        if !p.files.is_empty() {
            let env = self.env_of(key.env());
            // the paths known now (spooled `data_b64` files come with the result)
            let known: Vec<String> = p
                .files
                .iter()
                .filter_map(|f| match f {
                    FileRef::Path { path, .. } if path.starts_with('/') => Some(path.clone()),
                    _ => None,
                })
                .collect();
            self.remember_sent(&key, &p.text, &known);
            let text = p.text.clone();
            let op = Op::SendWithFiles { env, thread_id: key.thread().to_string(), text: p.text, files: p.files };
            self.op(op, crate::calls::Call::SendFiles { reply, key, text });
            return;
        }
        if p.text.trim().is_empty() {
            return self.reply_err(&reply, bad("nothing to send"));
        }
        let args = json!({"environmentId": key.env(), "threadId": key.thread(), "message": p.text, "mode": "auto"});
        self.bump(&key);
        let then = Then::Ack { key: Some(key.clone()), info: None, refetch: None, bump: true };
        self.request_call(reply, key.env(), "t3_thread_send", args, TIMEOUT, then);
    }

    /// settle / unsettle / snooze / unsnooze. The list is fetched again afterwards.
    fn organize(&mut self, reply: Reply, key: &ThreadKey, action: &str, until: Option<DateTime<Utc>>, info: String) {
        self.organize_with(reply, key, action, until, info, None)
    }

    fn organize_with(
        &mut self,
        reply: Reply,
        key: &ThreadKey,
        action: &str,
        until: Option<DateTime<Utc>>,
        info: String,
        journaled: Option<DateTime<Utc>>,
    ) {
        let until = until.map(iso);
        let args = json!({"environmentId": key.env(), "threadId": key.thread(), "action": action,
                          "snoozedUntil": until});
        let title = self.row(key).and_then(|r| r.s("title").map(|t| one_line(t, 40))).unwrap_or_default();
        let info = if title.is_empty() { info } else { format!("{info}: {title}") };
        let then = Then::Organized { key: key.clone(), action: action.to_string(), until, info, journaled };
        self.request_call(reply, key.env(), "t3_thread_organize", args, TIMEOUT, then);
    }

    /// Show an organize at once in the list (the refetch confirms it), as the board did. Only
    /// the list's row changes; the lifecycle diff still compares T3's listings.
    fn upsert_organized(&mut self, key: &ThreadKey, action: &str, until: Option<String>) {
        let Some(e) = self.envs.iter_mut().find(|e| e.env.id == key.env()) else { return };
        let Some(row) = e.rows.iter_mut().find(|r| r.st("threadId") == key.thread()) else { return };
        match action {
            "settle" => drop(row.insert("settled".into(), true.into())),
            "unsettle" => drop(row.insert("settled".into(), false.into())),
            "snooze" => drop(row.insert("snoozedUntil".into(), until.map(Value::from).unwrap_or(Value::Null))),
            _ => drop(row.insert("snoozedUntil".into(), Value::Null)),
        }
        t3code_nvim_model::set_state(row);
        let own = State::parse(row.st("state")).unwrap_or(State::Idle);
        let busy = self.busy_parents.contains(&(key.env().to_string(), key.thread().to_string()));
        row.insert("state".into(), t3code_nvim_model::children::roll_up(own, busy).as_str().into());
        self.list_broadcast();
    }

    /// The listed row of a thread, if any.
    pub(crate) fn row(&self, key: &ThreadKey) -> Option<&Obj> {
        let e = self.envs.iter().find(|e| e.env.id == key.env())?;
        e.rows.iter().find(|r| r.st("threadId") == key.thread())
    }

    fn snooze_presets(&mut self, reply: Reply, key: &ThreadKey) {
        let now = self.now;
        let local = now.with_timezone(&self.cfg.tz);
        let mut choices = vec![];
        if self.row(key).is_some_and(|r| is_snoozed(r, now)) {
            choices.push(SnoozeChoice { id: UNSNOOZE.into(), label: "Unsnooze".into(), until: None });
        }
        for r in resolve_all(&self.presets, &local) {
            choices.push(SnoozeChoice {
                id: r.id,
                label: format!("{}  {}", r.label, r.when_label),
                until: Some(r.until),
            });
        }
        choices.push(SnoozeChoice { id: CUSTOM.into(), label: "Custom: hours…".into(), until: None });
        self.reply_with(&reply, &SnoozeChoices { choices });
    }

    fn snooze(&mut self, reply: Reply, p: Snooze) {
        let now = self.now;
        let until = match p.when {
            SnoozeWhen::Until { until } => until,
            SnoozeWhen::Preset { preset_id } if preset_id == UNSNOOZE => {
                return self.organize(reply, &p.key, "unsnooze", None, "unsnoozed".into());
            }
            SnoozeWhen::Preset { preset_id } => {
                let local = now.with_timezone(&self.cfg.tz);
                match resolve_all(&self.presets, &local).into_iter().find(|r| r.id == preset_id) {
                    Some(r) => r.until,
                    None => return self.reply_err(&reply, bad(format!("no snooze preset {preset_id:?} now"))),
                }
            }
            SnoozeWhen::Span { span } => match parse_span(&span) {
                Some(d) => now + d,
                None => return self.reply_err(&reply, bad(format!("not a duration: {span}"))),
            },
        };
        if until <= now {
            return self.reply_err(&reply, bad("that time has passed"));
        }
        let when = until.with_timezone(&self.cfg.tz).naive_local().format("%a %H:%M").to_string();
        self.organize(reply, &p.key, "snooze", Some(until), format!("snoozed until {when}"));
    }

    fn projects(&mut self, reply: Reply, env: String) {
        let e = self.env_of(&env);
        let args = json!({"environmentId": list_env_arg(&e), "cursor": 0, "limit": 100});
        self.request_call(reply, &env.clone(), "t3_project_list", args, TIMEOUT, Then::Projects { env, acc: vec![] });
    }

    /// `launch`, as the board did it: a title from the first line (older servers need one),
    /// and, unless the project has a default model, the newest thread's model on that machine.
    fn launch(&mut self, reply: Reply, p: Launch) {
        if p.files.len() > MAX_FILES {
            return self.reply_err(&reply, too_many(p.files.len()));
        }
        let env = self.env_of(&p.env);
        let msg = p.message;
        let title = if msg.trim().is_empty() {
            "New thread".to_string()
        } else {
            one_line(msg.trim().lines().next().unwrap_or(""), 60)
        };
        let mut args = json!({"environmentId": list_env_arg(&env), "projectId": p.project, "message": msg.clone(),
                              "title": title, "generateTitle": true});
        if let Some(id) = p.client_request_id.filter(|id| !id.is_empty()) {
            // a retry of the same launch (the client's id) starts one thread, not two
            args["clientRequestId"] = Value::from(id);
        }
        let poll = self.envs.iter().find(|e| e.env.id == p.env);
        let proj = poll.and_then(|e| e.projects.iter().find(|pr| pr.st("id") == p.project));
        if !proj.is_some_and(|pr| pr.b("defaultModelSelection")) {
            let mut recent: Vec<&Obj> = poll.map(|e| e.rows.iter().collect()).unwrap_or_default();
            recent.sort_by(|a, b| b.st("updatedAt").cmp(a.st("updatedAt")));
            if let Some(last) = recent.iter().find(|t| t.s("model").is_some()) {
                args["modelSelection"] =
                    json!({"instanceId": last.get("providerInstanceId"), "model": last.st("model")});
            }
        }
        if !p.files.is_empty() {
            // the attachments go with the first message: uploaded (this machine) or copied over
            // SSH (linked machines) by the op, which then launches
            let op = Op::LaunchWithFiles { env, args, files: p.files };
            self.op(op, crate::calls::Call::LaunchFiles { reply, env: p.env, message: msg });
            return;
        }
        self.request_call(reply, &p.env.clone(), "t3_thread_launch", args, LAUNCH_TIMEOUT, Then::Launch { env: p.env });
    }

    /// A launch answered with the new thread's id: answer the client, fetch the list again.
    /// With files: remember the images sent with the first message, and say where they went.
    pub(crate) fn launched(
        &mut self,
        reply: Reply,
        env: String,
        tid: String,
        sent: Option<(String, Vec<String>, String)>,
    ) {
        match ThreadKey::new(env.clone(), tid) {
            Ok(key) => {
                if let Some((message, files, note)) = sent {
                    self.remember_sent(&key, &message, &files);
                    self.info(reply.client, Some(&key), note);
                }
                self.reply_with(&reply, &Launched { key })
            }
            Err(_) => self.reply_err(&reply, ProtoError::t3("t3_thread_launch", "no thread id in the answer")),
        }
        self.refetch(&env);
    }

    fn viewing(&mut self, reply: Reply, p: Viewing) {
        if let Some(c) = self.clients.get_mut(&reply.client) {
            c.viewing = p.key;
            c.focused = p.focused;
        }
        self.reply_ok(&reply, crate::io::empty());
        self.refresh_seen();
    }

    pub(crate) fn request_result(&mut self, reply: Reply, tool: String, then: Then, result: Result<Obj, ErrorInfo>) {
        let d = match result {
            Ok(d) => d,
            Err(mut e) => {
                if let Then::Organized { key, journaled: Some(at), .. } = &then {
                    // the settle didn't happen: a later one by someone else isn't ours
                    self.unjournal_settle(key, *at);
                }
                if let Then::Answered { key } = &then {
                    self.questions_forget(key);
                }
                if e.tool.is_none() {
                    e.tool = Some(tool);
                }
                let mut pe = e.to_proto();
                if e.kind == ErrorKind::ModeDenied {
                    pe.message.push_str(MODE_HINT);
                }
                return self.reply_err(&reply, pe);
            }
        };
        let chained = matches!(then, Then::QuestionsList { .. } | Then::QuestionsRead { .. } | Then::Projects { .. });
        if chained && self.timers.shutting_down {
            return self.reply_err(&reply, shutting_down());
        }
        match then {
            Then::Organized { key, action, until, info, .. } => {
                self.upsert_organized(&key, &action, until);
                self.info(reply.client, Some(&key), info);
                self.reply_ok(&reply, crate::io::empty());
                self.refetch(key.env());
            }
            Then::Ack { key, info, refetch, bump } => {
                if let (Some(k), true) = (&key, bump) {
                    self.bump(k);
                }
                if let Some(msg) = info {
                    self.info(reply.client, key.as_ref(), msg);
                }
                self.reply_ok(&reply, crate::io::empty());
                if let Some(env) = refetch {
                    self.refetch(&env);
                }
            }
            Then::Answered { key } => {
                self.bump(&key);
                self.info(reply.client, Some(&key), "answered".into());
                self.reply_ok(&reply, crate::io::empty());
            }
            Then::QuestionsList { key } => {
                let mut ids = request_ids(&d);
                ids.reverse();
                self.next_question(reply, key, ids, vec![]);
            }
            Then::QuestionsRead { key, current, rest, mut done } => {
                done.push(PendingRequest { request_id: current, questions: request_questions(&d) });
                self.next_question(reply, key, rest, done);
            }
            Then::Projects { env, mut acc } => {
                acc.extend(d.arr("projects").into_iter().map(obj));
                let cursor = d.get("nextCursor").cloned().unwrap_or(Value::Null);
                if cursor.is_null() {
                    let projects = acc.into_iter().filter(|p| !p.b("archivedAt") && !p.b("deletedAt")).collect();
                    self.reply_with(&reply, &Projects { projects });
                } else {
                    let e = self.env_of(&env);
                    let args = json!({"environmentId": list_env_arg(&e), "cursor": cursor, "limit": 100});
                    self.request_call(
                        reply,
                        &env.clone(),
                        "t3_project_list",
                        args,
                        TIMEOUT,
                        Then::Projects { env, acc },
                    );
                }
            }
            Then::Launch { env } => {
                let tid = d.st("threadId").to_string();
                self.launched(reply, env, tid, None);
            }
            Then::TermRow { key, ssh_auth_sock } => self.term_read(reply, key, ssh_auth_sock, d),
            Then::CompleteRow { key, what } => self.complete_read(reply, key, what, d),
        }
    }

    /// `questions`: read the next pending request, or answer with all of them.
    fn next_question(&mut self, reply: Reply, key: ThreadKey, mut rest: Vec<String>, done: Vec<PendingRequest>) {
        match rest.pop() {
            Some(rid) => {
                let args =
                    json!({"action": "read", "environmentId": key.env(), "threadId": key.thread(), "requestId": rid});
                let then = Then::QuestionsRead { key: key.clone(), current: rid, rest, done };
                self.request_call(reply, key.env(), "t3_pending_request", args, TIMEOUT, then);
            }
            None => {
                self.questions_read_live(&key, &done);
                self.send_questions(&reply, key, done);
            }
        }
    }
}
