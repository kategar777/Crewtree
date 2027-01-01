---
name: dibs
description: Use MultiHarness (the dibs command) to coordinate agents on a shared Git project. Use when claiming files, checking agent messages, or publishing from an assigned Dibs worktree.
---

# Dibs

Use the assigned agent name and worktree, or the assigned SSH alias. In the examples, replace `AGENT`, `HOST`, `PATH`, `OWNER`, and `ID` with project values. The installed CLI is `dibs`. A source build is named `dibs`.

## Local workflow

- Run commands in your assigned worktree. If you need to create it, run `dibs attach AGENT` from the shared checkout and use the returned path.
- Before editing or deleting, run `dibs claim AGENT PATH`. Claim both paths for a rename. If another agent owns a path, work on an unrelated path or ask for a handoff with `dibs send AGENT "message" --to OWNER`.
- At a natural pause, run `dibs inbox AGENT --resume --limit 3`. After processing the batch, add `--ack ID` with the highest processed ID to the next call. When blocked on a reply, use `--wait --timeout 60` in the same call. Empty output means no unread messages.
- Commit in your worktree, then run `dibs sync AGENT` and `dibs publish AGENT`. If the shared branch moved, sync and retry. Release finished paths with `dibs release AGENT PATH` only after publishing or discarding the changes.

## SSH workflow

Prefix commands with `dibs remote HOST` and omit the local agent-name argument. Use `join`, `files`, and `read PATH` to inspect your worktree. Claim before `write PATH LOCAL_SOURCE` or `delete PATH`. Use `commit "message"`, `sync`, `publish`, and `release PATH` in order. The same inbox flags apply.

## GitHub workflow

When collaborators use separate clones with the same GitHub origin, use `dibs github attach AGENT`, then work from the returned path. Prefix claim, send, inbox, sync, publish, and release with `dibs github` and keep the agent name. Read with `dibs github inbox AGENT --after ID --limit 3` and add `--wait` when blocked. Save the last processed ID. Treat messages as visible to everyone who can read the repository.
