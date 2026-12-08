-- t3code.nvim: a T3 Code thread as two buffers.
--   top:    the transcript (markdown drawn by t3.render, read-only, follows the thread live)
--   bottom: your reply (a normal buffer: edit as usual, :w sends it)
-- Everything T3 (sign-in, linked machines, polling) lives in the t3code-nvim daemon (`t3code-nvim serve`),
-- which this talks to over its socket (t3.client). This only draws.
--
-- Modules: client (the socket), proto (names, errors, versions), chat (transcript), reply
-- (the reply buffer), ask (questions), image (kitty images), list (the thread list) and app
-- (the T3 tab: list, chat and reply windows; `:T3` with no arguments).
local client = require("t3.client")
local proto = require("t3.proto")
local chat_mod = require("t3.chat")
local reply = require("t3.reply")

local M = {}

local chats = {} -- buffer number (transcript or input) -> chat
local by_key = {} -- key -> chat

--- The t3code-nvim binary: $T3CODE_NVIM_BIN, the repo's release build, its debug build, or `t3code-nvim` on PATH.
M.bin = client.bin

local listening -- the shared client's global handlers are installed

local function conn()
  local c = client.get()
  if listening ~= c then
    listening = c
    c:on_status(function()
      for _, chat in pairs(by_key) do
        chat_mod.redraw_bars(chat)
      end
    end)
    -- messages about no thread shown here (login, machines, other threads)
    c:on("info", function(p)
      vim.notify("t3: " .. p.msg, vim.log.levels.INFO)
      local url = M._login_pending and p.msg:match("(https?://%S+)")
      if url then
        M._login_pending = false
        pcall(vim.ui.open, url)
      end
    end)
    c:on(
      "error",
      function(p)
        vim.notify("t3: " .. proto.message_for({ kind = p.code, message = p.msg, tool = p.tool }), vim.log.levels.ERROR)
      end
    )
  end
  return c
end

M.conn = conn

local function find_local(envs)
  for _, e in ipairs(type(envs) == "table" and envs or {}) do
    if e["local"] then return e.id end
  end
end

--- The local environment's id. The daemon's `status` has it once T3's environment list is
--- read; a daemon T3 refuses says so (`signed_in: false` → need_login). Before the list is
--- read, the list subscription's `envs` event brings it (or, past 10 s, an error).
local function local_env(c, cb)
  c:request("status", nil, function(err, st)
    if err then return cb(nil, err) end
    if type(st) == "table" and st.signed_in == false then
      return cb(nil, { kind = "need_login", message = "T3 refused t3code-nvim's sign-in" })
    end
    local id = find_local(st and st.envs)
    if id then return cb(id) end
    local done, off_envs, off_err = false, nil, nil
    local function finish(v, e)
      if done then return end
      done = true
      off_envs()
      off_err()
      c:request("list.unsub", nil, function() end)
      cb(v, e)
    end
    off_envs = c:on("envs", function(p)
      local found = find_local(p.envs)
      if found then finish(found) end
    end)
    off_err = c:on("error", function(p)
      if p.code == "need_login" or p.code == "transport" then finish(nil, { kind = p.code, message = p.msg }) end
    end)
    c:request("list.sub", { all = false }, function(e)
      if e then finish(nil, e) end
    end)
    vim.defer_fn(
      function()
        finish(nil, { kind = "transport", message = "the daemon doesn't know this machine yet (is T3 running?)" })
      end,
      10000
    )
  end)
end

local function subscribe(chat)
  by_key[chat.key] = chat
  pcall(vim.api.nvim_buf_set_name, chat.ibuf, "t3-reply://" .. chat.key)
  require("t3.unsent").restore(chat)
  chat.client:open(chat.key, { history = 60 }, function(method, ev) chat_mod.on_event(chat, method, ev) end)
end

--- Show a chat in `win` (default: the current one), its reply below.
local function show(chat, win)
  win = (win and vim.api.nvim_win_is_valid(win)) and win or vim.api.nvim_get_current_win()
  vim.api.nvim_win_set_buf(win, chat.tbuf)
  local iwin = vim.fn.bufwinid(chat.ibuf)
  if iwin == -1 then
    vim.api.nvim_set_current_win(win)
    vim.cmd("botright 8split")
    vim.api.nvim_win_set_buf(0, chat.ibuf)
  else
    vim.api.nvim_set_current_win(iwin)
  end
  chat_mod.redraw_bars(chat)
end

--- Throw away a chat that never followed anything (it lost a race to `other`): its windows
--- show `other` instead (the reply's window closes), then its buffers go.
local function discard(chat, other)
  chat.closed = true
  chats[chat.tbuf], chats[chat.ibuf] = nil, nil
  for _, w in ipairs(vim.fn.win_findbuf(chat.ibuf)) do
    if #vim.api.nvim_list_wins() > 1 then pcall(vim.api.nvim_win_close, w, true) end
  end
  for _, w in ipairs(vim.fn.win_findbuf(chat.tbuf)) do
    pcall(vim.api.nvim_win_set_buf, w, other.tbuf)
  end
  for _, b in ipairs({ chat.ibuf, chat.tbuf }) do
    if vim.api.nvim_buf_is_valid(b) then pcall(vim.api.nvim_buf_delete, b, { force = true }) end
  end
end

local more_at_top -- below, with :T3More

--- Register a new chat's buffers and what happens when its transcript is wiped.
local function track(chat)
  chats[chat.tbuf], chats[chat.ibuf] = chat, chat
  more_at_top(chat)
  vim.api.nvim_create_autocmd("BufWipeout", {
    buffer = chat.tbuf,
    callback = function()
      require("t3.unsent").save(chat) -- before it's closed: what's typed now stays on disk
      chat.closed = true
      chats[chat.tbuf] = nil
      if chat.ibuf then chats[chat.ibuf] = nil end
      if chat.key and by_key[chat.key] == chat then
        by_key[chat.key] = nil
        chat.client:close_thread(chat.key)
      end
      -- the reply goes too, unless it holds a draft: that stays, under another name, so a
      -- reopened chat can name its own reply buffer
      local ibuf = chat.ibuf
      vim.schedule(function()
        if not (ibuf and vim.api.nvim_buf_is_valid(ibuf)) then return end
        local text = table.concat(vim.api.nvim_buf_get_lines(ibuf, 0, -1, false), "\n")
        if vim.trim(text) == "" then
          pcall(vim.api.nvim_buf_delete, ibuf, { force = true })
        else
          pcall(vim.api.nvim_buf_set_name, ibuf, vim.api.nvim_buf_get_name(ibuf) .. " (closed " .. ibuf .. ")")
        end
      end)
    end,
  })
end

local function alive(chat)
  return chat and not chat.closed and vim.api.nvim_buf_is_valid(chat.tbuf) and vim.api.nvim_buf_is_valid(chat.ibuf)
end

--- Follow an unfollowed chat again (the app evicted it): its transcript is replayed from the
--- start, so it is emptied first.
local function resume(chat)
  if not chat.unfollowed then return end
  chat.unfollowed = false
  chat_mod.clear(chat)
  subscribe(chat)
end

--- Stop following a chat but keep its buffers (and the reply's draft); `M.chat_for` or
--- `M.open` follows it again, replaying its transcript.
function M.unfollow(chat)
  if not chat.key or chat.unfollowed then return end
  chat.unfollowed = true
  chat.client:close_thread(chat.key)
end

--- The chat for `key`, made (buffers only, no windows) and followed if there is none yet;
--- an unfollowed one is followed again.
function M.chat_for(key)
  local existing = by_key[key]
  if alive(existing) then
    resume(existing)
    return existing
  end
  local env, thread = proto.split_key(key)
  local chat = { thread = thread, env = env, key = key, client = conn() }
  chat_mod.create(chat, false)
  reply.create(chat, M.command, false)
  track(chat)
  subscribe(chat)
  return chat
end

--- The chat a buffer belongs to (transcript or reply), if any.
function M.chat_of(buf) return chats[buf] end

--- Open a thread. opts: { thread, env?, key?, keep? }
---   key        "<env>:<thread>" instead of thread + env; with neither env nor key, this machine
---   keep       it was opened on purpose while settled: don't announce `settled`
function M.open(opts)
  if type(opts) == "string" then opts = { thread = opts } end
  local env, thread = opts.env, opts.thread
  if env == "" then env = nil end
  if opts.key then
    env, thread = proto.split_key(opts.key)
  end
  if not thread or thread == "" then return vim.notify("t3: which thread?", vim.log.levels.ERROR) end
  local key = env and proto.key(env, thread) or nil
  local existing = key and by_key[key]
  if alive(existing) then
    resume(existing)
    show(existing)
    vim.cmd("startinsert")
    return existing
  end

  local c = conn()
  local origin = vim.api.nvim_get_current_win()
  local chat = { thread = thread, env = env, key = key, keep = opts.keep, client = c }
  chat_mod.create(chat)
  reply.create(chat, M.command)
  track(chat)

  chat_mod.redraw_bars(chat)
  if key then
    subscribe(chat)
  else
    local_env(c, function(id, err)
      if not id then return vim.notify("t3: " .. proto.message_for(err), vim.log.levels.ERROR) end
      if chat.closed then return end
      local k = proto.key(id, thread)
      local other = by_key[k]
      if other and other ~= chat then
        -- opened meanwhile (or before, without an env): show that one where this was asked for
        local win = vim.fn.bufwinid(chat.tbuf)
        discard(chat, other)
        resume(other)
        return show(other, win ~= -1 and win or origin)
      end
      chat.env, chat.key = id, k
      subscribe(chat)
    end)
  end
  vim.cmd("startinsert")
  return chat
end

local function current()
  local chat = chats[vim.api.nvim_get_current_buf()]
  if not chat then vim.notify("t3: not in a T3 chat", vim.log.levels.WARN) end
  return chat
end

--- The chat, or the new thread's draft, the current buffer belongs to (for attachments).
local function current_or_draft()
  local app = package.loaded["t3.app"]
  local d = app and app.draft_of(vim.api.nvim_get_current_buf())
  return d or current()
end

--- :T3Attach <file>
function M.attach(path)
  local chat = current_or_draft()
  if not chat then return end
  path = vim.fn.fnamemodify(vim.fn.expand(path), ":p")
  if vim.fn.filereadable(path) == 0 then return vim.notify("t3: no such file: " .. path, vim.log.levels.ERROR) end
  reply.add_attachment(chat, path)
end

--- :T3Paste (the clipboard's image)
function M.paste()
  local chat = current_or_draft()
  if not chat then return end
  local ok, err = reply.paste_image(chat)
  if err then return vim.notify("t3: " .. err, vim.log.levels.ERROR) end
  if not ok then vim.notify("t3: no image on the clipboard", vim.log.levels.WARN) end
end

local function report(what)
  return function(err)
    if err then vim.notify("t3: " .. what .. ": " .. proto.message_for(err), vim.log.levels.ERROR) end
  end
end

--- A chat command (:T3Answer, :T3Stop, …, or `/name` in the reply).
function M.command(name, chat)
  chat = chat or current()
  if not chat then return end
  if name == "open" then
    local link = chat.meta and chat.meta.link
    if link and link:match("^https?://") then
      vim.ui.open(link)
    else
      vim.notify("t3: no web link", vim.log.levels.WARN)
    end
    return
  end
  if not chat.key then return vim.notify("t3: not connected to the thread yet", vim.log.levels.WARN) end
  local c, key = chat.client, chat.key
  if name == "answer" then
    c:request("questions", { key = key }, report("questions"))
  elseif name == "settle" then
    require("t3.settle").settle(c, key, chat.meta and chat.meta.title)
  elseif name == "stop" then
    c:request(name, { key = key }, report(name))
  elseif name == "v" or name == "verbose" then
    chat_mod.set_verbose(chat, not chat.verbose)
    vim.notify("t3: verbose " .. (chat.verbose and "on" or "off"), vim.log.levels.INFO)
  elseif name == "more" then
    M.more(chat)
  else
    vim.notify("t3: unknown command /" .. name, vim.log.levels.WARN)
  end
end

--- :T3Term [thread]: the thread's terminal session (t3.term). No argument: the chat you're
--- in, or the list's thread under the cursor.
function M.term(arg)
  local term = require("t3.term")
  local list = package.loaded["t3.list"]
  local chat = chats[vim.api.nvim_get_current_buf()]
  local key
  if arg and arg ~= "" then
    key = term.key_of(arg, list and list.envs or {}, chat and chat.key and chat.key:match("^([^:]+):"))
  elseif chat then
    key = chat.key
  elseif list and list.buf == vim.api.nvim_get_current_buf() then
    key = list.current_key()
  end
  if not key then return vim.notify("t3: no thread here (:T3Term <thread>)", vim.log.levels.WARN) end
  term.open(chat and chat.client or conn(), key)
end

--- :T3More: older history above what the chat shows. `auto` (the cursor reached the top):
--- quietly, and nothing at the start of the thread.
function M.more(chat, auto)
  chat = chat or current()
  if not chat or not chat.key or chat.more_loading then return end
  if chat.more_first == 0 then
    if not auto then vim.notify("t3: that's the start of the thread", vim.log.levels.INFO) end
    return
  end
  chat.more_loading = true
  local gen = chat.more_gen
  chat.client:request("thread.more", { key = chat.key, before = chat.more_first or 0 }, function(err, res)
    if chat.more_gen ~= gen then return end -- the transcript was replayed since
    chat.more_loading = nil
    if err then return report("more")(err) end
    chat.more_first = res.first or 0
    if #(res.items or {}) == 0 then
      if not auto then vim.notify("t3: that's the start of the thread", vim.log.levels.INFO) end
      return
    end
    if chat_mod.add_older(chat, res.items) == 0 and not auto then
      vim.notify("t3: nothing to show on that page (reasoning is hidden; /v shows it)", vim.log.levels.INFO)
    end
  end)
end

--- The cursor on a chat's first line loads the page before it.
function more_at_top(chat)
  vim.api.nvim_create_autocmd("CursorMoved", {
    buffer = chat.tbuf,
    callback = function()
      if chat.closed or chat.unfollowed or not chat.key then return end
      if vim.api.nvim_win_get_cursor(0)[1] ~= 1 then return end
      local buf = chat.tbuf
      if vim.api.nvim_buf_line_count(buf) == 1 and vim.api.nvim_buf_get_lines(buf, 0, 1, false)[1] == "" then return end
      M.more(chat, true)
    end,
  })
end

--- :T3Login: the daemon runs T3's sign-in; its URL (an `info` event) opens in the browser.
--- :T3Login secrets: instead, create t3code-nvim's own T3 session, which answering secret
--- requests needs (no browser): on this machine, or from a chat, on its thread's machine (a
--- linked one's is issued there over ssh).
function M.login(what)
  if what == "secrets" then
    local chat = chats[vim.api.nvim_get_current_buf()]
    local env = chat and chat.key and proto.split_key(chat.key) or nil
    return conn():request("login", { secrets = true, env = env }, function(err)
      if err then vim.notify("t3: login: " .. proto.message_for(err), vim.log.levels.ERROR) end
    end, { timeout_ms = 90 * 1000 })
  end
  M._login_pending = true
  conn():request("login", nil, function(err)
    M._login_pending = false
    if err then return vim.notify("t3: login: " .. proto.message_for(err), vim.log.levels.ERROR) end
    -- a list refused for want of a sign-in subscribes again
    local list = package.loaded["t3.list"]
    if list and list.attached and list.need_login then list.subscribe() end
  end, { timeout_ms = 15 * 60 * 1000 })
end

--- The T3 app (t3.app): the thread list, a chat and its reply in one tab. opts: { main? }
--- (`main`, or $T3CODE_NVIM_ROLE=main: this Neovim is the daemon's `main` client, the T3 tab's, and
--- the app takes the whole tab).
function M.app(opts) return require("t3.app").start(opts) end

M._chats = function() return by_key end

return M
