# t3code.nvim: T3 Code in Zellij, wired into the Zellij inbox

The T3 server (desktop app or `t3 up` service) stays the single source of truth, so the phone
and web clients (T3 Connect) keep working unchanged. `t3code-nvim` is one more client:

| piece | how |
|---|---|
| API | the local server's MCP endpoint (`/mcp`), the same one the `t3` CLI and T3 agents use |
| other machines | every linked environment (`t3 environment list`) through that same API |
| sign-in | `t3code-nvim login` (or `:T3Login`): T3's own approval page for outside MCP clients (OAuth). Pick **Full access**, or messages to full-access threads are refused. Lasts 30 days; t3code-nvim asks again when it expires. Token in `~/.config/t3code-nvim/token` (mode 600) |
| secret requests | answered over T3's WebSocket RPC (the one the T3 apps use), which refuses the MCP sign-in, so t3code-nvim keeps a second, narrower session for it: `t3code-nvim login --secrets` (or `:T3Login secrets`, or just say yes when asked). A linked machine's go to its T3 over SSH, with a session issued there. See *Secret requests* |
| logic | one daemon, `t3code-nvim serve`, started on demand: polling, state, sends, SSH, signals |
| UI | Neovim (`nvim/lua/t3`): a thread list, a chat and a reply buffer per thread |
| inbox | a notifier pane per thread in a "T3 inbox" tab, which Zellij's attention tracker lists |
| terminals | a Zellij session per thread, `t3@<machine>-<tag>`, whose every pane is a shell on the thread's machine in its worktree (SSH for linked machines) |

## Install

Every merge to `main` publishes a release (see *Releases* in [AGENTS.md](AGENTS.md)) with an
x86_64 Linux tarball, a ready-built Arch package and its PKGBUILD.

**Arch, with paru** (updates come with `paru -Syu`): add this repo as a PKGBUILD repository in
`~/.config/paru/paru.conf`,

```ini
[t3code]
Url = https://github.com/tomsjansons/t3code.nvim
Path = pkg/arch
```

then `paru -Sya && paru -S t3code-nvim-bin`. It installs `/usr/bin/t3code-nvim` and the Neovim
plugin in `/usr/share/t3code-nvim/nvim`, which `t3code-nvim up` finds on its own.

**Arch, one-off**: `sudo pacman -U <url of the .pkg.tar.zst on the release page>`.

**Anything else**: unpack the tarball and put `bin/t3code-nvim` on your PATH; keep `share/` next to
`bin/` so it finds the plugin.

## Build

```sh
cargo build --release          # -> target/release/t3code-nvim; link or copy it onto your PATH
ln -s ~/dev/t3code.nvim/target/release/t3code-nvim ~/.local/bin/t3code-nvim
```

Needs Zellij 0.46.1 or newer and Neovim 0.10+ (0.12+ for images). The Neovim plugin is the
repo's `nvim/` directory; `t3code-nvim up` puts it on the runtime path itself. In any other Neovim:
`set rtp^=~/dev/t3code.nvim/nvim`.

## Use

```sh
t3code-nvim                   # create or attach the Zellij session "t3" ($T3CODE_NVIM_SESSION)
t3code-nvim up --fresh        # kill and recreate it (after an update or a layout change)
t3code-nvim up --app          # in the Zellij desktop terminal (tray, desktop notifications)
t3code-nvim up --write-layout # just write ~/.config/zellij/layouts/t3.kdl ($T3CODE_NVIM_LAYOUT)
t3code-nvim restart [--force] # after a rebuild, without a terminal: new daemon, session recreated in the background
t3code-nvim list [--all]      # status of every thread on every machine (no daemon needed)
t3code-nvim login             # sign t3code-nvim in to T3
t3code-nvim login --secrets   # its session for answering secret requests (see Secret requests)
t3code-nvim term-session <thread>   # the thread's terminal session (see Terminals)
t3code-nvim term-session --prune    # kill terminal sessions of threads that are done (--dry-run)
```

Run from inside Zellij, `t3code-nvim up` goes to the T3 tab if the session you're in has one, else
switches to `t3` if it exists, else adds the two T3 tabs to the session you're in. `--fresh`
refuses to run inside the session it would kill.

### The layout

- **T3** tab: Neovim running the app, `require('t3').app({main=true})`: the thread list on the
  left, the selected thread's chat top right, its reply below. This Neovim is the daemon's
  `main` client: inbox jumps open threads here.
- **T3 inbox** tab: a stack whose first pane is `t3code-nvim inbox-pane` (it lists what wants your
  attention, and keeps the daemon alive while the session lives). Every thread that starts a
  turn, asks something or fails gets a notifier pane (`t3code-nvim notify-pane`) added to this stack,
  named `<state> [<machine>: ]<title> [<tag>]`. You never need to look at this tab.

### The list (`t3://threads`)

Groups in T3's order: NEEDS YOU, LIMITED, FAILED, DONE, WORKING, IDLE (and SETTLED with `a`),
under **DRAFTS**: new threads you started writing (`N`) but haven't sent yet, `✎ first line …
machine/project · age`. A draft is kept on disk (`stdpath("state")/t3code-nvim/drafts`, or
`vim.g.t3_drafts_dir`) as you type, so it survives closing Neovim; `<CR>` on it goes back to
writing, `:w` starts the thread (and the draft goes), `d` discards it. One draft per machine and
project: `N` on the same project opens it again.
Rows read `◆ title … [machine/]project · 5m`, `zz` when snoozed, `✎` when the thread's reply
holds text you haven't sent. Machines that can't be read are listed at the bottom with the reason.

| key | |
|---|---|
| `j` `k` `↑` `↓` `C-n` `C-p` | move (previews the thread on the right) |
| `<CR>` / `l` | open it and start typing a reply |
| `S` | settle / unsettle (if T3 refuses because it is running or has background work, you are offered Stop and settle) |
| `z` | snooze: T3's own presets (your `snoozePresets`), Unsnooze, or Custom hours |
| `a` | show all (settled, snoozed) |
| `N` | new thread: machine (or one of the last 3 machine + project pairs started), project, then a reply buffer; `:w` starts it (until then it's under DRAFTS) |
| `d` | discard the draft under the cursor |
| `o` | open in the browser |
| `A` | answer its questions |
| `C-s` | stop the running turn |
| `r` | regenerate its title (T3 writes a new one from the conversation) |
| `t` | its terminal session: switch to `t3@<machine>-<tag>` (see Terminals) |
| `R` | refetch |
| `g?` | help |

States: ◆ needs you · ! limited · ✗ failed · ✓ done · ● working · ◌ waiting · ○ idle.

◌ waiting: the turn ended but work it started goes on (background tasks, a thread it waits on,
or a subagent or delegated thread still busy). Those child threads aren't listed; a finished
parent shows them as waiting until the last one ends.

### Chat and reply

- **Chat** (top): the transcript as read-only markdown (render-markdown etc. apply), following
  the thread live. The daemon sends T3's items as they are; the plugin draws them (`t3.render`),
  T3's assistant quotes in your messages as blockquotes. `/v` shows or hides reasoning and
  draws the chat again. The winbar shows state, title, machine and what the agent is doing, and
  `GONE` once T3 no longer has the thread (deleted): the chat then stops reading it.
  It opens on the last 60 items; moving the cursor to the first line (`gg`, `k`) loads the
  50 before them, as `:T3More` does, until the start of the thread.
- **Reply** (bottom): an ordinary buffer; **`:w` sends it**. Drafts survive switching threads, and
  closing Neovim: what you type is kept on disk (`stdpath("state")/t3code-nvim/replies`, or
  `vim.g.t3_replies_dir`, one file per thread) until it's sent, and is back when you reopen the thread.
  `/answer`, `/settle`, `/stop`, `/open`, `/v`, `/more` typed alone and `:w` work too; any other
  `/name` (a skill, a provider command: `/simplify`, `/code-review high`) is sent to the agent.
- **Completion** in the reply, read on the thread's own machine (SSH for linked ones) by the
  daemon's `complete`: `/` at the start of the message offers those commands plus the thread's
  provider's skills and slash commands (Claude: `.claude/skills` and `.claude/commands` in the
  worktree and repo root, `~/.claude`, enabled plugins as `plugin:name`, a few built-ins;
  Codex: `.codex/skills`, `.agents/skills` as `$name`, `~/.codex/prompts` as `/prompts:name`);
  `@` offers files and folders of the thread's worktree (else its project root), relative to it
  (`git ls-files`, else `rg --files`, else `find`; 20 000 at most). The menu opens as you type
  and narrows fuzzily; `<Tab>`/`<S-Tab>` move, `<C-y>` takes one; `<C-x><C-o>` works too.
  Listings are cached (files 20 s, commands 60 s). `vim.g.t3_complete = false`: no automatic menu.
- Questions are asked as soon as the focused thread needs you (unless you're typing), in a
  float holding one markdown buffer for the whole request: a `## N.` section per question
  (wrapped in full), its options as `- [ ]` lines with their descriptions, and an `Other:` line
  for your own answer, which may run on over several lines. It's an ordinary buffer, so every
  motion and insert-mode key works. `<Space>`/`x` ticks an option (a single choice clears the
  others), `<Tab>`/`<S-Tab>` go option to option, `]]`/`[[` question to question, and the title
  counts what's answered. **`:w` sends** (it names any unanswered question and goes there; `:w!`
  sends anyway); `:q` cancels and the question stays open for `A`. Typed text wins over a tick on
  a single-choice question; multi-select answers are sent as `A, B`.

- **Secret requests.** When an agent needs a value only you have (a token, a password, a PIN,
  a sudo password), it asks with T3's secret card instead of in chat; the transcript shows
  `◆ the agent asks you for a secret (:T3Answer)`. `A` / `:T3Answer` asks the thread's open
  questions first, then each open card in a float: what it is for, its sign-in page (`o`
  opens it), the values it wants. `<CR>` reads each value **at the command line with
  `inputsecret()`** (masked; never in a buffer, so no undo, swap, register or history) and
  sends it straight to T3's secret store: the agent gets a one-use reference or a file to
  use in commands, never the value. A field the agent marked as not secret (an email) is
  read with an ordinary prompt. An empty value cancels; `d` declines (the agent is told to go
  on without it); `q` leaves the card open for later. See *Secret requests* below.

| command | |
|---|---|
| `:T3` | the app (list, chat, reply) in its own tab |
| `:T3 <thread> [env]` | open one thread here, in any Neovim |
| `:T3Answer` `:T3Settle` `:T3Stop` `:T3Open` `:T3Verbose` `:T3More` | act on the chat you're in |
| `:T3Attach <file>` / `:T3Paste` | attach a file / the clipboard image to the reply |
| `:T3Login` | sign t3code-nvim in (opens the approval page) |
| `:T3Login secrets` | create t3code-nvim's T3 session for answering secret requests (no browser); in a chat, on its thread's machine |
| `:T3Term [thread]` | the terminal session of the chat you're in, the list's thread, or `[thread]` (`<env>:<id>`, or an id on the chat's machine) |
| `:T3AskDemo [long]` | the question form on fake questions (`long`: ten of them); answers are shown, not sent |

**Images and files**: in the reply, **Ctrl+V** pastes a clipboard image (`wl-paste`, or `xclip`
on X11; with no image it does what it normally does). Each attachment is a tag `![name](/path)`
put right at the cursor, inline, with the cursor just after it: delete or move it like text. On `:w`, threads on this machine get real T3
attachments; threads on linked machines can't carry attachments over a link yet, so the file is
copied over SSH to `/tmp/t3code-nvim/` there and the message says where it is. The SSH host is the
machine's T3 name unless `~/.config/t3code-nvim/hosts.json` maps it:
`{"my-desktop": "desktop.tailnet"}`.

**Images in the transcript** (kitty graphics): images you sent and any `![…](path)` whose file
exists here are drawn under their line; on linked machines they are copied over SSH into
`~/.cache/t3code-nvim/remote/` first. Images attached from the T3 app or phone don't show (T3's API
returns those messages without them). `vim.g.t3_images = false` turns it off;
`vim.g.t3_cell = { 9, 19 }` is the cell size in pixels. `tools/kitty-test` checks a terminal.

## The inbox

Zellij's inbox (`go-to-next-attention`, the session list's attention marks) works per pane, so
each thread gets one: a notifier pane in the hidden "T3 inbox" tab. Its process is a daemon
client that writes the thread's signals to its own terminal, where Zellij reads them.

| T3 | signal | Zellij inbox |
|---|---|---|
| turn started | `OSC 133;A`, `B`, `E;<title>`, `C` | none: Working isn't reported by Zellij 0.46.1 (it only records the running turn, which Done needs) |
| turn finished | `OSC 133;D;0` + `OSC 777;notify;…;reply ready` | Needs You |
| agent asks a question | `OSC 777;notify` | Needs You |
| usage limit reached | `OSC 777;notify` | Needs You |
| turn failed | `OSC 133;D;1` | Failed |

- **Jumping.** `go-to-next-attention` (or picking an entry) focuses a notifier pane; t3code-nvim sees
  that in `zellij events`, opens the thread in the T3 tab's Neovim, and bounces focus back
  (inbox home pane, then Neovim). The inbox tab flashes for a moment; only that entry clears.
  Opening the inbox tab by hand is no jump, unless the pane it focuses is an entry that asks.
- Notifier panes and the home pane ignore their own output (`ignore-pane-output`), so their
  redraws never show as new output.
- **Seen.** A thread whose chat is in a focused Neovim window, in a tab some client shows,
  raises no notifications, and opening it clears its entry (`mark-pane-seen`).
- **Snoozed** threads (T3's `snoozedUntil`) only raise real questions.
- **Done instead of Needs You:** `T3CODE_NVIM_DONE=done` reports finished turns as green Done (Zellij
  only shows Done for turns longer than its `done_threshold_secs`, 10 s by default).
- **Entries go** when the thread is settled, archived or gone, after 30 minutes seen and quiet,
  or when you close the pane. At most 40 at once (the one seen longest ago makes room).
- **Choosing inboxes:** `~/.config/t3code-nvim/t3code-nvim.toml` (`$T3CODE_NVIM_CONFIG`):
  ```toml
  inbox = ["zellij"]   # the default; [] for none
  ```
  The Zellij inbox works in the session whose `t3code-nvim inbox-pane` (else whose `main` Neovim) is
  connected, addressed by name (`zellij --session <name> …`), whatever the daemon's own
  environment says.

## Terminals

`t` on a thread in the list (or `:T3Term`, or `t3code-nvim term-session <thread>` in a shell) takes you
to that thread's own Zellij session, `t3@<machine>-<tag>` (one per thread, created the first
time). Every pane in it, the first one, each new pane and each new tab, is a fresh login shell
on the thread's machine, starting in the thread's worktree (else its project's root, else
home): a local shell for this machine, `ssh -tt <host>` for a linked one (`hosts.json` as for
attachments, sharing t3code-nvim's SSH connection). Commands you run there raise their attention in
that session's own inbox.

- **How:** the session's Zellij config is yours (`$ZELLIJ_CONFIG_FILE`,
  `$ZELLIJ_CONFIG_DIR/config.kdl` or `~/.config/zellij/config.kdl`) with `default_shell`
  replaced by a wrapper, `~/.cache/t3code-nvim/shell/<session>.sh`, which runs `t3code-nvim term --key <thread>
  …`. Both, and `~/.cache/t3code-nvim/zellij/<session>.{kdl,json}`, are rewritten every time the
  session is opened, so config changes and moved worktrees are picked up.
- **From Neovim in Zellij** the daemon creates the session in the background and Neovim
  switches its client there (`zellij action switch-session`). Outside Zellij it tells you what
  to run (`zellij attach t3@…`). `t3code-nvim term-session` attaches from a shell, or switches when run
  inside Zellij.
- **Back to T3:** the session manager (`Ctrl o` `w` in Zellij's default keys, or your binding),
  which lists `t3` and every `t3@…`; or detach (`Ctrl o` `d`) and run `t3code-nvim` / `zellij attach t3`.
  From a shell in Zellij: `zellij action switch-session t3`.
- **Which transport, per machine** (`~/.config/t3code-nvim/t3code-nvim.toml`), tried in order, the first that
  works opens:
  ```toml
  [term]
  devinator = ["ssh"]          # a machine by T3 label or environment id
  my-laptop = ["local"]        # e.g. a machine whose files you mount here
  default = ["ssh"]            # every other linked machine (this is the default)
  local = ["local"]            # this machine (default)
  # prefix = "t3@"             # session name prefix
  ```
- **T3's own terminals** (the shells the T3 app shows, reachable without SSH) are not a transport
  yet; [`docs/t3rpc-findings.md`](docs/t3rpc-findings.md) records how they work and what t3code-nvim
  would need.
  `t3rpc` (T3's own terminals, what the phone uses) is reserved for later and is skipped.
- **SSH agent:** the session's shells get the `SSH_AUTH_SOCK` of whoever opened it (the
  Neovim that pressed `t`, or the shell that ran `t3code-nvim term-session`), written into the wrapper
  each time, so `ssh` to a linked machine can use your agent. Nothing else of that
  environment is passed on; the rest comes from the daemon's (or the creating shell's).
- **When sessions go** is the lifecycle policy (`crates/t3code-nvim-lifecycle`): a thread you settle
  from t3code-nvim kills its session; one T3 settles on a PR merge, or that is settled elsewhere, keeps
  it; an archived or deleted thread's session is killed. Tune it in `t3code-nvim.toml` (restart the
  daemon after: `t3code-nvim ctl shutdown`):
  ```toml
  [lifecycle]
  on_manual_settle = "kill"    # settled from t3code-nvim (S in the list, :T3Settle); or "keep"
  on_auto_settle = "keep"      # settled by T3 when a linked PR merged
  on_other_settle = "keep"     # settled from the phone, the web app, an idle rule …
  ```
  Anything beyond these verbs is code: `DefaultPolicy::on` in `crates/t3code-nvim-lifecycle/src/policy.rs`
  (the crate docs show how to wrap or replace it). `t3code-nvim term-session --prune [--dry-run]`
  applies the same policy to sessions left over from while no daemon was running.

## The daemon

Every Neovim and every inbox pane talks to one `t3code-nvim serve` on `$XDG_RUNTIME_DIR/t3code-nvim/sock`
(`$T3CODE_NVIM_SOCKET`), started on demand by whichever client finds none. It holds all T3 logic:
sign-in, linked machines, polling (this machine's list every 2 s, linked ones every 10 s; open
chats every 1 s / 3 s, slower when idle), signals, sends and SSH. It speaks JSON-RPC 2.0 in JSON
lines (`crates/t3code-nvim-proto/schema/protocol.json`). It logs to `~/.cache/t3code-nvim/daemon.log`, persists
its signal baseline in `~/.cache/t3code-nvim/signals.json` (a restart repeats nothing and loses no
failure), and exits 10 minutes after its last client; in a `t3` session the inbox home pane is
always connected, so it lives as long as the session.

`t3code-nvim ctl <method> [params] [--follow]` is a debug client (`t3code-nvim ctl status`).

### Upgrades

Each client speaks for the t3code-nvim binary it was started from. When a client of a newer build
connects, the older daemon is asked to finish in-flight sends and make way, and the new one
starts. An inbox pane that meets a newer daemon re-runs itself as the daemon's executable when
that is another build than its own; otherwise (its own binary was rebuilt in place) it says
"t3code-nvim was updated: run `t3code-nvim up --fresh`" and checks again every 30 s. A Neovim started before a
rebuild is told to restart (the message names both versions). After an upgrade, `t3code-nvim up
--fresh`, run from outside the session, rebuilds it so the layout points at the new binary.

`t3code-nvim restart` does the same with no terminal, for an agent or a script (e.g. after
`cargo build --release`, which the installed symlink into `target/release` picks up). It rewrites
the layout, hands the daemon over to this binary (the same make-way as above), and, when the
`t3` session is running, kills it and creates it again in the background with the new layout
(`t3code-nvim up` attaches). It never attaches and never signs in: when T3 wants a sign-in it
stops and tells you to run `t3code-nvim login` (or `up`) yourself. With nothing running it does
nothing and says so; run inside the session it refuses, like `--fresh`. If a client is attached
to the session (you, in a terminal), it is left running rather than thrown out: the daemon is
still replaced, so its Neovim and inbox pane ask to be restarted; detach and run `restart`
again, or pass `--force` to recreate it anyway (attached clients are disconnected, and
`t3code-nvim up` reattaches). It ends with a summary: what became of the daemon and the
session, and the layout's path.

## Layout of the code

Crates under `crates/`: pure ones (`t3code-nvim-model`, `t3code-nvim-render`, `t3code-nvim-follow`, `t3code-nvim-signals`,
`t3code-nvim-lifecycle`, `t3code-nvim-proto`, `t3code-nvim-hub`, the daemon's sans-IO core) and IO ones (`t3code-nvim-mcp`,
`t3code-nvim-ops`, `t3code-nvim-inbox` (the inbox seam), `t3code-nvim-inbox-zellij`, `t3code-nvim-term` (terminal targets,
routes, the ssh/local backends and the Zellij session host), `t3code-nvim-daemon`, `t3code-nvim` the binary).
See `docs/rebuild-plan.md`.

Tests: `cargo test --workspace`; `tests/nvim/run.sh` (headless Neovim against a fake daemon,
plus end-to-end runs with the real daemon and a fake T3); `T3CODE_NVIM_ZELLIJ_TESTS=1
tools/zellij-inbox-test` (a throwaway Zellij session with real notifier panes, checking the
inbox's attention fields, jumps, the bounce and that nothing outlives the session);
`T3CODE_NVIM_ZELLIJ_TESTS=1 tools/zellij-term-session-test` (throwaway `t3nt-*` terminal sessions:
first pane, new pane and new tab run the wrapper in the worktree, the switch from inside Zellij,
`term.open`, prune, and the kill on settle).
`T3CODE_NVIM_ZELLIJ_TESTS=1 tools/zellij-restart-test` (`t3code-nvim restart` with no TTY: the
no-op, an older daemon making way, the sign-in and in-session refusals, an unattended session
recreated, an attached one kept, and `--force`).

Formatting: `cargo fmt --all` (`rustfmt.toml`) and `stylua nvim tests` (`.stylua.toml`, StyLua 2.4.1).
Every pull request runs `.github/workflows/ci.yml`: the format checks, the workspace build and
`cargo test`, the release build, and `tests/nvim/run.sh` on stable Neovim.

## Limits

- Permission approvals can't be answered over this API: `o` / `:T3Open`, or the phone.
- Older linked servers (e.g. 0.1.6) need workarounds that `t3 update` there removes: t3code-nvim lists
  their threads project by project, reads the end of recently finished threads to tell
  waiting / limited, and some of their threads (those with linked PRs, it seems) can't be read
  through the link at all (counted at the bottom of the list).
- A linked machine on an older T3 server may refuse some calls ("did not match this version").
- Working isn't reported by Zellij 0.46.1: a working thread's notifier pane shows Idle.
- Opening the "T3 inbox" tab by hand while the pane it last focused is an entry that asks
  counts as a jump to it (and bounces you back).
- Polling: `/mcp` has no push.
- Terminals on linked machines go over SSH only (T3's own terminal RPC isn't reachable through
  the link yet), so they need an SSH login there (`hosts.json` for the host name).
- `--prune` can tell a settle t3code-nvim made only for a day (the action journal's span); older ones
  count as settled elsewhere, which the default policy keeps.

## Secret requests

T3 answers an agent's `request_secret` card over its WebSocket RPC (`secrets.answerRequest`),
the API the T3 apps use, and refuses MCP sign-ins there. MCP itself has no way to answer one.
So t3code-nvim holds a second credential, used only for these cards:

- **What:** a standard T3 client session from `t3 auth session issue`, run on this machine. It
  writes T3's own database, with no browser and no network. Its scopes are only
  `orchestration:read` (to read the card) and `orchestration:operate` (to answer it): no
  terminals, settings or access control. It lasts 30 days and is listed in T3 Settings →
  Access as "t3code-nvim (secret requests)", where you can revoke it.
- **Where:** `~/.config/t3code-nvim/rpc-token` (mode 600; `T3CODE_NVIM_RPC_TOKEN_FILE`), apart
  from the MCP token. The `t3` CLI is `~/.t3/bin/t3`, else `t3` on the `PATH`
  (`T3CODE_NVIM_T3_CLI`).
- **When:** `t3code-nvim login --secrets` or `:T3Login secrets`. Or answer a card without one:
  Neovim offers to create it, then carries on. When it expires or is revoked, you are asked
  again the same way. Each login creates a new session; older ones expire by themselves.
- **The value's path:** it is read in Neovim with `inputsecret()`, sent to the daemon over its
  Unix socket, and from there to T3 (`ws://127.0.0.1`). In the daemon it is a `Secret` that
  never prints and is zeroed when dropped. Nothing logs it or writes it to disk (the daemon's
  end-to-end test checks every file it leaves behind).
- **Which cards:** any machine's. Open cards are the ones the chat shows unanswered, so `A` in
  the list finds them once the thread's chat has been opened.
- **Linked machines:** the local T3 doesn't pass the RPC on, so a linked machine's cards go to
  that machine's T3 over SSH, the way its images and terminals do (`hosts.json` for the host
  name). The daemon reads where T3 listens from that machine's
  `~/.t3/userdata/server-runtime.json` (`$T3CODE_HOME`) and connects through `ssh -W` (so the
  server needs `AllowTcpForwarding`, which is on by default). The session is issued there, over
  ssh, with the same scopes: `t3 auth session issue` with T3's own `~/.t3/bin/t3`, else `t3` on
  the `PATH`, else the newest `~/.t3/runtime/versions/*/t3`. It shows in that T3's Settings →
  Access as "t3code-nvim on <this machine> (secret requests)", and is kept here as
  `rpc-token.<environment id>` beside `rpc-token`. You are offered to create it the first
  time you answer one of its cards, or run `:T3Login secrets` in one of its chats.
  (`t3code-nvim login --secrets` makes this machine's only.) The value travels inside the ssh
  connection to that machine's `127.0.0.1`.
