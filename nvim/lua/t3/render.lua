-- Transcript items as markdown lines: what the chat buffer shows for each `item` the daemon
-- sends (T3's fields plus the images it resolved). Pure: no IO, no vim.api.
local R = {}

R.CUT = "*(cut here; `:T3Open` for the rest)*"
R.QUOTE_CUT = "> ❝ *(quote cut; :T3Open for the rest)*"
R.QUOTE_LINES = 8 -- quoted text lines shown before `> …`

-- ── text helpers ──

-- Unicode whitespace beyond ASCII (Rust's char::is_whitespace), as UTF-8.
local USPACE = {
  "\194\133",
  "\194\160",
  "\225\154\128",
  "\226\128\168",
  "\226\128\169",
  "\226\128\175",
  "\226\129\159",
  "\227\128\128",
}
for c = 0x80, 0x8A do
  table.insert(USPACE, "\226\128" .. string.char(c))
end -- U+2000..U+200A

local function uspace_to_ascii(s)
  if not s:find("[\194\225\226\227]") then return s end
  for _, u in ipairs(USPACE) do
    s = s:gsub(u, " ")
  end
  return s
end

--- Whitespace runs (newlines too) collapsed to single spaces, trimmed.
function R.squash(s) return (uspace_to_ascii(s):gsub("%s+", " "):gsub("^ ", ""):gsub(" $", "")) end

--- The first `n` characters (UTF-8).
function R.take(s, n)
  local i, count = 1, 0
  while i <= #s and count < n do
    local c = s:byte(i)
    i = i + (c < 0xC0 and 1 or c < 0xE0 and 2 or c < 0xF0 and 3 or 4)
    count = count + 1
  end
  return s:sub(1, i - 1)
end

--- Without trailing whitespace (Unicode too).
function R.trim_end(s)
  while true do
    local t = s:gsub("%s+$", "")
    for _, u in ipairs(USPACE) do
      if #t >= #u and t:sub(-#u) == u then t = t:sub(1, -#u - 1) end
    end
    if t == s then return s end
    s = t
  end
end

--- The first line, squashed, at most 200 characters.
local function first(s) return R.take(R.squash(s:match("^[^\n]*")), 200) end

local function str(v) return (type(v) == "string" and v) or "" end
local function opt(v) return (type(v) == "string" and v ~= "") and v or nil end

local function split(s)
  local out = {}
  for l in (s .. "\n"):gmatch("(.-)\n") do
    table.insert(out, l)
  end
  return out
end

-- ── assistant quotes ──

local MARK = "[Assistant quote]("
local SCHEME = "t3-citation://v1/"
-- T3's limit on a citation URL: 9 * (8000 + 8000 + 3 * 4096 + 64) + 1000
local MAX_URL = 256168
-- where a citation URL ends: whitespace, `)`, or any non-ASCII byte (T3's URLs are ASCII)
local URL_END = "[%s)\128-\255]"
local REQUIRED = { "text", "start", "end", "prefix", "suffix" }

local function hex(h) return string.char(tonumber(h, 16)) end

--- decodeURIComponent: nil when a `%` isn't followed by two hex digits.
local function uri_decode(s)
  for esc in s:gmatch("%%(.?.?)") do
    if not esc:match("^%x%x$") then return nil end
  end
  return (s:gsub("%%(%x%x)", hex))
end

--- The bytes are UTF-8 (decodeURIComponent throws on anything else).
local function utf8_ok(s)
  local i, n = 1, #s
  while i <= n do
    local c = s:byte(i)
    local len = c < 0x80 and 1
      or (c >= 0xC2 and c <= 0xDF) and 2
      or (c >= 0xE0 and c <= 0xEF) and 3
      or (c >= 0xF0 and c <= 0xF4) and 4
      or nil
    if not len then return false end
    for k = i + 1, i + len - 1 do
      local b = s:byte(k)
      if not b or b < 0x80 or b > 0xBF then return false end
    end
    i = i + len
  end
  return true
end

--- application/x-www-form-urlencoded: `+` is a space, then %XX (a stray `%` stays).
local function form_decode(s) return (s:gsub("%+", " "):gsub("%%(%x%x)", hex)) end

--- A citation URL's fields ({text, comment?}), or nil where T3's parser would refuse it.
function R.parse_citation(url)
  if url:sub(1, #SCHEME) ~= SCHEME or #url > MAX_URL or url:find("#", 1, true) then return nil end
  local path, query = url:sub(#SCHEME + 1):match("^([^?]*)%?(.*)$")
  if not path then return nil end
  local segs = vim.split(path, "/", { plain = true })
  if #segs ~= 3 then return nil end
  for _, seg in ipairs(segs) do
    local d = seg ~= "" and uri_decode(seg)
    if not d or not utf8_ok(d) then return nil end
  end
  local params, count, n = {}, {}, 0
  for pair in query:gmatch("[^&]+") do
    local k, v = pair:match("^([^=]*)=?(.*)$")
    k = form_decode(k)
    params[k], count[k], n = form_decode(v), (count[k] or 0) + 1, n + 1
  end
  if n ~= #REQUIRED + (params.comment and 1 or 0) then return nil end
  for _, k in ipairs(REQUIRED) do
    if count[k] ~= 1 then return nil end
  end
  for _, v in pairs(params) do
    if not utf8_ok(v) then return nil end
  end
  for _, k in ipairs({ "start", "end" }) do
    if not params[k]:match("^%d+$") or #params[k] > 16 then return nil end
  end
  return { text = params.text, comment = params.comment }
end

--- A citation as blockquote lines.
function R.quote_lines(c)
  local text = split((c.text:gsub("^%s*\n", ""):gsub("%s+$", "")))
  local out = {}
  for i, l in ipairs(text) do
    if i > R.QUOTE_LINES then
      table.insert(out, "> …")
      break
    end
    l = (i == 1 and "❝ " or "") .. R.trim_end(l)
    table.insert(out, l == "" and ">" or "> " .. l)
  end
  local comment = c.comment and vim.trim(c.comment) or ""
  for i, l in ipairs(comment ~= "" and split(comment) or {}) do
    l = vim.trim(l)
    local body = l ~= "" and ("*" .. l .. "*") or ""
    table.insert(out, i == 1 and ("> — " .. body) or (body == "" and ">" or "> " .. body))
  end
  return out
end

--- Where a link cut off by the end of the text starts (`[Assistant quote](t3-citation://v1/…`
--- or any start of it past the `(`), or nil.
local function half_link(text)
  local s = text:find("[Assistant quote](", 1, true)
  local last
  while s do
    last = s
    s = text:find("[Assistant quote](", s + 1, true)
  end
  if not last then return nil end
  local rest = text:sub(last + #MARK)
  if rest:find(URL_END) then return nil end
  local n = math.min(#rest, #SCHEME)
  if rest:sub(1, n) ~= SCHEME:sub(1, n) then return nil end
  return last
end

--- Byte ranges ({from, to}) of the text inside fenced code blocks (``` or ~~~), fences included.
local function fences(text)
  local ranges, open, pos = {}, nil, 1
  for line in (text .. "\n"):gmatch("(.-)\n") do
    local m = line:match("^ ? ? ?(```+)") or line:match("^ ? ? ?(~~~+)")
    if m and not open then
      open = { pos, m }
    elseif m and m:sub(1, 1) == open[2]:sub(1, 1) and #m >= #open[2] and line:match("^%s*[`~]+%s*$") then
      table.insert(ranges, { open[1], pos + #line })
      open = nil
    end
    pos = pos + #line + 1
  end
  if open then table.insert(ranges, { open[1], #text + 1 }) end
  return ranges
end

local function inside(ranges, at)
  for _, r in ipairs(ranges) do
    if at >= r[1] and at <= r[2] then return true end
  end
  return false
end

--- A user message's text with its assistant quotes (T3's inline citation links) as
--- blockquotes, each its own block. Links that don't parse stay as they are; with
--- `truncated`, a link the cut left half is a note.
function R.quotes(text, truncated)
  if not text:find(MARK, 1, true) then return text end
  local lines, pending = { "" }, false
  local function add_text(s)
    if pending then
      if s:match("^[ \t]*\n") then
        while s:match("^[ \t]*\n") do
          s = s:gsub("^[ \t]*\n", "", 1)
        end
      else
        s = s:gsub("^[ \t]+", "")
      end
      if s == "" then return end
      pending = false
    end
    local parts = split(s)
    lines[#lines] = lines[#lines] .. parts[1]
    for i = 2, #parts do
      table.insert(lines, parts[i])
    end
  end
  local function add_block(block)
    local open = R.trim_end(table.remove(lines))
    if open ~= "" then table.insert(lines, open) end
    if #lines > 0 and lines[#lines] ~= "" then table.insert(lines, "") end
    vim.list_extend(lines, block)
    vim.list_extend(lines, { "", "" })
    pending = true
  end
  local tail = truncated and half_link(text) or #text + 1
  local code = fences(text)
  if tail <= #text and inside(code, tail) then tail = #text + 1 end
  local pos = 1
  while true do
    local s = text:find(MARK, pos, true)
    if not s or s >= tail then break end
    local j = s + #MARK
    local e = text:find(URL_END, j)
    -- a link in a code block is code: left as it is
    local c = not inside(code, s) and e and text:sub(e, e) == ")" and R.parse_citation(text:sub(j, e - 1))
    if c then
      add_text(text:sub(pos, s - 1))
      add_block(R.quote_lines(c))
      pos = e + 1
    else
      add_text(text:sub(pos, j - 1))
      pos = j
    end
  end
  add_text(text:sub(pos, tail - 1))
  if tail <= #text then add_block({ R.QUOTE_CUT }) end
  if pending then
    table.remove(lines)
    table.remove(lines)
  end
  return table.concat(lines, "\n")
end

-- ── images ──

local function attached(line)
  for _, kind in ipairs({ "image", "file" }) do
    local name, path = line:match("^%[Attached " .. kind .. ' "(.-)" is saved at: (%S+)%]%s*$')
    if name then return name, path end
  end
end

local MD_IMAGE = "^%s*!%[(.-)%]%((/[^)%s]+)%)%s*$"

--- Rewrite the image lines of a user or assistant message: each image the daemon resolved
--- (`item.images`) becomes `![name](local)` plus a blank line; images sent with a user
--- message (`item.sent`) that the text didn't already show are added at the end.
function R.images(lines, item)
  local typ = item.type
  if typ ~= "user_message" and typ ~= "assistant_message" then return lines end
  local by = {}
  for _, im in ipairs(item.images or {}) do
    by[im.path] = im["local"]
  end
  local out, shown = {}, {}
  for _, line in ipairs(lines) do
    local name, path = attached(vim.trim(line))
    if name and typ ~= "user_message" then
      name = nil
    elseif not name then
      name, path = line:match(MD_IMAGE)
    end
    local l = name and by[path]
    if l then
      if name == "" then name = path:match("([^/]+)/*$") or "" end
      vim.list_extend(out, { "![" .. name .. "](" .. l .. ")", "" })
      shown[l] = true
    else
      table.insert(out, line)
    end
  end
  if typ == "user_message" then
    for _, l in ipairs(item.sent or {}) do
      if not shown[l] then vim.list_extend(out, { "![image](" .. l .. ")", "" }) end
    end
  end
  return out
end

-- ── items ──

local ASK = { user_input_request = true, secret_request = true, link_request = true }
local OPEN = { running = true, pending = true, waiting = true, in_progress = true, streaming = true }

--- An item's markdown, or nil for items the chat doesn't show.
function R.markdown(item, verbose)
  local typ, st = str(item.type), str(item.status)
  local text, title = R.trim_end(str(item.text)), opt(item.title)
  local cut = item.truncated and ("\n\n" .. R.CUT) or ""
  if typ == "user_message" then
    return "## › you\n\n" .. R.quotes(text, item.truncated) .. cut .. "\n"
  elseif typ == "assistant_message" then
    return text .. cut .. "\n"
  elseif typ == "reasoning" then
    if not verbose then return nil end
    return "> *thinking:* " .. first(text ~= "" and text or title or "")
  elseif typ == "command_execution" then
    local mark = st == "failed" and "✗" or "$"
    local cmd = text:sub(1, 2) == "$ " and text:sub(3) or text
    return "- " .. mark .. " `" .. first(cmd):gsub("`", "'") .. "`"
  elseif typ == "file_change" then
    return "- ✎ `" .. first(title or text) .. "`"
  elseif typ == "web_search" then
    return "- ⌕ " .. first(title or text)
  elseif typ == "dynamic_tool" or typ == "mcp_tool_call" then
    local name = title or text:match('"toolName":%s*"([^"]+)"')
    if not name then
      local f = first(text)
      name = f ~= "" and f or typ
    end
    local prefix = "mcp__t3-code__"
    if name:sub(1, #prefix) == prefix then name = name:sub(#prefix + 1) end
    -- send_to_user is a message to the user mid-turn: show it as one, like the T3 app does
    if name == "send_to_user" then
      local ok, call = pcall(vim.json.decode, text)
      local msg = ok and type(call) == "table" and type(call.input) == "table" and opt(call.input.message)
      if msg then return R.trim_end(msg) .. cut .. "\n" end
    end
    return "- ⚙ `" .. name .. "`"
  elseif typ == "subagent" then
    return "- ⇢ " .. first(title or (text == "" and "subagent" or text))
  elseif typ == "error" then
    return "> [!CAUTION]\n> **" .. (title or "error") .. "**: " .. first(text) .. "\n"
  elseif typ == "system_notice" then
    return "> [!NOTE]\n> " .. first(title or text) .. "\n"
  elseif ASK[typ] then
    local what = typ == "secret_request" and "the agent asks you for a secret" or "the agent is asking you"
    local head = what .. (OPEN[st] and " (`:T3Answer`)" or " (answered)")
    return "> [!IMPORTANT]\n> **◆ " .. head .. "**\n> " .. first(title or text) .. "\n"
  elseif typ == "compaction" then
    return "*⋯ context compacted*"
  end
  return nil
end

--- An item's chat lines (ending in a blank line), or nil when it shows nothing. opts:
--- { verbose? } (reasoning shown).
function R.item(item, opts)
  if type(item) ~= "table" then return nil end
  local lines
  if item.phase == "answered_ask" then
    lines = { "  ◆ answered" }
  else
    local md = R.markdown(item, opts and opts.verbose)
    if not md then return nil end
    lines = R.images(split(md), item)
  end
  if not table.concat(lines, "\n"):find("%S") then return nil end
  table.insert(lines, "")
  return lines
end

--- A state change divider's lines.
function R.transition(label) return { "  ── " .. tostring(label or ""), "" } end

return R
