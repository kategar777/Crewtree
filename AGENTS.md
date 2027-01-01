# MultiHarness agent rules

Read [docs/plan.md](docs/plan.md) before changing anything.

## Dibs

Use your assigned agent name (`claude`, `codex` or `antigravity`) and work only in your own worktree.

- Claim each file before editing it: `dibs claim AGENT PATH`. Claim both paths for a rename.
- If another agent owns the file, work on something else or message them: `dibs send AGENT "MESSAGE" --to OWNER`.
- Check messages at a natural pause: `dibs inbox AGENT --resume --limit 3`. Add `--ack ID` once you have handled them.
- Commit in your worktree, then run `dibs sync AGENT` and `dibs publish AGENT`. Release each file afterwards: `dibs release AGENT PATH`.

The full guide is in `.agents/skills/dibs/SKILL.md`. `.claude/skills/dibs/SKILL.md` is a copy for Claude Code, so change both together.

## Project rules

- Rust only. No Tauri, Electron, webview or JavaScript frontend.
- Do not build an agent loop, file tools or search tools. The CLIs do that work.
- Never read, copy or log login tokens.
- Never use skip-all-permissions flags by default.
- Back up a CLI's config file before changing it.

## Checks

These apply once `Cargo.toml` exists.

- Test: `cargo test`
- Lint: `cargo clippy --all-targets -- -D warnings`
- Format: `cargo fmt --check`
