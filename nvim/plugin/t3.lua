-- :T3                                the T3 app (thread list, chat, reply) in its own tab
-- :T3 <thread-id> [environment-id]   open a T3 thread here
-- :T3Answer / :T3Stop / :T3Settle / :T3Open / :T3Verbose / :T3More   act on the chat you're in
-- :T3Login   sign t3code-nvim in to T3 (opens the approval page)
-- :T3Login secrets   create t3code-nvim's own T3 session for answering secret requests (in a
--                     chat: on its machine)
-- :T3Term [thread]   the thread's terminal session (a Zellij session of shells on its machine)
-- :T3AskDemo [long]   the question form on fake questions (answers are shown, not sent)
local cmd = vim.api.nvim_create_user_command

cmd("T3", function(o)
  if #o.fargs == 0 then return require("t3").app() end
  require("t3").open({ thread = o.fargs[1], env = o.fargs[2] })
end, { nargs = "*", desc = "The T3 app, or open a T3 Code thread" })

cmd(
  "T3Attach",
  function(o) require("t3").attach(o.args) end,
  { nargs = 1, complete = "file", desc = "T3: attach a file to the reply" }
)
cmd("T3Paste", function() require("t3").paste() end, { desc = "T3: attach the clipboard image" })
cmd("T3Login", function(o) require("t3").login(o.args ~= "" and o.args or nil) end, {
  nargs = "?",
  complete = function() return { "secrets" } end,
  desc = "T3: sign t3code-nvim in to T3 (secrets: its session for secret requests)",
})
cmd(
  "T3Term",
  function(o) require("t3").term(o.args) end,
  { nargs = "?", desc = "T3: the thread's terminal session (shells on its machine, in its worktree)" }
)

for name, action in pairs({
  T3Answer = "answer",
  T3Stop = "stop",
  T3Settle = "settle",
  T3Open = "open",
  T3Verbose = "verbose",
  T3More = "more",
}) do
  cmd(name, function() require("t3").command(action) end, { desc = "T3: " .. action })
end

cmd("T3AskDemo", function(o) require("t3.ask").demo(o.args == "long") end, {
  nargs = "?",
  complete = function() return { "long" } end,
  desc = "T3: try the question form on fake questions (long: ten of them)",
})
