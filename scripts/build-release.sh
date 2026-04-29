#!/usr/bin/env bash
# Stage-and-swap release build for Coalition.
#
# Why this exists: cargo cannot overwrite target/release/coalition.exe
# while a Claude Code session has the MCP server running, because
# Windows holds an exclusive image lock on a loaded executable. The OS
# does, however, allow that locked file to be *renamed* — the running
# process keeps a valid handle against whatever new path the file ends
# up at, so existing sessions are unaffected.
#
# We exploit that by renaming the in-use binary to a timestamped
# `.old.<stamp>` sibling before invoking cargo. Cargo then sees an
# empty release path and writes the new build cleanly. Old `.old.*`
# files are reaped on the next build, when no session has them open.
#
# The script is a no-op on platforms without the lock problem
# (Linux/macOS), but still works there — it just renames the unix
# binary `coalition` and rebuilds in place.

set -euo pipefail

repo_root="$(cd "$(dirname "$0")/.." && pwd)"
release_dir="$repo_root/target/release"

case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*|Windows_NT) binary_name="coalition.exe" ;;
  *)                                binary_name="coalition" ;;
esac

binary="$release_dir/$binary_name"

# Reap orphaned `.old.*` files from previous swaps. Any that are still
# locked by a long-lived session will fail to delete; we ignore those
# and try again next build.
if [[ -d "$release_dir" ]]; then
  shopt -s nullglob
  for old in "$release_dir"/$binary_name.old.*; do
    if rm -f "$old" 2>/dev/null; then
      echo "reaped $(basename "$old")"
    fi
  done
  shopt -u nullglob
fi

# Stage the in-use binary out of the way. Timestamped suffix avoids
# collisions when a previous `.old` couldn't be reaped (still locked).
if [[ -f "$binary" ]]; then
  stamp="$(date +%Y%m%d-%H%M%S)"
  staged="$binary.old.$stamp"
  mv "$binary" "$staged"
  echo "staged $(basename "$binary") -> $(basename "$staged")"
fi

# Path is now free. Hand off to cargo with any extra args passed through.
cd "$repo_root"
cargo build --release "$@"

echo "build complete: $binary"
