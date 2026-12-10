//! Scripted scenarios: inputs in, effects checked.
mod harness;

use harness::*;
use serde_json::json;
use t3code_nvim_hub::{Effect, ErrorInfo, InboxEvent, InputKind, Lane, Op, Persist};
use t3code_nvim_lifecycle::{Action, ActionJournal, Resource, Verb};
use t3code_nvim_model::{obj, Env, State};
use t3code_nvim_proto::event::Threads;
use t3code_nvim_proto::request::Role;
use t3code_nvim_proto::{ErrorKind, Event};
use t3code_nvim_signals::{Ctx, DoneMode, Snapshot, Tracker};

/// A local machine with one thread `t1` that has two finished items.
fn setup() -> H {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.t3.items.insert(
        key("L", "t1"),
        vec![item("a", 0, "user_message", "hello"), item("b", 1, "assistant_message", "hi there")],
    );
    h.envs(vec![local()]);
    h.serve();
    h
}

fn open(h: &mut H, client: u64, since: Option<u64>) -> Vec<Effect> {
    let mut p = json!({"key": "L:t1"});
    if let Some(s) = since {
        p["since"] = s.into();
    }
    let mut eff = h.req_json(client, "thread.open", p);
    eff.extend(h.serve());
    eff
}

fn seqs(evs: &[Event]) -> Vec<u64> {
    evs.iter().filter_map(|e| e.key_seq().map(|(_, s)| s)).collect()
}

#[test]
fn two_clients_share_one_follower_and_replay() {
    let mut h = setup();
    h.connect(1, Role::Main);
    h.connect(2, Role::Aux);
    let e1 = events_to(&open(&mut h, 1, None), 1);
    assert!(matches!(&e1[0], Event::Reset(r) if r.key == Some(key("L", "t1"))));
    assert!(e1
        .iter()
        .any(|e| matches!(e, Event::Meta(m) if m.title.as_deref() == Some("title t1") && m.machine == "here")));
    let lines = appended(&e1, &key("L", "t1"));
    assert!(lines.iter().any(|l| l.contains("hello")) && lines.iter().any(|l| l.contains("hi there")), "{lines:?}");
    assert!(e1.iter().any(|e| matches!(e, Event::State(s) if s.state == State::Done)));
    let reads_before =
        h.log.iter().filter(|e| matches!(e, Effect::CallT3 { tool, .. } if tool == "t3_thread_read")).count();

    let eff2 = open(&mut h, 2, None);
    let e2 = events_to(&eff2, 2);
    // the second client gets the same chat from the backlog, with the same seqs, no new reads
    assert_eq!(e2[1..], e1[1..]);
    let reads_after =
        h.log.iter().filter(|e| matches!(e, Effect::CallT3 { tool, .. } if tool == "t3_thread_read")).count();
    assert_eq!(reads_before, reads_after);
    assert_eq!(h.hub.followed(), vec![key("L", "t1")]);
}

#[test]
fn a_state_change_while_followed_is_a_transition() {
    let mut h = setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    set_status(&mut h, "t1", "running", "r2", 10);
    h.t3.items.get_mut(&key("L", "t1")).unwrap().push(item("c", 2, "user_message", "go on"));
    h.advance(5);
    let evs = events_to(&h.serve(), 1);
    let tr = evs.iter().find_map(|e| if let Event::Transition(t) = e { Some(t.clone()) } else { None });
    let tr = tr.unwrap_or_else(|| panic!("a transition: {evs:?}"));
    assert_eq!((tr.state, tr.label.as_str()), (State::Running, tr.state.style().label));
}

#[test]
fn resume_with_since_sends_only_what_was_missed() {
    let mut h = setup();
    h.connect(1, Role::Main);
    h.connect(2, Role::Aux);
    let e1 = events_to(&open(&mut h, 1, None), 1);
    open(&mut h, 2, None);
    let last = *seqs(&e1).iter().max().unwrap();
    h.gone(1);
    // a new item while client 1 is away; client 2 keeps the follower polling
    h.t3.items.get_mut(&key("L", "t1")).unwrap().push(item("c", 2, "assistant_message", "while you were away"));
    h.advance(5);
    let e2 = events_to(&h.serve(), 2);
    assert!(appended(&e2, &key("L", "t1")).iter().any(|l| l.contains("while you were away")));

    h.connect(3, Role::Main);
    let e3 = events_to(&open(&mut h, 3, Some(last)), 3);
    assert!(!e3.iter().any(|e| matches!(e, Event::Reset(_))), "{e3:?}");
    assert_eq!(appended(&e3, &key("L", "t1")), appended(&e2, &key("L", "t1")));
    assert!(seqs(&e3).iter().all(|s| *s > last));

    // a since the backlog doesn't cover (the follower restarted) is a full replay with reset
    h.gone(2);
    h.gone(3);
    h.advance(31);
    assert!(h.hub.followed().is_empty());
    h.connect(4, Role::Main);
    let e4 = events_to(&open(&mut h, 4, Some(last)), 4);
    assert!(matches!(&e4[0], Event::Reset(r) if r.key.is_some()));
    assert!(appended(&e4, &key("L", "t1")).iter().any(|l| l.contains("hello")));
    assert!(seqs(&e4[1..]).iter().all(|s| *s > last), "seq never goes back for a key");
}

#[test]
fn stale_read_after_close_and_reopen_is_dropped() {
    let mut h = setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    h.advance(5);
    let old = h.take("t3_thread_read"); // the next poll, left hanging
    h.req_json(1, "thread.close", json!({"key": "L:t1"}));
    h.advance(31); // the follower stops
    assert!(h.hub.followed().is_empty());
    h.req_json(1, "thread.open", json!({"key": "L:t1"}));
    // the old read comes back now, with something new in it: dropped
    let res = obj(
        json!({"thread": row("t1", "running", "r9", t0()), "items": [item("z", 5, "assistant_message", "STALE")], "hasMore": false}),
    );
    let eff = h.reply(old.corr, Ok(res));
    assert!(frames_to(&eff, 1).is_empty(), "{eff:?}");
    let e = events_to(&h.serve(), 1);
    assert!(!appended(&e, &key("L", "t1")).iter().any(|l| l.contains("STALE")));
    assert!(appended(&e, &key("L", "t1")).iter().any(|l| l.contains("hello")));
}

#[test]
fn queue_overflow_drops_streams_and_resets() {
    let mut h = H::with(|c| {
        c.queue.frames = 6;
    });
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.t3.items.insert(
        key("L", "t1"),
        (0..20).map(|i| item(&format!("i{i}"), i, "assistant_message", &format!("msg {i}"))).collect(),
    );
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    h.req_json(1, "list.sub", json!({}));
    h.input(InputKind::ClientDrained { client: 1, frames: 100, bytes: 1 << 30 });
    let eff = open(&mut h, 1, None);
    let evs = events_to(&eff, 1);
    let resets: Vec<_> = evs.iter().filter(|e| matches!(e, Event::Reset(r) if r.key.is_none())).collect();
    assert_eq!(resets.len(), 1, "{evs:?}");
    // after the reset, no more stream events for that client
    let after = evs.iter().skip_while(|e| !matches!(e, Event::Reset(r) if r.key.is_none())).skip(1).count();
    assert_eq!(after, 0);
    // its streams are gone: the list sends it nothing more
    h.t3.threads.get_mut("L").unwrap().push(row("t2", "running", "r1", t0()));
    h.input(InputKind::ClientDrained { client: 1, frames: 100, bytes: 1 << 30 });
    h.advance(3);
    assert!(events_to(&h.serve(), 1).is_empty());
}

#[test]
fn hard_cap_disconnects() {
    let mut h = H::with(|c| {
        c.queue.frames = 2;
    });
    h.connect(1, Role::Cli); // the welcome is 1 frame
    for _ in 0..4 {
        h.req_json(1, "status", json!({}));
    }
    assert!(h.log.iter().any(|e| matches!(e, Effect::Disconnect { client: 1 })));
    let n = h.log.iter().filter(|e| matches!(e, Effect::Send { client: 1, .. })).count();
    assert_eq!(n, 4);
}

fn osc_cfg(c: &mut t3code_nvim_hub::HubConfig<chrono::Utc>) {
    c.osc = Some(Box::new(|a| vec![att(a)]));
}

fn osc_to(eff: &[Effect], client: u64) -> Vec<String> {
    events_to(eff, client)
        .into_iter()
        .filter_map(|e| match e {
            Event::Osc(o) => Some(o.data),
            _ => None,
        })
        .collect()
}

fn set_status(h: &mut H, tid: &str, status: &str, run: &str, secs: i64) {
    let rows = h.t3.threads.get_mut("L").unwrap();
    let r = rows.iter_mut().find(|r| r["threadId"] == tid).unwrap();
    *r = row(tid, status, run, t0() + chrono::Duration::seconds(secs));
}

#[test]
fn exactly_one_osc_recipient_the_pane_reassigned_when_it_goes() {
    let mut h = H::with(osc_cfg);
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    h.connect_with(2, Role::Pane, Some(key("L", "t1")), Some(5));
    h.connect_with(3, Role::Pane, Some(key("L", "t1")), Some(6));
    set_status(&mut h, "t1", "running", "r2", 10);
    h.advance(3);
    let eff = h.serve();
    assert_eq!(osc_to(&eff, 2), ["TurnStart"]);
    assert!(osc_to(&eff, 1).is_empty(), "a chat never gets escapes");
    assert!(osc_to(&eff, 3).is_empty());

    h.gone(2);
    set_status(&mut h, "t1", "failed", "r2", 20);
    h.advance(3);
    let eff = h.serve();
    assert_eq!(osc_to(&eff, 3), ["TurnEnd(false)"]);
}

#[test]
fn a_thread_open_never_claims_the_escapes() {
    let mut h = H::with(osc_cfg);
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Aux);
    // an old client still asking for them: the field is ignored
    h.req_json(1, "thread.open", json!({"key": "L:t1", "osc": true}));
    set_status(&mut h, "t1", "running", "r2", 10);
    h.advance(3);
    let eff = h.serve();
    assert!(osc_to(&eff, 1).is_empty());
    assert_eq!(inbox(&eff), ["track L:t1", "signal L:t1 TurnStart"]);
}

#[test]
fn escapes_wait_for_the_new_pane() {
    let mut h = H::with(osc_cfg);
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.connect_with(1, Role::Main, None, Some(9));
    set_status(&mut h, "t1", "running", "r2", 10);
    h.advance(3);
    let eff = h.serve();
    assert_eq!(inbox(&eff), ["track L:t1", "signal L:t1 TurnStart"]);
    let entry = eff.iter().find_map(|e| match e {
        Effect::InboxTrack { entry, .. } => Some(entry.clone()),
        _ => None,
    });
    let entry = entry.unwrap();
    assert_eq!(
        (entry.state, entry.machine.as_deref(), entry.tag.as_str()),
        (State::Running, None, key("L", "t1").tag().as_str())
    );
    assert_eq!(h.hub.osc_pending(&key("L", "t1")), 1);
    // the pane made for it says hello: what waited goes out to it
    let eff = h.connect_with(2, Role::Pane, Some(key("L", "t1")), Some(5));
    assert_eq!(osc_to(&eff, 2), ["TurnStart"]);
    assert_eq!(h.hub.osc_pending(&key("L", "t1")), 0);
    let ctx = eff.iter().find_map(|e| match e {
        Effect::InboxContext(c) => Some(c.clone()),
        _ => None,
    });
    assert_eq!(ctx.unwrap().panes.get(&key("L", "t1")), Some(&vec![5]));
}

#[test]
fn a_clear_drops_waiting_notifications() {
    let mut h = H::with(osc_cfg);
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    set_status(&mut h, "t1", "running", "r2", 10);
    h.advance(3);
    h.serve();
    // the user opens it and looks while the pane is still starting
    h.connect_with(1, Role::Main, None, Some(9));
    h.req_json(1, "viewing", json!({"key": "L:t1", "focused": true}));
    set_status(&mut h, "t1", "completed", "r2", 30);
    h.advance(3);
    let eff = h.serve();
    assert!(inbox(&eff).contains(&"signal L:t1 Clear".to_string()), "{:?}", inbox(&eff));
    let eff = h.connect_with(2, Role::Pane, Some(key("L", "t1")), Some(5));
    let got = osc_to(&eff, 2);
    assert!(!got.iter().any(|a| a.starts_with("NeedsYou")), "{got:?}");
    assert_eq!(got.first().map(String::as_str), Some("TurnStart"));
    assert!(inbox(&eff).contains(&"seen L:t1".to_string()), "seen again once it landed");
}

#[test]
fn the_inbox_context_follows_the_hellos() {
    let mut h = H::new();
    let ctx = |eff: &[Effect]| {
        eff.iter().rev().find_map(|e| match e {
            Effect::InboxContext(c) => Some(c.clone()),
            _ => None,
        })
    };
    let eff = h.connect_with(1, Role::Main, None, Some(3));
    let c = ctx(&eff).unwrap();
    assert_eq!((c.session.as_deref(), c.main_pane, c.home_pane), (Some("s"), Some(3), None));
    assert_eq!(c.viewers.iter().copied().collect::<Vec<_>>(), [3]);
    let c = ctx(&h.connect_with(2, Role::Inbox, None, Some(7))).unwrap();
    assert_eq!((c.main_pane, c.home_pane), (Some(3), Some(7)));
    assert!(ctx(&h.connect(4, Role::Cli)).is_none(), "unchanged: not sent again");
    let c = ctx(&h.gone(1)).unwrap();
    assert_eq!((c.session.as_deref(), c.main_pane, c.home_pane), (Some("s"), None, Some(7)));
    let c = ctx(&h.gone(2)).unwrap();
    assert_eq!(c, t3code_nvim_hub::io::InboxContext::default());
}

#[test]
fn restart_against_baseline_raises_no_done() {
    let k = key("L", "t1");
    let mut tr = Tracker::new();
    let ctx = Ctx { seen: false, snoozed: false, done_mode: DoneMode::NeedsYou, now: t0() };
    tr.observe(&k, Snapshot { state: State::Running, run_id: Some("r1".into()), title: None }, &ctx);
    let mut h = H::new();
    h.input(InputKind::Restore { baseline: tr.baseline(), journal: ActionJournal::new() });
    // while the daemon was down, the turn finished
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    let eff = h.serve();
    let sig = inbox(&eff);
    assert!(!sig.iter().any(|s| s.contains("TurnEnd(true)")), "{sig:?}");
    // a failure while down still shows: on its pane when that reconnects
    let mut h = H::with(osc_cfg);
    h.input(InputKind::Restore { baseline: tr.baseline(), journal: ActionJournal::new() });
    h.t3.threads.insert("L".into(), vec![row("t1", "failed", "r1", t0())]);
    h.envs(vec![local()]);
    let sig = inbox(&h.serve());
    assert!(!sig.iter().any(|s| s.starts_with("track")), "its old pane is awaited: {sig:?}");
    let eff = h.connect_with(1, Role::Pane, Some(k.clone()), Some(4));
    assert_eq!(osc_to(&eff, 1), ["TurnEnd(false)"]);
    // or on a new pane when it doesn't come back in time
    let mut h = H::with(osc_cfg);
    h.input(InputKind::Restore { baseline: tr.baseline(), journal: ActionJournal::new() });
    h.t3.threads.insert("L".into(), vec![row("t1", "failed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    let mut eff = h.advance(25);
    eff.extend(h.serve());
    assert_eq!(inbox(&eff), ["track L:t1"]);
    let eff = h.connect_with(1, Role::Pane, Some(k.clone()), Some(4));
    assert_eq!(osc_to(&eff, 1), ["TurnEnd(false)"]);
}

#[test]
fn send_with_files_goes_through_ops() {
    let mut h = setup();
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "send", json!({"key": "L:t1", "text": "look", "files": [{"path": "/tmp/a.png"}]}));
    let (corr, op) = eff
        .iter()
        .find_map(|e| match e {
            Effect::Ops { corr, op } => Some((*corr, op.clone())),
            _ => None,
        })
        .unwrap();
    assert!(
        matches!(&op, Op::SendWithFiles { env, thread_id, text, files } if env.local && thread_id == "t1" && text == "look" && files.len() == 1)
    );
    assert!(replies_to(&eff, 1).is_empty(), "answered when done");
    let eff = h.input(InputKind::OpsResult { corr, result: Ok("sent with 1 attachment(s)".into()), files: vec![] });
    let evs = events_to(&eff, 1);
    assert!(evs
        .iter()
        .any(|e| matches!(e, Event::Info(m) if m.msg == "sent with 1 attachment(s)" && m.key == Some(key("L", "t1")))));
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
    // failures answer with the kind
    let eff = h.req_json(1, "send", json!({"key": "L:t1", "text": "x", "files": [{"path": "/nope"}]}));
    let corr = eff.iter().find_map(|e| if let Effect::Ops { corr, .. } = e { Some(*corr) } else { None }).unwrap();
    let eff = h.input(InputKind::OpsResult {
        corr,
        result: Err(t3code_nvim_hub::ErrorInfo::new(ErrorKind::NotFound, "/nope: no such file")),
        files: vec![],
    });
    let r = replies_to(&eff, 1);
    assert_eq!(r[0].as_ref().unwrap_err().data.as_ref().unwrap()["kind"], "not_found");
}

#[test]
fn settle_is_journaled_and_kills_the_term_session() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
    h.envs(vec![local()]);
    h.input(InputKind::TermSessions { keys: vec![key("L", "t1")] });
    let eff = h.serve();
    assert!(inbox(&eff).contains(&"track L:t1".to_string()), "a turn start tracks it");
    h.connect(1, Role::Main);
    h.now += chrono::Duration::seconds(1);
    let eff = h.req_json(1, "settle", json!({"key": "L:t1"}));
    assert!(eff.iter().any(|e| matches!(e, Effect::Persist(Persist::Journal(j)) if j.entries.len() == 1)));
    let call = h.take("t3_thread_organize");
    assert_eq!(call.args["action"], "settle");
    assert_eq!(call.lane, Lane::Interactive);
    // T3 settles it: gone from the active listing, settled when read
    let settled_at = (h.now + chrono::Duration::seconds(1)).to_rfc3339();
    {
        let r = &mut h.t3.threads.get_mut("L").unwrap()[0];
        r.insert("settled".into(), true.into());
        r.insert("settledAt".into(), settled_at.into());
        r.insert("status".into(), "completed".into());
    }
    let mut eff = h.reply(call.corr, Ok(obj(json!({}))));
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
    eff.extend(h.serve());
    let life: Vec<_> = eff
        .iter()
        .filter_map(|e| {
            if let Effect::Lifecycle { key, actions } = e {
                Some((key.clone(), actions.clone()))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(life, vec![(key("L", "t1"), vec![Action { resource: Resource::TermSession, verb: Verb::Kill }])]);
    assert!(inbox(&eff).contains(&"retire L:t1".to_string()), "{:?}", inbox(&eff));
}

#[test]
fn a_settle_elsewhere_keeps_the_term_session() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.input(InputKind::TermSessions { keys: vec![key("L", "t1")] });
    h.serve();
    {
        let r = &mut h.t3.threads.get_mut("L").unwrap()[0];
        r.insert("settled".into(), true.into());
        r.insert("settledAt".into(), t0().to_rfc3339().into());
    }
    h.advance(3);
    let eff = h.serve();
    let life: Vec<_> = eff
        .iter()
        .filter_map(|e| if let Effect::Lifecycle { actions, .. } = e { Some(actions.clone()) } else { None })
        .collect();
    assert_eq!(life, vec![vec![Action { resource: Resource::TermSession, verb: Verb::Keep }]]);
}

#[test]
fn partial_listings_never_report_gone() {
    // a failed listing
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.t3.list_fails.insert("L".into(), t3code_nvim_hub::ErrorInfo::new(ErrorKind::Transport, "down"));
    h.advance(3);
    let eff = h.serve();
    assert!(!eff.iter().any(|e| matches!(e, Effect::Lifecycle { .. })));
    assert!(!h.pending.iter().any(|c| c.tool == "t3_thread_read"), "no confirm reads either");

    // an older linked server that couldn't return one thread
    let mut h = H::new();
    h.t3.legacy.push("R".into());
    let mut bad = row("t2", "completed", "r1", t0());
    bad.insert("bad".into(), true.into());
    h.t3.threads.insert("R".into(), vec![row("t1", "completed", "r1", t0()), bad]);
    h.envs(vec![local(), remote()]);
    h.connect(1, Role::Main);
    h.req_json(1, "list.sub", json!({}));
    let eff = h.serve();
    let envs: Vec<_> =
        events_to(&eff, 1).into_iter().filter_map(|e| if let Event::Envs(e) = e { Some(e) } else { None }).collect();
    let r = envs.last().unwrap().envs.iter().find(|e| e.id == "R").unwrap().clone();
    assert!(r.legacy && r.skipped == 1, "{r:?}");
    // t1 goes missing from a listing that skipped a thread: proves nothing, so no Gone
    h.t3.threads.get_mut("R").unwrap().remove(0);
    h.advance(10);
    let eff = h.serve();
    assert!(!eff.iter().any(|e| matches!(e, Effect::Lifecycle { .. })));
    assert!(!h.log.iter().any(|e| matches!(e, Effect::InboxRetire { .. })));
}

#[test]
fn a_deleted_thread_is_gone_after_asking() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
    h.envs(vec![local()]);
    h.input(InputKind::TermSessions { keys: vec![key("L", "t1")] });
    h.serve();
    h.t3.threads.get_mut("L").unwrap().clear();
    h.advance(3);
    // one "not found" could be a hiccup: nothing yet
    let eff = h.serve();
    assert!(!eff.iter().any(|e| matches!(e, Effect::Lifecycle { .. })));
    h.advance(3);
    let eff = h.serve();
    let life: Vec<_> = eff
        .iter()
        .filter_map(|e| if let Effect::Lifecycle { actions, .. } = e { Some(actions.clone()) } else { None })
        .collect();
    assert_eq!(life, vec![vec![Action { resource: Resource::TermSession, verb: Verb::Kill }]]);
    assert!(inbox(&eff).contains(&"retire L:t1".to_string()));
}

#[test]
fn a_failing_confirm_is_not_gone() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.t3.threads.get_mut("L").unwrap().clear();
    for _ in 0..4 {
        h.advance(3);
        let mut eff = h.serve_except("t3_thread_read");
        let c = h.take("t3_thread_read");
        let e = t3code_nvim_hub::ErrorInfo {
            kind: ErrorKind::T3,
            tool: Some("t3_thread_read".into()),
            message: "boom".into(),
            mismatch: false,
        };
        eff.extend(h.reply(c.corr, Err(e)));
        assert!(!eff.iter().any(|e| matches!(e, Effect::Lifecycle { .. })));
    }
}

#[test]
fn seen_suppresses_needs_you() {
    let run = |seen: bool| {
        let mut h = H::new();
        h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
        h.envs(vec![local()]);
        h.serve();
        h.connect_with(1, Role::Main, None, Some(7));
        let eff = h.req_json(1, "viewing", json!({"key": "L:t1", "focused": seen}));
        assert_eq!(inbox(&eff).contains(&"seen L:t1".to_string()), seen);
        let mut r = row("t1", "running", "r1", t0() + chrono::Duration::seconds(5));
        r.insert("pendingRequestCount".into(), 1.into());
        h.t3.threads.insert("L".into(), vec![r]);
        h.advance(3);
        inbox(&h.serve())
    };
    let unseen = run(false);
    assert!(unseen.iter().any(|s| s.contains("NeedsYou")), "{unseen:?}");
    let seen = run(true);
    assert!(!seen.iter().any(|s| s.contains("NeedsYou") || s.contains("Bell")), "{seen:?}");
    assert!(seen.contains(&"signal L:t1 Clear".to_string()), "{seen:?}");
}

/// `t3_thread_list` has no `pendingRequestCount`: a running thread's count comes from a read,
/// once per `updatedAt`, so an open question lists as needs you and an answered one as working.
#[test]
fn a_running_threads_question_lists_as_needs_you() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    let state = |evs: &[Event]| -> Vec<String> {
        evs.iter()
            .flat_map(|e| match e {
                Event::Threads(Threads::Full { full }) => full.clone(),
                Event::Threads(Threads::Delta(d)) => d.upsert.clone(),
                _ => vec![],
            })
            .map(|r| r["state"].as_str().unwrap_or("").to_string())
            .collect()
    };
    assert_eq!(state(&events_to(&h.req_json(1, "list.sub", json!({})), 1)), ["running"]);
    let reads =
        |h: &H| h.log.iter().filter(|e| matches!(e, Effect::CallT3 { tool, .. } if tool == "t3_thread_read")).count();
    // unchanged: the cached count, no new read
    let before = reads(&h);
    h.advance(3);
    h.serve();
    assert_eq!(reads(&h), before);
    // the agent asks
    let mut r = row("t1", "running", "r1", t0() + chrono::Duration::seconds(5));
    r.insert("pendingRequestCount".into(), 1.into());
    h.t3.threads.insert("L".into(), vec![r]);
    h.advance(3);
    assert_eq!(state(&events_to(&h.serve(), 1)), ["needs_you"]);
    // answered: the turn goes on
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0() + chrono::Duration::seconds(9))]);
    h.advance(3);
    assert_eq!(state(&events_to(&h.serve(), 1)), ["running"]);
}

#[test]
fn an_inactive_tab_is_not_seen() {
    let mut h = H::new();
    h.connect_with(1, Role::Main, None, Some(7));
    let eff = h.input(InputKind::Inbox(InboxEvent::Visibility { pane_id: 7, active: false }));
    assert!(inbox(&eff).is_empty());
    let eff = h.req_json(1, "viewing", json!({"key": "L:t1", "focused": true}));
    assert!(inbox(&eff).is_empty(), "its tab isn't active");
    let eff = h.input(InputKind::Inbox(InboxEvent::Visibility { pane_id: 7, active: true }));
    assert_eq!(inbox(&eff), ["seen L:t1"]);
}

#[test]
fn idle_shutdown_after_ten_minutes_without_clients() {
    let mut h = H::new();
    assert!(!h.advance(599).iter().any(|e| matches!(e, Effect::Shutdown { .. })));
    let eff = h.advance(1);
    assert!(eff.contains(&Effect::Shutdown { graceful: true }));
    assert!(eff.iter().any(|e| matches!(e, Effect::Persist(Persist::Baseline(_)))));

    let mut h = H::new();
    h.connect(1, Role::Inbox);
    assert!(!h.advance(3600).iter().any(|e| matches!(e, Effect::Shutdown { .. })), "the inbox keeps it alive");
    h.gone(1);
    let sched: Vec<_> = h
        .log
        .iter()
        .rev()
        .find_map(|e| if let Effect::ScheduleTick { at } = e { Some(*at) } else { None })
        .into_iter()
        .collect();
    assert_eq!(sched, vec![h.now + chrono::Duration::seconds(600)]);
    assert!(!h.advance(599).iter().any(|e| matches!(e, Effect::Shutdown { .. })));
    assert!(h.advance(1).contains(&Effect::Shutdown { graceful: true }));
}

#[test]
fn stop_input_persists_and_shuts_down_once() {
    let mut h = H::new();
    h.connect(1, Role::Main);
    let eff = h.input(InputKind::Stop { graceful: true });
    assert!(eff.contains(&Effect::Shutdown { graceful: true }));
    assert!(eff.iter().any(|e| matches!(e, Effect::Persist(Persist::Baseline(_)))));
    assert!(!h.input(InputKind::Stop { graceful: false }).iter().any(|e| matches!(e, Effect::Shutdown { .. })));
}

#[test]
fn interactive_calls_use_the_interactive_lane() {
    let mut h = setup();
    assert!(h
        .log
        .iter()
        .filter_map(|e| if let Effect::CallT3 { tool, lane, .. } = e { Some((tool.clone(), *lane)) } else { None })
        .all(|(_, l)| l == Lane::Poll));
    h.connect(1, Role::Main);
    for (m, p) in [
        ("send", json!({"key": "L:t1", "text": "hi"})),
        ("stop", json!({"key": "L:t1"})),
        ("unsettle", json!({"key": "L:t1"})),
        ("unsnooze", json!({"key": "L:t1"})),
        ("questions", json!({"key": "L:t1"})),
        ("answer", json!({"key": "L:t1", "request_id": "q", "answers": {}})),
        ("projects", json!({"env": "L"})),
        ("launch", json!({"env": "L", "project": "p1", "message": "go"})),
    ] {
        let eff = h.req_json(1, m, p);
        let lanes: Vec<Lane> =
            eff.iter().filter_map(|e| if let Effect::CallT3 { lane, .. } = e { Some(*lane) } else { None }).collect();
        assert_eq!(lanes, vec![Lane::Interactive], "{m}");
    }
    let send = h.log.iter().find_map(|e| match e {
        Effect::CallT3 { tool, args, .. } if tool == "t3_thread_send" => Some(args.clone()),
        _ => None,
    });
    assert_eq!(send.unwrap(), json!({"environmentId": "L", "threadId": "t1", "message": "hi", "mode": "auto"}));
}

#[test]
fn list_sub_sends_full_then_deltas() {
    let mut h = setup();
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "list.sub", json!({}));
    let evs = events_to(&eff, 1);
    match &evs[0] {
        Event::Threads(Threads::Full { full }) => {
            assert_eq!(full.len(), 1);
            assert_eq!(full[0]["project"], "proj");
            assert_eq!(full[0]["state"], "done");
        }
        e => panic!("{e:?}"),
    }
    assert!(matches!(&evs[1], Event::Envs(e) if e.envs.len() == 1 && e.envs[0].error.is_none()));
    // nothing changed: nothing sent
    h.advance(3);
    assert!(events_to(&h.serve(), 1).is_empty());
    // one row changes, one appears
    set_status(&mut h, "t1", "running", "r2", 30);
    h.t3.threads.get_mut("L").unwrap().push(row("t2", "completed", "r1", t0()));
    h.advance(3);
    let evs = events_to(&h.serve(), 1);
    match &evs[..] {
        [Event::Threads(Threads::Delta(d))] => {
            assert_eq!(d.upsert.len(), 2);
            assert!(d.remove.is_empty());
        }
        e => panic!("{e:?}"),
    }
    h.t3.threads.get_mut("L").unwrap().retain(|r| r["threadId"] != "t2");
    h.advance(3);
    let evs = events_to(&h.serve(), 1);
    assert!(
        matches!(&evs[..], [Event::Threads(Threads::Delta(d))] if d.remove == vec![key("L", "t2")] && d.upsert.is_empty()),
        "{evs:?}"
    );
    // a machine error shows in envs
    h.t3.list_fails.insert("L".into(), t3code_nvim_hub::ErrorInfo::new(ErrorKind::Transport, "down"));
    h.advance(3);
    let evs = events_to(&h.serve(), 1);
    assert!(matches!(&evs[..], [Event::Envs(e)] if e.envs[0].error.as_deref() == Some("down")), "{evs:?}");
}

#[test]
fn projects_are_cached_for_two_minutes() {
    let mut h = setup();
    let count =
        |h: &H| h.log.iter().filter(|e| matches!(e, Effect::CallT3 { tool, .. } if tool == "t3_project_list")).count();
    assert_eq!(count(&h), 1);
    for _ in 0..30 {
        h.advance(3);
        h.serve();
    }
    assert_eq!(count(&h), 1);
    for _ in 0..12 {
        h.advance(3);
        h.serve();
    }
    assert_eq!(count(&h), 2);
}

#[test]
fn remote_machines_poll_slower() {
    let mut h = H::new();
    h.envs(vec![local(), remote()]);
    h.serve();
    let lists = |h: &H, env: &str| {
        h.log
            .iter()
            .filter(|e| matches!(e, Effect::CallT3 { tool, env: en, .. } if tool == "t3_thread_list" && en == env))
            .count()
    };
    for _ in 0..5 {
        h.advance(2);
        h.serve();
    }
    assert_eq!(lists(&h, "L"), 6);
    assert_eq!(lists(&h, "R"), 2);
}

#[test]
fn questions_are_read_in_turn() {
    let mut h = setup();
    h.connect(1, Role::Main);
    h.req_json(1, "questions", json!({"key": "L:t1"}));
    let c = h.take("t3_pending_request");
    assert_eq!(c.args["action"], "list");
    h.reply(c.corr, Ok(obj(json!({"requests": ["q1", {"requestId": "q2"}]}))));
    let c = h.take("t3_pending_request");
    assert_eq!((c.args["action"].clone(), c.args["requestId"].clone()), (json!("read"), json!("q1")));
    h.reply(c.corr, Ok(obj(json!({"questions": [{"id": "a", "question": "why?"}]}))));
    let c = h.take("t3_pending_request");
    assert_eq!(c.args["requestId"], "q2");
    let eff = h.reply(c.corr, Ok(obj(json!({"request": {"questions": [{"id": "b"}]}}))));
    let evs = events_to(&eff, 1);
    match &evs[..] {
        [Event::Questions(q)] => {
            assert_eq!(q.requests.iter().map(|r| r.request_id.as_str()).collect::<Vec<_>>(), ["q1", "q2"]);
            assert_eq!(q.requests[1].questions, vec![json!({"id": "b"})]);
        }
        e => panic!("{e:?}"),
    }
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
}

#[test]
fn errors_carry_kind_and_tool() {
    let mut h = setup();
    h.connect(1, Role::Main);
    h.req_json(1, "send", json!({"key": "L:t1", "text": "hi"}));
    let c = h.take("t3_thread_send");
    let e = t3code_nvim_hub::ErrorInfo {
        kind: ErrorKind::ModeDenied,
        tool: Some("t3_thread_send".into()),
        message: "This caller is limited to x".into(),
        mismatch: false,
    };
    let eff = h.reply(c.corr, Err(e));
    let r = replies_to(&eff, 1).remove(0).unwrap_err();
    assert_eq!(r.data.as_ref().unwrap()["kind"], "mode_denied");
    assert_eq!(r.data.as_ref().unwrap()["tool"], "t3_thread_send");
    assert!(r.message.contains("t3code-nvim login"));
    // empty text
    let eff = h.req_json(1, "send", json!({"key": "L:t1", "text": "  "}));
    assert_eq!(replies_to(&eff, 1).remove(0).unwrap_err().data.unwrap()["kind"], "bad_request");
}

#[test]
fn hello_first_and_unknown_methods() {
    let mut h = H::new();
    h.input(InputKind::ClientConnected { client: 1 });
    let eff = h.req_json(1, "status", json!({}));
    assert_eq!(replies_to(&eff, 1).remove(0).unwrap_err().data.unwrap()["kind"], "bad_request");
    h.req(
        1,
        t3code_nvim_proto::Request::Hello(t3code_nvim_proto::Hello {
            role: Role::Cli,
            version: VERSION.into(),
            protocol: t3code_nvim_proto::PROTOCOL_VERSION,
            pid: 1,
            zellij: None,
            key: None,
        }),
    );
    let frame =
        t3code_nvim_proto::Frame::Request { id: t3code_nvim_proto::Id::Num(99), method: "nope".into(), params: None };
    let eff = h.input(InputKind::ClientFrame { client: 1, frame });
    assert_eq!(replies_to(&eff, 1).remove(0).unwrap_err().code, t3code_nvim_proto::error::METHOD_NOT_FOUND);
    let eff = h.req_json(1, "status", json!({}));
    let s = replies_to(&eff, 1).remove(0).unwrap();
    assert_eq!(s["clients"], 1);
    assert_eq!(s["pid"], 42);
}

#[test]
fn snooze_presets_resolve_now() {
    let mut h = setup();
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "snooze.presets", json!({"key": "L:t1"}));
    let r = replies_to(&eff, 1).remove(0).unwrap();
    let ids: Vec<&str> = r["choices"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    // 2026-11-29 12:00 UTC is a Sunday: tomorrow 09:00 and monday 09:00 are the same minute
    assert_eq!(ids, ["after:60", "after:180", "at:today:18:00", "at:tomorrow:09:00", "t3code-nvim:custom"]);
    // T3's own presets from its settings
    h.input(InputKind::Settings { settings: json!({"snoozePresets": [{"kind": "after", "minutes": 15}]}) });
    let eff = h.req_json(1, "snooze.presets", json!({"key": "L:t1"}));
    let r = replies_to(&eff, 1).remove(0).unwrap();
    assert_eq!(r["choices"][0]["id"], "after:15");
    // snoozing with a preset sends T3 the resolved time
    h.req_json(1, "snooze", json!({"key": "L:t1", "preset_id": "after:15"}));
    let c = h.take("t3_thread_organize");
    assert_eq!(c.args["action"], "snooze");
    assert_eq!(c.args["snoozedUntil"], "2026-11-29T12:15:00.000Z");
    h.req_json(1, "snooze", json!({"key": "L:t1", "span": "2h"}));
    assert_eq!(h.take("t3_thread_organize").args["snoozedUntil"], "2026-11-29T14:00:00.000Z");
    let eff = h.req_json(1, "snooze", json!({"key": "L:t1", "span": "soon"}));
    assert!(replies_to(&eff, 1).remove(0).is_err());
}

#[test]
fn launch_reuses_the_newest_model_and_titles_from_the_first_line() {
    let mut h = H::new();
    let mut a = row("t1", "completed", "r1", t0());
    a.insert("model".into(), "old-model".into());
    let mut b = row("t2", "completed", "r1", t0() + chrono::Duration::seconds(5));
    b.insert("model".into(), "new-model".into());
    b.insert("providerInstanceId".into(), "inst".into());
    h.t3.threads.insert("L".into(), vec![a, b]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    h.req_json(1, "launch", json!({"env": "L", "project": "p1", "message": "fix the bug\nplease"}));
    let c = h.take("t3_thread_launch");
    assert_eq!(c.args["title"], "fix the bug");
    assert_eq!(c.args["generateTitle"], true);
    assert_eq!(c.args["environmentId"], serde_json::Value::Null);
    assert_eq!(c.args["modelSelection"], json!({"instanceId": "inst", "model": "new-model"}));
    let eff = h.reply(c.corr, Ok(obj(json!({"threadId": "t9"}))));
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({"key": "L:t9"}))]);
    assert!(h.pending.iter().any(|c| c.tool == "t3_thread_list"), "the list is fetched again");
}

#[test]
fn launch_with_files_goes_through_ops_and_answers_with_the_key() {
    let mut h = setup();
    h.connect(1, Role::Main);
    let eff = h.req_json(
        1,
        "launch",
        json!({"env": "L", "project": "p1", "message": "look at this", "files": [{"path": "/tmp/a.png"}]}),
    );
    assert!(
        !eff.iter().any(|e| matches!(e, Effect::CallT3 { tool, .. } if tool == "t3_thread_launch")),
        "the op launches"
    );
    let (corr, op) = eff
        .iter()
        .find_map(|e| if let Effect::Ops { corr, op } = e { Some((*corr, op.clone())) } else { None })
        .unwrap();
    match &op {
        Op::LaunchWithFiles { env, args, files } => {
            assert!(env.local);
            assert_eq!(args["projectId"], "p1");
            assert_eq!(args["message"], "look at this");
            assert_eq!(args["title"], "look at this");
            assert_eq!(files.len(), 1);
        }
        o => panic!("{o:?}"),
    }
    assert!(replies_to(&eff, 1).is_empty(), "answered when done");
    let eff = h.input(InputKind::OpsResult { corr, result: Ok("t9".into()), files: vec!["/tmp/a.png".into()] });
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({"key": "L:t9"}))]);
    assert!(events_to(&eff, 1).iter().any(|e| matches!(e, Event::Info(m) if m.msg == "started with 1 file(s)")));
    assert!(
        eff.iter().any(|e| matches!(e, Effect::CallT3 { tool, .. } if tool == "t3_thread_list")),
        "the list is fetched again"
    );
    // a failure answers with its kind, and nothing was launched
    let eff =
        h.req_json(1, "launch", json!({"env": "L", "project": "p1", "message": "m", "files": [{"path": "/nope"}]}));
    let corr = eff.iter().find_map(|e| if let Effect::Ops { corr, .. } = e { Some(*corr) } else { None }).unwrap();
    let eff = h.input(InputKind::OpsResult {
        corr,
        result: Err(t3code_nvim_hub::ErrorInfo::new(ErrorKind::NotFound, "no such file: /nope")),
        files: vec![],
    });
    assert!(replies_to(&eff, 1).remove(0).is_err());
}

#[test]
fn list_sub_again_refetches_every_machine() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.t3.threads.insert("R".into(), vec![]);
    let eff = h.envs(vec![local(), remote()]);
    // before the first listing comes back, a machine is loading
    let st = |eff: &[Effect]| -> Vec<(String, bool)> {
        events_to(eff, 1)
            .iter()
            .filter_map(|e| {
                if let Event::Envs(e) = e {
                    Some(e.envs.iter().map(|s| (s.id.clone(), s.loading)).collect::<Vec<_>>())
                } else {
                    None
                }
            })
            .next_back()
            .unwrap_or_default()
    };
    drop(eff);
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "list.sub", json!({}));
    assert_eq!(st(&eff), [("L".to_string(), true), ("R".to_string(), true)]);
    let eff = h.serve();
    assert_eq!(st(&eff), [("L".to_string(), false), ("R".to_string(), false)]);
    assert!(!h.pending.iter().any(|c| c.tool == "t3_thread_list"), "both listed, none due yet");
    // the first list.sub doesn't refetch; another one from the same client does, every machine
    let eff = h.req_json(1, "list.sub", json!({}));
    assert!(matches!(events_to(&eff, 1).first(), Some(Event::Threads(Threads::Full { .. }))));
    let envs: std::collections::BTreeSet<String> = h
        .pending
        .iter()
        .filter(|c| c.tool == "t3_thread_list" || c.tool == "t3_project_list")
        .map(|c| c.env.clone())
        .collect();
    assert_eq!(envs.into_iter().collect::<Vec<_>>(), ["L", "R"]);
}

#[test]
fn launch_passes_the_clients_request_id_and_refuses_too_many_files() {
    let mut h = setup();
    h.connect(1, Role::Main);
    h.req_json(1, "launch", json!({"env": "L", "project": "p1", "message": "go", "client_request_id": "nv-1"}));
    assert_eq!(h.take("t3_thread_launch").args["clientRequestId"], "nv-1");
    h.req_json(1, "launch", json!({"env": "L", "project": "p1", "message": "go"}));
    assert!(h.take("t3_thread_launch").args.get("clientRequestId").is_none());
    // with files the op gets it in its launch arguments
    let eff = h.req_json(1, "launch", json!({"env": "L", "project": "p1", "message": "go", "client_request_id": "nv-2", "files": [{"path": "/a.png"}]}));
    let (corr, op) = eff
        .iter()
        .find_map(|e| if let Effect::Ops { corr, op } = e { Some((*corr, op.clone())) } else { None })
        .unwrap();
    assert!(matches!(&op, Op::LaunchWithFiles { args, .. } if args["clientRequestId"] == "nv-2"));
    // the op's note says where the files went
    let out = json!({"threadId": "t7", "note": "started; 1 file(s) copied to box:/tmp/t3code-nvim"}).to_string();
    let eff = h.input(InputKind::OpsResult { corr, result: Ok(out), files: vec!["/a.png".into()] });
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({"key": "L:t7"}))]);
    assert!(events_to(&eff, 1)
        .iter()
        .any(|e| matches!(e, Event::Info(m) if m.msg == "started; 1 file(s) copied to box:/tmp/t3code-nvim")));
    // more than T3 takes: refused before anything is uploaded
    let nine: Vec<serde_json::Value> = (0..9).map(|i| json!({"path": format!("/f{i}")})).collect();
    for (m, p) in [
        ("launch", json!({"env": "L", "project": "p1", "message": "go", "files": nine})),
        ("send", json!({"key": "L:t1", "text": "go", "files": nine})),
    ] {
        let eff = h.req_json(1, m, p);
        assert!(!eff.iter().any(|e| matches!(e, Effect::Ops { .. } | Effect::CallT3 { .. })), "{m}");
        let e = replies_to(&eff, 1).remove(0).unwrap_err();
        assert!(e.message.contains("at most 8"), "{m}: {e:?}");
    }
}

#[test]
fn unsnooze_and_custom_are_namespaced() {
    let mut h = H::new();
    let mut r = row("t1", "completed", "r1", t0());
    r.insert("snoozedUntil".into(), "2026-11-30T00:00:00Z".into());
    h.t3.threads.insert("L".into(), vec![r]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "snooze.presets", json!({"key": "L:t1"}));
    let r = replies_to(&eff, 1).remove(0).unwrap();
    let ids: Vec<&str> = r["choices"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids.first(), Some(&"t3code-nvim:unsnooze"));
    assert_eq!(ids.last(), Some(&"t3code-nvim:custom"));
    h.req_json(1, "snooze", json!({"key": "L:t1", "preset_id": "t3code-nvim:unsnooze"}));
    assert_eq!(h.take("t3_thread_organize").args["action"], "unsnooze");
}

#[test]
fn remote_images_are_fetched_and_announced() {
    let mut h = H::new();
    h.t3.threads.insert("R".into(), vec![row("t1", "completed", "r1", t0())]);
    h.t3.items.insert(key("R", "t1"), vec![item("a", 0, "assistant_message", "see\n![shot](/remote/shot.png)")]);
    h.envs(vec![remote()]);
    h.serve();
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "thread.open", json!({"key": "R:t1"}));
    let mut eff2 = eff.clone();
    eff2.extend(h.serve());
    let local = format!("/cache/remote/{}", t3code_nvim_render::remote_cache_name("R", "/remote/shot.png"));
    assert!(appended(&events_to(&eff2, 1), &key("R", "t1")).contains(&format!("/remote/shot.png -> {local}")));
    let (corr, op) = h.ops.pop().unwrap();
    assert_eq!(op, Op::FetchImage { env: remote(), remote: "/remote/shot.png".into(), local: local.clone() });
    let eff = h.input(InputKind::OpsResult { corr, result: Ok(local.clone()), files: vec![] });
    assert!(events_to(&eff, 1).iter().any(|e| matches!(e, Event::Image(i) if i.path == local)));
}

#[test]
fn activation_focuses_main() {
    let mut h = H::new();
    h.connect(1, Role::Main);
    h.connect(2, Role::Aux);
    let eff = h.input(InputKind::Inbox(InboxEvent::Activated(key("L", "t1"))));
    assert!(matches!(&events_to(&eff, 1)[..], [Event::Focus(f)] if f.key == key("L", "t1")));
    assert!(events_to(&eff, 2).is_empty());
}

#[test]
fn subagents_are_never_tracked() {
    let mut h = H::new();
    let mut r = row("t1", "running", "r1", t0());
    r.insert("relationshipToParent".into(), "subagent".into());
    h.t3.threads.insert("L".into(), vec![r]);
    h.envs(vec![local()]);
    assert!(inbox(&h.serve()).is_empty());
}

#[test]
fn closed_pane_is_untracked_until_the_next_turn() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
    h.envs(vec![local()]);
    assert_eq!(inbox(&h.serve()), ["track L:t1", "signal L:t1 TurnStart"]);
    h.input(InputKind::Inbox(InboxEvent::PaneGone(key("L", "t1"))));
    set_status(&mut h, "t1", "failed", "r1", 5);
    h.advance(3);
    assert!(inbox(&h.serve()).is_empty());
    set_status(&mut h, "t1", "running", "r2", 10);
    h.advance(3);
    assert_eq!(inbox(&h.serve()), ["track L:t1", "signal L:t1 TurnStart"]);
}

#[test]
fn thread_more_reads_before_the_start() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.t3.items.insert(
        key("L", "t1"),
        (0..10).map(|i| item(&format!("i{i}"), i, "assistant_message", &format!("msg {i}"))).collect(),
    );
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    let mut eff = h.req_json(1, "thread.open", json!({"key": "L:t1", "history": 3}));
    eff.extend(h.serve());
    let lines = appended(&events_to(&eff, 1), &key("L", "t1"));
    assert!(lines.iter().any(|l| l == "msg 7") && !lines.iter().any(|l| l == "msg 6"), "{lines:?}");
    h.req_json(1, "thread.more", json!({"key": "L:t1", "before": 0}));
    let c = h.take("t3_thread_read");
    assert_eq!(c.lane, Lane::Interactive);
    let eff = h.reply(c.corr, h.t3.answer(&c).unwrap());
    let r = replies_to(&eff, 1).remove(0).unwrap();
    assert_eq!(r["first"], 0);
    let texts = more_texts(&r);
    assert_eq!(texts.first().map(String::as_str), Some("msg 0"), "oldest first: {texts:?}");
    assert!(texts.iter().any(|t| t == "msg 6") && !texts.iter().any(|t| t == "msg 7"), "{texts:?}");
    assert!(r["items"].as_array().unwrap().iter().all(|i| i["phase"] == "final"));
}

#[test]
fn shutdown_request_persists_and_stops() {
    let mut h = H::new();
    h.connect(1, Role::Cli);
    let eff = h.req_json(1, "shutdown", json!({"graceful": true}));
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
    assert!(eff.iter().any(|e| matches!(e, Effect::Persist(Persist::Baseline(_)))));
    assert_eq!(eff.last(), Some(&Effect::Shutdown { graceful: true }));
}

#[test]
fn login_reports_the_url() {
    let mut h = H::new();
    h.connect(1, Role::Main);
    h.req_json(1, "login", json!({}));
    let (corr, op) = h.ops.pop().unwrap();
    assert_eq!(op, Op::Login);
    let eff = h.input(InputKind::OpsNote { corr, msg: "open https://x/auth".into() });
    assert!(matches!(&events_to(&eff, 1)[..], [Event::Info(m)] if m.msg.contains("https://x/auth")));
    let eff = h.input(InputKind::OpsResult { corr, result: Ok("signed in".into()), files: vec![] });
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
}

#[test]
fn an_older_listing_does_not_undo_a_followers_newer_state() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
    h.envs(vec![local()]);
    assert_eq!(inbox(&h.serve()), ["track L:t1", "signal L:t1 TurnStart"]);
    h.connect(1, Role::Main);
    h.advance(2);
    let list = h.take("t3_thread_list"); // a slow listing, read before the turn ended
    set_status(&mut h, "t1", "completed", "r1", 10);
    let mut eff = h.req_json(1, "thread.open", json!({"key": "L:t1"}));
    while let Some(i) = h.pending.iter().position(|c| c.tool == "t3_thread_read") {
        let c = h.pending.remove(i);
        let r = h.t3.answer(&c).unwrap();
        eff.extend(h.reply(c.corr, r));
    }
    assert!(inbox(&eff).contains(&"signal L:t1 TurnEnd(true)".to_string()), "{:?}", inbox(&eff));
    let old = obj(json!({"threads": [row("t1", "running", "r1", t0())]}));
    let eff = h.reply(list.corr, Ok(old));
    assert!(inbox(&eff).is_empty(), "{:?}", inbox(&eff));
}

fn reads_of(h: &H, tid: &str) -> usize {
    h.log.iter().filter(|e| matches!(e, Effect::CallT3 { tool, args, .. } if tool == "t3_thread_read" && args["threadId"] == tid && args["limit"] != 25)).count()
}

#[test]
fn follower_and_list_recover_after_a_dropped_result() {
    let mut h = setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    h.connect(9, Role::Aux);
    h.req_json(9, "list.sub", json!({}));
    h.advance(3);
    // the daemon loses both answers
    let read = h.take("t3_thread_read");
    let list = h.take("t3_thread_list");
    h.serve();
    let before = reads_of(&h, "t1");
    h.advance(80); // past timeout + grace
    assert!(
        h.log.iter().any(|e| matches!(e, Effect::Send { client: 1, frame } if frame.method() == Some("error"))),
        "the chat hears about it"
    );
    // late answers are ignored
    let late = h.reply(read.corr, h.t3.answer(&read).unwrap());
    assert!(frames_to(&late, 1).is_empty());
    h.reply(list.corr, h.t3.answer(&list).unwrap());
    // and polling goes on
    h.t3.items.get_mut(&key("L", "t1")).unwrap().push(item("c", 2, "assistant_message", "back again"));
    set_status(&mut h, "t1", "completed", "r1", 200);
    h.advance(5);
    let eff = h.serve();
    assert!(reads_of(&h, "t1") > before);
    assert!(appended(&events_to(&eff, 1), &key("L", "t1")).iter().any(|l| l.contains("back again")));
    assert!(events_to(&eff, 9).iter().any(|e| matches!(e, Event::Threads(_))), "the list refreshed");
}

#[test]
fn ops_time_out_too() {
    let mut h = setup();
    h.connect(1, Role::Main);
    h.req_json(1, "send", json!({"key": "L:t1", "text": "x", "files": [{"path": "/tmp/a.png"}]}));
    let (corr, _) = h.ops.pop().unwrap();
    let eff = h.advance(400);
    let r = replies_to(&eff, 1);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].as_ref().unwrap_err().data.as_ref().unwrap()["kind"], "transport");
    // exactly one answer per request: the late result changes nothing
    let eff = h.input(InputKind::OpsResult { corr, result: Ok("sent".into()), files: vec![] });
    assert!(frames_to(&eff, 1).is_empty());
}

#[test]
fn sent_images_show_with_the_message_and_map_changes_rerender() {
    let mut h = setup();
    h.connect(1, Role::Main);
    let eff =
        h.req_json(1, "send", json!({"key": "L:t1", "text": "look", "files": [{"data_b64": "AA==", "name": "p.png"}]}));
    let corr = eff.iter().find_map(|e| if let Effect::Ops { corr, .. } = e { Some(*corr) } else { None }).unwrap();
    h.input(InputKind::OpsResult { corr, result: Ok("sent".into()), files: vec!["/spool/p.png".into()] });
    // the message comes back in the transcript: its image shows right away
    h.t3.items.get_mut(&key("L", "t1")).unwrap().push(item("u", 2, "user_message", "look"));
    let mut eff = h.req_json(1, "thread.open", json!({"key": "L:t1"}));
    eff.extend(h.serve());
    assert!(appended(&events_to(&eff, 1), &key("L", "t1")).contains(&"sent /spool/p.png".to_string()));

    // an older message resolved before the map knew its image is resolved again after a change
    let k = t3code_nvim_render::text_key("t1", "hello");
    h.input(InputKind::ImageMap { map: json!({"by_text": {k: ["/pics/h.png"]}, "by_remote": {}}) });
    h.connect(2, Role::Aux);
    let e2 = events_to(&open(&mut h, 2, None), 2);
    assert!(
        appended(&e2, &key("L", "t1")).contains(&"sent /pics/h.png".to_string()),
        "{:?}",
        appended(&e2, &key("L", "t1"))
    );
}

#[test]
fn settled_rows_left_out_by_an_active_listing_are_not_asked_about() {
    let mut h = H::new();
    let mut s = row("s1", "completed", "r1", t0());
    s.insert("settled".into(), true.into());
    let mut rows = vec![row("t1", "completed", "r1", t0()), s.clone()];
    for i in 0..10 {
        let mut r = s.clone();
        r.insert("threadId".into(), format!("s{}", i + 2).into());
        rows.push(r);
    }
    h.t3.threads.insert("L".into(), rows);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    h.req_json(1, "list.sub", json!({"all": true}));
    h.serve();
    h.req_json(1, "list.sub", json!({"all": false}));
    let before = h.log.iter().filter(|e| matches!(e, Effect::CallT3 { tool, .. } if tool == "t3_thread_read")).count();
    for _ in 0..3 {
        h.advance(3);
        h.serve();
    }
    let after = h.log.iter().filter(|e| matches!(e, Effect::CallT3 { tool, .. } if tool == "t3_thread_read")).count();
    assert_eq!(before, after, "no confirm reads for settled threads");
    assert!(!h.log.iter().any(|e| matches!(e, Effect::Lifecycle { .. })));
}

#[test]
fn a_panes_osc_claim_survives_an_overflow() {
    let mut h = H::with(|c| {
        osc_cfg(c);
        c.queue.frames = 3;
    });
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.connect_with(1, Role::Pane, Some(key("L", "t1")), None);
    assert_eq!(h.hub.osc_recipients(), vec![(key("L", "t1"), 1)]);
    // it falls behind and overflows
    h.req_json(1, "list.sub", json!({}));
    assert!(h.log.iter().any(|e| matches!(e, Effect::Send { client: 1, frame } if frame.method() == Some("reset"))));
    assert!(!h.log.iter().any(|e| matches!(e, Effect::Disconnect { .. })));
    assert_eq!(h.hub.osc_recipients(), vec![(key("L", "t1"), 1)], "still the recipient");
    h.input(InputKind::ClientDrained { client: 1, frames: 100, bytes: 1 << 30 });
    set_status(&mut h, "t1", "running", "r2", 10);
    h.advance(3);
    assert_eq!(osc_to(&h.serve(), 1), ["TurnStart"]);
}

#[test]
fn a_pane_rehello_after_restart_adopts_its_entry() {
    let k = key("L", "t1");
    let mut tr = Tracker::new();
    let ctx = Ctx { seen: false, snoozed: false, done_mode: DoneMode::NeedsYou, now: t0() };
    tr.observe(&k, Snapshot { state: State::Done, run_id: Some("r1".into()), title: None }, &ctx);
    let mut h = H::new();
    h.input(InputKind::Restore { baseline: tr.baseline(), journal: ActionJournal::new() });
    h.connect_with(1, Role::Pane, Some(k.clone()), Some(3));
    h.t3.threads.insert("L".into(), vec![row("t1", "failed", "r2", t0())]);
    h.envs(vec![local()]);
    let sig = inbox(&h.serve());
    assert_eq!(sig, ["signal L:t1 TurnEnd(false)"], "no second InboxTrack");
}

#[test]
fn a_failed_settle_is_taken_out_of_the_journal() {
    let mut h = setup();
    h.connect(1, Role::Main);
    h.req_json(1, "settle", json!({"key": "L:t1"}));
    let c = h.take("t3_thread_organize");
    let eff = h.reply(c.corr, Err(t3code_nvim_hub::ErrorInfo::new(ErrorKind::Transport, "down")));
    assert!(eff.iter().any(|e| matches!(e, Effect::Persist(Persist::Journal(j)) if j.entries.is_empty())), "{eff:?}");
    assert!(replies_to(&eff, 1)[0].is_err());
}

#[test]
fn an_organize_shows_in_the_list_at_once() {
    let mut h = setup();
    h.connect(1, Role::Main);
    h.req_json(1, "list.sub", json!({}));
    h.req_json(1, "snooze", json!({"key": "L:t1", "span": "2h"}));
    let c = h.take("t3_thread_organize");
    let eff = h.reply(c.corr, Ok(obj(json!({}))));
    let evs = events_to(&eff, 1);
    // snoozed and done: hidden from the list right away (the refetch confirms it later)
    assert!(
        evs.iter().any(|e| matches!(e, Event::Threads(Threads::Delta(d)) if d.remove == vec![key("L", "t1")])),
        "{evs:?}"
    );
}

#[test]
fn shutting_down_refuses_requests_and_starts_nothing() {
    let mut h = setup();
    h.connect(1, Role::Main);
    h.connect(2, Role::Cli);
    h.req_json(2, "shutdown", json!({}));
    let eff = h.req_json(1, "status", json!({}));
    let e = replies_to(&eff, 1).remove(0).unwrap_err();
    assert_eq!(e.data.unwrap()["kind"], "transport");
    h.serve();
    let n = h.log.iter().filter(|e| matches!(e, Effect::CallT3 { .. })).count();
    for _ in 0..5 {
        h.advance(3);
        h.serve();
    }
    assert_eq!(h.log.iter().filter(|e| matches!(e, Effect::CallT3 { .. })).count(), n);
}

#[test]
fn only_greeted_clients_keep_the_daemon_alive() {
    let mut h = H::new();
    h.input(InputKind::ClientConnected { client: 1 }); // never says hello
    assert!(h.advance(600).contains(&Effect::Shutdown { graceful: true }));
}

#[test]
fn a_version_mismatch_can_still_shut_down() {
    let mut h = H::new();
    h.input(InputKind::ClientConnected { client: 1 });
    let eff = h.req(
        1,
        t3code_nvim_proto::Request::Hello(t3code_nvim_proto::Hello {
            role: Role::Cli,
            version: "9.9.9".into(),
            protocol: t3code_nvim_proto::PROTOCOL_VERSION,
            pid: 1,
            zellij: None,
            key: None,
        }),
    );
    assert_eq!(replies_to(&eff, 1).remove(0).unwrap_err().data.unwrap()["kind"], "version");
    let eff = h.req_json(1, "list.sub", json!({}));
    assert_eq!(replies_to(&eff, 1).remove(0).unwrap_err().data.unwrap()["kind"], "version");
    let eff = h.req_json(1, "shutdown", json!({"graceful": true}));
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
    assert!(eff.contains(&Effect::Shutdown { graceful: true }));
}

#[test]
fn legacy_tails_are_read_once_per_update() {
    let mut h = H::new();
    let mut r = row("t1", "completed", "r1", t0());
    r.remove("pendingBackgroundTasks"); // an older server: no wait info in the row
    h.t3.threads.insert("L".into(), vec![r.clone()]);
    h.t3.items.insert(
        key("L", "t1"),
        vec![item("a", 0, "user_message", "x"), json!({"itemId": "e", "position": 1, "type": "error", "status": "completed", "text": "usage limit reached", "runId": "r1"})],
    );
    h.envs(vec![local()]);
    h.connect(1, Role::Main);
    h.req_json(1, "list.sub", json!({}));
    let eff = h.serve();
    let tails = |h: &H| {
        h.log
            .iter()
            .filter(
                |e| matches!(e, Effect::CallT3 { tool, args, .. } if tool == "t3_thread_read" && args["limit"] == 25),
            )
            .count()
    };
    assert_eq!(tails(&h), 1);
    let c = h.log.iter().find_map(|e| match e {
        Effect::CallT3 { args, .. } if args["limit"] == 25 => Some(args.clone()),
        _ => None,
    });
    assert_eq!(c.unwrap()["maxCharsPerItem"], 400);
    let limited = |evs: &[Event]| {
        evs.iter().any(|e| match e {
            Event::Threads(Threads::Full { full }) => full.iter().any(|r| r["state"] == "limited"),
            Event::Threads(Threads::Delta(d)) => d.upsert.iter().any(|r| r["state"] == "limited"),
            _ => false,
        })
    };
    assert!(limited(&events_to(&eff, 1)) || limited(&events_to(&h.log, 1)));
    // same updatedAt: cached
    for _ in 0..3 {
        h.advance(3);
        h.serve();
    }
    assert_eq!(tails(&h), 1);
    // a newer updatedAt: read again
    r.insert("updatedAt".into(), (t0() + chrono::Duration::seconds(60)).to_rfc3339().into());
    h.t3.threads.insert("L".into(), vec![r]);
    h.advance(3);
    h.serve();
    assert_eq!(tails(&h), 2);
}

#[test]
fn legacy_pages_split_around_a_bad_thread() {
    let mut h = H::new();
    h.t3.legacy.push("R".into());
    let mut rows: Vec<_> = (0..5).map(|i| row(&format!("t{i}"), "completed", "r1", t0())).collect();
    rows[3].insert("bad".into(), true.into());
    h.t3.threads.insert("R".into(), rows);
    h.envs(vec![remote()]);
    h.connect(1, Role::Main);
    h.req_json(1, "list.sub", json!({}));
    h.serve();
    let pages: Vec<(i64, i64)> = h
        .log
        .iter()
        .filter_map(|e| match e {
            Effect::CallT3 { tool, args, .. } if tool == "t3_thread_list" && args.get("projectId").is_some() => {
                Some((args["cursor"].as_i64().unwrap(), args["limit"].as_i64().unwrap()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(pages[0], (0, 30));
    assert!(pages.contains(&(3, 1)), "split down to the bad thread: {pages:?}");
    let full: Vec<String> = events_to(&h.log, 1)
        .into_iter()
        .filter_map(|e| if let Event::Threads(Threads::Delta(d)) = e { Some(d.upsert) } else { None })
        .flatten()
        .map(|r| r["threadId"].as_str().unwrap().to_string())
        .collect();
    let mut full = full;
    full.sort();
    assert_eq!(full, ["t0", "t1", "t2", "t4"]);
}

#[test]
fn reasoning_is_always_sent() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.t3.items.insert(
        key("L", "t1"),
        vec![
            json!({"itemId": "r", "position": 0, "type": "reasoning", "status": "completed", "text": "deep thoughts"}),
        ],
    );
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    let e1 = events_to(&open(&mut h, 1, None), 1);
    let it = e1.iter().find_map(|e| if let Event::Item(i) = e { Some(i.item.clone()) } else { None }).expect("an item");
    assert_eq!((it.id.as_str(), it.typ.as_str(), it.text.as_str()), ("r", "reasoning", "deep thoughts"));
    // showing it is the client's choice: there is no `verbose` call any more
    assert!(t3code_nvim_proto::Request::parse("verbose", Some(json!({"key": "L:t1"}))).is_err());
}

#[test]
fn thread_more_stays_under_a_frame() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    let big = "x".repeat(20_000);
    h.t3.items.insert(
        key("L", "t1"),
        (0..60).map(|i| item(&format!("i{i}"), i, "command_execution", &format!("{i} {big}"))).collect(),
    );
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    let mut eff = h.req_json(1, "thread.open", json!({"key": "L:t1", "history": 2}));
    eff.extend(h.serve());
    h.req_json(1, "thread.more", json!({"key": "L:t1", "before": 0}));
    let c = h.take("t3_thread_read");
    let eff = h.reply(c.corr, h.t3.answer(&c).unwrap());
    let r = replies_to(&eff, 1).remove(0).unwrap();
    let size = serde_json::to_string(&r).unwrap().len();
    assert!(size < t3code_nvim_proto::MAX_FRAME, "{size}");
    let texts = more_texts(&r);
    assert!(texts.len() < 50 && texts.last().unwrap().starts_with("57 "), "the newest kept: {}", texts.len());
    // the next page goes on from the oldest one sent
    let first = r["first"].as_u64().unwrap();
    assert!(first > 0 && texts[0].starts_with(&format!("{first} ")), "{first}");
}

#[test]
fn settled_once_then_unsettle_clears_it() {
    let mut h = setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    let settled = |h: &H| {
        h.log
            .iter()
            .filter(|e| matches!(e, Effect::Send { client: 1, frame } if frame.method() == Some("settled")))
            .count()
    };
    {
        let r = &mut h.t3.threads.get_mut("L").unwrap()[0];
        r.insert("settled".into(), true.into());
    }
    for _ in 0..3 {
        h.advance(4);
        h.serve();
    }
    assert_eq!(settled(&h), 1, "once, not every poll");
    h.t3.threads.get_mut("L").unwrap()[0].insert("settled".into(), false.into());
    for _ in 0..3 {
        h.advance(4);
        h.serve();
    }
    h.t3.threads.get_mut("L").unwrap()[0].insert("settled".into(), true.into());
    for _ in 0..3 {
        h.advance(4);
        h.serve();
    }
    assert_eq!(settled(&h), 2, "settled again after an unsettle");
}

#[test]
fn a_send_polls_fast_and_idle_chats_slowly() {
    let mut h = setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    let base = reads_of(&h, "t1");
    for _ in 0..9 {
        h.advance(1);
        h.serve();
    }
    assert_eq!(reads_of(&h, "t1") - base, 3, "a finished local chat: every 3 s");
    h.req_json(1, "send", json!({"key": "L:t1", "text": "go"}));
    h.serve();
    let base = reads_of(&h, "t1");
    for _ in 0..9 {
        h.advance(1);
        h.serve();
    }
    assert!(reads_of(&h, "t1") - base >= 8, "after a send: every second ({})", reads_of(&h, "t1") - base);
}

#[test]
fn poll_errors_are_reported_first_and_every_twentieth() {
    let mut h = setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    h.t3.read_fail = Some(t3code_nvim_hub::ErrorInfo::new(ErrorKind::Transport, "relay down"));
    let mut errors = 0;
    for _ in 0..40 {
        h.advance(3);
        let eff = h.serve();
        errors += events_to(&eff, 1).iter().filter(|e| matches!(e, Event::Error(m) if m.msg == "relay down")).count();
    }
    let polls = h
        .log
        .iter()
        .filter(|e| matches!(e, Effect::CallT3 { args, .. } if args["threadId"] == "t1" && args["limit"] == 100))
        .count();
    assert!(polls >= 40, "{polls}");
    assert_eq!(errors, 3, "1st, 20th, 40th");
}

#[test]
fn a_deleted_thread_tells_its_chat_once_and_stops_reading() {
    let mut h = setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    h.t3.threads.get_mut("L").unwrap().clear(); // deleted in T3
    let mut gone = vec![];
    for _ in 0..20 {
        h.advance(3);
        let eff = h.serve();
        gone.extend(events_to(&eff, 1).into_iter().filter(|e| matches!(e, Event::Error(_))));
    }
    assert_eq!(gone.len(), 1, "{gone:?}");
    assert!(
        matches!(&gone[0], Event::Error(m) if m.code == Some(ErrorKind::NotFound) && m.key == Some(key("L", "t1"))),
        "{gone:?}"
    );
    let base = reads_of(&h, "t1");
    for _ in 0..10 {
        h.advance(3);
        h.serve();
    }
    assert_eq!(reads_of(&h, "t1"), base, "not read again");
    // a second chat on it hears it from the backlog
    h.connect(2, Role::Main);
    let eff = open(&mut h, 2, None);
    assert!(events_to(&eff, 2).iter().any(|e| matches!(e, Event::Error(m) if m.code == Some(ErrorKind::NotFound))));
}

#[test]
fn one_not_found_read_is_not_gone() {
    let mut h = setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    let rows = h.t3.threads.get("L").unwrap().clone();
    h.t3.threads.get_mut("L").unwrap().clear();
    h.advance(3);
    let eff = h.serve();
    assert!(!events_to(&eff, 1).iter().any(|e| matches!(e, Event::Error(_))), "silent the first time");
    h.t3.threads.insert("L".into(), rows);
    let base = reads_of(&h, "t1");
    for _ in 0..4 {
        h.advance(3);
        let eff = h.serve();
        assert!(!events_to(&eff, 1).iter().any(|e| matches!(e, Event::Error(_))));
    }
    assert!(reads_of(&h, "t1") > base, "still followed");
}

#[test]
fn thread_more_on_an_older_server_goes_on_from_zero() {
    let mut h = H::new();
    h.t3.reject_minus_one = true;
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.t3.items.insert(
        key("L", "t1"),
        (0..6).map(|i| item(&format!("i{i}"), i, "assistant_message", &format!("msg {i}"))).collect(),
    );
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    let mut eff = h.req_json(1, "thread.open", json!({"key": "L:t1", "history": 2}));
    eff.extend(h.serve());
    h.req_json(1, "thread.more", json!({"key": "L:t1", "before": 0}));
    let eff = h.serve();
    let r = replies_to(&eff, 1).remove(0).unwrap();
    let texts = more_texts(&r);
    assert!(texts.iter().any(|t| t == "msg 1") && texts.iter().any(|t| t == "msg 3"), "{texts:?}");
    assert_eq!(r["first"], 0, "nothing older left to read");
    let minus: Vec<_> =
        h.log.iter().filter(|e| matches!(e, Effect::CallT3 { args, .. } if args["afterPosition"] == -1)).collect();
    assert!(minus.len() <= 1, "tried -1 at most once: {minus:?}");
}

// ── waiting for the environment list ──────────────────────────────────────

#[test]
fn requests_needing_the_environments_wait_for_them() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.connect(1, Role::Main);
    // a send with files before the list: parked, not sent down the SSH path
    let eff = h.req_json(1, "send", json!({"key": "L:t1", "text": "x", "files": [{"path": "/tmp/a.png"}]}));
    assert!(replies_to(&eff, 1).is_empty() && !eff.iter().any(|e| matches!(e, Effect::Ops { .. })), "{eff:?}");
    // requests that don't need it still answer at once
    assert_eq!(replies_to(&h.req_json(1, "status", json!({})), 1).len(), 1);
    let eff = h.envs(vec![local()]);
    let op = eff.iter().find_map(|e| {
        if let Effect::Ops { op: Op::SendWithFiles { env, .. }, .. } = e {
            Some(env.clone())
        } else {
            None
        }
    });
    assert_eq!(op.map(|e| e.local), Some(true), "run once the list is in, as this machine");
}

#[test]
fn parked_requests_give_up_after_five_seconds() {
    let mut h = H::new();
    h.connect(1, Role::Main);
    assert!(replies_to(&h.req_json(1, "thread.open", json!({"key": "L:t1"})), 1).is_empty());
    let sched = h.log.iter().rev().find_map(|e| if let Effect::ScheduleTick { at } = e { Some(*at) } else { None });
    assert!(sched.is_some_and(|t| t <= t0() + chrono::Duration::seconds(5)));
    let r = replies_to(&h.advance(5), 1);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].as_ref().unwrap_err().data.as_ref().unwrap()["kind"], json!("transport"));
    // later ones don't wait any more
    assert_eq!(replies_to(&h.req_json(1, "thread.open", json!({"key": "L:t1"})), 1).len(), 1);
}

#[test]
fn a_failed_environment_list_answers_parked_requests_and_tells_the_user() {
    let mut h = H::new();
    h.connect(1, Role::Main);
    h.connect(2, Role::Aux);
    h.req_json(1, "thread.open", json!({"key": "L:t1"}));
    let err = ErrorInfo::new(ErrorKind::NeedLogin, "not signed in: run `t3code-nvim login`");
    let eff = h.input(InputKind::EnvsFailed { error: err.clone() });
    let r = replies_to(&eff, 1);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].as_ref().unwrap_err().data.as_ref().unwrap()["kind"], json!("need_login"));
    assert!(events_to(&eff, 1).iter().any(|e| matches!(e, Event::Error(m) if m.code == Some(ErrorKind::NeedLogin))));
    assert!(events_to(&eff, 2).is_empty(), "aux clients aren't alerted");
    // the same failure again: no second alert; a new cli client hears it on hello
    assert!(events_to(&h.input(InputKind::EnvsFailed { error: err }), 1).is_empty());
    let eff = h.connect(3, Role::Cli);
    assert!(events_to(&eff, 3).iter().any(|e| matches!(e, Event::Error(m) if m.code == Some(ErrorKind::NeedLogin))));
    let st = replies_to(&h.req_json(3, "status", json!({})), 3);
    assert_eq!(st[0].as_ref().unwrap()["signed_in"], json!(false));
    // a list clears it
    h.envs(vec![local()]);
    let st = replies_to(&h.req_json(3, "status", json!({})), 3);
    assert_eq!(st[0].as_ref().unwrap()["signed_in"], json!(true));
}

#[test]
fn followers_take_their_machine_from_a_later_list() {
    let mut h = setup();
    h.connect(1, Role::Main);
    let eff = open(&mut h, 1, None);
    assert!(events_to(&eff, 1).iter().any(|e| matches!(e, Event::Meta(m) if m.machine == "here")));
    // the machine is relabelled
    h.envs(vec![Env { label: "renamed".into(), ..local() }]);
    h.t3.items.get_mut(&key("L", "t1")).unwrap().push(item("c", 2, "assistant_message", "more"));
    h.connect(2, Role::Aux);
    h.advance(5);
    let eff = h.serve();
    let evs: Vec<Event> = [events_to(&eff, 1), events_to(&h.log, 1)].concat();
    assert!(evs.iter().any(|e| matches!(e, Event::Meta(m) if m.machine == "renamed")), "{evs:?}");
}

fn busy_baseline() -> t3code_nvim_signals::Baseline {
    let k = key("L", "t1");
    let mut tr = Tracker::new();
    let ctx = Ctx { seen: false, snoozed: false, done_mode: DoneMode::NeedsYou, now: t0() };
    tr.observe(&k, Snapshot { state: State::Running, run_id: Some("r1".into()), title: None }, &ctx);
    tr.baseline()
}

#[test]
fn a_busy_threads_pane_rehello_within_the_grace_gets_what_waited() {
    let k = key("L", "t1");
    let mut h = H::with(osc_cfg);
    h.input(InputKind::Restore { baseline: busy_baseline(), journal: ActionJournal::new() });
    h.t3.threads.insert("L".into(), vec![row("t1", "failed", "r1", t0())]);
    h.envs(vec![local()]);
    assert!(inbox(&h.serve()).is_empty(), "nothing yet: its pane is awaited");
    assert_eq!(h.hub.osc_pending(&k), 1);
    h.advance(10);
    let eff = h.connect_with(1, Role::Pane, Some(k.clone()), None);
    assert_eq!(osc_to(&eff, 1), ["TurnEnd(false)"]);
    // the inbox hears it too (the re-adopted entry shows a failure)
    assert_eq!(inbox(&eff), ["signal L:t1 TurnEnd(false)"]);
    let mut eff = h.advance(15);
    eff.extend(h.serve());
    assert!(!inbox(&eff).iter().any(|s| s.starts_with("track")), "its pane came back: {:?}", inbox(&eff));
}

#[test]
fn a_busy_threads_pane_rehello_adopts_without_a_new_entry() {
    let k = key("L", "t1");
    let mut h = H::with(osc_cfg);
    h.input(InputKind::Restore { baseline: busy_baseline(), journal: ActionJournal::new() });
    h.connect_with(1, Role::Pane, Some(k.clone()), Some(3));
    h.t3.threads.insert("L".into(), vec![row("t1", "failed", "r1", t0())]);
    h.envs(vec![local()]);
    let eff = h.serve();
    assert_eq!(inbox(&eff), ["signal L:t1 TurnEnd(false)"], "no InboxTrack");
    assert_eq!(osc_to(&eff, 1), ["TurnEnd(false)"]);
}

#[test]
fn past_the_grace_nothing_worth_showing_is_forgotten() {
    let mut h = H::with(osc_cfg);
    h.input(InputKind::Restore { baseline: busy_baseline(), journal: ActionJournal::new() });
    // still the same turn: nothing raised while its pane is awaited
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    let mut eff = h.advance(25);
    eff.extend(h.serve());
    assert!(inbox(&eff).is_empty(), "{:?}", inbox(&eff));
    // what comes next makes a new entry (the reply-ready notification opens one)
    set_status(&mut h, "t1", "completed", "r1", 30);
    let mut eff = h.advance(3);
    eff.extend(h.serve());
    let sig = inbox(&eff);
    assert_eq!(sig.first().map(String::as_str), Some("track L:t1"), "{sig:?}");
}

#[test]
fn waiting_escapes_are_bounded() {
    let mut h = H::with(osc_cfg);
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r0", t0())]);
    h.envs(vec![local()]);
    h.serve();
    // many turns while no pane connects
    for i in 1..30 {
        set_status(&mut h, "t1", "running", &format!("r{i}"), i * 20);
        h.advance(3);
        h.serve();
        set_status(&mut h, "t1", "failed", &format!("r{i}"), i * 20 + 10);
        h.advance(3);
        h.serve();
    }
    assert_eq!(h.hub.osc_pending(&key("L", "t1")), t3code_nvim_hub::PENDING_CAP);
    let eff = h.connect_with(1, Role::Pane, Some(key("L", "t1")), None);
    let got = osc_to(&eff, 1);
    assert_eq!(got.len(), t3code_nvim_hub::PENDING_CAP);
    assert_eq!(got.last().map(String::as_str), Some("TurnEnd(false)"), "the latest kept");
}

#[test]
fn the_recipient_is_the_pane_in_the_inbox_session() {
    let k = key("L", "t1");
    let mut h = H::with(osc_cfg);
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    // a leftover pane from another session first, then this session's
    h.input(InputKind::ClientConnected { client: 1 });
    let hello = |pane: u32, sess: &str, key: Option<t3code_nvim_model::ThreadKey>, role: Role| {
        t3code_nvim_proto::Request::Hello(t3code_nvim_proto::Hello {
            role,
            version: harness::VERSION.into(),
            protocol: t3code_nvim_proto::PROTOCOL_VERSION,
            pid: 1,
            zellij: Some(t3code_nvim_proto::request::Zellij { session: sess.into(), pane_id: pane }),
            key,
        })
    };
    h.req(1, hello(4, "old", Some(k.clone()), Role::Pane));
    h.input(InputKind::ClientConnected { client: 2 });
    h.req(2, hello(5, "s", Some(k.clone()), Role::Pane));
    h.input(InputKind::ClientConnected { client: 3 });
    h.req(3, hello(1, "s", None, Role::Inbox));
    assert_eq!(h.hub.osc_recipients(), vec![(k.clone(), 2)]);
    set_status(&mut h, "t1", "running", "r2", 10);
    h.advance(3);
    let eff = h.serve();
    assert_eq!(osc_to(&eff, 2), ["TurnStart"]);
    assert!(osc_to(&eff, 1).is_empty());
}

#[test]
fn no_term_session_no_term_decision() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.t3.threads.get_mut("L").unwrap()[0].insert("archivedAt".into(), t0().to_rfc3339().into());
    h.advance(3);
    let eff = h.serve();
    assert!(!eff.iter().any(|e| matches!(e, Effect::Lifecycle { .. })), "the thread has no terminal session");
}

#[test]
fn term_open_runs_the_host_and_names_the_session() {
    let mut h = H::new();
    let mut r = row("t1", "completed", "r1", t0());
    r.insert("worktreePath".into(), "/w/t1".into());
    h.t3.threads.insert("L".into(), vec![r, row("t2", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    // T3's list has no worktreePath: after the listing, each thread is read for it in the background
    let reads = |h: &H, tid: &str| {
        h.log.iter().filter(|e| matches!(e, Effect::CallT3 { tool, args, lane: Lane::Poll, .. } if tool == "t3_thread_read" && args["threadId"] == tid)).count()
    };
    assert_eq!((reads(&h, "t1"), reads(&h, "t2")), (1, 1));
    h.advance(3);
    h.serve();
    assert_eq!((reads(&h, "t1"), reads(&h, "t2")), (1, 1), "known threads aren't read again");
    h.connect(1, Role::Main);
    // so a listed thread opens at once, in its worktree
    h.req_json(1, "term.open", json!({"key": "L:t1", "ssh_auth_sock": "/run/agent"}));
    assert!(!h.pending.iter().any(|c| c.tool == "t3_thread_read"));
    let (corr, op) = h.ops.pop().expect("an op");
    assert_eq!(
        op,
        Op::TermOpen {
            key: key("L", "t1"),
            env: local(),
            cwd: Some("/w/t1".into()),
            title: "title t1".into(),
            ssh_auth_sock: Some("/run/agent".into())
        }
    );
    let eff = h.input(InputKind::OpsResult {
        corr,
        result: Ok(json!({"session": "t3@here-abc", "created": true}).to_string()),
        files: vec![],
    });
    assert_eq!(
        replies_to(&eff, 1),
        vec![Ok(json!({"session": "t3@here-abc", "created": true, "attach": "zellij attach t3@here-abc"}))]
    );
    // no worktree: confirmed by a read, then the project root
    h.req_json(1, "term.open", json!({"key": "L:t2"}));
    assert!(h
        .pending
        .iter()
        .any(|c| c.tool == "t3_thread_read" && c.lane == Lane::Interactive && c.args["threadId"] == "t2"));
    h.serve();
    let (_, op) = h.ops.pop().unwrap();
    assert!(matches!(op, Op::TermOpen { cwd: Some(ref c), .. } if c == "/w"), "{op:?}");
    // a thread that changed since it was read (here: given a worktree) is read again in the background
    {
        let r = &mut h.t3.threads.get_mut("L").unwrap()[1];
        r.insert("worktreePath".into(), "/w/t2".into());
        r.insert("updatedAt".into(), (t0() + chrono::Duration::seconds(1)).to_rfc3339().into());
    }
    h.advance(3);
    h.serve();
    assert_eq!(reads(&h, "t2"), 2);
    h.req_json(1, "term.open", json!({"key": "L:t2"}));
    assert!(!h.pending.iter().any(|c| c.tool == "t3_thread_read"));
    let (_, op) = h.ops.pop().unwrap();
    assert!(matches!(op, Op::TermOpen { cwd: Some(ref c), .. } if c == "/w/t2"), "{op:?}");
    // a thread the list doesn't show is read first
    let mut s = row("t3", "completed", "r1", t0());
    s.insert("settled".into(), true.into());
    s.insert("worktreePath".into(), "/w/t3".into());
    h.t3.threads.get_mut("L").unwrap().push(s);
    h.req_json(1, "term.open", json!({"key": "L:t3"}));
    assert!(h.pending.iter().any(|c| c.tool == "t3_thread_read" && c.lane == Lane::Interactive));
    h.serve();
    let (_, op) = h.ops.pop().unwrap();
    assert!(matches!(op, Op::TermOpen { cwd: Some(ref c), .. } if c == "/w/t3"), "{op:?}");
    // unknown threads and machines are errors
    let eff = h.req_json(1, "term.open", json!({"key": "X:t1"}));
    assert!(
        matches!(&replies_to(&eff, 1)[..], [Err(e)] if e.message.contains("no machine")),
        "{:?}",
        replies_to(&eff, 1)
    );
    h.req_json(1, "term.open", json!({"key": "L:nope"}));
    let eff = h.serve();
    assert!(matches!(&replies_to(&eff, 1)[..], [Err(_)]), "{:?}", replies_to(&eff, 1));
    // a failed open is the client's error
    h.req_json(1, "term.open", json!({"key": "L:t1"}));
    let (corr, _) = h.ops.pop().unwrap();
    let eff = h.input(InputKind::OpsResult {
        corr,
        result: Err(ErrorInfo::new(ErrorKind::Transport, "zellij is not installed")),
        files: vec![],
    });
    assert!(matches!(&replies_to(&eff, 1)[..], [Err(e)] if e.message.contains("zellij")));
}

#[test]
fn worktrees_are_read_in_the_background_a_few_at_a_time() {
    let mut h = H::new();
    let rows: Vec<_> =
        (0..6).map(|i| row(&format!("t{i}"), "completed", "r1", t0() - chrono::Duration::seconds(i))).collect();
    h.t3.threads.insert("L".into(), rows);
    h.envs(vec![local()]);
    h.serve_except("t3_thread_read");
    let out: Vec<_> = h.pending.iter().filter(|c| c.tool == "t3_thread_read").cloned().collect();
    assert_eq!(out.len(), 4, "{out:?}");
    assert!(out.iter().all(|c| c.lane == Lane::Poll));
    assert_eq!(
        out.iter().map(|c| c.args["threadId"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>(),
        ["t0", "t1", "t2", "t3"],
        "newest first"
    );
    // a failed read isn't tried again until the thread changes
    let c = h.take("t3_thread_read");
    h.reply(c.corr, Err(ErrorInfo::new(ErrorKind::Transport, "timeout")));
    h.serve();
    let reads = |h: &H, tid: &str| {
        h.log.iter().filter(|e| matches!(e, Effect::CallT3 { tool, args, .. } if tool == "t3_thread_read" && args["threadId"] == tid)).count()
    };
    assert_eq!((0..6).map(|i| reads(&h, &format!("t{i}"))).collect::<Vec<_>>(), [1; 6]);
    h.advance(3);
    h.serve();
    assert_eq!(reads(&h, "t0"), 1);
    h.t3.threads.get_mut("L").unwrap()[0]
        .insert("updatedAt".into(), (t0() + chrono::Duration::seconds(5)).to_rfc3339().into());
    h.advance(3);
    h.serve();
    assert_eq!(reads(&h, "t0"), 2);
}

#[test]
fn an_opened_session_is_killed_by_our_settle() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    h.req_json(1, "term.open", json!({"key": "L:t1"}));
    h.serve();
    let (corr, _) = h.ops.pop().unwrap();
    h.input(InputKind::OpsResult { corr, result: Ok(json!({"session": "t3@here-abc"}).to_string()), files: vec![] });
    h.req_json(1, "settle", json!({"key": "L:t1"}));
    let call = h.take("t3_thread_organize");
    {
        let r = &mut h.t3.threads.get_mut("L").unwrap()[0];
        r.insert("settled".into(), true.into());
        r.insert("settledAt".into(), h.now.to_rfc3339().into());
    }
    let mut eff = h.reply(call.corr, Ok(obj(json!({}))));
    eff.extend(h.serve());
    let life: Vec<_> = eff
        .iter()
        .filter_map(|e| if let Effect::Lifecycle { actions, .. } = e { Some(actions.clone()) } else { None })
        .collect();
    assert_eq!(life, vec![vec![Action { resource: Resource::TermSession, verb: Verb::Kill }]]);
}

#[test]
fn retitle_asks_t3_to_regenerate_the_title_and_refetches() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    h.req_json(1, "retitle", json!({"key": "L:t1"}));
    let c = h.take("t3_thread_update");
    assert_eq!(c.args, json!({"action": "regenerate_title", "environmentId": "L", "threadId": "t1"}));
    let eff = h.reply(c.corr, Ok(obj(json!({}))));
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
    assert!(h.pending.iter().any(|c| c.tool == "t3_thread_list"), "the list is fetched again");
}

#[test]
fn complete_lists_on_the_threads_machine_in_its_worktree() {
    let mut h = H::new();
    let mut r = row("t1", "completed", "r1", t0());
    r.insert("worktreePath".into(), "/w/t1".into());
    r.insert("providerInstanceId".into(), "claudeAgent".into());
    h.t3.threads.insert("L".into(), vec![r]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    h.req_json(1, "complete", json!({"key": "L:t1", "what": "files"}));
    h.serve();
    let (corr, op) = h.ops.pop().expect("an op");
    assert_eq!(
        op,
        Op::Complete {
            env: local(),
            cwd: Some("/w/t1".into()),
            provider: Some("claudeAgent".into()),
            what: t3code_nvim_proto::request::CompleteWhat::Files
        }
    );
    let out = json!({"cwd": "/w/t1", "items": [{"word": "src/", "kind": "dir"}], "truncated": false});
    let eff = h.input(InputKind::OpsResult { corr, result: Ok(out.to_string()), files: vec![] });
    assert_eq!(replies_to(&eff, 1), vec![Ok(out)]);
    // a failed listing is the client's error
    h.req_json(1, "complete", json!({"key": "L:t1", "what": "commands"}));
    h.serve();
    let (corr, _) = h.ops.pop().unwrap();
    let eff = h.input(InputKind::OpsResult {
        corr,
        result: Err(ErrorInfo::new(ErrorKind::Transport, "ssh: no route")),
        files: vec![],
    });
    assert!(matches!(&replies_to(&eff, 1)[..], [Err(e)] if e.message.contains("no route")));
    let eff = h.req_json(1, "complete", json!({"key": "X:t1", "what": "files"}));
    assert!(matches!(&replies_to(&eff, 1)[..], [Err(e)] if e.message.contains("no machine")));
}

/// Chat reads by followers (not tail or count probes).
fn follow_reads(h: &H, k: &str) -> usize {
    h.log
        .iter()
        .filter(|e| {
            matches!(e, Effect::CallT3 { tool, args, .. }
            if tool == "t3_thread_read" && args["maxCharsPerItem"] == 20000 && args["threadId"] == k)
        })
        .count()
}

#[test]
fn active_threads_are_followed_in_the_background() {
    let mut h = H::with(|c| c.background_follow = true);
    let mut settled = row("t2", "completed", "r1", t0());
    settled.insert("settled".into(), true.into());
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0()), settled]);
    h.t3.items.insert(key("L", "t1"), vec![item("a", 0, "user_message", "hello")]);
    h.envs(vec![local()]);
    h.serve();
    // the active thread is read (a probe, then its page) on the poll lane; the settled one
    // waits for an open
    assert_eq!(h.hub.followed(), vec![key("L", "t1")]);
    let first = follow_reads(&h, "t1");
    assert!(first > 0);
    assert_eq!(follow_reads(&h, "t2"), 0);
    assert!(h
        .log
        .iter()
        .any(|e| matches!(e, Effect::CallT3 { lane: Lane::Poll, args, .. } if args["maxCharsPerItem"] == 20000)));

    // nobody watches and the row is unchanged: no more reads, however many list polls
    for _ in 0..10 {
        h.advance(3);
        h.serve();
    }
    assert_eq!(follow_reads(&h, "t1"), first);

    // the list sees it change: one read picks the new item up
    h.t3.items.get_mut(&key("L", "t1")).unwrap().push(item("b", 1, "assistant_message", "fresh news"));
    h.t3.threads.get_mut("L").unwrap()[0] = row("t1", "completed", "r1", t0() + chrono::Duration::seconds(60));
    h.advance(3);
    h.serve();
    assert_eq!(follow_reads(&h, "t1"), first + 1);

    // opening it shows the whole chat straight from the backlog
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "thread.open", json!({"key": "L:t1"}));
    let lines = appended(&events_to(&eff, 1), &key("L", "t1"));
    assert!(lines.iter().any(|l| l.contains("hello")) && lines.iter().any(|l| l.contains("fresh news")), "{lines:?}");

    // closed again, it stays while the thread is active
    h.req_json(1, "thread.close", json!({"key": "L:t1"}));
    h.advance(60);
    h.serve();
    assert_eq!(h.hub.followed(), vec![key("L", "t1")]);

    // settled: it lingers out like any follower
    h.t3.threads.get_mut("L").unwrap()[0].insert("settled".into(), true.into());
    h.advance(3);
    h.serve();
    assert_eq!(h.hub.followed(), vec![key("L", "t1")]);
    h.advance(31);
    assert!(h.hub.followed().is_empty());
}

#[test]
fn a_background_follower_of_a_settled_open_chat_stays_while_it_is_open() {
    let mut h = H::with(|c| c.background_follow = true);
    h.t3.threads.insert("L".into(), vec![row("t1", "completed", "r1", t0())]);
    h.t3.items.insert(key("L", "t1"), vec![item("a", 0, "user_message", "hello")]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    h.req_json(1, "thread.open", json!({"key": "L:t1"}));
    h.serve();
    h.t3.threads.get_mut("L").unwrap()[0].insert("settled".into(), true.into());
    h.advance(3);
    h.serve();
    h.advance(60);
    h.serve();
    // still open: still followed (and polled like an open chat)
    assert_eq!(h.hub.followed(), vec![key("L", "t1")]);
    let before = follow_reads(&h, "t1");
    h.advance(5);
    h.serve();
    assert!(follow_reads(&h, "t1") > before);
    h.req_json(1, "thread.close", json!({"key": "L:t1"}));
    h.advance(31);
    assert!(h.hub.followed().is_empty());
}

/// `t1` with an open secret card (and a subagent's, whose items carry their own thread).
fn secret_setup() -> H {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
    let card = |id: &str, pos: i64, src: &str| {
        json!({"itemId": id, "position": pos, "type": "secret_request", "status": "waiting",
               "title": "GitHub token", "text": "Asked the user for GitHub token: pending.", "sourceThreadId": src})
    };
    h.t3.items.insert(
        key("L", "t1"),
        vec![item("a", 0, "user_message", "deploy it"), card("s1", 1, "t1"), card("s2", 2, "sub-9")],
    );
    h.envs(vec![local()]);
    h.serve();
    h
}

fn the_op(eff: &[Effect]) -> (t3code_nvim_hub::Corr, Op) {
    eff.iter()
        .find_map(|e| if let Effect::Ops { corr, op } = e { Some((*corr, op.clone())) } else { None })
        .expect("an op")
}

fn questions(h: &mut H) -> t3code_nvim_proto::event::Questions {
    let mut eff = h.req_json(1, "questions", json!({"key": "L:t1"}));
    eff.extend(h.serve());
    events_to(&eff, 1)
        .into_iter()
        .find_map(|e| if let Event::Questions(q) = e { Some(q) } else { None })
        .expect("questions")
}

#[test]
fn questions_list_the_open_secret_cards() {
    let mut h = secret_setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    let q = questions(&mut h);
    let got: Vec<_> =
        q.secrets.iter().map(|s| (s.item_id.as_str(), s.thread_id.as_str(), s.label.as_deref())).collect();
    assert_eq!(got, [("s1", "t1", Some("GitHub token")), ("s2", "sub-9", Some("GitHub token"))]);
    // answered elsewhere: once the transcript shows it final, it isn't listed
    h.t3.items.get_mut(&key("L", "t1")).unwrap()[1]["status"] = "completed".into();
    h.advance(5);
    h.serve();
    assert_eq!(questions(&mut h).secrets.iter().map(|s| s.item_id.as_str()).collect::<Vec<_>>(), ["s2"]);
}

#[test]
fn secret_cards_are_read_and_answered_through_ops() {
    let mut h = secret_setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);

    let eff = h.req_json(1, "secret.card", json!({"key": "L:t1", "item_id": "s1", "thread_id": "t1"}));
    let (corr, op) = the_op(&eff);
    assert_eq!(op, Op::SecretCard { env: local(), thread_id: "t1".into(), item_id: "s1".into() });
    let card =
        json!({"item_id": "s1", "thread_id": "t1", "label": "GitHub token", "reason": "to push", "status": "pending"});
    let eff = h.input(InputKind::OpsResult { corr, result: Ok(card.to_string()), files: vec![] });
    assert_eq!(replies_to(&eff, 1), vec![Ok(card)]);

    let eff = h.req_json(
        1,
        "secret.answer",
        json!({"key": "L:t1", "item_id": "s1", "thread_id": "t1", "answer": {"type": "save", "secret": "hunter2"}}),
    );
    let (corr, op) = the_op(&eff);
    match &op {
        Op::SecretAnswer { env, thread_id, item_id, answer } => {
            assert_eq!((env.id.as_str(), thread_id.as_str(), item_id.as_str()), ("L", "t1", "s1"));
            assert!(
                matches!(answer, t3code_nvim_proto::secret::SecretAnswer::Save { secret: Some(s), .. } if s.expose() == "hunter2")
            );
        }
        o => panic!("{o:?}"),
    }
    // the effect can be logged: the value never prints
    assert!(!format!("{eff:?}").contains("hunter2"));
    let eff = h.input(InputKind::OpsResult { corr, result: Ok(String::new()), files: vec![] });
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
    assert!(events_to(&eff, 1).iter().any(|e| matches!(e, Event::Info(m) if m.msg == "secret saved")));
    assert_eq!(questions(&mut h).secrets.iter().map(|s| s.item_id.as_str()).collect::<Vec<_>>(), ["s2"]);
}

#[test]
fn secret_answers_are_checked_and_failures_keep_their_kind() {
    let mut h = secret_setup();
    h.connect(1, Role::Main);
    open(&mut h, 1, None);
    // a blank value never becomes an op
    let eff = h.req_json(
        1,
        "secret.answer",
        json!({"key": "L:t1", "item_id": "s1", "thread_id": "t1", "answer": {"type": "save", "secret": "  "}}),
    );
    assert!(!eff.iter().any(|e| matches!(e, Effect::Ops { .. })));
    assert_eq!(replies_to(&eff, 1)[0].as_ref().unwrap_err().data.as_ref().unwrap()["kind"], "bad_request");
    // no session yet: the client is told to make one
    let eff = h.req_json(
        1,
        "secret.answer",
        json!({"key": "L:t1", "item_id": "s1", "thread_id": "t1", "answer": {"type": "decline"}}),
    );
    let (corr, _) = the_op(&eff);
    let e = t3code_nvim_hub::ErrorInfo::new(ErrorKind::NeedSecretsLogin, "no session");
    let eff = h.input(InputKind::OpsResult { corr, result: Err(e), files: vec![] });
    assert_eq!(replies_to(&eff, 1)[0].as_ref().unwrap_err().data.as_ref().unwrap()["kind"], "need_secrets_login");
    // still open: it wasn't answered
    assert_eq!(questions(&mut h).secrets.len(), 2);
}

#[test]
fn linked_machines_secret_cards_go_to_that_machine() {
    let mut h = H::new();
    h.t3.threads.insert("R".into(), vec![row("t1", "running", "r1", t0())]);
    h.envs(vec![local(), remote()]);
    h.serve();
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "secret.card", json!({"key": "R:t1", "item_id": "s1", "thread_id": "t1"}));
    assert_eq!(the_op(&eff).1, Op::SecretCard { env: remote(), thread_id: "t1".into(), item_id: "s1".into() });
    let eff = h.req_json(
        1,
        "secret.answer",
        json!({"key": "R:t1", "item_id": "s1", "thread_id": "t1", "answer": {"type": "decline"}}),
    );
    assert!(matches!(the_op(&eff).1, Op::SecretAnswer { env, .. } if env == remote()));
    // its session is made there
    let eff = h.req_json(1, "login", json!({"secrets": true, "env": "R"}));
    assert_eq!(the_op(&eff).1, Op::LoginSecrets { env: Some(remote()) });
}

#[test]
fn login_secrets_is_its_own_op() {
    let mut h = setup();
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "login", json!({"secrets": true}));
    let (corr, op) = the_op(&eff);
    assert_eq!(op, Op::LoginSecrets { env: None });
    let eff = h.input(InputKind::OpsResult { corr, result: Ok("created".into()), files: vec![] });
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
    // this machine's id is this machine
    let eff = h.req_json(1, "login", json!({"secrets": true, "env": "L"}));
    assert_eq!(the_op(&eff).1, Op::LoginSecrets { env: None });
    let eff = h.req_json(1, "login", json!({}));
    assert_eq!(the_op(&eff).1, Op::Login);
}

// ── questions read ahead ──────────────────────────────────────────────────────

/// t1 asks a question; T3 has its request.
fn asking_setup() -> H {
    let mut h = H::with(|c| c.background_follow = true);
    h.t3.threads.insert("L".into(), vec![row("t1", "running", "r1", t0())]);
    let mut q = item("q1", 1, "user_input_request", "Which branch?");
    q["status"] = "waiting".into();
    h.t3.items.insert(key("L", "t1"), vec![item("a", 0, "user_message", "go"), q]);
    h.t3.requests.insert(key("L", "t1"), vec![("r-1".into(), json!([{"id": "branch", "question": "Which branch?"}]))]);
    h
}

fn pending_calls(eff: &[Effect]) -> usize {
    eff.iter().filter(|e| matches!(e, Effect::CallT3 { tool, .. } if tool == "t3_pending_request")).count()
}

fn the_questions(eff: &[Effect]) -> Vec<String> {
    events_to(eff, 1)
        .into_iter()
        .find_map(|e| {
            if let Event::Questions(q) = e {
                Some(q.requests.into_iter().map(|r| r.request_id).collect())
            } else {
                None
            }
        })
        .expect("a questions event")
}

#[test]
fn questions_are_read_ahead_and_answered_at_once() {
    let mut h = asking_setup();
    h.envs(vec![local()]);
    let eff = h.serve();
    // the background follower saw the open question and read its request
    assert_eq!(pending_calls(&eff), 2);
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "questions", json!({"key": "L:t1"}));
    assert_eq!(pending_calls(&eff), 0, "answered from what was read ahead");
    assert_eq!(the_questions(&eff), ["r-1"]);
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
}

#[test]
fn questions_wait_for_the_read_under_way() {
    let mut h = asking_setup();
    h.envs(vec![local()]);
    h.serve_except("t3_pending_request");
    let list = h.take("t3_pending_request");
    assert_eq!(list.lane, Lane::Poll);
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "questions", json!({"key": "L:t1"}));
    assert_eq!(pending_calls(&eff), 0);
    assert!(replies_to(&eff, 1).is_empty(), "waits for the read");
    let result = h.t3.answer(&list).unwrap();
    h.reply(list.corr, result);
    // the rest goes on the interactive lane: someone is waiting
    let read = h.take("t3_pending_request");
    assert_eq!(read.lane, Lane::Interactive);
    let result = h.t3.answer(&read).unwrap();
    let eff = h.reply(read.corr, result);
    assert_eq!(the_questions(&eff), ["r-1"]);
    assert_eq!(replies_to(&eff, 1), vec![Ok(json!({}))]);
}

#[test]
fn a_failed_read_ahead_falls_back_to_reading_for_the_request() {
    let mut h = asking_setup();
    h.envs(vec![local()]);
    h.serve_except("t3_pending_request");
    let list = h.take("t3_pending_request");
    h.connect(1, Role::Main);
    h.req_json(1, "questions", json!({"key": "L:t1"}));
    let eff = h.reply(list.corr, Err(ErrorInfo::new(ErrorKind::Transport, "relay down")));
    assert_eq!(pending_calls(&eff), 1, "its own read");
    let eff = h.serve();
    assert_eq!(the_questions(&eff), ["r-1"]);
}

#[test]
fn answered_questions_leave_the_read_ahead() {
    let mut h = asking_setup();
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "answer", json!({"key": "L:t1", "request_id": "r-1", "answers": {"branch": "main"}}));
    assert_eq!(pending_calls(&eff), 1);
    h.serve();
    // nothing left read ahead: the request reads for itself
    h.t3.requests.clear();
    let eff = h.req_json(1, "questions", json!({"key": "L:t1"}));
    assert_eq!(pending_calls(&eff), 1);
    let eff = h.serve();
    assert!(the_questions(&eff).is_empty());
}

#[test]
fn a_failed_answer_forgets_the_read_ahead() {
    let mut h = asking_setup();
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    h.req_json(1, "answer", json!({"key": "L:t1", "request_id": "r-1", "answers": {"branch": "main"}}));
    let c = h.take("t3_pending_request");
    h.reply(c.corr, Err(ErrorInfo::new(ErrorKind::T3, "nope")));
    let eff = h.req_json(1, "questions", json!({"key": "L:t1"}));
    assert_eq!(pending_calls(&eff), 1, "read again");
    let eff = h.serve();
    assert_eq!(the_questions(&eff), ["r-1"]);
}

#[test]
fn a_question_answered_elsewhere_is_read_again() {
    let mut h = asking_setup();
    h.envs(vec![local()]);
    h.serve();
    // a second question arrives; the list sees the thread change
    let mut q = item("q2", 2, "user_input_request", "Ship it?");
    q["status"] = "waiting".into();
    h.t3.items.get_mut(&key("L", "t1")).unwrap().push(q);
    h.t3.requests.get_mut(&key("L", "t1")).unwrap().push(("r-2".into(), json!([{"id": "ship"}])));
    h.t3.threads.get_mut("L").unwrap()[0] = row("t1", "running", "r1", t0() + chrono::Duration::seconds(30));
    h.advance(10);
    let eff = h.serve();
    assert_eq!(pending_calls(&eff), 3, "list and both reads");
    h.connect(1, Role::Main);
    let eff = h.req_json(1, "questions", json!({"key": "L:t1"}));
    assert_eq!(the_questions(&eff), ["r-1", "r-2"]);
}

/// A child row: a subagent of `parent` on the same machine.
fn subagent(tid: &str, parent: &str, status: &str, secs: i64) -> t3code_nvim_model::Obj {
    let mut r = row(tid, status, "c1", t0() + chrono::Duration::seconds(secs));
    r.insert("relationshipToParent".into(), "subagent".into());
    r.insert("parentThreadId".into(), parent.into());
    r
}

fn set_row(h: &mut H, env: &str, r: t3code_nvim_model::Obj) {
    let rows = h.t3.threads.entry(env.into()).or_default();
    match rows.iter_mut().find(|x| x["threadId"] == r["threadId"]) {
        Some(x) => *x = r,
        None => rows.push(r),
    }
}

/// The listed rows' states by thread, from a `list.sub`.
fn listed(h: &mut H, client: u64) -> Vec<(String, String)> {
    let evs = events_to(&h.req_json(client, "list.sub", json!({})), client);
    evs.iter()
        .flat_map(|e| match e {
            Event::Threads(Threads::Full { full }) => full.clone(),
            _ => vec![],
        })
        .map(|r| (r["threadId"].as_str().unwrap_or("").to_string(), r["state"].as_str().unwrap_or("").to_string()))
        .collect()
}

/// A parent whose turn ended while its subagent works lists as waiting, raises no "reply ready"
/// until the child is done, and the child stays hidden.
#[test]
fn a_parent_waits_for_its_busy_children() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("p", "running", "r1", t0()), subagent("c", "p", "running", 0)]);
    h.envs(vec![local()]);
    assert_eq!(inbox(&h.serve()), ["track L:p", "signal L:p TurnStart"]);
    h.connect(1, Role::Main);
    assert_eq!(listed(&mut h, 1), [("p".to_string(), "running".to_string())]);

    set_row(&mut h, "L", row("p", "completed", "r1", t0() + chrono::Duration::seconds(10)));
    h.advance(3);
    assert!(inbox(&h.serve()).is_empty(), "the parent still works through its child");
    assert_eq!(listed(&mut h, 1), [("p".to_string(), "waiting".to_string())]);

    set_row(&mut h, "L", subagent("c", "p", "completed", 20));
    h.advance(3);
    assert_eq!(inbox(&h.serve()), ["signal L:p TurnEnd(true)", "signal L:p NeedsYou(reply ready)"]);
    assert_eq!(listed(&mut h, 1), [("p".to_string(), "done".to_string())]);
}

/// A failed parent stays failed, whatever its children do.
#[test]
fn a_failed_parent_is_not_rolled_up() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("p", "failed", "r1", t0()), subagent("c", "p", "running", 0)]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    assert_eq!(listed(&mut h, 1), [("p".to_string(), "failed".to_string())]);
}

/// A `delegate_task` child on another machine names its parent in `delegatedFrom`.
#[test]
fn a_delegated_child_on_another_machine_holds_its_parent() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("p", "completed", "r1", t0())]);
    let mut c = row("c", "running", "c1", t0());
    c.insert("delegatedFrom".into(), json!({"environmentId": "L", "threadId": "p", "title": "title p"}));
    h.t3.threads.insert("R".into(), vec![c.clone()]);
    h.envs(vec![local(), remote()]);
    h.serve();
    h.connect(1, Role::Main);
    let rows = listed(&mut h, 1);
    assert!(rows.contains(&("p".to_string(), "waiting".to_string())), "{rows:?}");

    c.insert("status".into(), "completed".into());
    c.insert("updatedAt".into(), (t0() + chrono::Duration::seconds(30)).to_rfc3339().into());
    set_row(&mut h, "R", c);
    h.advance(120);
    h.serve();
    let rows = listed(&mut h, 1);
    assert!(rows.contains(&("p".to_string(), "done".to_string())), "{rows:?}");
}

/// The open chat of a finished parent shows it working while a child starts, and done again
/// when the child ends.
#[test]
fn an_open_parent_shows_its_children_working() {
    let mut h = H::new();
    h.t3.threads.insert("L".into(), vec![row("p", "completed", "r1", t0())]);
    h.t3.items.insert(key("L", "p"), vec![item("a", 0, "assistant_message", "started a child")]);
    h.envs(vec![local()]);
    h.serve();
    h.connect(1, Role::Main);
    let states = |evs: &[Event]| -> Vec<State> {
        evs.iter().filter_map(|e| if let Event::State(s) = e { Some(s.state) } else { None }).collect()
    };
    let mut eff = h.req_json(1, "thread.open", json!({"key": "L:p"}));
    eff.extend(h.serve());
    assert_eq!(states(&events_to(&eff, 1)), [State::Done]);

    set_row(&mut h, "L", subagent("c", "p", "running", 5));
    h.advance(3);
    assert_eq!(states(&events_to(&h.serve(), 1)), [State::Waiting]);

    set_row(&mut h, "L", subagent("c", "p", "completed", 10));
    h.advance(3);
    assert_eq!(states(&events_to(&h.serve(), 1)), [State::Done]);
}

#[test]
fn term_open_confirms_no_worktree_with_a_read() {
    // the background read says "no worktree", but the thread has one by the time `t` is pressed
    let mut h = H::new();
    h.t3.threads.insert("R".into(), vec![row("t1", "completed", "r1", t0())]);
    h.envs(vec![local(), remote()]);
    h.serve();
    h.t3.threads.get_mut("R").unwrap()[0].insert("worktreePath".into(), "/far/wt/t1".into());
    h.connect(1, Role::Main);
    h.req_json(1, "term.open", json!({"key": "R:t1"}));
    assert!(
        h.pending.iter().any(|c| c.tool == "t3_thread_read" && c.lane == Lane::Interactive),
        "a cached null is not trusted"
    );
    h.serve();
    let (_, op) = h.ops.pop().expect("an op");
    assert!(matches!(op, Op::TermOpen { cwd: Some(ref c), .. } if c == "/far/wt/t1"), "{op:?}");
    // a known worktree is used without asking again
    h.req_json(1, "term.open", json!({"key": "R:t1"}));
    assert!(!h.pending.iter().any(|c| c.tool == "t3_thread_read" && c.lane == Lane::Interactive));
    let (_, op) = h.ops.pop().expect("an op");
    assert!(matches!(op, Op::TermOpen { cwd: Some(ref c), .. } if c == "/far/wt/t1"), "{op:?}");
}
