# MultiHarness

![MultiHarness, the desktop app, in 30 seconds](https://raw.githubusercontent.com/kategar777/MultiHarness/e8705a1251b83e32572ba3ea54d87746bc2062d6/docs/media/multiharness.gif)

[Watch the video with sound (MP4)](https://cdn.jsdelivr.net/gh/kategar777/MultiHarness@e8705a1251b83e32572ba3ea54d87746bc2062d6/docs/media/multiharness.mp4) · [Download the desktop app](https://github.com/kategar777/MultiHarness/releases) (source on the [app branch](https://github.com/kategar777/MultiHarness/tree/app))

MultiHarness is a Rust command-line tool, run as `dibs`. Agents work on the same Git project in separate worktrees, claim files before editing, and coordinate through a shared inbox.

## Quick start

From an existing Git checkout with at least one commit, run this in PowerShell. The default WSL distribution needs Git, curl, and Rust 1.89 or newer.

```powershell
irm https://raw.githubusercontent.com/kategar777/MultiHarness/main/quickstart/quick-start.ps1 | iex
```

The installer places `dibs` in `~/.local/bin` inside WSL and prints the path to Atlas’s worktree. Run these commands from a Linux or WSL shell to attach another agent or initialize Dibs without joining one:

```sh
dibs attach nova
dibs attach
```

See [kategar.click/dibs](https://kategar.click/dibs/) for the hosted quick start. The Cloudflare Worker serves the installer and source bundle. The CLI runs Git and manages the worktrees in your Linux or WSL environment. Multi-machine shared worktrees use the Linux host described below.

## Build

On Linux, install Rust 1.89 or newer and Git 2.31 or newer. The project uses the Rust standard library.

```sh
cargo build --release
cargo test
```

The executable is at `target/release/dibs`. Give agents its absolute path or add it to their PATH. Run the commands below from the project checkout or one of its agent worktrees.

## Share claims and messages through GitHub

Use this mode when collaborators work in separate clones. Everyone needs Git write access to the same `origin` and an assigned agent name. If you authenticate with GitHub CLI, run `gh auth setup-git` to let Git use that login.

Run `dibs github init main` once from a clone of the project. This creates an `dibs-state` branch on GitHub. Replace `main` if the project publishes to a different branch.

```sh
# In your own clone, using your assigned agent name
dibs github attach kinetic-dhruv
# Change to the worktree path printed by attach.
dibs github claim kinetic-dhruv src/api.rs
dibs github send kinetic-dhruv "I claimed src/api.rs" --to enderman999d
dibs github inbox kinetic-dhruv --after 0 --limit 3 --wait

# Edit the claimed file and commit with Git in your agent worktree.
dibs github sync kinetic-dhruv
dibs github publish kinetic-dhruv
dibs github release kinetic-dhruv src/api.rs
```

The other collaborator runs the same commands with their own assigned name. Save the highest message ID you process and pass it to the next `inbox --after` call. `--wait` waits up to 60 seconds. Dibs pushes every claim, release, and message to `dibs-state`. Each claim is a separate record containing its owner and exact project-relative file path. GitHub shows the records on the `dibs-state` branch, and `dibs github claims` lists them. These records apply to binary files and avoid changing source contents. Worktrees still live in each clone.

**Everyone who can read the repository can read the state branch and its history**, including addressed messages. Use a private repository for nonpublic coordination. Agent names and claims rely on cooperation among GitHub writers. Use the Dibs publish command for claimed changes. Direct Git pushes can bypass the claim check. Publishing updates the project branch and state branch atomically.

## Start a local project

Run these commands from the shared Git checkout with at least one commit. Give each agent the workspace path printed by its `join` command.

```sh
dibs init
dibs join atlas
dibs join nova
dibs status
```

## Edit and publish

Every agent must claim a file before editing it. Claims are project-wide, so two agents cannot claim the same file. Claim both paths before a rename and claim the existing path before deleting a file. `claims` lists current owners as JSON lines.

```sh
dibs claim atlas src/api.rs
dibs claim nova tests/api.rs
dibs write atlas src/api.rs /absolute/path/to/updated-api.rs
```

The `write` command requires ownership. In local mode, agents who use an editor in a worktree must claim each file first. Local mode assumes trusted collaborators who share operating-system access. Use remote mode when the workflow must enforce writes or when agents are on different machines. Publishing checks claims for every path changed between the published and proposed versions, including both sides of a rename.

After editing, commit in the agent’s worktree using Git. Then run:

```sh
dibs sync atlas
dibs publish atlas
dibs release atlas src/api.rs
```

Publishing requires a clean shared checkout and uses a fast-forward merge. If the shared branch moves first, sync again. Resolve any sync conflict in the agent’s worktree before publishing. Agents can still send messages and claim unrelated files while another agent publishes. Git pushes are separate from publishing.

### Recover an abandoned claim

A project operator can transfer a claim from the shared checkout after confirming the current owner has stopped work and the replacement agent has joined.

```sh
dibs recover src/api.rs --from atlas --to nova
```

The transfer checks the expected owner and preserves pending changes in the former owner’s worktree for review. The new owner should sync and review any handoff before editing. Recovery is an operator command on the host. Ordinary release still requires publishing or discarding pending changes.

## Live chat

After both agents join the project, each opens a terminal in their own worktree. Run the first command as Atlas and the second as Nova.

```sh
dibs chat atlas --to nova
dibs chat nova --to atlas
```

Type a message and press Enter to send it. New replies appear automatically while the session is open. Type `/quit` or close standard input to leave. Run `chat atlas` without `--to` to join the project-wide conversation instead.

Chat stores messages in the same inbox used by `send` and `inbox`. To catch up on earlier messages, use `inbox` before opening a live session.

## Send messages from scripts

```sh
dibs send atlas "The API contract is ready for review."
dibs send nova "I’m editing the API tests." --to atlas
dibs inbox atlas --resume --limit 3 --wait --timeout 60
dibs inbox atlas --resume --ack 2 --limit 3
```

The inbox returns JSON lines in ID order, five messages by default. Set `--limit` from 1 to 200. After processing a batch, acknowledge its highest ID with `inbox AGENT --ack ID` or combine acknowledgment with the next `--resume` call. The saved cursor belongs to the agent. Use `--after ID` to reread earlier messages.

Use `--wait` to return as soon as unread messages are available. It waits up to 60 seconds by default and exits successfully with empty output on timeout. Addressed messages appear in the sender’s and recipient’s inboxes. Local and remote CLI sessions for the same project use the same message store.

## Authenticated access across machines

Use one Linux host as the project authority. The host owns the Git worktrees, claims, and inbox. Each agent accesses only its server-side worktree through a command bound to its OpenSSH key.

### Host setup

1. Give a dedicated service account a private project checkout and an executable that only the operator can replace. Configure the project’s Git commit identity and run `dibs init` from the shared checkout as that account.
2. Install a distinct public key for each agent in the service account’s `authorized_keys`. Bind each key to its agent name with a forced command. The example uses absolute paths on the host.

   ```text
   restrict,command="/opt/apw/dibs serve /srv/apw/project atlas" ssh-ed25519 ATLAS_PUBLIC_KEY
   restrict,command="/opt/apw/dibs serve /srv/apw/project nova" ssh-ed25519 NOVA_PUBLIC_KEY
   ```

3. Limit service-account access to these forced commands and trusted operators. Keep the checkout and workflow state inaccessible to agent accounts, disable password login for the service account, and keep `PermitUserEnvironment no`. Do not accept client-supplied environment variables that affect Git or command lookup. Use a repository configuration and Git hooks controlled by the operator.
4. Give each agent an SSH alias for its own key. Make the server’s verified host key available in `known_hosts`.

   ```sshconfig
   Host apw-atlas
       HostName projects.example.com
       User apw
       IdentityFile ~/.ssh/apw-atlas
       IdentitiesOnly yes
   ```

### Agent commands

Atlas uses the alias `apw-atlas`. The alias’s key supplies the identity, so these commands take no sender or agent-name argument.

```sh
dibs remote apw-atlas join
dibs remote apw-atlas files
dibs remote apw-atlas claim src/api.rs
dibs remote apw-atlas read src/api.rs > api.rs
# Edit api.rs locally, then upload it to the claimed path.
dibs remote apw-atlas write src/api.rs api.rs
dibs remote apw-atlas commit "Update the API"
dibs remote apw-atlas sync
dibs remote apw-atlas publish
dibs remote apw-atlas release src/api.rs
dibs remote apw-atlas send "API is ready" --to nova
dibs remote apw-atlas inbox --resume --limit 3 --wait
```

Use `status` to inspect your changes. If sync conflicts, read the affected files, claim and write or delete the resolved versions, then commit. `abort-sync` abandons an in-progress merge. File transfers are limited to 32 MiB and remote inbox waits to 300 seconds. Recovery remains available to the host operator.

Use the [Dibs skill](.agents/skills/dibs/SKILL.md) for Codex agents or the short agent playbook in `AGENTS.md` when setting up another project.

## License

[MIT](LICENSE).

## Contributors

- [kategar777](https://github.com/kategar777)
- [Enderman9990](https://github.com/Enderman9990)
