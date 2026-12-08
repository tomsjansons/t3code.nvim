//! End to end, in process: a real daemon (socket, pools, ops, persistence) against FakeMcp,
//! driven by the client library. The process-level scenarios (detach, spawn races, SIGKILL,
//! SIGTERM, version upgrades) are in the `t3code-nvim` binary's tests.
mod common;

use common::*;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use t3code_nvim_daemon::{bind, Conn, ConnectOpts, DaemonConfig, Exit, Handle, NullInbox, Sinks};
use t3code_nvim_inbox::{EventSink, Inbox, InboxCaps, InboxContext, InboxEntry, InboxEvent};
use t3code_nvim_model::{Get, ThreadKey};
use t3code_nvim_proto::request::Role;
use t3code_nvim_proto::Frame;
use t3code_nvim_signals::Attention;

const T: Duration = Duration::from_secs(10);

/// Inbox effects, as lines; it can report events too.
#[derive(Clone, Default)]
struct Rec(Arc<Mutex<Vec<String>>>, Arc<Mutex<Option<EventSink>>>);

impl Rec {
    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn report(&self, e: InboxEvent) {
        let sink = self.1.lock().unwrap().clone().expect("started");
        sink(e);
    }
}

impl Inbox for Rec {
    fn start(&mut self, events: EventSink) {
        *self.1.lock().unwrap() = Some(events);
    }
    fn context(&mut self, ctx: &InboxContext) {
        self.0.lock().unwrap().push(format!("context {:?} {:?} {:?}", ctx.session, ctx.main_pane, ctx.panes));
    }
    fn track(&mut self, key: &ThreadKey, entry: &InboxEntry) {
        self.0.lock().unwrap().push(format!("track {key} {}", entry.title));
    }
    fn caps(&self) -> InboxCaps {
        InboxCaps::default()
    }
    fn signal(&mut self, key: &ThreadKey, a: &Attention) {
        self.0.lock().unwrap().push(format!("signal {key} {a:?}"));
    }
    fn seen(&mut self, key: &ThreadKey) {
        self.0.lock().unwrap().push(format!("seen {key}"));
    }
    fn retire(&mut self, key: &ThreadKey) {
        self.0.lock().unwrap().push(format!("retire {key}"));
    }
}

fn config(fx: &Fixture) -> DaemonConfig {
    let mut c = DaemonConfig::with_paths(fx.socket(), fx.cache());
    c.server_url = Some(fx.fake.origin());
    c.token_file = fx.path("token");
    c.t3_settings = fx.path("settings.json");
    c.spool_dir = fx.path("spool");
    c.persist_every = Duration::from_millis(200);
    c.watch_every = Duration::from_millis(100);
    c
}

fn start_with(fx: &Fixture, tweak: impl FnOnce(&mut DaemonConfig)) -> (Handle, Rec) {
    let mut c = config(fx);
    tweak(&mut c);
    let rec = Rec::default();
    let b = bind(c).expect("bind").expect("the lock is free");
    (b.spawn(Sinks::with(Box::new(rec.clone()), Box::new(NullInbox))), rec)
}

fn start(fx: &Fixture) -> (Handle, Rec) {
    start_with(fx, |_| {})
}

fn client(fx: &Fixture, role: Role) -> Conn {
    let mut o = ConnectOpts::new(fx.socket(), role);
    o.spawn = None;
    t3code_nvim_daemon::connect_or_spawn(&o).expect("connect")
}

/// Wait for a `threads` event that lists `tid`.
fn wait_row(c: &mut Conn, tid: &str) -> Value {
    let f = c
        .wait_event(T, |m, p| {
            m == "threads" && p.arr("full").iter().chain(p.arr("upsert").iter()).any(|r| r.st("threadId") == tid)
        })
        .unwrap_or_else(|| panic!("no threads event with {tid}"));
    note(&f).unwrap().1.clone()
}

/// Collect notifications until one has an append containing `text`.
fn until_text(c: &mut Conn, key: &str, text: &str) -> Vec<Frame> {
    let mut got = vec![];
    let until = std::time::Instant::now() + T;
    while std::time::Instant::now() < until {
        if let Some(f) = c.next_event(Duration::from_millis(200)) {
            got.push(f);
            if appended(&got, key).iter().any(|l| l.contains(text)) {
                return got;
            }
        }
    }
    panic!("no append with {text:?} for {key}; got {got:?}");
}

fn seqs(frames: &[Frame], key: &str) -> Vec<u64> {
    frames
        .iter()
        .filter_map(note)
        .filter(|(_, p)| p.st("key") == key)
        .filter_map(|(_, p)| p.get("seq")?.as_u64())
        .collect()
}

fn chat() -> Fixture {
    let fx = Fixture::new(vec![row("t1", "completed", "r1")]);
    fx.world(|w| {
        w.push_item("t1", "user_message", "hello");
        w.push_item("t1", "assistant_message", "hi there");
    });
    fx
}

#[test]
fn two_clients_get_the_list_and_the_thread_replay() {
    let fx = chat();
    let (d, _) = start(&fx);
    let mut c1 = client(&fx, Role::Main);
    let mut c2 = client(&fx, Role::Aux);
    for c in [&mut c1, &mut c2] {
        c.call("list.sub", json!({}), T).unwrap();
        wait_row(c, "t1");
    }
    c1.call("thread.open", json!({"key": "L:t1"}), T).unwrap();
    let e1 = until_text(&mut c1, "L:t1", "hi there");
    assert!(appended(&e1, "L:t1").iter().any(|l| l.contains("hello")));
    c2.call("thread.open", json!({"key": "L:t1"}), T).unwrap();
    let e2 = until_text(&mut c2, "L:t1", "hi there");
    assert_eq!(appended(&e1, "L:t1"), appended(&e2, "L:t1"), "the replay is the same chat");
    assert!(seqs(&e2, "L:t1").iter().max() >= seqs(&e1, "L:t1").iter().max(), "seqs only go up");
    // one follower serves both
    let st = c1.call("status", json!({}), T).unwrap();
    assert_eq!(st.i("followed"), 1);
    assert_eq!(st.i("clients"), 2);
    d.stop(true);
    assert_eq!(d.join(), Exit::Shutdown);
    assert!(!fx.socket().exists(), "the socket is removed");
}

#[test]
fn reconnect_with_since_resumes() {
    let fx = chat();
    let (d, _) = start(&fx);
    let mut c1 = client(&fx, Role::Main);
    let mut c2 = client(&fx, Role::Aux);
    c1.call("thread.open", json!({"key": "L:t1"}), T).unwrap();
    let e1 = until_text(&mut c1, "L:t1", "hi there");
    c2.call("thread.open", json!({"key": "L:t1"}), T).unwrap();
    until_text(&mut c2, "L:t1", "hi there");
    let last = *seqs(&e1, "L:t1").iter().max().unwrap();
    drop(c1);
    fx.world(|w| w.push_item("t1", "assistant_message", "while you were away"));
    until_text(&mut c2, "L:t1", "while you were away");

    let mut c3 = client(&fx, Role::Main);
    c3.call("thread.open", json!({"key": "L:t1", "since": last}), T).unwrap();
    let e3 = until_text(&mut c3, "L:t1", "while you were away");
    assert!(!e3.iter().filter_map(note).any(|(m, _)| m == "reset"), "a resume, not a replay: {e3:?}");
    let lines = appended(&e3, "L:t1");
    assert!(!lines.iter().any(|l| l.contains("hi there")), "{lines:?}");
    assert!(seqs(&e3, "L:t1").iter().all(|s| *s > last));
    d.stop(true);
    d.join();
}

#[test]
fn send_with_a_data_b64_file_goes_through_the_upload_sink() {
    use base64::Engine;
    let fx = chat();
    let (d, _) = start(&fx);
    let mut c = client(&fx, Role::Main);
    // sent at once: the hub holds it until the environment list says L is this machine
    let data = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG fake image");
    let r =
        c.call("send", json!({"key": "L:t1", "text": "look", "files": [{"data_b64": data, "name": "shot.png"}]}), T);
    assert_eq!(r.unwrap(), json!({}));
    let info = c.wait_event(T, |m, p| m == "info" && p.st("msg").contains("attachment")).expect("an info");
    assert_eq!(note(&info).unwrap().1.st("msg"), "sent with 1 attachment(s)");
    // the bytes reached T3's upload endpoint, and the message went with the attachment
    let ups = fx.fake.with(|s| s.uploads.clone());
    assert_eq!(ups.len(), 1);
    assert_eq!(ups[0].body, b"\x89PNG fake image");
    assert_eq!(ups[0].content_type, "image/png");
    let sent = fx.world(|w| w.sent.clone());
    let (tool, args) = &sent[0];
    assert_eq!(tool, "t3_thread_send_attachments");
    assert_eq!(args.st("message"), "look");
    assert_eq!(args.arr("attachments")[0].st("name"), "shot.png");
    // spooled privately, and remembered in the image map
    let spooled: Vec<_> = std::fs::read_dir(fx.path("spool")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(spooled.len(), 1);
    assert_eq!(std::fs::metadata(&spooled[0]).unwrap().permissions().mode() & 0o777, 0o600);
    let map: Value = serde_json::from_str(&read(&fx.cache().join("images.json"))).unwrap();
    let paths: Vec<Value> =
        map["by_text"].as_object().unwrap().values().flat_map(|v| v.as_array().cloned().unwrap()).collect();
    assert_eq!(paths, vec![json!(spooled[0].to_string_lossy())]);
    d.stop(true);
    d.join();
}

#[test]
fn launch_with_a_file_uploads_it_and_launches_once_with_the_attachment() {
    use base64::Engine;
    let fx = chat();
    let (d, _) = start(&fx);
    let mut c = client(&fx, Role::Main);
    let data = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG launch image");
    let r = c.call("launch", json!({"env": "L", "project": "p1", "message": "look", "client_request_id": "nv-9", "files": [{"data_b64": data, "name": "l.png"}]}), T);
    assert_eq!(r.unwrap(), json!({"key": "L:t-new"}));
    let info = c.wait_event(T, |m, p| m == "info" && p.st("key") == "L:t-new").expect("an info");
    assert_eq!(note(&info).unwrap().1.st("msg"), "started with 1 attachment(s)");
    let ups = fx.fake.with(|s| s.uploads.clone());
    assert_eq!(ups.len(), 1);
    assert_eq!(ups[0].body, b"\x89PNG launch image");
    let sent = fx.world(|w| w.sent.clone());
    assert_eq!(sent.len(), 1, "one launch, no follow-up message: {sent:?}");
    let (tool, args) = &sent[0];
    assert_eq!(tool, "t3_thread_launch");
    assert_eq!(args.st("message"), "look");
    assert_eq!(args.st("projectId"), "p1");
    assert_eq!(args.arr("attachments")[0].st("id"), "att-l.png");
    assert_eq!(args.st("clientRequestId"), "nv-9");
    d.stop(true);
    d.join();
}

#[test]
fn a_client_that_stops_reading_is_reset() {
    let fx = Fixture::new(vec![row("t1", "completed", "r1")]);
    fx.world(|w| {
        for i in 0..80 {
            w.push_item("t1", "assistant_message", &format!("item {i} {}", "x".repeat(4000)));
        }
    });
    let (d, _) = start_with(&fx, |c| {
        c.queue.frames = 8;
        c.sndbuf = Some(4096);
    });
    // a raw client: hello, open, then read nothing for a while
    let mut s = UnixStream::connect(fx.socket()).unwrap();
    let hello = json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {"role": "aux",
        "version": t3code_nvim_daemon::build_version(), "protocol": t3code_nvim_proto::PROTOCOL_VERSION, "pid": 1}});
    let open = json!({"jsonrpc": "2.0", "id": 2, "method": "thread.open", "params": {"key": "L:t1", "history": 80}});
    writeln!(s, "{hello}\n{open}").unwrap();
    wait_for(10.0, "the chat to be read", || !fx.fake.calls_of("t3_thread_read").is_empty());
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut methods = vec![];
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut line = String::new();
    while r.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
        let v: Value = serde_json::from_str(&line).unwrap();
        line.clear();
        let m = v.s("method").unwrap_or("reply").to_string();
        let reset_all = m == "reset" && v.get("params").and_then(|p| p.get("key")).is_none();
        methods.push(m);
        if reset_all {
            break;
        }
    }
    assert_eq!(methods.last().map(String::as_str), Some("reset"), "{methods:?}");
    let items = methods.iter().filter(|m| *m == "item").count();
    assert!(items < 80, "the stream was cut short ({items} items)");
    // the connection is still usable: open again, get a fresh replay
    let again = json!({"jsonrpc": "2.0", "id": 3, "method": "status"});
    writeln!(s, "{again}").unwrap();
    let mut got_status = false;
    while r.read_line(&mut line).map(|n| n > 0).unwrap_or(false) {
        let v: Value = serde_json::from_str(&line).unwrap();
        line.clear();
        if v.get("id") == Some(&json!(3)) {
            got_status = v.get("result").is_some();
            break;
        }
    }
    assert!(got_status);
    d.stop(true);
    d.join();
}

#[test]
fn graceful_stop_lets_a_send_in_flight_finish() {
    let fx = chat();
    let (d, _) = start(&fx);
    fx.world(|w| w.send_delay = Some(Duration::from_millis(800)));
    let mut c = client(&fx, Role::Main);
    let id = 77;
    c.send_frame(&Frame::Request {
        id: id.into(),
        method: "send".into(),
        params: Some(json!({"key": "L:t1", "text": "bye"})),
    })
    .unwrap();
    wait_for(5.0, "the send to reach T3", || !fx.fake.calls_of("t3_thread_send").is_empty());
    d.stop(true);
    // the reply still arrives, then the daemon hangs up
    let mut reply = None;
    while let Ok(f) = c.next_frame(T) {
        if let Frame::Response { id: Some(i), outcome } = f {
            if i == id.into() {
                reply = Some(outcome);
            }
        }
    }
    assert!(c.is_closed(), "the daemon hung up");
    assert_eq!(reply, Some(Ok(json!({}))));
    assert_eq!(fx.world(|w| w.sent.len()), 1);
    assert_eq!(d.join(), Exit::Shutdown);
}

#[test]
fn bad_frames_are_answered_and_the_connection_stays() {
    let fx = chat();
    let (d, _) = start(&fx);
    let mut s = UnixStream::connect(fx.socket()).unwrap();
    s.write_all(b"this is not json\n{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"status\"}\n").unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut a = String::new();
    r.read_line(&mut a).unwrap();
    let a: Value = serde_json::from_str(&a).unwrap();
    assert_eq!(a["id"], Value::Null);
    assert_eq!(a["error"]["code"], json!(-32700));
    let mut b = String::new();
    r.read_line(&mut b).unwrap();
    let b: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(b["id"], json!(5));
    assert_eq!(b["error"]["data"]["kind"], json!("bad_request"), "hello must come first: {b}");
    d.stop(false);
    d.join();
}

#[test]
fn one_daemon_per_socket_and_a_crash_leaves_a_stale_socket_that_the_next_one_replaces() {
    let fx = chat();
    let (d, _) = start(&fx);
    assert!(bind(config(&fx)).unwrap().is_none(), "the lock is held");
    d.crash();
    assert_eq!(d.join(), Exit::Crashed);
    assert!(fx.socket().exists(), "a crash leaves the socket file");
    assert!(UnixStream::connect(fx.socket()).is_err(), "nobody listens");
    let (d2, _) = start(&fx);
    let mut c = client(&fx, Role::Cli);
    assert!(c.call("status", json!({}), T).is_ok());
    d2.stop(true);
    d2.join();
}

#[test]
fn restart_restores_the_baseline_without_repeating_signals() {
    let fx = Fixture::new(vec![row("t1", "running", "r1"), row("t2", "running", "r1")]);
    let (d, rec) = start(&fx);
    wait_for(10.0, "turn starts", || rec.lines().iter().filter(|l| l.contains("TurnStart")).count() == 2);
    fx.world(|w| w.set_status("t1", "completed", "r1"));
    wait_for(10.0, "t1's turn end", || rec.lines().iter().any(|l| l.starts_with("signal L:t1 TurnEnd")));
    wait_for(10.0, "the baseline", || {
        let b: t3code_nvim_signals::Baseline =
            serde_json::from_str(&read(&fx.cache().join("signals.json"))).unwrap_or_default();
        b.threads.iter().any(|(k, e)| k.thread() == "t1" && e.snapshot.state != t3code_nvim_model::State::Running)
    });
    let lists = fx.fake.calls_of("t3_thread_list").len();
    wait_for(10.0, "another poll", || fx.fake.calls_of("t3_thread_list").len() > lists + 1);
    d.crash();
    d.join();

    // while it was down, t2 failed
    fx.world(|w| w.set_status("t2", "failed", "r1"));
    let (d, rec) = start(&fx);
    let lists = fx.fake.calls_of("t3_thread_list").len();
    // its notifier pane reconnects and gets the failure
    let mut pane = zellij_client(&fx, Role::Pane, Some("L:t2"), 7);
    pane.wait_event(T, |m, p| m == "osc" && p.st("data") == "\x1b]133;D;1\x07").expect("t2's failure");
    wait_for(10.0, "two more polls", || fx.fake.calls_of("t3_thread_list").len() >= lists + 2);
    let lines = rec.lines();
    assert!(!lines.iter().any(|l| l.starts_with("signal L:t1") || l.starts_with("track")), "nothing new: {lines:?}");
    let mut more = vec![];
    while let Some(f) = pane.next_event(Duration::from_millis(300)) {
        more.extend(note(&f).filter(|(m, _)| *m == "osc").map(|(_, p)| p.st("data").to_string()));
    }
    assert!(!more.iter().any(|d| d.starts_with("\x1b]133;D")), "once: {more:?}");
    d.stop(true);
    d.join();
}

#[test]
fn snooze_presets_follow_t3s_settings_file() {
    let fx = chat();
    std::fs::write(fx.path("settings.json"), r#"{"snoozePresets":[{"kind":"after","minutes":15}]}"#).unwrap();
    let (d, _) = start(&fx);
    let mut c = client(&fx, Role::Main);
    let labels = |c: &mut Conn| -> Vec<String> {
        let v = c.call("snooze.presets", json!({"key": "L:t1"}), T).unwrap();
        v.arr("choices").iter().map(|ch| ch.st("id").to_string()).collect()
    };
    wait_for(5.0, "the settings", || labels(&mut c).len() == 2);
    std::fs::write(
        fx.path("settings.json"),
        r#"{"snoozePresets":[{"kind":"after","minutes":15},{"kind":"after","minutes":30}]}"#,
    )
    .unwrap();
    wait_for(5.0, "the new settings", || labels(&mut c).len() == 3);
    d.stop(true);
    d.join();
}

#[test]
fn a_daemon_whose_socket_was_replaced_stops_and_leaves_the_new_one() {
    let fx = chat();
    let (d, _) = start(&fx);
    std::fs::remove_file(fx.socket()).unwrap();
    let other = std::os::unix::net::UnixListener::bind(fx.socket()).unwrap();
    assert_eq!(d.join(), Exit::Shutdown);
    assert!(fx.socket().exists(), "a successor's socket is not ours to remove");
    drop(other);
}

#[test]
fn without_a_valid_token_requests_fail_fast_and_the_user_is_told() {
    let fx = chat();
    std::fs::write(fx.path("token"), "wrong\n").unwrap();
    let (d, _) = start(&fx);
    let mut c = client(&fx, Role::Cli);
    let ev = c.wait_event(T, |m, p| m == "error" && p.st("code") == "need_login");
    assert!(ev.is_some(), "the cli client hears about the sign-in");
    let t0 = std::time::Instant::now();
    match c.call("thread.open", json!({"key": "L:t1"}), T) {
        Err(t3code_nvim_daemon::ClientError::Proto(e)) => assert_eq!(e.kind, t3code_nvim_proto::ErrorKind::NeedLogin),
        r => panic!("{r:?}"),
    }
    assert!(t0.elapsed() < Duration::from_secs(3));
    assert_eq!(c.call("status", json!({}), T).unwrap()["signed_in"], json!(false));
    // signing in (a good token) clears it on the next read of the environments
    std::fs::write(fx.path("token"), format!("{TOKEN}\n")).unwrap();
    wait_for(40.0, "a signed-in status", || c.call("status", json!({}), T).unwrap()["signed_in"] == json!(true));
    d.stop(true);
    d.join();
}

#[test]
fn a_flood_of_bad_frames_is_cut_off() {
    let fx = chat();
    let (d, _) = start(&fx);
    let mut s = UnixStream::connect(fx.socket()).unwrap();
    s.write_all(&b"nope\n".repeat(100)).unwrap();
    s.set_read_timeout(Some(T)).unwrap();
    let mut r = BufReader::new(s.try_clone().unwrap());
    let mut n = 0;
    let mut line = String::new();
    while r.read_line(&mut line).map(|k| k > 0).unwrap_or(false) {
        n += 1;
        line.clear();
    }
    assert_eq!(n, 64, "answered up to the cap, then hung up on");
    d.stop(true);
    d.join();
}

#[test]
fn a_daemon_whose_socket_was_removed_stops_by_itself() {
    let fx = chat();
    let (d, _) = start(&fx);
    std::fs::remove_file(fx.socket()).unwrap();
    assert_eq!(d.join(), Exit::Shutdown, "unreachable daemons don't linger");
    assert!(fx.cache().join("signals.json").exists(), "it saved its baseline first");
}

fn zellij_client(fx: &Fixture, role: Role, key: Option<&str>, pane: u32) -> Conn {
    let mut o = ConnectOpts::new(fx.socket(), role);
    o.spawn = None;
    o.zellij = Some(t3code_nvim_proto::request::Zellij { session: "t3nt-e2e".into(), pane_id: pane });
    o.key = key.map(|k| k.parse().unwrap());
    t3code_nvim_daemon::connect_or_spawn(&o).expect("connect")
}

#[test]
fn the_notifier_pane_gets_the_zellij_escapes() {
    let fx = chat();
    let (d, rec) = start(&fx);
    let _main = zellij_client(&fx, Role::Main, None, 0);
    let mut chat = client(&fx, Role::Aux);
    chat.call("thread.open", json!({"key": "L:t1"}), T).unwrap();
    until_text(&mut chat, "L:t1", "hi there");
    let mut pane = zellij_client(&fx, Role::Pane, Some("L:t1"), 7);
    wait_for(10.0, "the context", || rec.lines().iter().any(|l| l.contains("Some(0)") && l.contains("[7]")));
    fx.world(|w| w.set_status("t1", "running", "r2"));
    let f = pane
        .wait_event(T, |m, p| m == "osc" && p.st("data") == "\x1b]133;C\x07")
        .expect("a turn start ends with 133;C");
    assert_eq!(note(&f).unwrap().1.st("key"), "L:t1");
    fx.world(|w| w.set_status("t1", "completed", "r2"));
    pane.wait_event(T, |m, p| m == "osc" && p.st("data").starts_with("\x1b]133;D;")).expect("the turn end");
    // the chat never gets them
    let mut got = vec![];
    while let Some(f) = chat.next_event(Duration::from_millis(300)) {
        got.push(f);
    }
    assert!(!got.iter().filter_map(note).any(|(m, _)| m == "osc"), "{got:?}");
    d.stop(true);
    d.join();
}

#[test]
fn an_inbox_jump_focuses_main() {
    let fx = chat();
    let (d, rec) = start(&fx);
    let mut main = zellij_client(&fx, Role::Main, None, 0);
    wait_for(10.0, "the context", || rec.lines().iter().any(|l| l.starts_with("context Some(\"t3nt-e2e\")")));
    rec.report(InboxEvent::Activated("L:t1".parse().unwrap()));
    let f = main.wait_event(T, |m, _| m == "focus").expect("focus");
    assert_eq!(note(&f).unwrap().1.st("key"), "L:t1");
    d.stop(true);
    d.join();
}

/// `zellij` as far as the terminal host can tell: records calls, keeps a session list.
#[derive(Clone, Default)]
struct FakeZellij(Arc<Mutex<(Vec<String>, Vec<String>)>>);

impl FakeZellij {
    fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().0.clone()
    }
}

impl t3code_nvim_term::ZellijCli for FakeZellij {
    fn run(&self, args: &[String], _scrub: bool) -> std::io::Result<(bool, String, String)> {
        let mut g = self.0.lock().unwrap();
        g.0.push(args.join(" "));
        let ok = |s: String| Ok((true, s, String::new()));
        match args[0].as_str() {
            "list-sessions" => ok(g.1.iter().map(|s| format!("{s} [Created 1s ago]\n")).collect()),
            "-c" => {
                let s = args.last().unwrap().clone();
                g.1.push(s);
                ok(String::new())
            }
            "delete-session" => {
                let s = args[2].clone();
                g.1.retain(|x| *x != s);
                ok(String::new())
            }
            "setup" => ok(String::new()),
            _ => ok(String::new()),
        }
    }
}

#[test]
fn term_open_creates_the_session_and_our_settle_kills_it() {
    let mut r = row("t1", "completed", "r1");
    r.insert("worktreePath".into(), "/w/t1".into());
    let fx = Fixture::new(vec![r]);
    // settles land in the world, so the next listing shows them
    let w = fx.world.clone();
    fx.fake.on("t3_thread_organize", move |args| {
        let mut w = w.lock().unwrap();
        let tid = args.st("threadId").to_string();
        if let Some(r) = w.threads.iter_mut().find(|r| r.st("threadId") == tid) {
            r.insert("settled".into(), true.into());
            r.insert("settledAt".into(), chrono::Utc::now().to_rfc3339().into());
            r.insert("updatedAt".into(), chrono::Utc::now().to_rfc3339().into());
        }
        t3code_nvim_mcp::fake::ToolReply::Ok(json!({"ok": true}))
    });
    let mut c = config(&fx);
    c.term_prefix = Some("t3nt-".into());
    let zj = FakeZellij::default();
    let host: Arc<dyn t3code_nvim_daemon::term::Terminals> =
        Arc::new(t3code_nvim_daemon::term::host_with(&c, zj.clone(), "/bin/t3code-nvim".into()));
    let rec = Rec::default();
    let b = bind(c).unwrap().unwrap();
    let d = b.spawn(Sinks {
        inbox: Box::new(rec.clone()),
        lifecycle: Box::new(t3code_nvim_daemon::term::TermSink(host.clone())),
        terminals: host,
    });
    let mut cl = client(&fx, Role::Main);
    cl.call("list.sub", json!({}), T).unwrap();
    wait_row(&mut cl, "t1");
    let res = cl.call("term.open", json!({"key": "L:t1"}), T).expect("term.open");
    let tag = ThreadKey::new("L", "t1").unwrap().tag();
    let session = res.st("session").to_string();
    assert!(session.starts_with("t3nt-") && session.ends_with(&tag), "{res}");
    assert_eq!(res.st("attach"), format!("zellij attach {session}"));
    assert!(res.b("created"));
    let sh = read(&fx.cache().join("shell").join(format!("{session}.sh")));
    assert!(sh.contains("/bin/t3code-nvim term --key=L:t1") && sh.contains("--local --cwd=/w/t1"), "{sh}");
    let kdl = read(&fx.cache().join("zellij").join(format!("{session}.kdl")));
    assert!(kdl.contains("default_shell"), "{kdl}");
    assert!(
        zj.calls().iter().any(|c| c.ends_with(&format!("attach --create-background {session}"))),
        "{:?}",
        zj.calls()
    );
    // a second open reuses it
    let res = cl.call("term.open", json!({"key": "L:t1"}), T).unwrap();
    assert!(!res.b("created"));
    // settled from t3code-nvim: the policy kills the session
    cl.call("settle", json!({"key": "L:t1"}), T).expect("settle");
    wait_for(15.0, "the session to be killed", || zj.calls().iter().any(|c| c == &format!("kill-session {session}")));
    wait_for(5.0, "its files to go", || !fx.cache().join("zellij").join(format!("{session}.json")).exists());
    d.stop(true);
    d.join();
}

/// Every file under `dir`, read as bytes.
fn files_under(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else if let Ok(b) = std::fs::read(&p) {
            out.push((p, b));
        }
    }
    out
}

#[test]
fn a_secret_card_is_answered_over_the_rpc_and_the_value_stays_out_of_files() {
    use t3code_nvim_t3rpc::fake::{success, Fake, GOOD};
    const VALUE: &str = "hunter2-e2e-ZQX";
    let fx = Fixture::new(vec![row("t1", "running", "r1")]);
    fx.world(|w| {
        w.push_item("t1", "user_message", "deploy it");
        w.items.get_mut("t1").unwrap().push(json!({"itemId": "card-1", "position": 1, "type": "secret_request",
            "status": "waiting", "title": "Deploy key", "text": "Asked the user for Deploy key: pending."}));
    });
    fx.fake.reply("t3_pending_request", json!({"requestIds": []}));
    let rpc = Fake::start(Box::new(|tag, p| match tag {
        "orchestration.getTurnItem" => vec![success(json!({"item": {"id": p["itemId"], "type": "secret_request",
            "label": "Deploy key", "reason": "for the deploy", "secretStatus": "pending"}}))],
        _ => vec![success(Value::Null)],
    }));
    let origin = rpc.origin.clone();
    let (d, _) = start_with(&fx, |c| {
        c.rpc_url = Some(origin);
        c.rpc_token_file = fx.path("rpc-token");
        c.t3_cli = fx.path("no-t3-here");
    });
    let mut c = client(&fx, Role::Main);
    c.call("thread.open", json!({"key": "L:t1"}), T).unwrap();
    until_text(&mut c, "L:t1", "Deploy key");

    // no session yet: the client is asked to make one, and nothing reached T3
    let ask = json!({"key": "L:t1", "item_id": "card-1", "thread_id": "t1"});
    match c.call("secret.card", ask.clone(), T) {
        Err(t3code_nvim_daemon::ClientError::Proto(e)) => {
            assert_eq!(e.kind, t3code_nvim_proto::ErrorKind::NeedSecretsLogin)
        }
        r => panic!("{r:?}"),
    }
    assert!(rpc.requests.lock().unwrap().is_empty());
    // making one fails cleanly when there is no `t3` CLI
    assert!(c.call("login", json!({"secrets": true}), T).is_err());
    std::fs::write(fx.path("rpc-token"), format!("{GOOD}\n")).unwrap();

    c.call("questions", json!({"key": "L:t1"}), T).unwrap();
    let q = c.wait_event(T, |m, _| m == "questions").expect("questions");
    let (_, p) = note(&q).unwrap();
    assert_eq!(p["secrets"], json!([{"item_id": "card-1", "thread_id": "t1", "label": "Deploy key"}]));

    let card = c.call("secret.card", ask, T).unwrap();
    assert_eq!((card.st("label"), card.st("reason"), card.st("status")), ("Deploy key", "for the deploy", "pending"));

    let answer =
        json!({"key": "L:t1", "item_id": "card-1", "thread_id": "t1", "answer": {"type": "save", "secret": VALUE}});
    assert_eq!(c.call("secret.answer", answer, T).unwrap(), json!({}));
    let reqs = rpc.requests.lock().unwrap().clone();
    assert_eq!(
        reqs.last().unwrap(),
        &(
            "secrets.answerRequest".to_string(),
            json!({"threadId": "t1", "turnItemId": "card-1", "answer": {"type": "save", "secret": VALUE}})
        )
    );

    d.stop(true);
    d.join();
    // T3 got it; nothing t3code-nvim keeps on disk did
    for (path, bytes) in files_under(fx.dir.path()) {
        assert!(!String::from_utf8_lossy(&bytes).contains(VALUE), "{} holds the secret", path.display());
    }
}

#[test]
fn a_linked_machines_secret_card_is_answered_through_ssh() {
    use t3code_nvim_t3rpc::fake::{success, Fake, GOOD};
    let fx = Fixture::new(vec![]);
    let rpc = Fake::start(Box::new(|tag, p| match tag {
        "orchestration.getTurnItem" => vec![success(json!({"item": {"id": p["itemId"], "type": "secret_request",
            "label": "Deploy key", "reason": "on the box", "secretStatus": "pending"}}))],
        _ => vec![success(Value::Null)],
    }));
    let port = rpc.origin.rsplit(':').next().unwrap().to_string();
    // the linked machine: its T3 home, with where T3 listens and a `t3` that issues a session
    let home = fx.path("remote-t3");
    std::fs::create_dir_all(home.join("userdata")).unwrap();
    std::fs::create_dir_all(home.join("bin")).unwrap();
    std::fs::write(home.join("userdata/server-runtime.json"), format!(r#"{{"port": {port}}}"#)).unwrap();
    let t3_args = fx.path("t3-args");
    let exe = |p: &std::path::Path, body: String| {
        std::fs::write(p, body).unwrap();
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    exe(&home.join("bin/t3"), format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\necho {GOOD}\n", t3_args.display()));
    // `ssh`: runs the command "there" (with that T3 home), or bridges `-W` to the fake RPC
    let ssh_log = fx.path("ssh-log");
    let ssh = fx.path("ssh");
    exe(
        &ssh,
        format!(
            r#"#!/bin/bash
w=""
while [ $# -gt 0 ]; do case "$1" in -o) shift 2;; -W) w=$2; shift 2;; --) shift; break;; *) shift;; esac; done
echo "host=$1 w=$w" >> '{log}'
if [ -n "$w" ]; then exec 3<>"/dev/tcp/${{w%:*}}/${{w##*:}}"; cat <&3 & exec cat >&3; fi
T3CODE_HOME='{home}' exec sh -c "$2"
"#,
            log = ssh_log.display(),
            home = home.display()
        ),
    );
    let (d, _) = start_with(&fx, |c| c.ssh = ssh.into_os_string());
    let mut c = client(&fx, Role::Main);
    let ask = json!({"key": "R:t1", "item_id": "card-1", "thread_id": "t1"});

    // no session there yet: asked for one, naming the machine
    match c.call("secret.card", ask.clone(), T) {
        Err(t3code_nvim_daemon::ClientError::Proto(e)) => {
            assert_eq!(e.kind, t3code_nvim_proto::ErrorKind::NeedSecretsLogin);
            assert!(e.message.contains("on R"), "{}", e.message);
        }
        r => panic!("{r:?}"),
    }
    c.call("login", json!({"secrets": true, "env": "R"}), T).unwrap();
    let token_file = fx.cache().join("rpc-token.R");
    assert_eq!(std::fs::read_to_string(&token_file).unwrap().trim(), GOOD);
    assert!(!fx.cache().join("rpc-token").exists(), "this machine's session is untouched");
    let args = std::fs::read_to_string(&t3_args).unwrap();
    assert!(args.starts_with("auth\nsession\nissue\n"), "{args}");
    assert!(args.contains("t3code-nvim on "), "{args}");

    let card = c.call("secret.card", ask, T).unwrap();
    assert_eq!((card.st("label"), card.st("reason")), ("Deploy key", "on the box"));
    let answer = json!({"key": "R:t1", "item_id": "card-1", "thread_id": "t1", "answer": {"type": "decline"}});
    assert_eq!(c.call("secret.answer", answer, T).unwrap(), json!({}));
    let tags: Vec<String> = rpc.requests.lock().unwrap().iter().map(|(t, _)| t.clone()).collect();
    assert_eq!(tags, ["orchestration.getTurnItem", "secrets.answerRequest"]);
    assert_eq!(*rpc.tickets.lock().unwrap(), 0);
    let log = std::fs::read_to_string(&ssh_log).unwrap();
    assert!(log.lines().all(|l| l.starts_with("host=R ")), "{log}");
    assert!(log.contains(&format!("w=127.0.0.1:{port}")), "{log}");

    d.stop(true);
    d.join();
}
