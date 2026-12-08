-- The daemon protocol as the Neovim client sees it: method and event names, the error kinds
-- and their JSON-RPC codes, version ordering, and small validators. Pure: no IO, no vim.api.
-- Mirrors crates/t3code-nvim-proto (schema: crates/t3code-nvim-proto/schema/protocol.json).
local P = {}

--- Bumped with t3code_nvim_proto::PROTOCOL_VERSION.
P.PROTOCOL = 2

--- The longest frame either side accepts (t3code_nvim_proto::MAX_FRAME).
P.MAX_FRAME = 1024 * 1024

--- Request methods (t3code_nvim_proto::Request::METHODS).
P.METHODS = {
  "hello",
  "list.sub",
  "list.unsub",
  "thread.open",
  "thread.close",
  "thread.more",
  "send",
  "stop",
  "settle",
  "unsettle",
  "snooze.presets",
  "snooze",
  "unsnooze",
  "questions",
  "answer",
  "projects",
  "launch",
  "viewing",
  "term.open",
  "retitle",
  "complete",
  "login",
  "status",
  "shutdown",
  "secret.card",
  "secret.answer",
}

--- Event names (t3code_nvim_proto::Event::METHODS).
P.EVENTS = {
  "threads",
  "envs",
  "reset",
  "item",
  "transition",
  "meta",
  "state",
  "image",
  "questions",
  "info",
  "error",
  "settled",
  "focus",
  "osc",
  "conn",
}

local function set(list)
  local s = {}
  for _, v in ipairs(list) do
    s[v] = true
  end
  return s
end
P.is_method = set(P.METHODS)
P.is_event = set(P.EVENTS)

--- Error kinds and their JSON-RPC codes (t3code_nvim_proto::ErrorKind::code).
P.CODES = {
  need_login = -32001,
  version = -32002,
  not_found = -32003,
  mode_denied = -32004,
  transport = -32005,
  t3 = -32006,
  need_secrets_login = -32007,
  bad_request = -32600,
}
local BY_CODE = {}
for k, c in pairs(P.CODES) do
  BY_CODE[c] = k
end
for _, c in ipairs({ -32700, -32601, -32602 }) do
  BY_CODE[c] = "bad_request"
end -- parse / method / params

--- A JSON-RPC error object as {kind, message, tool?, code}: `data.kind` wins, else the code
--- decides; unknown codes read as `t3` (a server-side failure), like ErrorKind::from_code.
function P.error_of(e)
  if type(e) ~= "table" then return { kind = "t3", message = tostring(e) } end
  local data = type(e.data) == "table" and e.data or {}
  local kind = P.CODES[data.kind] and data.kind or BY_CODE[e.code] or "t3"
  return { kind = kind, message = tostring(e.message or kind), tool = data.tool, code = e.code }
end

--- What to tell the user about an error ({kind, message|msg, tool?}): the message plus what
--- to do about it.
function P.message_for(err)
  local kind = err.kind or err.code
  local msg = tostring(err.message or err.msg or "")
  if kind == "need_login" then
    return msg .. (msg ~= "" and " — " or "") .. "not signed in to T3: run :T3Login (or `t3code-nvim login`)"
  elseif kind == "need_secrets_login" then
    return msg .. (msg ~= "" and " — " or "") .. "run :T3Login secrets in its chat"
  elseif kind == "mode_denied" then
    if msg:find("t3code-nvim login", 1, true) then return msg end
    return msg .. (msg ~= "" and " — " or "") .. "run `t3code-nvim login`, pick Full access"
  elseif kind == "version" then
    return "t3code-nvim was updated; restart Neovim"
  elseif kind == "t3" and err.tool and not msg:find(err.tool, 1, true) then
    return err.tool .. ": " .. msg
  end
  return msg ~= "" and msg or tostring(kind or "error")
end

--- A version's order, as t3code_nvim_daemon::config::version_order: the package version's numbers,
--- then the build's mtime. nil when it isn't "<pkg>+<mtime>".
function P.version_order(v)
  if type(v) ~= "string" then return nil end
  local pkg, mtime = v:match("^(.-)%+(%d+)$")
  if not pkg then return nil end
  local nums = {}
  for part in (pkg .. "."):gmatch("([^%.%-]*)[%.%-]") do
    table.insert(nums, tonumber(part) or 0)
  end
  return { nums = nums, mtime = tonumber(mtime) }
end

local function cmp_nums(a, b)
  for i = 1, math.max(#a, #b) do
    -- like Rust's Vec ordering: a missing element is less than any present one
    if a[i] == nil then return -1 end
    if b[i] == nil then return 1 end
    if a[i] ~= b[i] then return a[i] < b[i] and -1 or 1 end
  end
  return 0
end

--- Whether a client of version `client` should replace a daemon of version `daemon`
--- (t3code_nvim_daemon::config::replaces): only a newer build does.
function P.replaces(client, daemon)
  local c, d = P.version_order(client), P.version_order(daemon)
  if c and not d then return true end
  if not c or not d then return false end
  local n = cmp_nums(c.nums, d.nums)
  if n ~= 0 then return n > 0 end
  return c.mtime > d.mtime
end

--- "<env>:<thread>", split at the first ':' only (thread ids contain colons). nil, nil when it
--- isn't a key.
function P.split_key(key)
  if type(key) ~= "string" then return nil end
  local env, thread = key:match("^([^:]+):(.+)$")
  return env, thread
end

function P.key(env, thread) return env .. ":" .. thread end

--- Whether a decoded event's params have what the client relies on: a string key and a
--- numeric seq where the event is per thread, and the fields it reads.
local NEEDS = {
  item = { item = "table" },
  transition = { label = "string" },
  meta = { machine = "string" },
  state = { state = "string" },
  questions = { requests = "table" },
  osc = { data = "string" },
  image = { path = "string" },
  info = { msg = "string" },
  error = { msg = "string" },
}
local KEYED = set({ "item", "transition", "meta", "state", "image", "questions", "settled", "focus", "osc" })

function P.valid_event(method, p)
  if type(p) ~= "table" then return false end
  if KEYED[method] then
    if not P.split_key(p.key) or type(p.seq) ~= "number" then return false end
  elseif p.key ~= nil and not P.split_key(p.key) then
    return false
  end
  for field, ty in pairs(NEEDS[method] or {}) do
    if type(p[field]) ~= ty then return false end
  end
  return true
end

return P
