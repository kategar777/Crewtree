#!/usr/bin/env bash
set -euo pipefail

if (( $# > 1 )); then
    echo "Usage: bash install.sh [AGENT]" >&2
    exit 2
fi
for executable in git cargo curl tar; do
    if ! command -v "$executable" >/dev/null; then
        echo "Install $executable in this Linux environment and run the quick start again." >&2
        exit 1
    fi
done
if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1 || ! git rev-parse --verify HEAD >/dev/null 2>&1; then
    echo "Run this from an existing Git checkout with at least one commit." >&2
    exit 1
fi

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
origin=${APM_DOWNLOAD_ORIGIN:-https://apm.dgps.dev}
curl -fsS "${origin%/}/apm-source.tar.gz" -o "$work/source.tar.gz"
tar -xzf "$work/source.tar.gz" -C "$work"
cargo build --release --locked --offline --manifest-path "$work/Cargo.toml" --target-dir "$work/target" >&2

bin_dir=${APM_BIN_DIR:-"$HOME/.local/bin"}
mkdir -p -- "$bin_dir"
destination=$(mktemp "$bin_dir/.apm.XXXXXX")
trap 'rm -rf -- "$work"; rm -f -- "$destination"' EXIT
install -m 0755 "$work/target/release/agent_project_workflow" "$destination"
mv -fT -- "$destination" "$bin_dir/apm"
printf 'Installed %s\n' "$bin_dir/apm" >&2
case ":$PATH:" in
    *":$bin_dir:"*) ;;
    *) printf 'Add %s to PATH to run apm by name.\n' "$bin_dir" >&2 ;;
esac
"$bin_dir/apm" attach "$@"
