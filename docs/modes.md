# Modes and the stale check

## How it fits together

The CLIs (Claude Code, Codex, Antigravity) run the tools. MultiHarness sets each CLI's permission options and answers its permission requests. Paths below are under `crates/`.

- **Tool execution:** inside the CLI. `core/src/claude.rs` and `core/src/rpc.rs` (Codex, Antigravity) turn each request into a call for `core/src/gate.rs`, which allows or refuses it. For Claude Code, hooks and a permission tool reach the window through `core/src/approval.rs`.
- **Modes:** `core/src/agent.rs` defines them, `core/src/gate.rs` enforces them.
- **Swarm:** `core/src/swarm.rs`. The planner and the 7 workers are always read-only. Only the final agent gets your mode.
- **Storage:** SQLite in `core/src/store.rs`. File snapshots and the stale check are in `core/src/git.rs`, `guard.rs` and `plan.rs`.
- **UI:** `app/src/app.rs` (state) and `app/src/views.rs` (drawing).

## The three modes

Pick **Plan**, **Limited** or **Full** by the message box. The mode can't change during a run. A new chat starts in Limited.

- **Plan:** the agent only reads. MultiHarness saves the text after its last tool step (or the whole reply, if there is none) to `plans/multiharness-plan-<chat id>.md` in the working folder, with your task, and offers to carry it out in Limited or Full access. You can edit the file first.
- **Limited access:** each write, command or outside call waits for **Approve** or **Deny**. You can type what to do instead when you deny.
- **Full access:** calls run without asking and are marked in the chat. You must confirm it. It is never saved, so after a restart the chat is back in Limited.

| CLI | Plan | Limited and Full |
|---|---|---|
| Claude Code | Only the `Read`, `Glob` and `Grep` tools. Hooks, slash commands, skill shell lines and other MCP servers are off, and nothing can prompt. | Hooks send every tool call to MultiHarness. `permissions.ask` rules for the shell, edit and web tools send those to the permission tool if a hook fails. |
| Codex | See below. | See below. |
| Antigravity | Switched to a mode called `plan`, told to only read, and any permission request is refused. | Switched to a mode that asks, if the session lists its modes. MultiHarness answers what it asks. |

**Claude Code project files.** In Plan, Limited and swarm planner and worker runs, Claude Code gets `--setting-sources user`. A repository's `.claude` settings, hooks, `.mcp.json` servers and project slash commands don't load, and project skills and agents likely don't either. MultiHarness reads the project's `CLAUDE.md` files and their imports itself, from inside the project only, and passes them in. Full access still loads project settings, so **use it only on repositories you trust**.

**Git.** MultiHarness's own git calls ignore the fsmonitor, hooks, textconv and filters set in a repository's config (a filter you also set globally keeps your version). This needs git 2.26 or newer. A repository whose own config has git-lfs extension, custom-transfer or standalone-agent settings is refused, because those run commands. If the project folder is your home folder or above it, no `CLAUDE.md` is read in Plan and Limited.

**Codex** settings (`thread_params` in `rpc.rs`):

- **Plan:** approval policy `never` and a read-only permissions profile of MultiHarness's own. Your MCP servers, plugins, apps, hooks, `notify` and web search are off. Nothing is sent if Codex doesn't report a read-only sandbox.
- **Limited:** approval policy `untrusted`, read-only sandbox, you as the reviewer. Plugins and apps are off, and your MCP servers' tools are set to prompt.
- **Full:** approval policy `untrusted` and read-only sandbox, with no other overrides. MultiHarness says yes to what Codex asks.

**Antigravity** mode names are guesses. In Limited and Full, MultiHarness picks `default`, `ask` or `normal`, or else the first mode whose name doesn't contain `plan`, `auto`, `yolo`, `bypass`, `accept` or `full`. If none is left, the run stops with an error. This was never tested on the real Antigravity.

In Limited access MultiHarness asks you. In Full access it says yes. In both, a write or command is first checked for stale files.

## State

Settings in the database:

| Key | Holds |
|---|---|
| `mode:<chat id>` | `Plan` or `Limited access`. Full access is saved as Limited. |
| `plan-base:<chat id>` | The snapshot commit a saved plan was made against. Empty when there is none. |
| `tree:<chat id>` | A separate copy's folder and starting commit, on two lines. Empty when the chat works in the project folder. |
| `task:<chat id>` | The latest message you typed. Used for the plan file and the stale card's buttons. |
| `isolate-swarm` | `1` to give swarm runs a separate copy. Turn it on in the Swarm menu. |

Git refs under `refs/multiharness/`: `chat-<id>` (before a run), `chat-<id>-after` (after it), `chat-<id>-plan` (before a plan, then with the plan file taken in), and `worktree` (a separate copy being applied).

Full access confirmations are kept in memory only.

Each gated call is in one of these states: `pending_approval`, `approved`, `denied`, `auto` (Full access) or `blocked` (read-only or stale).

**The stale check.** Before a write or command, MultiHarness compares the files and `HEAD` with what the agent started from: the saved plan's snapshot, or else the snapshot taken when you sent the message. It checks again after you approve. The agent's own changes are taken in. If anything else changed, the call is refused and the agent is told:

```
STALE_WORKING_TREE: {"code":"STALE_WORKING_TREE","base":"<commit>","files":[{"status":"M","path":"a.txt"}],"commits":[]}
```

`status` is `A` (added), `M` (modified) or `D` (deleted). `commits` lists up to 20 commits `HEAD` gained or lost, as `<short hash> <subject>`. The window offers **Re-analyze & refresh plan**, **Run in separate worktree**, **Force apply** (asks first) and **Dismiss**.

## Testing by hand

Use a throwaway git repository with a committed file, `a.txt`.

**Plan**
1. Choose Plan and ask for a change to `a.txt`.
2. `git status` should show only the new file under `plans/`. The "Plan ready" card should offer **Open plan**.

**Limited access**
1. Choose Limited and ask it to create a file. An approval card shows the exact command or change.
2. Deny it with "name it b.txt instead". The agent should get that message.
3. Approve the next request and check the step is marked "approved".

**Full access**
1. Click **Full**, then **Cancel**. The mode should not change.
2. Click **Full**, then **Confirm & Enable Full Access**. Ask for a file. No card should appear, and the step is marked "ran without asking".
3. Restart the app. The chat should be in Limited.

**Stale files**
1. Make a plan in Plan mode.
2. Edit `a.txt` yourself.
3. Approve the plan in Limited or Full access. The first write or command should be blocked, and the card should list `M a.txt`.
4. Try the card's buttons. A separate copy can then be applied to the project or discarded. If something in it can't be carried over (such as ignored files or edits inside a submodule), the rest is applied and the copy is kept.

## Automated tests

The Claude Code tests drive a real `claude` against a stand-in API, so no account is needed. CI uses version 2.1.358 (see [build.yml](../.github/workflows/build.yml)). Without `MULTIHARNESS_TEST_CLAUDE` they are skipped.

```sh
python3 tools/fake-anthropic.py > fake-api.log 2>&1 &
MULTIHARNESS_TEST_CLAUDE="$(command -v claude)" cargo test --workspace
```

## Limits

- Ignored files aren't watched.
- Any change anywhere in the repository counts, even in files the task never touches.
- Edits you make while an agent command is running are taken as the agent's.
- Background commands that write after their call has ended can show up as stale.
- Folders that aren't git repositories have no stale check.
- A separate worktree doesn't have the project's ignored files.
- Codex and Antigravity enforcement, including the stale check, depends on them asking. It was not tested against the real CLIs. Antigravity's auto-approval could skip the question.
- In Limited access, your own Codex `allow` rules still run commands without asking and outside the sandbox.
- Uncommitted edits inside a git submodule never count as stale.
- In Claude Code Full access, project settings load, and project hooks run without approval.
- The git protections don't cover lazy fetches in partial clones or filters in nested submodules.
- If MultiHarness's hook fails, your allow rules for MCP or unlisted tools still apply.
- Managed Claude Code policies could disable the hook.
