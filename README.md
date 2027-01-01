# MultiHarness

![MultiHarness, the desktop app, in 30 seconds](https://raw.githubusercontent.com/kategar777/MultiHarness/e8705a1251b83e32572ba3ea54d87746bc2062d6/docs/media/multiharness.gif)

[Watch the video with sound (MP4)](https://cdn.jsdelivr.net/gh/kategar777/MultiHarness@e8705a1251b83e32572ba3ea54d87746bc2062d6/docs/media/multiharness.mp4)

A lightweight desktop app for Windows, macOS and Linux that runs coding tasks on Claude Code, Codex and Antigravity from one window. It is written in Rust.

MultiHarness starts the CLI you pick, shows its output and approval requests, and tracks sessions and usage. The CLIs do the agent work and keep their own logins.

## Features

- **Pick your agent.** Claude Code, Codex or Antigravity. The app says if one isn't installed.
- **Swarm Mode.** Your agent splits a message into 7 subtasks, 7 workers look into them at once without changing anything, and the agent then does the work with their reports. Workers can come from every installed CLI in turn, or from one you choose. Each message costs about nine runs of your quota.
- **Auto.** Swarm where your chosen model leads and picks a CLI for each subtask.
- **Three modes.** Plan only reads and saves a Markdown plan file. Limited access asks before each write, command or outside call. Full access runs without asking, once you confirm it.
- **Stale check.** In a git project, a write or command is blocked if the files changed since the agent started from them.
- **Separate copies.** Swarm runs, or a blocked task, can work in their own git worktree that you apply or discard. See [docs/modes.md](docs/modes.md) for the details and limits.
- **Updates.** The app tells you about a new release and installs it when you ask (Windows and AppImage), opens the new disk image (macOS), or links to the download (`.deb`).

## Status

Early. Claude Code, Codex and Antigravity work. Connectors, skills, Playwright, the test loop and the usage screen are not built yet. See [docs/plan.md](docs/plan.md).

## Building

Needs Rust 1.89 or newer, Git, and at least one of Claude Code, Codex or Antigravity signed in.

```sh
cargo run --release
```

GitHub Actions lints, tests and builds MultiHarness for Windows, macOS and Linux, and keeps each build as a download on the run.

Linux needs the packages listed in [.github/workflows/build.yml](.github/workflows/build.yml).

## Working on it

Agents share this repo through [Dibs](https://kategar.click/dibs) (Dibs). It runs on Linux or in WSL and needs Git, curl and Rust 1.89 or newer.

Clone the repo inside WSL, then run this from the checkout:

```sh
curl -fsS https://raw.githubusercontent.com/kategar777/MultiHarness/main/quickstart/install.sh | bash -s -- claude
dibs attach codex
dibs attach antigravity
```

Each command prints that agent's worktree path. Start the agent in that folder. Its rules are in [AGENTS.md](AGENTS.md).

Claims, messages and worktrees live inside your clone's `.git` folder, so they are not pushed to GitHub. People on different machines need Dibs's SSH setup to share them, or can work through branches and pull requests.

## License

[MIT](LICENSE). The bundled Geist fonts and Phosphor icons keep their own licenses, found next to them in `crates/app/assets`.
