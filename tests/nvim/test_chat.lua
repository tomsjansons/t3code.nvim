-- The chat and reply buffers (require('t3').open) against the in-process fake daemon.
local T = dofile(vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":p:h") .. "/helpers.lua")
local Fake = require("fake_daemon")
local client = require("t3.client")
local proto = require("t3.proto")
local chat_mod = require("t3.chat")
local t3 = require("t3")

local live = {}
local notes

local function setup(fake_opts)
  local dir = T.tmpdir()
  vim.g.t3_replies_dir = dir .. "/replies"
  local sock = dir .. "/sock"
  local fake = Fake.start(sock, fake_opts)
  local c = client.new({
    socket = sock,
    bin = T.root .. "/tests/nvim/fake_t3code-nvim.sh",
    version = "0.2.0+100",
    idle_close_ms = 0,
  })
  client.set(c)
  table.insert(live, fake)
  notes = T.capture_notify()
  return fake, c, dir
end

T.after_each = function()
  for key, chat in pairs(t3._chats()) do
    if vim.api.nvim_buf_is_valid(chat.tbuf) then pcall(vim.api.nvim_buf_delete, chat.tbuf, { force = true }) end
    if vim.api.nvim_buf_is_valid(chat.ibuf) then pcall(vim.api.nvim_buf_delete, chat.ibuf, { force = true }) end
  end
  client.set(nil)
  for _, f in ipairs(live) do
    pcall(f.stop, f)
  end
  live = {}
  vim.cmd("stopinsert")
end

--- Answer thread.open by sending these events (functions of the conn), in order.
local function script(fake, events)
  fake:on("thread.open", function(p, conn)
    vim.schedule(function()
      for _, e in ipairs(events) do
        conn:event(e[1], vim.tbl_extend("keep", e[2], { key = p.key }))
      end
    end)
  end)
end

--- An `item` event's params: an assistant message, or another type.
local function item(seq, text, typ)
  return {
    "item",
    { seq = seq, item = { type = typ or "assistant_message", text = text, status = "completed", phase = "final" } },
  }
end

local function wait_lines(buf, want, what)
  T.wait(function() return vim.deep_equal(T.lines(buf), want) end, what or vim.inspect(want))
end

T.test("items, transitions, reset and replay land in order; meta and state set the bars", function()
  local fake = setup()
  script(fake, {
    item(1, "old 1"),
    { "reset", { seq = 4 } },
    { "meta", { seq = 2, title = "Fix it", machine = "box", ["local"] = false, link = "https://t3/x" } },
    item(3, "hello", "user_message"),
    { "state", { seq = 4, state = "needs_you", glyph = "◆", label = "NEEDS YOU", detail = "a question" } },
    { "transition", { seq = 5, state = "needs_you", label = "NEEDS YOU" } },
    item(6, "hi"),
  })
  local chat = t3.open({ thread = "t1", env = "L" })
  T.eq(chat.key, "L:t1")
  wait_lines(chat.tbuf, { "## › you", "", "hello", "", "", "  ── NEEDS YOU", "", "hi", "", "" })
  local open = fake:got("thread.open")[1].params
  T.eq(open, { key = "L:t1", history = 60 })
  T.match(vim.api.nvim_buf_get_name(chat.tbuf), "t3://box/Fix it$")
  local bar = vim.wo[vim.fn.bufwinid(chat.tbuf)].winbar
  T.match(bar, "NEEDS YOU")
  T.match(bar, "Fix it")
  T.match(bar, "box")
  T.match(bar, "a question")
  T.eq(vim.bo[chat.tbuf].modifiable, false)
  T.eq(vim.wo[vim.fn.bufwinid(chat.ibuf)].winbar, chat_mod.REPLY_BAR)
  -- opening it again shows the same chat
  T.eq(t3.open({ thread = "t1", env = "L" }), chat)
  T.eq(#fake:got("thread.open"), 1)
end)

T.test("without an env the local machine's id comes from status", function()
  local fake = setup()
  fake.envs = { { id = "far", label = "far", ["local"] = false }, { id = "L0", label = "here", ["local"] = true } }
  script(fake, { item(1, "x") })
  local chat = t3.open("t9")
  T.wait(function() return chat.key end, "the key")
  T.eq(chat.key, "L0:t9")
  wait_lines(chat.tbuf, { "x", "", "" })
end)

T.test(":w sends the text and the attachments, split out of the reply", function()
  local fake, _, dir = setup()
  script(fake, {})
  local img = dir .. "/shot.png"
  vim.fn.writefile({ "png" }, img)
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return #fake:got("thread.open") == 1 end, "open")
  vim.api.nvim_buf_set_lines(
    chat.ibuf,
    0,
    -1,
    false,
    { "look at this", "![screen](" .. img .. ")", "![gone](/nope/missing.png)", "", "thanks" }
  )
  vim.api.nvim_buf_call(chat.ibuf, function() vim.cmd("write") end)
  T.eq(T.lines(chat.ibuf), { "" }, "emptied")
  T.wait(function() return #fake:got("send") == 1 end, "the send")
  T.eq(fake:got("send")[1].params, {
    key = "L:t1",
    text = "look at this\n![gone](/nope/missing.png)\n\nthanks",
    files = { { path = img, name = "screen" } },
  })
  T.wait(function() return T.notified(notes, "sent with 1 attachment") end, "the note")
  -- text only: no files field
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "just text" })
  vim.api.nvim_buf_call(chat.ibuf, function() vim.cmd("write") end)
  T.wait(function() return #fake:got("send") == 2 end, "the second send")
  T.eq(fake:got("send")[2].params, { key = "L:t1", text = "just text" })
  -- inline tags are attachments too, and leave their text behind
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "see ![a](" .. img .. ") here", "![b](" .. img .. ")" })
  vim.api.nvim_buf_call(chat.ibuf, function() vim.cmd("write") end)
  T.wait(function() return #fake:got("send") == 3 end, "the third send")
  T.eq(
    fake:got("send")[3].params,
    { key = "L:t1", text = "see here", files = { { path = img, name = "a" }, { path = img, name = "b" } } }
  )
  -- :T3Attach puts the tag after the cursor's character, inline, cursor on its end
  vim.api.nvim_set_current_buf(chat.ibuf)
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "ab" })
  vim.api.nvim_win_set_cursor(0, { 1, 0 })
  t3.attach(img)
  local tag = "![shot.png](" .. img .. ")"
  T.eq(T.lines(chat.ibuf), { "a" .. tag .. "b" })
  T.eq(vim.api.nvim_win_get_cursor(0), { 1, 1 + #tag }) -- normal mode: on the char after the tag
  -- in insert mode (Ctrl+V): at the insert position, typing goes on right after the tag
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "" })
  _G.T3_ADD = function() require("t3.reply").add_attachment(chat, img, "shot.png") end
  vim.api.nvim_feedkeys(vim.keycode("Ahi <Cmd>lua T3_ADD()<CR>z"), "xt", false)
  T.eq(T.lines(chat.ibuf), { "hi " .. tag .. "z" })
end)

T.test("slash commands in the reply become requests", function()
  local fake = setup()
  script(fake, {})
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return #fake:got("thread.open") == 1 end, "open")
  for _, cmd in ipairs({ "/stop", "/settle", "/answer" }) do
    vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { cmd })
    vim.api.nvim_buf_call(chat.ibuf, function() vim.cmd("write") end)
  end
  T.wait(function() return #fake:got("questions") == 1 end, "questions")
  T.eq(#fake:got("stop"), 1)
  T.eq(#fake:got("settle"), 1)
  T.eq(fake:got("stop")[1].params, { key = "L:t1" })
  T.eq(#fake:got("send"), 0, "commands aren't sent as text")
end)

T.test("/v shows reasoning: the chat is drawn again, the cursor stays on its item", function()
  local fake = setup()
  script(fake, { item(1, "q", "user_message"), item(2, "deep", "reasoning"), item(3, "a"), item(4, "b"), item(5, "c") })
  local chat = t3.open({ thread = "t1", env = "L" })
  local plain = { "## › you", "", "q", "", "", "a", "", "", "b", "", "", "c", "", "" }
  wait_lines(chat.tbuf, plain)
  local win = vim.fn.bufwinid(chat.tbuf)
  vim.api.nvim_win_set_cursor(win, { 6, 0 })
  for _, cmd in ipairs({ "/v", "/verbose" }) do
    vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { cmd })
    vim.api.nvim_buf_call(chat.ibuf, function() vim.cmd("write") end)
    if cmd == "/v" then
      T.eq(chat.verbose, true)
      T.eq(
        T.lines(chat.tbuf),
        { "## › you", "", "q", "", "", "> *thinking:* deep", "", "a", "", "", "b", "", "", "c", "", "" }
      )
      T.eq(vim.api.nvim_win_get_cursor(win)[1], 8, "still on a")
      T.ok(T.notified(notes, "verbose on"))
    end
  end
  T.eq(T.lines(chat.tbuf), plain)
  T.eq(vim.api.nvim_win_get_cursor(win)[1], 6)
  T.eq(#fake:got("verbose"), 0, "nothing asked of the daemon")
  -- new items follow the setting
  chat_mod.set_verbose(chat, true)
  chat_mod.on_event(chat, "item", { key = "L:t1", seq = 6, item = { type = "reasoning", text = "more" } })
  T.eq(T.lines(chat.tbuf)[#T.lines(chat.tbuf) - 1], "> *thinking:* more")
end)

T.test("any other /name (a skill, the provider's command) is sent to the agent", function()
  local fake = setup()
  script(fake, {})
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return #fake:got("thread.open") == 1 end, "open")
  for _, cmd in ipairs({ "/simplify", "/code-review high", "/git:push" }) do
    vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { cmd })
    vim.api.nvim_buf_call(chat.ibuf, function() vim.cmd("write") end)
  end
  T.wait(function() return #fake:got("send") == 3 end, "the sends")
  T.eq(
    vim.tbl_map(function(f) return f.params.text end, fake:got("send")),
    { "/simplify", "/code-review high", "/git:push" }
  )
end)

T.test("completion: /skills, @files from the thread's machine, cached", function()
  local fake = setup()
  script(fake, {})
  local cm = require("t3.complete")
  cm.clear()
  fake:on("complete", function(p)
    if p.what == "files" then
      return {
        cwd = "/w/t1",
        items = {
          { word = "src/", kind = "dir" },
          { word = "src/main.rs", kind = "file" },
          { word = "README.md", kind = "file" },
        },
      }
    end
    return {
      items = {
        { word = "/simplify", kind = "skill", info = "Review the code", source = "user" },
        { word = "/stop", kind = "skill", source = "user" },
        { word = "$review", kind = "skill", source = "user" },
      },
    }
  end)
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return #fake:got("thread.open") == 1 end, "open")
  T.eq({ cm.context("/sim", 4) }, { "/", "sim", 0 })
  T.eq({ cm.context("see @src/ma", 11) }, { "@", "src/ma", 4 })
  T.eq({ cm.context("a@b", 3) }, {}, "not in a word")
  T.eq({ cm.context("x /y", 4) }, {}, "a command starts the line")
  local got
  T.ok(cm.fetch(chat, "commands", function(items) got = items end) == nil, "not cached yet")
  T.wait(function() return got ~= nil end, "the listing")
  T.eq(fake:got("complete")[1].params, { key = "L:t1", what = "commands" })
  local words = vim.tbl_map(function(i) return i.word end, cm.items("/", "", got))
  T.eq(
    words,
    { "/answer", "/stop", "/settle", "/open", "/verbose", "/v", "/more", "/simplify" },
    "ours first, no shadowed one"
  )
  T.eq(cm.items("/", "smpl", got)[1].word, "/simplify", "fuzzy")
  T.eq(cm.items("/", "smpl", got)[1].info, "Review the code")
  T.eq(vim.tbl_map(function(i) return i.word end, cm.items("$", "", got)), { "$review" })
  T.ok(cm.fetch(chat, "commands") ~= nil, "cached")
  T.eq(#fake:got("complete"), 1, "no second request")
  local files
  cm.fetch(chat, "files", function(items) files = items end)
  T.wait(function() return files ~= nil end, "the files")
  T.eq(
    vim.tbl_map(function(i) return i.word end, cm.items("@", "", files)),
    { "@src/", "@README.md" },
    "top level, folders first"
  )
  T.eq(cm.items("@", "main", files)[1].word, "@src/main.rs")
  -- the reply's omnifunc
  vim.api.nvim_set_current_buf(chat.ibuf)
  T.eq(vim.bo[chat.ibuf].omnifunc, "v:lua.require't3.complete'.omnifunc")
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "look at @mai" })
  vim.api.nvim_win_set_cursor(0, { 1, 12 })
  T.eq(cm.omnifunc(1, ""), 8)
  T.eq(cm.omnifunc(0, "@mai")[1].word, "@src/main.rs")
  -- typing opens the menu by itself
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "" })
  local seen
  vim.api.nvim_create_autocmd("CompleteChanged", {
    buffer = chat.ibuf,
    once = true,
    callback = function()
      seen = vim.tbl_map(function(i) return i.word end, vim.fn.complete_info({ "items" }).items)
    end,
  })
  -- (fed keys don't raise TextChangedI headless: refresh as it would)
  vim.api.nvim_feedkeys("i/smp" .. vim.keycode("<Cmd>lua require't3.complete'.refresh_current()<CR>"), "tx", false)
  T.wait(function() return seen ~= nil end, "the menu")
  T.eq(seen[1], "/simplify")
  vim.cmd("stopinsert")
end)

T.test("error codes become messages that say what to do", function()
  T.match(
    proto.message_for({ kind = "mode_denied", message = "refused" }),
    "run `t3code%-nvim login`, pick Full access"
  )
  local hinted =
    "x (t3code-nvim's sign-in allows less than this thread's mode: run `t3code-nvim login`, pick Full access)"
  T.eq(proto.message_for({ kind = "mode_denied", message = hinted }), hinted, "no second hint")
  T.match(proto.message_for({ kind = "need_login", message = "401" }), ":T3Login")
  T.eq(proto.message_for({ kind = "version", message = "x" }), "t3code-nvim was updated; restart Neovim")
  T.eq(proto.message_for({ kind = "t3", message = "boom", tool = "t3_thread_send" }), "t3_thread_send: boom")
  T.eq(proto.message_for({ kind = "transport", message = "down" }), "down")
  T.eq(proto.error_of({ code = -32001, message = "m" }).kind, "need_login")
  T.eq(proto.error_of({ code = -32700, message = "m" }).kind, "bad_request")
  T.eq(proto.error_of({ code = 1, message = "m" }).kind, "t3")
  T.eq(proto.error_of({ code = -32005, message = "m", data = { kind = "not_found" } }).kind, "not_found")

  local fake = setup()
  script(fake, { { "error", { seq = 1, msg = "T3 refused the token", code = "need_login" } } })
  fake:on("send", function() return nil, { code = -32004, message = "refused", data = { kind = "mode_denied" } } end)
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return T.notified(notes, "T3Login") end, "the need_login hint")
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "my draft" })
  vim.api.nvim_buf_call(chat.ibuf, function() vim.cmd("write") end)
  T.wait(function() return T.notified(notes, "pick Full access") end, "the mode hint")
  T.ok(T.notified(notes, "not sent"))
  T.eq(T.lines(chat.ibuf), { "my draft" }, "the draft comes back")
end)

T.test("questions are asked one by one and answered", function()
  local fake = setup()
  script(fake, {})
  fake:on("questions", function(p, conn, id)
    conn:event("questions", {
      key = p.key,
      seq = 7,
      requests = {
        {
          request_id = "r1",
          questions = {
            { id = "q1", header = "Pick", question = "Which?", options = { { label = "A" }, { label = "B" } } },
            { id = "q2", question = "Why?" },
          },
        },
      },
    })
    conn:reply(id)
    return Fake.NO_REPLY
  end)
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return #fake:got("thread.open") == 1 end, "open")
  vim.api.nvim_set_current_buf(chat.ibuf)
  t3.command("answer")
  T.answer_form({ "B" }, { "because" })
  T.wait(function() return #fake:got("answer") == 1 end, "the answer")
  T.eq(fake:got("answer")[1].params, { key = "L:t1", request_id = "r1", answers = { q1 = "B", q2 = "because" } })
end)

T.test("settled is announced unless the chat was opened to keep", function()
  local fake = setup()
  script(fake, { { "settled", { seq = 3 } } })
  local a = t3.open({ thread = "t1", env = "L" })
  local b = t3.open({ thread = "t2", env = "L", keep = true })
  T.wait(function() return a.settled end, "the settle")
  T.sleep(300)
  T.eq(b.settled, nil, "the kept chat ignores it")
  T.eq(#vim.tbl_filter(function(n) return n.msg == "t3: thread settled" end, notes), 1)
  T.ok(vim.api.nvim_buf_is_valid(a.tbuf), "the chat stays open")
end)

T.test("a not_found error marks the chat gone; a reset clears it", function()
  local fake = setup()
  script(fake, {
    { "meta", { seq = 1, title = "Old one", machine = "here", ["local"] = true } },
    {
      "error",
      {
        seq = 2,
        msg = "this thread is gone: T3 no longer has it (deleted?). The chat stopped following it.",
        code = "not_found",
      },
    },
  })
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return chat.gone end, "gone")
  local bar = vim.wo[vim.fn.bufwinid(chat.tbuf)].winbar
  T.match(bar, "GONE")
  T.match(bar, "Old one")
  T.ok(T.notified(notes, "this thread is gone"), "said once")
  chat_mod.handle(chat, "reset", { key = "L:t1", seq = 3 })
  T.eq(chat.gone, nil)
end)

T.test(":T3Settle on a thread with background work offers Stop and settle", function()
  local fake = setup()
  script(fake, { { "meta", { seq = 1, title = "Monitor deploy", machine = "here", ["local"] = true } } })
  local refusals = 2 -- the first settle, then once more while the stop lands
  fake:on("settle", function()
    if refusals > 0 then
      refusals = refusals - 1
      return nil,
        {
          code = -32006,
          data = { kind = "t3", tool = "t3_thread_organize" },
          message = "Thread x is still running background agents or commands, and settling would end them. Wait for them to finish, or press Stop, then settle.",
        }
    end
  end)
  local settle = require("t3.settle")
  settle.retry_ms = 20
  local asked
  local orig = vim.ui.select
  vim.ui.select = function(items, o, cb)
    asked = { items = items, prompt = o.prompt }
    cb(items[1])
  end
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return chat.meta end, "meta")
  vim.api.nvim_set_current_buf(chat.ibuf)
  t3.command("settle")
  T.wait(function() return #fake:got("settle") == 3 end, "settled after the stop")
  vim.ui.select = orig
  T.eq(asked.items, { "Stop and settle", "Leave it running" })
  T.match(asked.prompt, "Can't settle “Monitor deploy”: it still has background agents or commands running")
  T.eq(#fake:got("stop"), 1)
  T.ok(fake.frames[#fake.frames].method == "settle", "the stop came before the settles that worked")
  T.ok(not T.notified(notes, "settle:"), "no raw error")
end)

T.test("a settle refusal a stop can't clear just says why", function()
  local fake = setup()
  script(fake, {})
  fake:on(
    "settle",
    function()
      return nil,
        {
          code = -32006,
          data = { kind = "t3", tool = "t3_thread_organize" },
          message = "Thread x is waiting on an approval or question. Answer it before settling.",
        }
    end
  )
  local picked = false
  local orig = vim.ui.select
  vim.ui.select = function() picked = true end
  local chat = t3.open({ thread = "t1", env = "L" })
  vim.api.nvim_set_current_buf(chat.ibuf)
  t3.command("settle")
  T.wait(function() return T.notified(notes, "can't settle this thread: it is waiting on an approval") end, "why")
  vim.ui.select = orig
  T.ok(not picked, "nothing to offer")
  T.eq(#fake:got("stop"), 0)
end)

T.test("wiping the chat closes the thread", function()
  local fake = setup()
  script(fake, {})
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return #fake:got("thread.open") == 1 end, "open")
  vim.api.nvim_buf_delete(chat.tbuf, { force = true })
  T.wait(function() return #fake:got("thread.close") == 1 end, "close")
  T.eq(fake:got("thread.close")[1].params, { key = "L:t1" })
  T.eq(t3._chats()["L:t1"], nil)
  T.wait(function() return not vim.api.nvim_buf_is_valid(chat.ibuf) end, "the empty reply to go")
  -- with a draft, the reply stays (renamed) and a reopened chat can still :w
  local again = t3.open({ thread = "t1", env = "L" })
  vim.api.nvim_buf_set_lines(again.ibuf, 0, -1, false, { "draft" })
  vim.api.nvim_buf_delete(again.tbuf, { force = true })
  T.wait(function() return vim.api.nvim_buf_get_name(again.ibuf):find("closed") end, "the rename")
  local third = t3.open({ thread = "t1", env = "L" })
  T.match(vim.api.nvim_buf_get_name(third.ibuf), "t3%-reply://L:t1$")
  pcall(vim.api.nvim_buf_delete, again.ibuf, { force = true })
end)

T.test(":T3Login opens the URL the daemon reports", function()
  local fake = setup()
  local opened
  local orig = vim.ui.open
  vim.ui.open = function(u) opened = u end
  fake:on("login", function(_, conn)
    vim.schedule(
      function()
        conn:event("info", { msg = "Approve t3code-nvim in T3 (choose Full access): https://t3.test/oauth?x=1" })
      end
    )
    return Fake.NO_REPLY
  end)
  t3.login()
  T.wait(function() return opened end, "the browser")
  vim.ui.open = orig
  T.eq(opened, "https://t3.test/oauth?x=1")
  T.ok(T.notified(notes, "Approve t3code%-nvim"))
end)

T.test(":T3More puts older items on top", function()
  local fake = setup()
  script(fake, { item(1, "new") })
  fake:on("thread.more", function(p)
    if p.before == 0 then
      return {
        items = { item(0, "older 1")[2].item, item(0, "hmm", "reasoning")[2].item, item(0, "older 2")[2].item },
        first = 5,
      }
    end
    return { items = {}, first = 0 }
  end)
  local chat = t3.open({ thread = "t1", env = "L" })
  wait_lines(chat.tbuf, { "new", "", "" })
  t3.more(chat)
  wait_lines(chat.tbuf, { "older 1", "", "", "older 2", "", "", "new", "", "" })
  -- they are drawn again with the rest
  chat_mod.set_verbose(chat, true)
  T.eq(T.lines(chat.tbuf), { "older 1", "", "", "> *thinking:* hmm", "", "older 2", "", "", "new", "", "" })
  t3.more(chat)
  T.wait(function() return #fake:got("thread.more") == 2 end, "the second page")
  T.eq(fake:got("thread.more")[2].params.before, 5)
  T.wait(function() return T.notified(notes, "start of the thread") end, "the end")
end)

T.test("the cursor on the first line loads older lines, quietly at the start", function()
  local fake = setup()
  script(fake, { item(1, "new 1\nnew 2") })
  fake:on("thread.more", function(p)
    if p.before == 0 then return { items = { item(0, "older")[2].item }, first = 5 } end
    return { items = {}, first = 0 }
  end)
  local chat = t3.open({ thread = "t1", env = "L" })
  wait_lines(chat.tbuf, { "new 1", "new 2", "", "" })
  local win = vim.fn.bufwinid(chat.tbuf)
  vim.api.nvim_set_current_win(win)
  local function top()
    vim.api.nvim_win_set_cursor(win, { 1, 0 })
    vim.api.nvim_exec_autocmds("CursorMoved", { buffer = chat.tbuf })
  end
  vim.api.nvim_win_set_cursor(win, { 2, 0 })
  vim.api.nvim_exec_autocmds("CursorMoved", { buffer = chat.tbuf })
  T.eq(#fake:got("thread.more"), 0, "not off the top")
  top()
  wait_lines(chat.tbuf, { "older", "", "", "new 1", "new 2", "", "" })
  T.eq(vim.api.nvim_win_get_cursor(win)[1], 4, "the view stays put")
  top()
  T.wait(function() return chat.more_first == 0 end, "the start")
  top()
  T.eq(#fake:got("thread.more"), 2, "nothing past the start")
  T.ok(not T.notified(notes, "start of the thread"), "no notice when automatic")
end)

T.test("the winbar shows the connection when it isn't up", function()
  local fake, c = setup()
  script(fake, {})
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return c.state == "up" end, "up")
  fake:stop()
  T.wait(
    function() return vim.wo[vim.fn.bufwinid(chat.tbuf)].winbar:find("connecting", 1, true) ~= nil end,
    "a reconnecting winbar"
  )
end)

T.test("a send that can't reach the daemon gives the draft back", function()
  local fake, c = setup()
  script(fake, {})
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return c.state == "up" end, "up")
  fake:stop()
  T.wait(function() return c.state ~= "up" end, "the drop")
  c.timeout_ms = 200
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "my words", "more" })
  vim.api.nvim_buf_call(chat.ibuf, function() vim.cmd("write") end)
  T.eq(T.lines(chat.ibuf), { "" })
  T.wait(function() return T.notified(notes, "not sent") end, "the failure", 3000)
  T.eq(T.lines(chat.ibuf), { "my words", "more" })
end)

T.test("an unsent reply is kept on disk and comes back when the chat is made again", function()
  local fake = setup()
  script(fake, {})
  local unsent = require("t3.unsent")
  local file = unsent.file_for("L:t1")
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return #fake:got("thread.open") == 1 end, "open")
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "half a thought", "" })
  vim.api.nvim_exec_autocmds("TextChanged", { buffer = chat.ibuf })
  T.wait(function() return vim.fn.filereadable(file) == 1 end, "the file")
  T.eq(unsent.keys()["L:t1"], true, "the list marks it")
  -- what's typed right before the chat goes is saved too (as on quitting Neovim)
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "a whole thought" })
  vim.api.nvim_buf_delete(chat.tbuf, { force = true })
  T.wait(
    function() return not vim.api.nvim_buf_is_valid(chat.ibuf) or vim.api.nvim_buf_get_name(chat.ibuf):find("closed") end,
    "the old reply set aside"
  )
  if vim.api.nvim_buf_is_valid(chat.ibuf) then vim.api.nvim_buf_delete(chat.ibuf, { force = true }) end
  local again = t3.chat_for("L:t1")
  T.ok(again ~= chat, "a new chat")
  T.eq(T.lines(again.ibuf), { "a whole thought" })
  T.eq(vim.bo[again.ibuf].modified, false)
  -- sent: the file goes
  vim.api.nvim_buf_call(again.ibuf, function() vim.cmd("write") end)
  T.eq(vim.fn.filereadable(file), 1, "kept while the send is on its way")
  T.wait(function() return #fake:got("send") == 1 end, "the send")
  T.wait(function() return vim.fn.filereadable(file) == 0 end, "the file gone")
  T.eq(unsent.keys()["L:t1"], nil, "no longer marked")
end)

T.test("an unsent reply whose send fails stays on disk", function()
  local fake, c = setup()
  script(fake, {})
  local file = require("t3.unsent").file_for("L:t1")
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return c.state == "up" end, "up")
  fake:on("send", function() return nil, { code = -32004, message = "refused", data = { kind = "mode_denied" } } end)
  vim.api.nvim_buf_set_lines(chat.ibuf, 0, -1, false, { "my words" })
  vim.api.nvim_buf_call(chat.ibuf, function() vim.cmd("write") end)
  T.wait(function() return T.notified(notes, "not sent") end, "the failure")
  T.eq(T.lines(chat.ibuf), { "my words" })
  T.eq(require("t3.unsent").load("L:t1"), { "my words" })
end)

T.test(":T3 without an env: signed out says so", function()
  local fake = setup()
  fake:on("status", function() return { version = "0.2.0+100", envs = {}, signed_in = false } end)
  local chat = t3.open({ thread = "t1", env = "" })
  T.wait(function() return T.notified(notes, "T3Login") end, "the need_login message")
  T.eq(chat.key, nil)
  T.eq(#fake:got("thread.open"), 0)
end)

T.test(":T3 without an env before the daemon knows the machines waits for envs", function()
  local fake = setup()
  fake:on("status", function() return { version = "0.2.0+100", envs = {} } end)
  fake:on("list.sub", function(_, conn)
    vim.defer_fn(function()
      conn:event("threads", { full = {} })
      conn:event("envs", { envs = { { id = "L7", label = "here", ["local"] = true } } })
    end, 50)
  end)
  script(fake, {})
  local chat = t3.open({ thread = "t1" })
  T.wait(function() return chat.key end, "the key")
  T.eq(chat.key, "L7:t1")
  T.wait(function() return #fake:got("list.unsub") == 1 end, "the unsub")
end)

T.test(":T3 twice without an env: one chat, the other cleaned up", function()
  local fake = setup()
  fake.envs = { { id = "L", label = "here", ["local"] = true } }
  script(fake, {})
  local first = t3.open({ thread = "t1", env = "L" })
  local win = vim.api.nvim_get_current_win()
  vim.cmd("tabnew")
  local tabwin = vim.api.nvim_get_current_win()
  local loser = t3.open({ thread = "t1" })
  T.wait(function() return loser.closed end, "the loser to go")
  T.ok(not vim.api.nvim_buf_is_valid(loser.tbuf) and not vim.api.nvim_buf_is_valid(loser.ibuf), "buffers gone")
  T.eq(vim.api.nvim_win_get_buf(tabwin), first.tbuf, "shown where it was asked for")
  T.eq(#fake:got("thread.open"), 1)
  T.ok(vim.api.nvim_win_is_valid(win))
  vim.cmd("tabclose!")
end)

T.test("a secret card: a session is offered first, the value is read masked and never lands in a buffer", function()
  local fake = setup()
  script(fake, {})
  local secret = require("t3.secret")
  local VALUE = "hunter2-nvim"
  local has_session = false
  fake:on("questions", function(p, conn, id)
    conn:event("questions", {
      key = p.key,
      seq = 7,
      requests = {},
      secrets = { { item_id = "card-1", thread_id = "t1", label = "Deploy key" } },
    })
    conn:reply(id)
    return Fake.NO_REPLY
  end)
  local function need()
    return nil,
      {
        code = proto.CODES.need_secrets_login,
        message = "answering secret requests needs t3code-nvim's own T3 session",
        data = { kind = "need_secrets_login" },
      }
  end
  fake:on("secret.card", function(p)
    if not has_session then return need() end
    return {
      item_id = p.item_id,
      thread_id = p.thread_id,
      label = "Deploy key",
      reason = "for the deploy",
      url = "https://example.com/keys",
      status = "pending",
    }
  end)
  fake:on("login", function(p)
    if p.secrets then has_session = true end
    return {}
  end)
  local prompts, confirms = {}, {}
  local orig = { secret.read_secret, secret.read_plain, secret.confirm }
  secret.read_secret = function(prompt)
    table.insert(prompts, prompt)
    return VALUE
  end
  secret.confirm = function(msg)
    table.insert(confirms, msg)
    return 1
  end

  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return #fake:got("thread.open") == 1 end, "open")
  vim.api.nvim_set_current_buf(chat.ibuf)
  t3.command("answer")
  -- no session: offered, created, the card read again
  T.wait(function() return #fake:got("secret.card") == 2 end, "the card, after the login")
  T.eq(fake:got("login")[1].params, { secrets = true, env = "L" })
  T.match(confirms[1], "own T3 session")
  -- the card float shows what it is for; the value isn't in it
  T.wait(function() return vim.api.nvim_win_get_config(0).relative ~= "" end, "the card float")
  local buf = vim.api.nvim_get_current_buf()
  local shown = table.concat(T.lines(buf), "\n")
  T.match(shown, "Deploy key")
  T.match(shown, "for the deploy")
  T.match(shown, "https://example.com/keys")
  vim.api.nvim_feedkeys(vim.api.nvim_replace_termcodes("<CR>", true, false, true), "x", false)
  T.wait(function() return #fake:got("secret.answer") == 1 end, "the answer")
  T.eq(
    fake:got("secret.answer")[1].params,
    { key = "L:t1", item_id = "card-1", thread_id = "t1", answer = { type = "save", secret = VALUE } }
  )
  T.eq(prompts, { "Deploy key: " })
  T.wait(function() return T.notified(notes, "secret saved") end, "saved")
  -- typed at the prompt only: no buffer holds it
  for _, b in ipairs(vim.api.nvim_list_bufs()) do
    if vim.api.nvim_buf_is_loaded(b) then
      T.ok(not table.concat(T.lines(b), "\n"):find(VALUE, 1, true), "buffer " .. b .. " holds the value")
    end
  end
  secret.read_secret, secret.read_plain, secret.confirm = orig[1], orig[2], orig[3]
end)

T.test("a secret card with fields asks each; an empty one cancels; d declines", function()
  local fake = setup()
  script(fake, {})
  local secret = require("t3.secret")
  fake:on(
    "secret.card",
    function(p)
      return {
        item_id = p.item_id,
        thread_id = p.thread_id,
        label = "Login",
        reason = "r",
        status = "pending",
        fields = {
          { name = "user", label = "User", secret = false },
          { name = "pass", label = "Password", secret = true },
        },
      }
    end
  )
  local orig = { secret.read_secret, secret.read_plain, secret.confirm }
  local answers = { "me@x.org", "" }
  local asked = {}
  secret.read_plain = function(p)
    table.insert(asked, "plain " .. p)
    return table.remove(answers, 1)
  end
  secret.read_secret = function(p)
    table.insert(asked, "secret " .. p)
    return table.remove(answers, 1)
  end
  secret.confirm = function() return 1 end
  local chat = t3.open({ thread = "t1", env = "L" })
  T.wait(function() return #fake:got("thread.open") == 1 end, "open")
  secret.run(chat, { { item_id = "c2", thread_id = "t1" } })
  T.wait(function() return #fake:got("secret.card") == 1 end, "card")
  T.sleep(50)
  local enter = vim.api.nvim_replace_termcodes("<CR>", true, false, true)
  vim.api.nvim_feedkeys(enter, "x", false)
  T.eq(asked, { "plain User: ", "secret Password: " })
  T.ok(T.notified(notes, "nothing sent"), "an empty value cancels")
  T.eq(#fake:got("secret.answer"), 0)
  answers = { "me@x.org", "pw" }
  vim.api.nvim_feedkeys(enter, "x", false)
  T.wait(function() return #fake:got("secret.answer") == 1 end, "sent")
  T.eq(fake:got("secret.answer")[1].params.answer, { type = "save", values = { user = "me@x.org", pass = "pw" } })
  -- another card, declined
  secret.run(chat, { { item_id = "c3", thread_id = "t1" } })
  T.wait(function() return #fake:got("secret.card") == 2 end, "card 2")
  T.sleep(50)
  vim.api.nvim_feedkeys("d", "x", false)
  T.wait(function() return #fake:got("secret.answer") == 2 end, "declined")
  T.eq(fake:got("secret.answer")[2].params.answer, { type = "decline" })
  secret.read_secret, secret.read_plain, secret.confirm = orig[1], orig[2], orig[3]
end)

T.run()
