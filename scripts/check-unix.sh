#!/bin/sh
# Compiles and tests the Unix-only code in WSL (clippy + cargo test). Run from Git bash on Windows.
# Distro: $COLOMBO_WSL_DISTRO, default archlinux. Setup: see "Commands" in AGENTS.md.
set -e

distro="${COLOMBO_WSL_DISTRO:-archlinux}"

if ! command -v wsl.exe >/dev/null 2>&1; then
  echo "check-unix: warning: wsl.exe not found, Unix code not checked (CI still checks it)." >&2
  exit 0
fi

# wsl.exe -l prints UTF-16: drop the NUL bytes before matching the distro name.
if ! wsl.exe -l -q 2>/dev/null | tr -d '\000\r' | grep -qx "$distro"; then
  echo "check-unix: warning: WSL distro '$distro' not found, Unix code not checked (CI still checks it)." >&2
  exit 0
fi

repo=$(pwd)
if command -v cygpath >/dev/null 2>&1; then
  repo=$(cygpath -m "$repo")
fi

# --cd converts the Windows path. The script goes through stdin because wsl.exe expands $ in its arguments.
# MSYS_NO_PATHCONV stops Git bash from rewriting the arguments of wsl.exe.
MSYS_NO_PATHCONV=1 wsl.exe -d "$distro" --cd "$repo/src-tauri" -- bash -l -s <<'EOF'
set -e
export CARGO_TARGET_DIR="$HOME/.cache/colombo-sync-target"
cargo clippy --all-targets -- -D warnings
cargo test
EOF
