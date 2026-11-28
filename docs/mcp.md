# MCP server

`undo mcp` speaks the Model Context Protocol over stdin/stdout, so an agent
can inspect the store, run a command under capture, and revert its own last
command. It is the CLI behind ten tools, not a second implementation:

| Tool | What it does |
| --- | --- |
| `undo_list` | recent sessions, newest first (`limit`) |
| `undo_log` | recent commands, oldest first (`since`, `limit`) |
| `undo_show` | what a session changed (`id`, defaults to the latest) |
| `undo_diff` | the same, with unified content diffs |
| `undo_revert` | revert a session or the latest undoable one (`id`, `dry_run`, `force`) |
| `undo_redo` | re-apply an undone session (`id`, `dry_run`, `force`) |
| `undo_checkpoint` | name the state before a session (`name`, `id`) |
| `undo_checkpoints` | list named checkpoints |
| `undo_run` | run a command under capture (`command`, `cwd`), return its output, exit code and session id |
| `undo_restore` | go back to a checkpoint (`name`, `dry_run`) |

Register it with any MCP client:

```json
{
  "mcpServers": {
    "undo": {
      "command": "undo",
      "args": ["mcp"]
    }
  }
}
```

`undo_run` is the one tool that executes something, and it exists for a
reason: an agent that does not live inside the hooked shell has no other way
to get its own changes recorded. Everything else inspects or reverts, so an
agent can keep using its own shell and call `undo_revert` when the result
was not what it wanted. Pass a `progressToken` in `_meta` and the command's
output arrives as `notifications/progress` while it runs, instead of in one
lump at the end.

Sessions are also exposed as resources: `resources/list` returns one
`undo://session/<id>` per session (newest first, 25 per page, with
`nextCursor`) and `resources/read` returns what `undo show` prints, so a
client can put the store in a sidebar instead of calling a tool.
`resources/subscribe` is real: after any tool call that changes the store,
the server sends `notifications/resources/updated` for the subscribed URIs.
There is no watcher thread, so those notifications only arrive while the
server is answering a request, which is when a client can act on them
anyway. Every tool runs against the store selected by `UNDO_DATA_DIR` in the
server's environment, and `undo doctor` checks that store before the agent
starts.

`undo-cli` links `serde_json` for the JSON-RPC transport; `undo-core` and
the shim still depend on `libc` alone.
