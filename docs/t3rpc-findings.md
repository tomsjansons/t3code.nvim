# T3 terminal RPC: spike findings (chunk 09)

Spike for plan §7 stage 5 and risk §11.1. Probe: `crates/t3code-nvim-term/examples/t3rpc_probe.rs`
(run `cargo run -p t3code-nvim-term --example t3rpc_probe -- [--origin URL] [--token-file F] [--observe THREAD TERM]`; flags are documented in its header).
Sources: the T3 0.1.13 web bundle (`client/assets/network-*.js`, `utils-*.js`,
`ThreadTerminalDrawer-*.js`), the server binary's embedded, unminified JS (`strings ~/.t3/runtime/versions/0.1.13/t3`),
read-only GETs against the local server and one linked environment's relay URL, and a live run of
the probe.

**How it was verified.** Against the real local server (`127.0.0.1:3773`) the probe only got as
far as the ticket request, which is refused for t3code-nvim's token (see §2). To check the wire framing end
to end without touching the real server, the probe was run against a **throwaway T3 instance**
(`t3 serve --base-dir <scratch> --port 37991`, separate `HOME`, its own environment id, no threads,
no terminals), with a token from `t3 auth session issue --base-dir <scratch> --scope terminal:read`.
That instance was stopped and its tokens deleted afterwards. No `terminal.open|attach|write|resize|clear|close`
was sent to anything.

## 1. Wire framing

**Endpoint.** `GET /ws?orchestrationProtocol=2&wsTicket=<ticket>` (WebSocket upgrade).
- Without `orchestrationProtocol=2` the server answers **426** `{code:"orchestration_protocol_incompatible", orchestrationProtocolVersion:2}`. That is the 426 in fact 12, not "WebSocket required".
- Optional query: `clientSurface`, `clientAppVersion`, `clientDeviceType` (`phone|desktop|tablet|unknown`), `clientOs` (analytics/labels only); `clientCapabilities=a,b` (settings features); `frameParts` (server splits text frames > 48 KiB into parts; don't set it, then every frame is one whole JSON document); `dpop=<proof>` for DPoP-bound tickets.
- The ticket can also be skipped in favour of `Authorization: Bearer` on the upgrade (`authenticateWebSocketUpgrade` falls back to `authenticateRequest`), but the web client always uses a ticket; t3code-nvim should too.

**Ticket.** `POST /api/auth/websocket-ticket/rpc` with `Authorization: Bearer <token>`, empty body
→ `200 {ticket, expiresAt}`. TTL is ~60 s, single-route (`audience: "rpc"`; `media` is the other
use). The client falls back to `POST /api/auth/websocket-ticket` on 404 (older servers).

**Serialization.** Effect 4.1.5 RPC, `RpcSerialization.json`: each WebSocket **text** frame is one
JSON message object *or a JSON array of them* (decoder: `Array.isArray(x) ? x : [x]`). No
newline framing, no JSON-RPC.

Client → server:
| `_tag` | Fields | Notes |
|---|---|---|
| `Request` | `id` (string or number; the client uses decimal strings), `tag` (method), `payload`, `headers` (array of `[k,v]`, `[]` is fine), optional `traceId/spanId/sampled`, `discard` | unknown `tag` → Exit with defect |
| `Ack` | `requestId` | **must** be sent after every `Chunk` of a stream; the server's output window stops after 8 unacked chunks / 64 KiB (`terminal.attach`, `terminal.observe` are byte-windowed; `subscribeServerConfig` and shell/thread subscriptions count-windowed) |
| `Interrupt` | `requestId` | cancels a stream or call; answered with `Exit` (Failure/Interrupt) |
| `Ping` | — | answered with `Pong` |
| `Eof` | — | |

Server → client:
| `_tag` | Fields |
|---|---|
| `Chunk` | `requestId`, `values: [..]` (one or more stream items) |
| `Exit` | `requestId`, `exit: {_tag:"Success", value} \| {_tag:"Failure", cause:[{_tag:"Fail", error} \| {_tag:"Die", defect} \| {_tag:"Interrupt", fiberId}]}` |
| `Defect` | `defect` (connection-level) |
| `ClientProtocolError` | `error`, `requestIds?` |
| `Pong` | — also sent unsolicited every **20 s** as the server heartbeat |

Example (actual probe transcript against the throwaway instance):
```text
POST /api/auth/websocket-ticket/rpc [200] {"expiresAt":"2026-11-29T20:25:57.675Z","ticket":"<redacted>"}
WS /ws upgraded [101 Switching Protocols]
>> {"_tag":"Ping"}
>> {"_tag":"Request","headers":[],"id":"1","payload":{},"tag":"subscribeTerminalMetadata"}
<< Pong
<< Chunk requestId=1 values=1      # values[0] = {"type":"snapshot","terminals":[],"managerId":"1ee2…"}
>> {"_tag":"Ack","requestId":"1"}
>> {"_tag":"Request","headers":[],"id":"2","payload":{"supportsSnapshotSequenceState":false,"terminalId":"term-1","threadId":"thread-x"},"tag":"terminal.observe"}
<< Exit requestId="2" exit={"_tag":"Failure","cause":[{"_tag":"Fail","error":{"_tag":"TerminalSessionLookupError","terminalId":"term-1","threadId":"thread-x"}}]}
>> {"_tag":"Interrupt","interruptors":[],"requestId":"1"}
<< Exit requestId="1" exit={"_tag":"Failure","cause":[{"_tag":"Interrupt","fiberId":2087}]}
```
Missing scope, with an `orchestration:read`-only session:
```text
<< Exit requestId="1" exit={"_tag":"Failure","cause":[{"_tag":"Fail","error":{"_tag":"EnvironmentAuthorizationError","message":"The authenticated token is missing required scope: terminal:read.","requiredPermission":"terminal:read","requiredScope":"terminal:operate"}}]}
```

**Correction to the brief/plan.** `terminal.observe` is **not** the terminal list. Its payload is
`{threadId, terminalId, supportsSnapshotSequenceState?}`; it watches *one existing* terminal
(`requireSession`, never starts one) and streams `snapshot` then `output|exited|closed|error|cleared|restarted|activity`.
The **list** is `subscribeTerminalMetadata` (payload `{}`, scope `terminal:read`), streaming
`{type:"snapshot", terminals:[TerminalSummary], managerId}` then `upsert{terminal}` / `remove{threadId,terminalId}`.
`TerminalSummary = {threadId, terminalId, cwd, worktreePath|null, status: starting|running|exited|error, pid|null, exitCode, exitSignal, hasRunningSubprocess, label, updatedAt}`.
The probe uses `subscribeTerminalMetadata` for the list and `terminal.observe` only with `--observe`.

Method → scope (server `ws.ts` table): `terminal.observe`, `subscribeTerminalMetadata` →
`terminal:read`; `terminal.open|attach|write|resize|clear|close` → `terminal:operate`.

## 2. Can t3code-nvim's token get a ticket? Which scopes?

**No.** t3code-nvim's token is an **MCP OAuth client session** (subject `mcp-client`, from
`/oauth/mcp/*`, scope `orchestration:read orchestration:operate`). The server rejects that subject
everywhere except `/mcp` (`rejectMcpClientAudience`: "MCP client sessions are only accepted by the
MCP endpoint"):
- `GET /api/auth/session` → `{"authenticated": false}`.
- `POST /api/auth/websocket-ticket/rpc` → `401 {"_tag":"EnvironmentAuthInvalidError","reason":"invalid_credential"}` (probe output).
- Even a ticket would not help: the `/ws` upgrade also runs `rejectMcpClientAudience`.

**Asking `t3code-nvim login` for more scopes does not work either.** The MCP authorization server only
supports `orchestration:read` and `orchestration:operate` (`scopes_supported`, `MCP_OAUTH_SCOPES`);
MCP access levels map to at most `orchestration:*`, `settings:write`, `source-control:write`
(`full-access`). There is no `terminal:*` in the MCP flow.

**What does work: a standard client session** (subject ≠ `mcp-client`, method `bearer-access-token`
or `dpop-access-token`). Scope semantics: `terminal:operate` is the grantable *scope*;
`terminal:read` is a *permission* implied by it (`AuthScopeImplications[terminal:read] = terminal:operate`).
A session issued with only `terminal:read` also works for observe (verified). Ways to get one:
1. **`t3 auth session issue --scope terminal:operate [--scope terminal:read] --ttl 30d --label t3code-nvim --token-only`**
   on the machine running the server (local control plane, writes the server's DB; no browser).
   Simplest for the local environment. Shows up under Settings → Access, revocable.
2. **Pairing credential + token exchange** (what the apps do): a one-time pairing credential
   (Settings → Access "pair a device", `t3 pair`, or `POST /api/auth/pairing-token` with an
   `access:write` session), then
   `POST /oauth/token` (form-encoded) `{grant_type:"urn:ietf:params:oauth:grant-type:token-exchange", subject_token:<credential>, subject_token_type:"urn:t3:params:oauth:token-type:environment-bootstrap", requested_token_type:"urn:ietf:params:oauth:token-type:access_token", scope:"terminal:operate orchestration:read", client_label:"t3code-nvim", client_device_type:"desktop"}`
   → `{access_token, token_type:"Bearer", expires_in, scope}`. Without a DPoP proof the session is a plain bearer token
   (not renewable via `accessTokenRenewal`, which is for DPoP pairing-link sessions). A `t3code-nvim login --terminals`
   could accept a pairing code/URL the user pastes and do this exchange.

So `t3code-nvim` would hold **two credentials**: the MCP token (`/mcp`, unchanged) and a terminal session
token (`~/.config/t3code-nvim/term-token.<env>`), requesting `terminal:operate` (+ `orchestration:read`
if it ever wants `subscribeThread` over WS).

## 3. Reaching a linked environment's server

- **The local server does not proxy `/ws` or `terminal.*` for linked environments.** The peer
  machinery (`PeerLinks`, `PeerThreadRelay`, `peerLinks.subscribeThread|threadHistoryPage|threadItem`)
  relays *threads* over the link's MCP session only (capabilities `orchestration|worktree|pull-requests`).
- **Linked environments have a direct URL: their T3 Connect managed tunnel.** `t3 environment list`
  shows e.g. `devinator → https://prod-f9d1cc3e5e605464.t3coderelay.com`. That URL is a Cloudflare
  reverse proxy straight to the remote server: `GET /.well-known/t3/environment` returns its
  descriptor (`orchestrationProtocolVersion: 2`, `linkClientPairing: true`), `GET /ws` → 426,
  `GET /ws?orchestrationProtocol=2` → 401 `missing_credential`, and `/api/auth/session` lists
  `bearer-access-token` among session methods. So wss to the tunnel with a plain bearer-derived
  ticket is expected to work (not exercised: no credential for that machine was minted). The MCP
  tools (`t3_environment_links`, `t3_environment_read`) do **not** expose these URLs; `t3 environment list [--json]` does.
  A LAN/tailnet URL is also possible if the remote runs `--lan`/`--tailscale-serve`, but the tunnel needs no setup.
- **Getting a credential there without visiting the machine: `peerLinks.pairClient`.** WS method on
  the *local* server, payload `{environmentId}`, scope **`access:write`**. The local server asks the
  linked environment (needs a `full-access` link, which both of ours are, and `linkedEnvironmentsEnabled`)
  to mint a **3-minute one-time pairing credential** carrying the caller's own standard scopes, and
  returns `{type:"credential", environmentId, label, urls, credential, expiresAt}` (or
  `{type:"unsupported", reason: link_access|version|refused|unreachable}`). The client then does the
  §2 token exchange **at the remote** and connects to the remote's `/ws` directly ("the client tries
  [the urls] itself"). This is how the web app opens linked environments.
  Consequence: the local credential t3code-nvim uses for this needs `access:write` as well as `terminal:operate`.
- **The phone's T3 Connect relay** (`/api/connect/relay-config`, DPoP-bound `dpop-access-token`
  sessions, `wsTicket` + `dpop` query proofs) is a separate path for devices without a link; t3code-nvim
  does not need it given the tunnel URL plus `pairClient`.

## 4. Recommendation: build `T3RpcBackend` (a `Stream` backend) now?

**Not yet; keep SSH/Local (`Exec`) as the v1 path, build `T3RpcBackend` as the next optional chunk.**
The protocol is simple and now known, and the probe is the skeleton of the client. What is missing
is not protocol but **credentials and user consent**: t3code-nvim needs a second, broader token per
environment (`terminal:operate`, plus `access:write` locally for linked machines), which means a
new login step, a token store per env, and the user agreeing that t3code-nvim holds a token that can type
into any terminal on the machine. Do it once someone wants terminals on a machine without SSH.

**Design when it is built** (crate `t3code-nvim-t3rpc`, sync, `tungstenite` + `rustls` for wss):
- *Credential:* `t3code-nvim login --terminals [--env E]`. Local env: run `t3 auth session issue --scope terminal:operate --scope access:write --label t3code-nvim-term --ttl 30d --token-only` (or accept a pasted pairing code and exchange it). Linked env E: open local WS, `peerLinks.pairClient{environmentId:E}`, exchange the credential at `urls[0]/oauth/token` with `scope:"terminal:operate"`, store `{url, token, expiresAt}`. On 401 later, repeat the pairClient step silently.
- *Connection:* ticket (`POST …/websocket-ticket/rpc`, fresh per connect, TTL 60 s) → `wss://<url>/ws?orchestrationProtocol=2&wsTicket=…&clientSurface=cli`. Reconnect with backoff; send `Ping` if no frame for > 45 s (server heartbeats every 20 s).
- *Open:* `terminal.attach {threadId, terminalId:"t3code-nvim-<n>", cwd: <worktree>, worktreePath, cols, rows, resume:false, restartIfNotRunning:true, maxHistoryBytes: 262144, supportsSnapshotSequenceState:false}`. First chunk is `snapshot`; write `snapshot.history` to stdout (screen replay), then stream `output.data`. **Ack every Chunk.** On reconnect: `resume:true` (returns nothing/ends if the terminal was closed meanwhile) plus `maxHistoryBytes` to repaint. `attach` creates the terminal if missing and `cwd` is given, so no separate `open`.
- *Shared grid:* a terminal has one pty size shared by every viewer (`withSharedGrid`); attach/resize from t3code-nvim resizes it for the web app too. Accept that (it is what two web tabs do).
- *Write:* `terminal.write {threadId, terminalId, data}`; `data` ≤ 65 536 **UTF-16 code units** (JS string length), split on char boundaries. Multi-chunk input that is one bracketed paste (`ESC[200~ … ESC[201~`) carries `bracketedPaste: start|continue|end`; other multi-chunk input carries `plainWrite: start|continue|end`; on a failed chunk send `bracketedPaste:"abort"` with `data:"\x1b[201~"` or `plainWrite:"abort"` with `data:""`. Single chunks carry neither. Optional `expectedPid` (from the snapshot, when `supportsConditionalWrites`) guards against typing into a restarted shell.
- *Resize:* SIGWINCH → `terminal.resize {threadId, terminalId, cols≤1000, rows≤500}`.
- *Exit:* `exited`/`closed` events or stream Exit end `t3code-nvim term`; never call `terminal.close` on exit (the terminal belongs to the thread and survives, like a tmux pane); `t3code-nvim term-session --prune` may `close` terminals named `t3code-nvim-*` of settled threads, behind the lifecycle policy.
- *Pty bridge (`t3code-nvim term --env E --thread T`):* raw-mode stdin → write queue (one in-flight `write` at a time, coalescing keystrokes); stdout ← output; OSC 133/777 pass through so Zellij attention works; OSC 7 is tracked per env; exit on SIGHUP/write error/`getppid()==1` (fact 9). `TerminalBackend::open` returns `Stream(Box<dyn TermSession>)`; `TermRoute` picks it per machine when a terminal token exists, else SSH.
- *Tests:* a fake `/ws` server in-process (same JSON framing) for attach/ack/resume/write-chunking; property test for the chunk splitter (UTF-16 lengths, marker sequence).

**What to ask T3 for** (none is blocking; each would remove a step):
1. Let MCP OAuth request `terminal:operate` (an MCP access level or an explicit scope), or accept MCP client sessions on `/api/auth/websocket-ticket` for terminal methods — then one `t3code-nvim login` covers both.
2. Expose linked environments' URLs (and maybe `pairClient`) through MCP (`t3_environment_links`), so t3code-nvim need not parse `t3 environment list`.
3. Or: proxy `terminal.*` for linked environments through the local server's `/ws` (like `peerLinks.subscribeThread`), keyed by `environmentId` — then t3code-nvim needs only one local terminal token.
4. Document the `/ws` protocol version and the terminal schemas as a stable contract (they are Effect-RPC internals today).

## 5. Built on this: secret requests (`t3code-nvim-t3rpc`)

The first thing built on the RPC is answering an agent's `request_secret` card, which MCP can't
do (`t3_pending_request` lists only `user_input` requests; MCP's `t3_thread_read` shows the card
as `"Asked the user for <label>: pending."`, without its reason, URL or fields).

- **Read:** `orchestration.getTurnItem {threadId, itemId}` (scope `orchestration:read`) →
  `{item: {id, type: "secret_request", label, reason, url?, placeholder?, delivery?: "file",
  fields?: [{name, label, placeholder?, secret?}], secretStatus: pending|saved|declined|cancelled}}`
  or `{item: null}`. MCP's `itemId` is the turn item's `id`; its `sourceThreadId` is the card's thread.
- **Answer:** `secrets.answerRequest {threadId, turnItemId, answer}` (scope `orchestration:operate`)
  with `answer` one of `{type:"save", secret}` (no fields), `{type:"save", values:{<name>: v}}`
  (every field, non-blank), `{type:"decline"}`. (`{type:"reference", reference}`, a secret-provider
  reference, also needs `providers:manage`; t3code-nvim doesn't use it.) Failures are
  `SecretRequestError{reason}`: `not_found`, `already_answered`, `agent_stopped`,
  `fields_mismatch`, `load_failed`, `store_failed`, `record_failed`, … The value goes to T3's secret
  store; the agent gets a one-use `secretRef` (or a file path with `delivery: "file"`).
- **Credential:** `t3 auth session issue --scope orchestration:read --scope orchestration:operate
  --ttl 30d --label "t3code-nvim (secret requests)" --token-only`, as §2 option 1.
- **Checked against a throwaway T3 0.1.13** (`t3 serve --base-dir <scratch> --port 37993`,
  stopped and deleted afterwards): with the issued token, `getTurnItem` answers `{"item":null}` for
  an unknown item, and `answerRequest` for an unknown thread fails `SecretRequestError{reason:
  "load_failed"}`. A bad token, and the MCP token, are refused at the ticket. Probe:
  `cargo run -p t3code-nvim-t3rpc --example probe -- <origin> <token-file> <method> '<payload>'`.

### Linked machines (over SSH)

A linked machine's cards are answered at that machine's T3 (the local server relays threads to
a link, not `secrets.*`). t3code-nvim reaches it over SSH, as it does for images and terminals,
rather than through `peerLinks.pairClient` and the relay URL (§3), which would need TLS in the
client and `access:write` on the local session:

- **Where:** `cat ${T3CODE_HOME:-$HOME/.t3}/userdata/server-runtime.json` over ssh, then
  `ssh -W 127.0.0.1:<port> <host>` as the connection (one end of a socket pair as its stdin and
  stdout).
- **No ticket:** `/ws` falls back to the request's own credential when there's no `wsTicket`
  (`authenticateWebSocketUpgrade` → `authenticateRequest`), so through the tunnel the upgrade
  carries `authorization: Bearer <token>` and skips the ticket POST.
- **Credential:** `t3 auth session issue` run there over ssh (same scopes, label
  `t3code-nvim on <host> (secret requests)`), kept here as `rpc-token.<environment id>`.
