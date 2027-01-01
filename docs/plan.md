# MultiHarness plan

Build step 1 is done for Claude Code, along with the git checkpoints from step 2.

## Proposed stack

| Part | Choice |
|---|---|
| Window and UI | GPUI Kit 1.2 (fallback: egui 0.38) |
| Running the CLIs | tokio child processes, no daemons |
| Logs and usage | SQLite through rusqlite |
| Delivery | One Windows `.exe` with an installer |

## How each CLI is driven

| CLI | Command | Approvals in the window |
|---|---|---|
| Claude Code | `claude -p` with stream-json | Through a permission prompt tool |
| Codex | `codex app-server` over stdio | Built into the protocol |
| Antigravity | `agy acp` over stdio | Through the Agent Client Protocol |

Claude Code is started when a chat is opened and kept for its next message, so replies start sooner. It closes after ten idle minutes, when another chat takes its place, or with the window. Plain `codex exec` and `agy -p` cannot show approval requests in another app's window.

## Still to confirm

- The Claude Code and Antigravity CLI versions installed on the PC. Codex is 0.175.0.
- What Claude's limit events contain.
- Whether `agy acp` reports tokens and supports resuming a session.
- OpenAI's full terms.

Show "not available" for any limit or token count a CLI does not report officially. Antigravity's remaining quota is one of these.

## Build order

1. Window, database and the Claude adapter: start, stream, approve, cancel, resume.
2. Git checkpoints, then the test-and-fix loop, up to 3 tries. Checkpoints stay out of branch history.
3. Codex, then Antigravity.
4. Connectors, skills and Playwright.
5. Usage screen and installer.

## Done when

The same task, fixing a failing UI bug and confirming it with Playwright, works on all three CLIs from the app. The usage screen shows those runs, and a release build runs on Windows.

## Not in version 1

Parallel agents, a built-in code editor, and direct model API calls.
