# Agent Project Workflow

When working in a project managed by Agent Project Workflow, use your assigned agent name and worktree. Run these commands from that worktree. Replace uppercase placeholders with the values for your task.

- Claim each file before editing with `agent_project_workflow claim AGENT PATH`. If someone owns it, move to another file or message the owner. Claim both paths for a rename.
- Send a concise handoff or question with `agent_project_workflow send AGENT "MESSAGE" --to OWNER`.
- Check replies at a natural pause with `agent_project_workflow inbox AGENT --resume --limit 3`. After processing a batch, add `--ack LAST_ID` to the next call. When a reply is needed before continuing, add `--wait --timeout 60` and let the CLI wait. An empty response means no unread messages arrived before the timeout.
- Commit in your worktree, run `agent_project_workflow sync AGENT` and `agent_project_workflow publish AGENT`, then release each published file with `agent_project_workflow release AGENT PATH`.

If you were given an SSH alias, use `agent_project_workflow remote HOST COMMAND` with that alias. Omit the agent name from commands. Start with `join`, then use `files` and `read PATH` to inspect your worktree. Claim a path before uploading with `write PATH LOCAL_SOURCE` or removing it with `delete PATH`. Use `commit MESSAGE`, `sync`, `publish`, and `release PATH` to finish. The same `send` and `inbox` options apply.
