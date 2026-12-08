-- Answer an agent's secret requests (T3's `request_secret` card): a token, a password, a
-- PIN only you have. The value goes to T3's secret store; the agent gets a one-use
-- reference (or a file it reads in a command), never the value.
--
-- A card is shown in a read-only float (what it is for, its sign-in page, the values it
-- wants). The values themselves are never typed into a buffer: they are read at the command
-- line with inputsecret() (masked, kept out of history, undo, registers and swap files) and
-- sent straight to the daemon, which hands them to T3.
--   <CR>  enter the value(s) and send      o  open the sign-in page
--   d     decline (the agent goes on without it)      q  later (A asks again)
--
-- T3 answers these over its WebSocket RPC, which refuses t3code-nvim's MCP sign-in, so the
-- daemon uses a session of its own (`login{secrets}`, `t3code-nvim login --secrets`), one per
-- machine: a linked machine's card goes to that machine's T3 over ssh, with a session issued
-- there. Without one you are offered to create it first.
local proto = require("t3.proto")

local S = {}

local api = vim.api

--- How a value is read; tests replace these.
S.read_secret = function(prompt) return vim.fn.inputsecret(prompt) end
S.read_plain = function(prompt) return vim.fn.input({ prompt = prompt, cancelreturn = "" }) end
S.confirm = function(msg, choices, default) return vim.fn.confirm(msg, choices, default) end

local function notify(msg, level) vim.notify("t3: " .. msg, level or vim.log.levels.INFO) end

local function wrap(text, width)
  local out = {}
  for para in ((text or "") .. "\n"):gmatch("(.-)\n") do
    local line = ""
    for word in para:gmatch("%S+") do
      if line == "" then
        line = word
      elseif vim.fn.strdisplaywidth(line .. " " .. word) <= width then
        line = line .. " " .. word
      else
        table.insert(out, line)
        line = word
      end
    end
    table.insert(out, line)
  end
  while #out > 0 and out[#out] == "" do
    table.remove(out)
  end
  return out
end

--- The card as markdown lines.
function S.lines(card, width)
  local l = { "# " .. (card.label or "a secret"), "" }
  for _, x in ipairs(wrap(card.reason, width)) do
    table.insert(l, x)
  end
  if card.url then
    table.insert(l, "")
    table.insert(l, "Get it here (`o`): " .. card.url)
  end
  table.insert(l, "")
  if #(card.fields or {}) > 0 then
    table.insert(l, "It asks for:")
    for _, f in ipairs(card.fields) do
      local how = f.secret == false and "shown as you type" or "hidden"
      table.insert(
        l,
        "- " .. f.label .. " (" .. how .. ")" .. (f.placeholder and (" — e.g. " .. f.placeholder) or "")
      )
    end
  elseif card.placeholder then
    table.insert(l, "Looks like: " .. card.placeholder)
  end
  if card.delivery == "file" then
    table.insert(l, "")
    table.insert(l, "The agent gets it as a file to use in commands.")
  end
  table.insert(l, "")
  table.insert(
    l,
    "> Typed at the prompt below, never into a buffer; it goes to T3's secret store and the agent never sees it."
  )
  return l
end

--- Ask for each value the card wants: {secret = v} or {values = {name = v}}, or nil when a
--- prompt was left empty (cancelled).
function S.prompt(card)
  local fields = card.fields or {}
  if #fields == 0 then
    local v = S.read_secret((card.label or "secret") .. ": ")
    if not v or vim.trim(v) == "" then return nil end
    return { type = "save", secret = v }
  end
  local values = {}
  for _, f in ipairs(fields) do
    local read = f.secret == false and S.read_plain or S.read_secret
    local v = read(f.label .. ": ")
    if not v or vim.trim(v) == "" then return nil end
    values[f.name] = v
  end
  return { type = "save", values = values }
end

--- Run `call(done)`; if the daemon says it has no session for secrets on the machine of `key`'s
--- thread, offer to create one there and run it again. `done(err, res)` gets the final outcome.
function S.with_session(client, key, call, done)
  call(function(err, res)
    if not (err and err.kind == "need_secrets_login") then return done(err, res) end
    -- the daemon says which machine's T3 wants one (this one's, or a linked one's over ssh)
    local why = tostring(err.message or "")
    if why == "" then why = "answering secret requests needs t3code-nvim's own T3 session" end
    local ok = S.confirm(
      why:sub(1, 1):upper()
        .. why:sub(2)
        .. ".\n\nCreate it now? It lasts 30 days and is listed in that T3's Settings → Access.",
      "&Create\n&Not now",
      1
    )
    if ok ~= 1 then return done(err) end
    local env = proto.split_key(key)
    client:request("login", { secrets = true, env = env }, function(lerr)
      if lerr then return done(lerr) end
      call(done)
    end, { timeout_ms = 90 * 1000 })
  end)
end

--- Show one card and act on it; `next()` goes on to the following one (not after `q`).
function S.card(chat, card, next)
  local W = math.max(40, math.min(84, vim.o.columns - 8))
  local lines = S.lines(card, W - 2)
  local buf = api.nvim_create_buf(false, true)
  vim.bo[buf].bufhidden = "wipe"
  api.nvim_buf_set_lines(buf, 0, -1, false, lines)
  vim.bo[buf].modifiable = false
  vim.bo[buf].filetype = "markdown"
  local H = math.min(#lines + 1, math.max(6, vim.o.lines - 8))
  local win = api.nvim_open_win(buf, true, {
    relative = "editor",
    width = W,
    height = H,
    row = math.max(0, math.floor((vim.o.lines - H) / 2) - 1),
    col = math.floor((vim.o.columns - W) / 2),
    border = "rounded",
    style = "minimal",
    zindex = 50,
    title = " secret request ",
    title_pos = "left",
    footer = " <CR> enter · " .. (card.url and "o open page · " or "") .. "d decline · q later ",
    footer_pos = "right",
  })
  vim.wo[win].wrap = true
  vim.wo[win].linebreak = true
  vim.wo[win].conceallevel = 2
  local busy = false
  local function close()
    if api.nvim_win_is_valid(win) then api.nvim_win_close(win, true) end
  end
  local key = { key = chat.key, item_id = card.item_id, thread_id = card.thread_id }
  local function send(answer, done_msg)
    busy = true
    S.with_session(
      chat.client,
      chat.key,
      function(cb) chat.client:request("secret.answer", vim.tbl_extend("force", key, { answer = answer }), cb) end,
      function(err)
        busy = false
        answer = nil -- drop our reference to the value
        if err then
          notify("secret: " .. proto.message_for(err), vim.log.levels.ERROR)
          if err.kind ~= "need_secrets_login" and err.kind ~= "transport" then close() end
          return
        end
        close()
        notify(done_msg)
        next()
      end
    )
  end
  local function map(lhs, fn)
    vim.keymap.set("n", lhs, function()
      if not busy then fn() end
    end, { buffer = buf, nowait = true, silent = true })
  end
  map("<CR>", function()
    local answer = S.prompt(card)
    vim.cmd("redraw") -- clear the prompt line
    if not answer then return notify("nothing sent (an empty value cancels)") end
    send(answer, "secret saved: " .. (card.label or "") .. " (the agent gets a reference, not the value)")
  end)
  map("d", function()
    if
      S.confirm(
        'Decline "' .. (card.label or "this") .. '"? The agent is told to go on without it.',
        "&Decline\n&Cancel",
        2
      ) ~= 1
    then
      return
    end
    send({ type = "decline" }, "secret request declined")
  end)
  map("o", function()
    if card.url then vim.ui.open(card.url) end
  end)
  for _, lhs in ipairs({ "q", "<Esc>" }) do
    map(lhs, function()
      close()
      notify("the secret request stays open (A / :T3Answer asks again)")
    end)
  end
end

--- Ask the open secret cards one by one (`asks`: the `questions` event's `secrets`).
--- `chat`: {client, key}.
function S.run(chat, asks)
  local i = 0
  local function next_one()
    i = i + 1
    local ask = asks[i]
    if not ask then return end
    local params = { key = chat.key, item_id = ask.item_id, thread_id = ask.thread_id }
    S.with_session(
      chat.client,
      chat.key,
      function(cb) chat.client:request("secret.card", params, cb) end,
      function(err, card)
        if err then return notify("secret: " .. proto.message_for(err), vim.log.levels.ERROR) end
        if card.status ~= "pending" then
          notify('"' .. (card.label or "secret") .. '" was already ' .. tostring(card.status))
          return next_one()
        end
        S.card(chat, card, function() vim.schedule(next_one) end)
      end
    )
  end
  next_one()
end

return S
