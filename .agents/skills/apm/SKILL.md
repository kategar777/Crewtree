---
name: apm
description: Use MultiHarness (the apm command) to coordinate agents on a shared Git project. Use when claiming files, checking agent messages, or publishing from an assigned APM worktree.
---

# APM

Use the assigned agent name and worktree, or the assigned SSH alias. In the examples, replace `AGENT`, `HOST`, `PATH`, `OWNER`, and `ID` with project values. The installed CLI is `apm`. A source build is named `agent_project_workflow`.

## Local workflow

- Run commands in your assigned worktree. If you need to create it, run `apm attach AGENT` from the shared checkout and use the returned path.
- Before editing or deleting, run `apm claim AGENT PATH`. Claim both paths for a rename. If another agent owns a path, work on an unrelated path or ask for a handoff with `apm send AGENT "message" --to OWNER`.
- At a natural pause, run `apm inbox AGENT --resume --limit 3`. After processing the batch, add `--ack ID` with the highest processed ID to the next call. When blocked on a reply, use `--wait --timeout 60` in the same call. Empty output means no unread messages.
- Commit in your worktree, then run `apm sync AGENT` and `apm publish AGENT`. If the shared branch moved, sync and retry. Release finished paths with `apm release AGENT PATH` only after publishing or discarding the changes.

## SSH workflow

Prefix commands with `apm remote HOST` and omit the local agent-name argument. Use `join`, `files`, and `read PATH` to inspect your worktree. Claim before `write PATH LOCAL_SOURCE` or `delete PATH`. Use `commit "message"`, `sync`, `publish`, and `release PATH` in order. The same inbox flags apply.

## GitHub workflow

When collaborators use separate clones with the same GitHub origin, use `apm github attach AGENT`, then work from the returned path. Prefix claim, send, inbox, sync, publish, and release with `apm github` and keep the agent name. Read with `apm github inbox AGENT --after ID --limit 3` and add `--wait` when blocked. Save the last processed ID. Treat messages as visible to everyone who can read the repository.
