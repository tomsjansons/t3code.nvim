use crate::fake::{fail, success, Fake, GOOD};
use crate::secrets;
use crate::{exit_of, Rpc, RpcError, Tunnel};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;
use t3code_nvim_proto::secret::{Secret, SecretAnswer};

const T: Duration = Duration::from_secs(5);

fn card_item() -> Value {
    json!({"id": "item-1", "type": "secret_request", "label": "GitHub token", "reason": "to push",
           "url": "https://github.com/settings/tokens", "secretStatus": "pending",
           "fields": [{"name": "user", "label": "User", "secret": false}, {"name": "pass", "label": "Password"}]})
}

#[test]
fn a_call_gets_a_ticket_and_its_exit() {
    let f = Fake::start(Box::new(|tag, p| {
        assert_eq!(tag, "orchestration.getTurnItem");
        // a stream chunk first (must be acked), batched with an unrelated exit, then ours
        vec![
            json!([{"_tag": "Pong"}, {"_tag": "Chunk", "requestId": "1", "values": [1]}]),
            json!({"_tag": "Exit", "requestId": "9", "exit": {"_tag": "Success"}}),
            success(json!({"item": card_item(), "echo": p.clone()})),
        ]
    }));
    let rpc = Rpc::new(&f.origin, GOOD);
    let card = secrets::card(&rpc, "th-1", "item-1", T).unwrap();
    assert_eq!(card.label, "GitHub token");
    assert_eq!(card.reason, "to push");
    assert_eq!(card.url.as_deref(), Some("https://github.com/settings/tokens"));
    assert_eq!(card.fields.len(), 2);
    assert!(!card.fields[0].secret && card.fields[1].secret, "secret unless said otherwise");
    assert_eq!(card.status, "pending");
    assert_eq!(f.requests.lock().unwrap()[0].1, json!({"threadId": "th-1", "itemId": "item-1"}));
    // the ack is written before our exit is read, but the fake may not have read it yet
    let deadline = std::time::Instant::now() + T;
    while f.others.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(f.others.lock().unwrap().first(), Some(&json!({"_tag": "Ack", "requestId": "1"})));
}

#[test]
fn answers_are_sent_as_t3_takes_them() {
    let f = Fake::start(Box::new(|_, _| vec![success(Value::Null)]));
    let rpc = Rpc::new(&f.origin, GOOD);
    secrets::answer(&rpc, "th", "it", &SecretAnswer::Save { secret: Some(Secret::new("  s3cret\n")), values: None }, T)
        .unwrap();
    let values: BTreeMap<_, _> =
        [("user".to_string(), Secret::new("me")), ("pass".to_string(), Secret::new("pw"))].into();
    secrets::answer(&rpc, "th", "it", &SecretAnswer::Save { secret: None, values: Some(values) }, T).unwrap();
    secrets::answer(&rpc, "th", "it", &SecretAnswer::Decline, T).unwrap();
    let got: Vec<Value> = f
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|(t, p)| {
            assert_eq!(t, "secrets.answerRequest");
            p.clone()
        })
        .collect();
    assert_eq!(
        got,
        vec![
            json!({"threadId": "th", "turnItemId": "it", "answer": {"type": "save", "secret": "s3cret"}}),
            json!({"threadId": "th", "turnItemId": "it", "answer": {"type": "save", "values": {"pass": "pw", "user": "me"}}}),
            json!({"threadId": "th", "turnItemId": "it", "answer": {"type": "decline"}}),
        ]
    );
}

#[test]
fn a_blank_answer_never_reaches_t3() {
    let f = Fake::start(Box::new(|_, _| vec![success(Value::Null)]));
    let rpc = Rpc::new(&f.origin, GOOD);
    let e = secrets::answer(&rpc, "th", "it", &SecretAnswer::Save { secret: Some(Secret::new(" ")), values: None }, T)
        .unwrap_err();
    assert!(matches!(e, RpcError::Failed { .. }));
    assert!(f.requests.lock().unwrap().is_empty());
}

#[test]
fn t3_failures_keep_their_reason() {
    let f = Fake::start(Box::new(|_, _| vec![fail(json!({"_tag": "SecretRequestError", "reason": "agent_stopped"}))]));
    let rpc = Rpc::new(&f.origin, GOOD);
    let e = secrets::answer(&rpc, "th", "it", &SecretAnswer::Decline, T).unwrap_err();
    assert_eq!(
        e,
        RpcError::Failed {
            tag: "SecretRequestError".into(),
            reason: Some("agent_stopped".into()),
            message: "The agent that asked has stopped, so this secret can't be used.".into(),
        }
    );
}

#[test]
fn a_refused_or_missing_token_is_unauthorized() {
    let f = Fake::start(Box::new(|_, _| vec![success(Value::Null)]));
    assert!(matches!(Rpc::new(&f.origin, "bad").call("x", json!({}), T), Err(RpcError::Unauthorized(_))));
    assert!(matches!(Rpc::new(&f.origin, " ").call("x", json!({}), T), Err(RpcError::Unauthorized(_))));
    let scope = Fake::start(Box::new(|_, _| {
        vec![fail(
            json!({"_tag": "EnvironmentAuthorizationError", "message": "missing required scope: orchestration:operate"}),
        )]
    }));
    match Rpc::new(&scope.origin, GOOD).call("x", json!({}), T) {
        Err(RpcError::Unauthorized(m)) => assert!(m.contains("orchestration:operate")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn no_exit_times_out() {
    let f = Fake::start(Box::new(|_, _| vec![]));
    let e = Rpc::new(&f.origin, GOOD).call("x", json!({}), Duration::from_millis(400)).unwrap_err();
    assert_eq!(e, RpcError::Transport("timed out".into()));
}

#[test]
fn unreachable_and_https_servers_are_transport_errors() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", l.local_addr().unwrap());
    drop(l);
    assert!(matches!(Rpc::new(origin, GOOD).call("x", json!({}), T), Err(RpcError::Transport(_))));
    assert!(matches!(Rpc::new("https://example.com", GOOD).call("x", json!({}), T), Err(RpcError::Transport(_))));
}

#[test]
fn exits() {
    assert_eq!(exit_of(&json!({"_tag": "Success"})).unwrap(), Value::Null);
    let die = exit_of(&json!({"_tag": "Failure", "cause": [{"_tag": "Die", "defect": "boom"}]})).unwrap_err();
    assert!(matches!(die, RpcError::Failed { ref tag, .. } if tag == "Die"));
    assert!(matches!(
        exit_of(&json!({"_tag": "Failure", "cause": [{"_tag": "Interrupt"}]})),
        Err(RpcError::Transport(_))
    ));
    assert!(matches!(exit_of(&json!({})), Err(RpcError::Protocol(_))));
}

#[test]
fn cards_are_secret_requests_only() {
    assert!(secrets::card_of(&json!({"type": "user_input_request"}), "t", "i").is_err());
    let c = secrets::card_of(
        &json!({"type": "secret_request", "label": "K", "reason": "", "url": "javascript:x"}),
        "t",
        "i",
    )
    .unwrap();
    assert_eq!((c.item_id.as_str(), c.url, c.fields.len(), c.status.as_str()), ("i", None, 0, "pending"));
}

#[test]
fn a_missing_item_is_not_found() {
    let f = Fake::start(Box::new(|_, _| vec![success(json!({"item": null}))]));
    let e = secrets::card(&Rpc::new(&f.origin, GOOD), "t", "i", T).unwrap_err();
    assert!(matches!(e, RpcError::Failed { reason: Some(ref r), .. } if r == "not_found"));
}

#[test]
fn issue_token_runs_the_cli() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let cli = d.path().join("t3");
    let args = d.path().join("args");
    std::fs::write(&cli, format!("#!/bin/sh\necho \"$@\" > {}\necho 'noise'\necho tok-123\n", args.display())).unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(crate::issue_token(&cli).unwrap(), "tok-123");
    let a = std::fs::read_to_string(&args).unwrap();
    assert!(a.contains("auth session issue --scope orchestration:read --scope orchestration:operate --ttl 30d"), "{a}");
    std::fs::write(&cli, "#!/bin/sh\necho nope >&2\nexit 3\n").unwrap();
    assert!(crate::issue_token(&cli).unwrap_err().contains("nope"));
}

/// A tunnel to `origin` as `ssh -W` would make one: stdin and stdout bridged to its port.
fn tunnel_to(origin: &str) -> Tunnel {
    let port = origin.rsplit(':').next().unwrap();
    let script = format!("exec 3<>/dev/tcp/127.0.0.1/{port}; cat <&3 & exec cat >&3");
    Tunnel { argv: ["bash", "-c", &script].map(Into::into).into() }
}

#[test]
fn through_a_tunnel_the_token_is_the_credential() {
    let f = Fake::start(Box::new(|_, p| vec![success(json!({"item": card_item(), "echo": p.clone()}))]));
    // the origin is the server as its own machine sees it: never dialled from here
    let rpc = Rpc::through("http://127.0.0.1:1", GOOD, tunnel_to(&f.origin));
    let card = secrets::card(&rpc, "th-1", "item-1", T).unwrap();
    assert_eq!(card.label, "GitHub token");
    assert_eq!(*f.tickets.lock().unwrap(), 0, "no ticket round trip");
    secrets::answer(&rpc, "th-1", "item-1", &SecretAnswer::Decline, T).unwrap();
    assert_eq!(f.requests.lock().unwrap().len(), 2);

    let bad = Rpc::through("http://127.0.0.1:1", "bad", tunnel_to(&f.origin));
    assert!(matches!(bad.call("x", json!({}), T), Err(RpcError::Unauthorized(_))));
}

#[test]
fn a_tunnel_that_fails_says_why() {
    let argv = ["sh", "-c", "echo 'ssh: Could not resolve hostname devbox' >&2; exit 255"].map(Into::into).into();
    let rpc = Rpc::through("http://127.0.0.1:1", GOOD, Tunnel { argv });
    match rpc.call("x", json!({}), T) {
        Err(RpcError::Transport(m)) => assert!(m.contains("Could not resolve hostname devbox"), "{m}"),
        other => panic!("{other:?}"),
    }
    let rpc = Rpc::through("http://127.0.0.1:1", GOOD, Tunnel { argv: vec!["/nonexistent/ssh".into()] });
    assert!(matches!(rpc.call("x", json!({}), T), Err(RpcError::Transport(m)) if m.contains("/nonexistent/ssh")));
}

#[test]
fn issued_tokens_are_the_last_line() {
    assert_eq!(crate::token_in(b"warming up\n  tok-123  \n\n").unwrap(), "tok-123");
    assert!(crate::token_in(b"\n").is_err());
    assert!(crate::token_in(b"two words").is_err());
    let a = crate::issue_args("lbl");
    assert_eq!(a[..3], ["auth", "session", "issue"]);
    assert!(a.windows(2).any(|w| w == ["--label", "lbl"]));
    assert!(a.windows(2).any(|w| w == ["--scope", "orchestration:operate"]));
}
