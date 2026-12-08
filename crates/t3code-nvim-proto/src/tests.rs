use crate::codec::*;
use crate::error::*;
use crate::event::*;
use crate::frame::*;
use crate::request::*;
use crate::session::*;
use crate::PROTOCOL_VERSION;
use proptest::prelude::*;
use serde_json::{json, Map, Value};
use t3code_nvim_model::{State, ThreadKey};

fn key(s: &str) -> ThreadKey {
    s.parse().unwrap()
}

fn hello(version: &str) -> Request {
    Request::Hello(Hello {
        role: Role::Main,
        version: version.into(),
        protocol: PROTOCOL_VERSION,
        pid: 42,
        zellij: Some(Zellij { session: "t3".into(), pane_id: 3 }),
        key: None,
    })
}

fn line(v: Value) -> Vec<u8> {
    let mut b = serde_json::to_vec(&v).unwrap();
    b.push(b'\n');
    b
}

// ── frames ─────────────────────────────────────────────────────────────────

#[test]
fn request_wire_shape() {
    let req = Request::ThreadOpen(ThreadOpen { key: key("e1:t:1"), history: Some(20), since: None });
    let v = req.to_frame(Id::Num(7)).to_value();
    assert_eq!(
        v,
        json!({"jsonrpc": "2.0", "id": 7, "method": "thread.open",
               "params": {"key": "e1:t:1", "history": 20}})
    );
    let f = Frame::from_value(v).unwrap();
    assert_eq!(Request::from_frame(&f).unwrap(), (Id::Num(7), req));
}

#[test]
fn event_wire_shape() {
    let item = Item {
        id: "i1".into(),
        typ: "user_message".into(),
        status: "completed".into(),
        text: "hi".into(),
        title: None,
        truncated: false,
        phase: Phase::Final,
        images: vec![ItemImage { path: "/r/a.png".into(), local: "/l/a.png".into() }],
        sent: vec![],
    };
    let ev = Event::Item(ItemEvent { key: key("e:t"), seq: 3, item });
    assert_eq!(
        ev.to_frame().to_value(),
        json!({"jsonrpc": "2.0", "method": "item", "params": {"key": "e:t", "seq": 3, "item": {
            "id": "i1", "type": "user_message", "status": "completed", "text": "hi", "truncated": false,
            "phase": "final", "images": [{"path": "/r/a.png", "local": "/l/a.png"}]}}})
    );
    assert_eq!(ev.method(), "item");
    assert_eq!(ev.key_seq(), Some((&key("e:t"), 3)));
    let tr = Event::Transition(Transition { key: key("e:t"), seq: 4, state: State::Done, label: "DONE".into() });
    assert_eq!(tr.to_frame().to_value()["params"], json!({"key": "e:t", "seq": 4, "state": "done", "label": "DONE"}));
    let osc = Event::Osc(Osc { key: key("e:t"), seq: 4, data: "\x1b]133;A\x07".into() });
    assert_eq!(osc.to_frame().to_value()["params"]["data"], "\x1b]133;A\x07");
    let st = Event::State(StateEvent {
        key: key("e:t"),
        seq: 5,
        state: State::NeedsYou,
        glyph: "◆".into(),
        label: "NEEDS YOU".into(),
        detail: String::new(),
        title: None,
    });
    assert_eq!(st.to_frame().to_value()["params"]["state"], "needs_you");
}

#[test]
fn threads_full_and_delta() {
    let row: Row = serde_json::from_value(json!({"env": "e", "threadId": "t"})).unwrap();
    let full = Event::Threads(Threads::Full { full: vec![row.clone()] });
    assert_eq!(full.to_frame().to_value()["params"], json!({"full": [{"env": "e", "threadId": "t"}]}));
    let delta = Event::Threads(Threads::Delta(ThreadsDelta { upsert: vec![], remove: vec![key("e:t")] }));
    let f = delta.to_frame();
    assert_eq!(f.to_value()["params"], json!({"upsert": [], "remove": ["e:t"]}));
    assert_eq!(Event::from_frame(&f).unwrap(), Some(delta));
    // a bare remove list still reads as a delta
    assert_eq!(
        Event::parse("threads", Some(json!({"remove": ["e:t"]}))).unwrap(),
        Some(Event::Threads(Threads::Delta(ThreadsDelta { upsert: vec![], remove: vec![key("e:t")] })))
    );
    // a malformed full list doesn't read as an empty delta
    assert!(Event::parse("threads", Some(json!({"full": "oops"}))).is_err());
}

#[test]
fn unknown_events_are_ignorable_and_resets() {
    assert_eq!(Event::parse("future.thing", Some(json!({"x": 1}))).unwrap(), None);
    assert!(Event::parse("item", Some(json!({}))).is_err(), "known event, bad params");
    let all = Event::Reset(Reset { key: None, seq: None });
    assert_eq!(all.to_frame().to_value()["params"], json!({}));
    assert_eq!(all.key_seq(), None);
    let one = Event::Reset(Reset { key: Some(key("e:t")), seq: Some(9) });
    assert_eq!(one.key_seq(), Some((&key("e:t"), 9)));
    let e = Event::error(Some((key("e:t"), 2)), &ProtoError::t3("t3_thread_send", "nope"));
    let v = e.to_frame().to_value();
    assert_eq!(v["params"], json!({"key": "e:t", "seq": 2, "msg": "nope", "code": "t3", "tool": "t3_thread_send"}));
}

#[test]
fn snooze_and_files_shapes() {
    let p = |v: Value| Request::parse("snooze", Some(v));
    assert!(matches!(
        p(json!({"key": "e:t", "span": "3h"})).unwrap(),
        Request::Snooze(Snooze { when: SnoozeWhen::Span { .. }, .. })
    ));
    assert!(matches!(
        p(json!({"key": "e:t", "preset_id": "after-60"})).unwrap(),
        Request::Snooze(Snooze { when: SnoozeWhen::Preset { .. }, .. })
    ));
    assert!(matches!(
        p(json!({"key": "e:t", "until": "2026-11-29T18:00:00Z"})).unwrap(),
        Request::Snooze(Snooze { when: SnoozeWhen::Until { .. }, .. })
    ));
    assert_eq!(p(json!({"key": "e:t"})).unwrap_err().code, Some(INVALID_PARAMS));
    let s = Request::parse(
        "send",
        Some(json!({"key": "e:t", "text": "x", "files": [{"path": "~/a.png"}, {"data_b64": "AA==", "name": "b.bin"}]})),
    )
    .unwrap();
    let Request::Send(s) = s else { panic!() };
    assert_eq!(s.files[0], FileRef::Path { path: "~/a.png".into(), name: None });
    assert_eq!(s.files[1], FileRef::Data { data_b64: "AA==".into(), name: "b.bin".into() });
}

#[test]
fn params_default_and_unknown_fields() {
    // absent params read as {}; extra fields are ignored (newer clients)
    assert_eq!(Request::parse("status", None).unwrap(), Request::Status(NoParams {}));
    assert_eq!(Request::parse("list.sub", Some(json!({"x": 1}))).unwrap(), Request::ListSub(ListSub { all: false }));
    assert_eq!(Request::parse("shutdown", None).unwrap(), Request::Shutdown(Shutdown { graceful: false }));
    // keys are validated
    assert_eq!(Request::parse("stop", Some(json!({"key": "nocolon"}))).unwrap_err().code, Some(INVALID_PARAMS));
    let e = Request::parse("frobnicate", None).unwrap_err();
    assert_eq!((e.kind, e.code), (ErrorKind::BadRequest, Some(METHOD_NOT_FOUND)));
}

#[test]
fn bad_shapes() {
    let bad = |v: Value| Frame::from_value(v).unwrap_err();
    assert_eq!(bad(json!([1])).id, None);
    assert_eq!(bad(json!({"id": 1, "method": "x"})).id, Some(Id::Num(1))); // no jsonrpc
    bad(json!({"jsonrpc": "1.0", "id": 1, "method": "x"}));
    bad(json!({"jsonrpc": "2.0", "id": 1.5, "method": "x"}));
    bad(json!({"jsonrpc": "2.0", "id": null, "method": "x"}));
    bad(json!({"jsonrpc": "2.0", "id": 1, "method": 3}));
    bad(json!({"jsonrpc": "2.0", "id": 1, "method": "x", "params": 3}));
    bad(json!({"jsonrpc": "2.0", "id": 1}));
    bad(json!({"jsonrpc": "2.0", "id": 1, "result": 1, "error": {"code": 1, "message": ""}}));
    bad(json!({"jsonrpc": "2.0", "id": null, "result": 1}));
    bad(json!({"jsonrpc": "2.0", "result": 1}));
    // fine: a null-id error, a string id, a notification
    Frame::from_value(json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "x"}})).unwrap();
    Frame::from_value(json!({"jsonrpc": "2.0", "id": "a", "result": null})).unwrap();
    Frame::from_value(json!({"jsonrpc": "2.0", "method": "conn", "params": {"state": "up"}})).unwrap();
}

// ── errors ─────────────────────────────────────────────────────────────────

#[test]
fn error_codes_round_trip() {
    let mut codes = std::collections::HashSet::new();
    for k in ErrorKind::ALL {
        assert!(codes.insert(k.code()), "codes are distinct");
        assert_eq!(ErrorKind::from_code(k.code()), k);
        let e = ProtoError::new(k, "boom");
        let rpc = e.to_rpc();
        assert_eq!(rpc.data.as_ref().unwrap()["kind"], k.as_str());
        assert_eq!(ProtoError::from_rpc(&rpc), e);
    }
    for c in [PARSE_ERROR, INVALID_REQUEST, METHOD_NOT_FOUND, INVALID_PARAMS] {
        assert_eq!(ErrorKind::from_code(c), ErrorKind::BadRequest);
    }
    let t3 = ProtoError::t3("t3_thread_send", "nope");
    let rpc = t3.to_rpc();
    assert_eq!(rpc.data, Some(json!({"kind": "t3", "tool": "t3_thread_send"})));
    assert_eq!(ProtoError::from_rpc(&rpc), t3);
    let um = ProtoError::unknown_method("x");
    assert_eq!(ProtoError::from_rpc(&um.to_rpc()), um);
    // a foreign error without data still gets a kind
    let foreign = RpcError { code: -32001, message: "m".into(), data: None };
    assert_eq!(ProtoError::from_rpc(&foreign).kind, ErrorKind::NeedLogin);
}

// ── handshake ──────────────────────────────────────────────────────────────

fn reply_kind(a: &Accept) -> (ErrorKind, i64) {
    let Accept::Reply(Frame::Response { outcome: Err(e), .. }) = a else { panic!("{a:?}") };
    (ProtoError::from_rpc(e).kind, e.code)
}

#[test]
fn hello_must_come_first() {
    let mut s = Session::new("0.2.0");
    let status = Request::Status(NoParams {}).to_frame(Id::Num(1));
    assert_eq!(reply_kind(&s.accept(status.clone())).0, ErrorKind::BadRequest);
    // unknown methods before hello are refused the same way
    let unknown = Frame::Request { id: Id::Num(2), method: "zap".into(), params: None };
    assert_eq!(reply_kind(&s.accept(unknown.clone())).0, ErrorKind::BadRequest);
    // version mismatch: refused, still un-greeted
    assert_eq!(reply_kind(&s.accept(hello("0.1.0").to_frame(Id::Num(3)))).0, ErrorKind::Version);
    assert!(s.hello().is_none());
    let mut old = hello("0.2.0");
    if let Request::Hello(h) = &mut old {
        h.protocol = 0;
    }
    assert_eq!(reply_kind(&s.accept(old.to_frame(Id::Num(4)))).0, ErrorKind::Version);
    // mismatched: only status and shutdown get through, so the client can replace the daemon
    assert!(s.mismatched().is_some());
    assert!(matches!(
        s.accept(Request::Status(NoParams {}).to_frame(Id::Num(40))),
        Accept::Call { req: Request::Status(_), .. }
    ));
    let stop = Request::Settle(KeyParams { key: key("e:t") }).to_frame(Id::Num(41));
    assert_eq!(reply_kind(&s.accept(stop)).0, ErrorKind::Version);
    let unknown_m = Frame::Request { id: Id::Num(42), method: "zap".into(), params: None };
    assert_eq!(reply_kind(&s.accept(unknown_m)), (ErrorKind::BadRequest, METHOD_NOT_FOUND));
    assert!(matches!(
        s.accept(Request::Shutdown(Shutdown { graceful: true }).to_frame(Id::Num(43))),
        Accept::Call { req: Request::Shutdown(Shutdown { graceful: true }), .. }
    ));
    assert!(s.hello().is_none());
    // a fresh connection that never said hello can't shut down
    let mut fresh = Session::new("0.2.0");
    let sd = Request::Shutdown(Shutdown { graceful: true }).to_frame(Id::Num(1));
    assert_eq!(reply_kind(&fresh.accept(sd)).0, ErrorKind::BadRequest);
    // ok: a matching hello still greets a mismatched connection
    assert!(matches!(s.accept(hello("0.2.0").to_frame(Id::Num(5))), Accept::Call { req: Request::Hello(_), .. }));
    assert!(s.mismatched().is_none());
    assert_eq!(s.hello().unwrap().pid, 42);
    assert!(matches!(s.accept(status), Accept::Call { req: Request::Status(_), .. }));
    // after hello: unknown method → method-not-found reply, session stays usable
    assert_eq!(reply_kind(&s.accept(unknown)), (ErrorKind::BadRequest, METHOD_NOT_FOUND));
    assert_eq!(reply_kind(&s.accept(hello("0.2.0").to_frame(Id::Num(6)))).0, ErrorKind::BadRequest);
    let bad_params = Frame::Request { id: Id::Num(7), method: "stop".into(), params: Some(json!({})) };
    assert_eq!(reply_kind(&s.accept(bad_params)), (ErrorKind::BadRequest, INVALID_PARAMS));
    assert!(matches!(
        s.accept(Request::Login(crate::request::Login::default()).to_frame(Id::Num(8))),
        Accept::Call { .. }
    ));
    // notifications and responses from clients are ignored
    assert_eq!(s.accept(Frame::Notification { method: "x".into(), params: None }), Accept::Ignore);
    assert_eq!(s.accept(Frame::ok(Id::Num(1), json!(1))), Accept::Ignore);
}

#[test]
fn pending_correlates() {
    let mut p: Pending<&str> = Pending::new();
    let f1 = p.call(&Request::Status(NoParams {}), "status");
    let id2 = p.start("other");
    let Frame::Request { id: id1, .. } = &f1 else { panic!() };
    assert_ne!(id1, &id2);
    assert_eq!(p.len(), 2);
    let (t, r) = p.resolve(&Frame::err(Some(id2.clone()), ProtoError::new(ErrorKind::NotFound, "x"))).unwrap();
    assert_eq!((t, r.unwrap_err().kind), ("other", ErrorKind::NotFound));
    assert!(p.resolve(&Frame::ok(id2, json!(1))).is_none(), "answered once only");
    assert!(p.resolve(&Frame::ok(Id::Num(99), json!(1))).is_none());
    assert!(p.resolve(&Frame::Notification { method: "x".into(), params: None }).is_none());
    assert_eq!(p.resolve(&Frame::ok(id1.clone(), json!({}))).unwrap(), ("status", Ok(json!({}))));
    assert!(p.is_empty());
    p.start("a");
    assert_eq!(p.drain(), vec!["a"]);
    // id:null errors aren't matched, but can be surfaced
    let orphan = Frame::err(None, ProtoError::bad_request("bad frame"));
    assert!(p.resolve(&orphan).is_none());
    assert_eq!(Pending::<()>::unaddressed(&orphan).unwrap().kind, ErrorKind::BadRequest);
    assert!(Pending::<()>::unaddressed(&Frame::ok(Id::Num(1), json!(1))).is_none());
}

// ── codec ──────────────────────────────────────────────────────────────────

#[test]
fn decoder_splits_and_joins() {
    let a = line(json!({"jsonrpc": "2.0", "id": 1, "method": "status"}));
    let b = line(json!({"jsonrpc": "2.0", "method": "conn", "params": {"state": "up"}}));
    let all = [a.clone(), b.clone()].concat();
    // byte by byte
    let mut d = Decoder::new();
    let out: Vec<_> = all.iter().flat_map(|byte| d.feed(&[*byte])).collect();
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|f| f.is_ok()));
    assert_eq!(d.buffered(), 0);
    assert_eq!(d.finish(), None);
    // all at once, with blank lines and CRLF
    let mut d = Decoder::new();
    let mut crlf = a.clone();
    crlf.insert(crlf.len() - 1, b'\r');
    let out = d.feed(&[b"\n  \n".as_slice(), &crlf, &b].concat());
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|f| f.is_ok()));
    // a partial line at the end
    assert!(d.feed(b"{\"jsonrpc\"").is_empty());
    assert_eq!(d.finish(), Some(DecodeError::Truncated(10)));
}

#[test]
fn decoder_resyncs_after_garbage_and_oversize() {
    let ok = line(json!({"jsonrpc": "2.0", "id": 1, "method": "status"}));
    let mut d = Decoder::with_max(64);
    let mut input = b"not json\n".to_vec();
    input.extend_from_slice(&[b'x'; 200]); // oversize, newline comes later
    input.extend_from_slice(b"\n");
    input.extend_from_slice(&ok);
    input.extend_from_slice(&[b'y'; 65]);
    input.extend_from_slice(b"\n");
    input.extend_from_slice(&ok);
    let mut out = vec![];
    for chunk in input.chunks(7) {
        out.extend(d.feed(chunk));
        assert!(d.buffered() <= 64);
    }
    let kinds: Vec<&str> = out
        .iter()
        .map(|r| match r {
            Ok(_) => "ok",
            Err(DecodeError::Parse(_)) => "parse",
            Err(DecodeError::TooLarge { .. }) => "large",
            Err(_) => "other",
        })
        .collect();
    assert_eq!(kinds, ["parse", "large", "ok", "large", "ok"]);
    // exactly at the limit is fine
    let mut d = Decoder::with_max(ok.len() - 1);
    assert!(d.feed(&ok)[0].is_ok());
    let mut d = Decoder::with_max(ok.len() - 2);
    assert!(matches!(d.feed(&ok)[0], Err(DecodeError::TooLarge { .. })));
}

#[test]
fn error_replies_for_bad_lines() {
    let mut d = Decoder::new();
    let out = d.feed(b"{oops\n{\"jsonrpc\":\"2.0\",\"id\":9}\n");
    let r0 = out[0].as_ref().unwrap_err().reply();
    let r1 = out[1].as_ref().unwrap_err().reply();
    assert_eq!(r0.to_value()["error"]["code"], PARSE_ERROR);
    assert_eq!(r0.to_value()["id"], Value::Null);
    assert_eq!(r1.to_value()["error"]["code"], INVALID_REQUEST);
    assert_eq!(r1.to_value()["id"], 9);
    assert_eq!(r1.to_value()["error"]["data"]["kind"], "bad_request");
}

#[test]
fn encoder_limits() {
    let big =
        Event::Info(Message { key: None, seq: None, msg: "x".repeat(MAX_FRAME), code: None, tool: None }).to_frame();
    assert!(matches!(encode(&big), Err(EncodeError::TooLarge { .. })));
    let small = Event::Conn(Conn { state: ConnState::Up, msg: Some("a\nb".into()) }).to_frame();
    let bytes = encode(&small).unwrap();
    assert_eq!(bytes.iter().filter(|b| **b == b'\n').count(), 1, "one line");
    let huge = ProtoError::bad_request("é".repeat(10_000));
    let e = encode_error(None, &huge);
    assert!(e.len() < 5000);
}

// ── schema ─────────────────────────────────────────────────────────────────

#[test]
fn schema_is_up_to_date() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/schema/protocol.json");
    let want = crate::schema::protocol_schema_text();
    let have = std::fs::read_to_string(path).unwrap_or_default();
    assert!(have == want, "{path} is stale: run `cargo run -p t3code-nvim-proto --example schema` and commit it");
}

#[test]
fn schema_names_every_method() {
    let text = crate::schema::protocol_schema_text();
    for m in Request::METHODS.iter().chain(Event::METHODS.iter()) {
        assert!(text.contains(&format!("\"{m}\"")), "{m} missing from the schema");
    }
}

// ── generators ─────────────────────────────────────────────────────────────

fn s() -> impl Strategy<Value = String> {
    any::<String>().prop_map(|s| s.chars().take(12).collect())
}

fn k() -> impl Strategy<Value = ThreadKey> {
    ("[a-z0-9-]{1,8}", "[a-zA-Z0-9:_-]{1,12}").prop_map(|(e, t)| ThreadKey::new(e, t).unwrap())
}

fn json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::from),
        any::<i64>().prop_map(Value::from),
        any::<f64>().prop_filter("finite", |f| f.is_finite()).prop_map(Value::from),
        s().prop_map(Value::from),
    ];
    leaf.prop_recursive(3, 24, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
            prop::collection::btree_map(s(), inner, 0..4).prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

fn obj() -> impl Strategy<Value = Map<String, Value>> {
    prop::collection::btree_map(s(), json_value(), 0..4).prop_map(|m| m.into_iter().collect())
}

fn time() -> impl Strategy<Value = chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone;
    (0i64..4_000_000_000, 0u32..1_000_000_000).prop_map(|(s, n)| chrono::Utc.timestamp_opt(s, n).unwrap())
}

fn file() -> impl Strategy<Value = FileRef> {
    prop_oneof![
        (s(), prop::option::of(s())).prop_map(|(path, name)| FileRef::Path { path, name }),
        (s(), s()).prop_map(|(data_b64, name)| FileRef::Data { data_b64, name }),
    ]
}

fn files() -> impl Strategy<Value = Vec<FileRef>> {
    prop::collection::vec(file(), 0..3)
}

fn kp() -> impl Strategy<Value = KeyParams> {
    k().prop_map(|key| KeyParams { key })
}

fn role() -> impl Strategy<Value = Role> {
    prop_oneof![Just(Role::Main), Just(Role::Aux), Just(Role::Pane), Just(Role::Inbox), Just(Role::Cli)]
}

pub(crate) fn request() -> impl Strategy<Value = Request> {
    prop_oneof![
        (role(), s(), any::<u32>(), any::<u32>(), prop::option::of((s(), any::<u32>())), prop::option::of(k()))
            .prop_map(|(role, version, protocol, pid, z, key)| Request::Hello(Hello {
                role,
                version,
                protocol,
                pid,
                zellij: z.map(|(session, pane_id)| Zellij { session, pane_id }),
                key
            })),
        any::<bool>().prop_map(|all| Request::ListSub(ListSub { all })),
        Just(Request::ListUnsub(NoParams {})),
        (k(), prop::option::of(any::<u32>()), prop::option::of(any::<u64>()))
            .prop_map(|(key, history, since)| Request::ThreadOpen(ThreadOpen { key, history, since })),
        kp().prop_map(Request::ThreadClose),
        (k(), any::<u64>()).prop_map(|(key, before)| Request::ThreadMore(ThreadMore { key, before })),
        (k(), s(), files()).prop_map(|(key, text, files)| Request::Send(Send { key, text, files })),
        kp().prop_map(Request::Stop),
        kp().prop_map(Request::Retitle),
        kp().prop_map(Request::Settle),
        kp().prop_map(Request::Unsettle),
        kp().prop_map(Request::SnoozePresets),
        (
            k(),
            prop_oneof![
                time().prop_map(|until| SnoozeWhen::Until { until }),
                s().prop_map(|preset_id| SnoozeWhen::Preset { preset_id }),
                s().prop_map(|span| SnoozeWhen::Span { span }),
            ]
        )
            .prop_map(|(key, when)| Request::Snooze(Snooze { key, when })),
        kp().prop_map(Request::Unsnooze),
        kp().prop_map(Request::Questions),
        (k(), s(), obj()).prop_map(|(key, request_id, answers)| Request::Answer(Answer { key, request_id, answers })),
        s().prop_map(|env| Request::Projects(EnvParams { env })),
        (s(), s(), s(), files(), prop::option::of(s())).prop_map(
            |(env, project, message, files, client_request_id)| {
                Request::Launch(Launch { env, project, message, files, client_request_id })
            }
        ),
        (prop::option::of(k()), any::<bool>()).prop_map(|(key, focused)| Request::Viewing(Viewing { key, focused })),
        (kp(), prop::option::of(s()))
            .prop_map(|(k, ssh_auth_sock)| Request::TermOpen(crate::request::TermOpen { key: k.key, ssh_auth_sock })),
        (k(), prop_oneof![Just(crate::request::CompleteWhat::Files), Just(crate::request::CompleteWhat::Commands)])
            .prop_map(|(key, what)| Request::Complete(crate::request::Complete { key, what })),
        (any::<bool>(), prop::option::of(s()))
            .prop_map(|(secrets, env)| Request::Login(crate::request::Login { secrets, env })),
        Just(Request::Status(NoParams {})),
        any::<bool>().prop_map(|graceful| Request::Shutdown(Shutdown { graceful })),
        (k(), s(), s()).prop_map(|(key, item_id, thread_id)| Request::SecretCard(crate::secret::SecretCardParams {
            key,
            item_id,
            thread_id
        })),
        (k(), s(), s(), secret_answer()).prop_map(|(key, item_id, thread_id, answer)| {
            Request::SecretAnswer(crate::secret::SecretAnswerParams { key, item_id, thread_id, answer })
        }),
    ]
}

fn secret_answer() -> impl Strategy<Value = crate::secret::SecretAnswer> {
    use crate::secret::{Secret, SecretAnswer};
    prop_oneof![
        Just(SecretAnswer::Decline),
        s().prop_map(|v| SecretAnswer::Save { secret: Some(Secret::new(v)), values: None }),
        prop::collection::btree_map(s(), s().prop_map(Secret::new), 0..3)
            .prop_map(|values| SecretAnswer::Save { secret: None, values: Some(values) }),
    ]
}

fn ks() -> impl Strategy<Value = KeySeq> {
    (k(), any::<u64>()).prop_map(|(key, seq)| KeySeq { key, seq })
}

fn message() -> impl Strategy<Value = Message> {
    (
        prop::option::of(k()),
        prop::option::of(any::<u64>()),
        s(),
        prop::option::of(prop::sample::select(ErrorKind::ALL.to_vec())),
        prop::option::of(s()),
    )
        .prop_map(|(key, seq, msg, code, tool)| Message { key, seq, msg, code, tool })
}

pub(crate) fn item() -> impl Strategy<Value = Item> {
    (
        (s(), s(), s(), s(), prop::option::of(s()), any::<bool>()),
        prop_oneof![Just(Phase::Ask), Just(Phase::Final), Just(Phase::AnsweredAsk)],
        prop::collection::vec((s(), s()).prop_map(|(path, local)| ItemImage { path, local }), 0..3),
        prop::collection::vec(s(), 0..3),
    )
        .prop_map(|((id, typ, status, text, title, truncated), phase, images, sent)| Item {
            id,
            typ,
            status,
            text,
            title,
            truncated,
            phase,
            images,
            sent,
        })
}

pub(crate) fn event() -> impl Strategy<Value = Event> {
    prop_oneof![
        prop::collection::vec(obj(), 0..3).prop_map(|full| Event::Threads(Threads::Full { full })),
        (prop::collection::vec(obj(), 0..3), prop::collection::vec(k(), 0..3))
            .prop_map(|(upsert, remove)| Event::Threads(Threads::Delta(ThreadsDelta { upsert, remove }))),
        prop::collection::vec((s(), s(), any::<bool>(), prop::option::of(s()), any::<u64>(), any::<bool>()), 0..3)
            .prop_map(|v| Event::Envs(Envs {
                envs: v
                    .into_iter()
                    .map(|(id, label, local, error, skipped, legacy)| EnvStatus {
                        id,
                        label,
                        local,
                        error,
                        skipped,
                        legacy,
                        loading: false
                    })
                    .collect()
            })),
        (prop::option::of(k()), prop::option::of(any::<u64>())).prop_map(|(key, seq)| Event::Reset(Reset { key, seq })),
        (ks(), item()).prop_map(|(ks, item)| Event::Item(ItemEvent { key: ks.key, seq: ks.seq, item })),
        (ks(), prop::sample::select(State::ALL.to_vec()), s())
            .prop_map(|(ks, state, label)| Event::Transition(Transition { key: ks.key, seq: ks.seq, state, label })),
        (
            ks(),
            prop::option::of(s()),
            s(),
            any::<bool>(),
            prop::option::of(s()),
            prop::option::of(s()),
            prop::option::of(s())
        )
            .prop_map(|(ks, title, machine, local, model, worktree, link)| Event::Meta(Meta {
                key: ks.key,
                seq: ks.seq,
                title,
                machine,
                local,
                model,
                worktree,
                link
            })),
        (ks(), prop::sample::select(State::ALL.to_vec()), s(), s(), s(), prop::option::of(s())).prop_map(
            |(ks, state, glyph, label, detail, title)| Event::State(StateEvent {
                key: ks.key,
                seq: ks.seq,
                state,
                glyph,
                label,
                detail,
                title
            })
        ),
        (ks(), s()).prop_map(|(ks, path)| Event::Image(Image { key: ks.key, seq: ks.seq, path })),
        (
            ks(),
            prop::collection::vec((s(), prop::collection::vec(json_value(), 0..3)), 0..3),
            prop::collection::vec((s(), s(), prop::option::of(s())), 0..2)
        )
            .prop_map(|(ks, r, sec)| {
                Event::Questions(Questions {
                    key: ks.key,
                    seq: ks.seq,
                    requests: r
                        .into_iter()
                        .map(|(request_id, questions)| PendingRequest { request_id, questions })
                        .collect(),
                    secrets: sec
                        .into_iter()
                        .map(|(item_id, thread_id, label)| crate::secret::SecretAsk { item_id, thread_id, label })
                        .collect(),
                })
            }),
        message().prop_map(Event::Info),
        message().prop_map(Event::Error),
        ks().prop_map(Event::Settled),
        ks().prop_map(Event::Focus),
        (ks(), s()).prop_map(|(ks, data)| Event::Osc(Osc { key: ks.key, seq: ks.seq, data })),
        (prop_oneof![Just(ConnState::Up), Just(ConnState::Reconnecting), Just(ConnState::Down)], prop::option::of(s()))
            .prop_map(|(state, msg)| Event::Conn(Conn { state, msg })),
    ]
}

fn id() -> impl Strategy<Value = Id> {
    prop_oneof![any::<i64>().prop_map(Id::Num), s().prop_map(Id::Str)]
}

fn frame() -> impl Strategy<Value = Frame> {
    prop_oneof![
        (request(), id()).prop_map(|(r, id)| r.to_frame(id)),
        event().prop_map(|e| e.to_frame()),
        (id(), json_value()).prop_map(|(id, v)| Frame::ok(id, v)),
        (prop::option::of(id()), prop::sample::select(ErrorKind::ALL.to_vec()), s())
            .prop_map(|(id, k, m)| Frame::err(id, ProtoError::new(k, m))),
    ]
}

/// Decode `bytes` fed in chunks of `cut` bytes.
fn decode_all(bytes: &[u8], cut: usize) -> Vec<Result<Frame, DecodeError>> {
    let mut d = Decoder::new();
    bytes.chunks(cut.max(1)).flat_map(|c| d.feed(c)).collect()
}

proptest! {
    #[test]
    fn requests_round_trip(r in request(), id in id(), cut in 1usize..64) {
        let bytes = encode(&r.to_frame(id.clone())).unwrap();
        let out = decode_all(&bytes, cut);
        prop_assert_eq!(out.len(), 1);
        let f = out[0].clone().unwrap();
        prop_assert_eq!(Request::from_frame(&f).unwrap(), (id, r.clone()));
        prop_assert!(Request::METHODS.contains(&r.method()));
        prop_assert_eq!(f.method(), Some(r.method()));
    }

    #[test]
    fn events_round_trip(e in event(), cut in 1usize..64) {
        let bytes = encode(&e.to_frame()).unwrap();
        let out = decode_all(&bytes, cut);
        prop_assert_eq!(out.len(), 1);
        let f = out[0].clone().unwrap();
        prop_assert_eq!(Event::from_frame(&f).unwrap(), Some(e.clone()));
        prop_assert_eq!(f.method(), Some(e.method()));
    }

    #[test]
    fn frame_streams_round_trip(frames in prop::collection::vec(frame(), 0..8), cut in 1usize..200) {
        let bytes: Vec<u8> = frames.iter().flat_map(|f| encode(f).unwrap()).collect();
        let out: Vec<Frame> = decode_all(&bytes, cut).into_iter().map(|r| r.unwrap()).collect();
        prop_assert_eq!(out, frames);
    }

    #[test]
    fn decoder_never_panics_and_bounds_memory(bytes in prop::collection::vec(any::<u8>(), 0..600), cut in 1usize..50) {
        let mut d = Decoder::with_max(100);
        for c in bytes.chunks(cut) {
            for f in d.feed(c).into_iter().flatten() {
                // anything that decodes re-encodes and decodes the same (re-encoding may be longer:
                // numbers are reformatted, so the limit isn't checked here)
                let again = encode_max(&f, usize::MAX).unwrap();
                prop_assert_eq!(decode_line(&again[..again.len() - 1]).unwrap().unwrap(), f);
            }
            prop_assert!(d.buffered() <= 100);
        }
        let _ = d.finish();
    }
}

#[test]
fn generators_cover_every_method() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    let mut runner = TestRunner::deterministic();
    let (mut reqs, mut evs) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    for _ in 0..3000 {
        reqs.insert(request().new_tree(&mut runner).unwrap().current().method());
        evs.insert(event().new_tree(&mut runner).unwrap().current().method());
    }
    assert_eq!(reqs.len(), Request::METHODS.len());
    assert_eq!(evs.len(), Event::METHODS.len());
}
