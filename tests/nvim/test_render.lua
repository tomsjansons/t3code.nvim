-- t3.render: transcript items as markdown (the former daemon-side render_md, its snapshots as
-- exact strings), image lines, and assistant quotes.
local T = dofile(vim.fn.fnamemodify(debug.getinfo(1, "S").source:sub(2), ":p:h") .. "/helpers.lua")
local R = require("t3.render")

local function md(item, verbose) return R.markdown(item, verbose) end

T.test("items as markdown (render_md's cases)", function()
  T.eq(md({ type = "user_message", text = "hi\n" }), "## › you\n\nhi\n")
  T.eq(md({ type = "command_execution", text = "$ ls `x`\nmore" }), "- $ `ls 'x'`")
  T.eq(md({ type = "mcp_tool_call", text = '{"toolName": "mcp__t3-code__t3_thread_read"}' }), "- ⚙ `t3_thread_read`")
  T.eq(md({ type = "reasoning", text = "x" }), nil)
  T.eq(
    md({ type = "user_input_request", status = "pending", title = "Pick" }),
    "> [!IMPORTANT]\n> **◆ the agent is asking you (`:T3Answer`)**\n> Pick\n"
  )
  -- newer servers report an open question's item as "waiting"
  T.match(md({ type = "user_input_request", status = "waiting", title = "Pick" }), ":T3Answer")
  local secret = md({ type = "secret_request", status = "waiting", title = "Deploy key" })
  T.match(secret, "asks you for a secret %(`:T3Answer`%)")
  T.match(secret, "Deploy key")
end)

-- render_md's insta snapshots, exactly (with the trailing newline insta leaves out)
local SNAPSHOTS = {
  {
    "user_message",
    { type = "user_message", text = "Fix the build\n\nIt fails on CI.\n" },
    "## › you\n\nFix the build\n\nIt fails on CI.\n",
  },
  {
    "user_message_cut",
    { type = "user_message", text = "long…", truncated = true },
    "## › you\n\nlong…\n\n*(cut here; `:T3Open` for the rest)*\n",
  },
  {
    "assistant_message",
    { type = "assistant_message", text = "Done. **Tests** pass:\n\n```sh\ncargo test\n```\n" },
    "Done. **Tests** pass:\n\n```sh\ncargo test\n```\n",
  },
  {
    "command_ok",
    { type = "command_execution", status = "completed", text = "$ cargo build --release\n   Compiling t3code-nvim" },
    "- $ `cargo build --release`",
  },
  { "command_failed", { type = "command_execution", status = "failed", text = "$ false" }, "- ✗ `false`" },
  {
    "file_change",
    { type = "file_change", title = "crates/t3code-nvim/src/main.rs", text = "@@ -1 +1 @@" },
    "- ✎ `crates/t3code-nvim/src/main.rs`",
  },
  { "web_search", { type = "web_search", text = "chrono FixedOffset docs" }, "- ⌕ chrono FixedOffset docs" },
  { "mcp_tool_titled", { type = "mcp_tool_call", title = "mcp__t3-code__t3_thread_list" }, "- ⚙ `t3_thread_list`" },
  { "dynamic_tool_json", { type = "dynamic_tool", text = '{"toolName": "Monitor", "input": {}}' }, "- ⚙ `Monitor`" },
  {
    "send_to_user",
    {
      type = "dynamic_tool",
      text = '{"toolName": "mcp__t3-code__send_to_user", "input": {"message": "Run this:\\n\\n```sh\\nls\\n```\\n"}}',
    },
    "Run this:\n\n```sh\nls\n```\n",
  },
  {
    "send_to_user_cut",
    { type = "dynamic_tool", text = '{"toolName": "mcp__t3-code__send_to_user", "input": {"mess' },
    "- ⚙ `send_to_user`",
  },
  { "dynamic_tool_bare", { type = "dynamic_tool" }, "- ⚙ `dynamic_tool`" },
  { "subagent", { type = "subagent", title = "Explore the repo" }, "- ⇢ Explore the repo" },
  {
    "ask_open",
    { type = "user_input_request", status = "running", title = "Which branch?\nmore" },
    "> [!IMPORTANT]\n> **◆ the agent is asking you (`:T3Answer`)**\n> Which branch?\n",
  },
  {
    "ask_answered",
    { type = "link_request", status = "completed", text = "Sign in" },
    "> [!IMPORTANT]\n> **◆ the agent is asking you (answered)**\n> Sign in\n",
  },
  {
    "error",
    { type = "error", title = "Usage limit", text = "You hit the limit.\nRetry later." },
    "> [!CAUTION]\n> **Usage limit**: You hit the limit.\n",
  },
  { "error_untitled", { type = "error", text = "boom" }, "> [!CAUTION]\n> **error**: boom\n" },
  { "system_notice", { type = "system_notice", text = "Model switched" }, "> [!NOTE]\n> Model switched\n" },
  { "compaction", { type = "compaction" }, "*⋯ context compacted*" },
  { "reasoning_verbose", { type = "reasoning", text = "Let me think\nabout it" }, "> *thinking:* Let me think", true },
  { "reasoning_title_verbose", { type = "reasoning", title = "Planning" }, "> *thinking:* Planning", true },
}

for _, s in ipairs(SNAPSHOTS) do
  T.test("snapshot " .. s[1], function() T.eq(md(s[2], s[4] or false), s[3]) end)
end

T.test("hidden items", function()
  T.eq(md({ type = "reasoning", text = "Let me think" }, false), nil)
  T.eq(md({ type = "notification", text = "x" }, true), nil)
  T.eq(R.item(nil, { verbose = true }), nil)
  T.eq(R.item({ type = "assistant_message", text = "  \n" }), nil, "nothing but whitespace")
end)

T.test("item lines end in a blank line; answered asks are one line", function()
  T.eq(R.item({ type = "user_message", text = "hi", phase = "final" }), { "## › you", "", "hi", "", "" })
  T.eq(R.item({ type = "compaction", phase = "final" }), { "*⋯ context compacted*", "" })
  T.eq(R.item({ type = "user_input_request", phase = "answered_ask", title = "Pick" }), { "  ◆ answered", "" })
  T.eq(R.item({ type = "reasoning", text = "deep" }, { verbose = true }), { "> *thinking:* deep", "" })
  T.eq(R.item({ type = "reasoning", text = "deep" }, {}), nil)
  T.eq(R.transition("DONE"), { "  ── DONE", "" })
end)

T.test("first lines: whitespace squashed, 200 characters, UTF-8 safe", function()
  T.eq(md({ type = "web_search", text = "  a \t b\u{00A0}c  \nnext" }), "- ⌕ a b c")
  local long = string.rep("ä", 250)
  T.eq(md({ type = "web_search", text = long }), "- ⌕ " .. string.rep("ä", 200))
  T.eq(R.take("a€b", 2), "a€")
  T.eq(R.take("😀😀", 1), "😀")
  T.eq(R.squash(" x\n\ny "), "x y")
  T.eq(R.trim_end("x \n\u{3000}"), "x")
  T.eq(md({ type = "subagent" }), "- ⇢ subagent")
  T.eq(md({ type = "file_change", text = "a.rs\nb.rs" }), "- ✎ `a.rs`")
end)

-- ── images ──

local function lines(item) return R.item(item) end

T.test("user attachments and images become local image lines", function()
  local it = {
    type = "user_message",
    text = 'look\n[Attached image "shot.png" is saved at: /tmp/t3code-nvim/a.png]\n![](/r/b.png)\n![x](/missing.png)',
    images = {
      { path = "/tmp/t3code-nvim/a.png", ["local"] = "/cache/a.png" },
      { path = "/r/b.png", ["local"] = "/cache/b.png" },
    },
    sent = { "/cache/a.png", "/cache/c.png" },
  }
  T.eq(
    table.concat(lines(it), "\n"),
    "## › you\n\nlook\n![shot.png](/cache/a.png)\n\n![b.png](/cache/b.png)\n\n![x](/missing.png)\n\n![image](/cache/c.png)\n\n"
  )
end)

T.test("assistant messages keep attachment notes; sent images are only for user messages", function()
  local it = {
    type = "assistant_message",
    text = '[Attached image "x.png" is saved at: /tmp/x.png]\n![p](/tmp/p.png)',
    images = { { path = "/tmp/x.png", ["local"] = "/l/x.png" }, { path = "/tmp/p.png", ["local"] = "/l/p.png" } },
    sent = { "/l/never.png" },
  }
  T.eq(table.concat(lines(it), "\n"), '[Attached image "x.png" is saved at: /tmp/x.png]\n![p](/l/p.png)\n\n\n')
end)

T.test("other items' image lines are untouched", function()
  local it =
    { type = "command_execution", text = "![x](/a.png)", images = { { path = "/a.png", ["local"] = "/l.png" } } }
  T.eq(R.images({ "same" }, it), { "same" })
end)

-- ── assistant quotes ──

--- As URLSearchParams writes a value (form encoding: a space is `+`).
local function form(s)
  return (s:gsub("[^%w%*%-%._ ]", function(c) return string.format("%%%02X", c:byte()) end):gsub(" ", "+"))
end

local function cite(text, comment, extra)
  local q = "text=" .. form(text) .. "&start=3&end=9&prefix=" .. form("before ") .. "&suffix=" .. form(" after")
  if comment then q = q .. "&comment=" .. form(comment) end
  return "[Assistant quote](t3-citation://v1/env%201/thr:1/msg-1?" .. q .. (extra or "") .. ")"
end

local function user(text, truncated)
  return R.item({ type = "user_message", text = text, truncated = truncated, phase = "final" })
end

T.test(
  "a quote alone is a blockquote",
  function()
    T.eq(user(cite("Use the cache") .. "\nwhy?"), { "## › you", "", "> ❝ Use the cache", "", "why?", "", "" })
  end
)

T.test("a quote with a comment", function()
  T.eq(R.quotes(cite("the plan", "too slow?")), "> ❝ the plan\n> — *too slow?*")
  T.eq(R.quotes(cite("the plan", "  ")), "> ❝ the plan", "an empty comment isn't shown")
end)

T.test("several quotes, each its own block, inline ones broken out", function()
  local text = "see " .. cite("one") .. " and " .. cite("two") .. "\n" .. cite("three") .. "\nend"
  T.eq(
    R.quotes(text),
    table.concat({ "see", "", "> ❝ one", "", "and", "", "> ❝ two", "", "> ❝ three", "", "end" }, "\n")
  )
end)

T.test("form decoding: + is a space, %2B a plus; unicode", function()
  T.eq(R.parse_citation(cite("a+b c"):match("%((.*)%)$")).text, "a+b c")
  T.eq(R.quotes(cite("1 + 1 = 2")), "> ❝ 1 + 1 = 2")
  local raw = "[Assistant quote](t3-citation://v1/e/t/m?text=x%2By+z&start=1&end=2&prefix=&suffix=)"
  T.eq(R.quotes(raw), "> ❝ x+y z")
  T.eq(R.quotes(cite("Grüße — 日本語 😀")), "> ❝ Grüße — 日本語 😀")
end)

T.test("multi-line quotes keep their lines, past 8 cut", function()
  T.eq(R.quotes(cite("first\n\n  indented\nlast\n")), "> ❝ first\n>\n>   indented\n> last")
  local many = {}
  for i = 1, 12 do
    table.insert(many, "line " .. i)
  end
  local out = vim.split(R.quotes(cite(table.concat(many, "\n"))), "\n")
  T.eq(#out, 9)
  T.eq(out[1], "> ❝ line 1")
  T.eq(out[8], "> line 8")
  T.eq(out[9], "> …")
end)

T.test("malformed citations stay as they are", function()
  local bad = {
    cite("x"):gsub("&start=3", "&start=three"), -- start isn't a number
    cite("x"):gsub("&suffix=[^)]*", ""), -- a field missing
    cite("x", nil, "&text=again"), -- a field twice
    cite("x", nil, "&other=1"), -- an unknown field
    cite("x"):gsub("env%%201/", ""), -- two path segments
    cite("x"):gsub("thr:1", "thr%%zz"), -- a bad escape in the path
    cite("x"):gsub("%?", "#?"), -- a fragment
    "[Assistant quote](t3-citation://v2/e/t/m?text=x&start=1&end=2&prefix=&suffix=)",
    "[Assistant quote](t3-citation://v1/e/t/m?text=" .. string.rep("a", 256200) .. "&start=1&end=2&prefix=&suffix=)",
    "[Assistant quote](t3-citation://v1/e/t/m?text=x&start=12345678901234567&end=2&prefix=&suffix=)",
  }
  for _, b in ipairs(bad) do
    T.eq(R.quotes(b), b, b:sub(1, 120))
  end
end)

T.test("ordinary links are untouched", function()
  local text = "see [the docs](https://example.com/a?b=c+d) and [Assistant quote](https://x.y)"
  T.eq(R.quotes(text), text)
  T.eq(
    user("[x](t3-citation://v1/e/t/m?text=a&start=1&end=2&prefix=&suffix=)")[3],
    "[x](t3-citation://v1/e/t/m?text=a&start=1&end=2&prefix=&suffix=)"
  )
end)

T.test("a link the cut left half is a note", function()
  local half = cite("long text"):sub(1, 60)
  T.eq(user("look at " .. half, true), { "## › you", "", "look at", "", R.QUOTE_CUT, "", R.CUT, "", "" })
  T.eq(R.quotes("x [Assistant quote](t3-cit", true), "x\n\n" .. R.QUOTE_CUT)
  -- not cut: left as it is
  T.eq(R.quotes("look at " .. half, false), "look at " .. half)
  -- a whole quote before the cut one still renders
  T.eq(R.quotes(cite("a") .. "\n" .. half, true), "> ❝ a\n\n" .. R.QUOTE_CUT)
end)

T.test("links that aren't UTF-8 or end at a non-ASCII byte are left as they are", function()
  for _, b in ipairs({
    "[Assistant quote](t3-citation://v1/e/t/m?text=%FF&start=1&end=2&prefix=&suffix=)",
    "[Assistant quote](t3-citation://v1/e/t/%C3?text=a&start=1&end=2&prefix=&suffix=)",
    "[Assistant quote](t3-citation://v1/e/t/m?text=ü&start=1&end=2&prefix=&suffix=)",
  }) do
    T.eq(R.quotes(b), b, b)
  end
end)

T.test("quotes in code blocks stay code", function()
  for _, f in ipairs({ "```", "~~~", "````sh" }) do
    local close = f:match("^[`~]+")
    local text = "x\n" .. f .. "\n" .. cite("a") .. "\n" .. close .. "\n" .. cite("b")
    T.eq(R.quotes(text), "x\n" .. f .. "\n" .. cite("a") .. "\n" .. close .. "\n\n> ❝ b", f)
  end
  -- an unclosed fence runs to the end, and a cut link in it is code too
  local open = "```\n" .. cite("a")
  T.eq(R.quotes(open), open)
  local half = "```\n" .. cite("long text"):sub(1, 60)
  T.eq(R.quotes(half, true), half)
end)

T.test("quotes only in user messages", function()
  local text = cite("a")
  T.eq(md({ type = "assistant_message", text = text }), text .. "\n")
end)

T.run()
