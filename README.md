# MultiHarness

A desktop app for Windows, macOS and Linux that runs coding tasks on Claude Code, Codex and Antigravity from one window. It is written in Rust.

![MultiHarness, the desktop app, in 30 seconds](https://raw.githubusercontent.com/kategar777/MultiHarness/e8705a1251b83e32572ba3ea54d87746bc2062d6/docs/media/multiharness.gif)

[Watch the video with sound (MP4)](https://cdn.jsdelivr.net/gh/kategar777/MultiHarness@e8705a1251b83e32572ba3ea54d87746bc2062d6/docs/media/multiharness.mp4)

## Download

Get the [latest release](https://github.com/kategar777/MultiHarness/releases/latest):

- Windows: `multiharness-windows.exe`
- macOS (Apple Silicon only, macOS 11 or later): `multiharness-macos-arm64.dmg`
- Linux: `multiharness-linux-x86_64.AppImage` or `multiharness-linux-amd64.deb`

You also need Git and at least one of Claude Code, Codex or Antigravity installed and signed in. MultiHarness starts that CLI and shows its output and approval requests. The CLIs do the agent work and keep their own logins.

The builds aren't signed, so Windows and macOS may warn before opening them.

## Features

- **Pick your agent.** Claude Code, Codex or Antigravity.
- **Three modes.** Plan only reads and saves a Markdown plan file. Limited access asks before each write, command or outside call. Full access runs without asking, once you confirm it.
- **Swarm Mode.** Your agent splits a message into 7 subtasks, 7 workers look into them at once without changing anything, and the agent then does the work with their reports. Each message costs about nine runs of your quota.
- **Auto.** Swarm where your chosen model leads and picks a CLI for each subtask.
- **Stale check.** In a git project, a write or command is blocked if the files changed since the agent started from them.
- **Separate copies.** Swarm runs, or a blocked task, can work in their own git worktree that you apply or discard.

See [modes](https://github.com/kategar777/MultiHarness/blob/app/docs/modes.md) for the details and limits.

## Status

Early. Full access loads a project's settings and runs its hooks without asking, so use it only on repositories you trust. Mode enforcement for Codex and Antigravity hasn't been tested against the real CLIs. The macOS build hasn't been run on Apple Silicon. Connectors, skills, Playwright, the test loop and the usage screen aren't built yet.

## Build from source

The app's source is on the [`app` branch](https://github.com/kategar777/MultiHarness/tree/app). You need Rust 1.89 or newer. Linux also needs the packages listed in [build.yml](https://github.com/kategar777/MultiHarness/blob/app/.github/workflows/build.yml).

```sh
git clone -b app https://github.com/kategar777/MultiHarness
cd MultiHarness
cargo run --release
```

## Dibs

This `main` branch holds [Dibs](docs/dibs.md), the command-line tool the agents working on MultiHarness use to claim files and message each other.

## License

[MIT](LICENSE).

## Contributors

- [kategar777](https://github.com/kategar777)
- [Enderman9990](https://github.com/Enderman9990)
