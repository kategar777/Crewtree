# MultiHarness

![MultiHarness, the desktop app, in 30 seconds](https://raw.githubusercontent.com/kategar777/Crewtree/app/docs/media/multiharness.gif)

[Watch the video with sound (MP4)](https://github.com/kategar777/Crewtree/blob/app/docs/media/multiharness.mp4)

A lightweight desktop app for Windows, macOS and Linux that runs coding tasks on Claude Code, Codex and Antigravity from one window. It is written in Rust. Claude Code works today; Codex and Antigravity are being added.

MultiHarness starts the CLI you pick, shows its output and approval requests, and tracks sessions and usage. The CLIs do the agent work and keep their own logins.

## Status

Early. Claude Code works: chats, live replies, approval prompts, a list of changed files and Undo. Codex, Antigravity, connectors, skills, Playwright, the test loop and the usage screen are not built yet. See [docs/plan.md](docs/plan.md).

## Building

Needs Rust 1.89 or newer, Git, and Claude Code signed in.

```sh
cargo run --release
```

GitHub Actions lints, tests and builds MultiHarness for Windows, macOS and Linux, and keeps each build as a download on the run.

Linux needs the packages listed in [.github/workflows/build.yml](.github/workflows/build.yml).

## Working on it

Agents share this repo through [Agent Project Workflow](https://apm.dgps.dev) (APM). It runs on Linux or in WSL and needs Git, curl and Rust 1.89 or newer.

Clone the repo inside WSL, then run this from the checkout:

```sh
curl -fsS https://apm.dgps.dev/install.sh | bash -s -- claude
apm attach codex
apm attach antigravity
```

Each command prints that agent's worktree path. Start the agent in that folder. Its rules are in [AGENTS.md](AGENTS.md).

Claims, messages and worktrees live inside your clone's `.git` folder, so they are not pushed to GitHub. People on different machines need APM's SSH setup to share them, or can work through branches and pull requests.

## License

[MIT](LICENSE). The bundled Geist fonts and Phosphor icons keep their own licenses, found next to them in `crates/app/assets`.
