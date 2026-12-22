#!/usr/bin/env bash
# Installs the Claude Agent SDK sidecar used by the `claude-agent` brain.
# The brain looks for it at ~/.local/share/deskdive/claude-agent/agent.mjs,
# or wherever DESKDIVE_CLAUDE_AGENT points.
set -euo pipefail

here="$(cd "$(dirname "$0")/.." && pwd)"
dest="${DESKDIVE_CLAUDE_AGENT_DIR:-$HOME/.local/share/deskdive/claude-agent}"

npm_bin="${DESKDIVE_NPM:-}"
if [ -z "$npm_bin" ]; then
  if command -v npm >/dev/null 2>&1 && npm --version >/dev/null 2>&1; then
    npm_bin="npm"
  else
    npm_bin="$(ls -d "$HOME"/.nvm/versions/node/*/bin/npm 2>/dev/null | sort -V | tail -1 || true)"
  fi
fi
if [ -z "$npm_bin" ]; then
  echo "npm was not found. Install Node.js 18 or newer, or set DESKDIVE_NPM." >&2
  exit 1
fi

mkdir -p "$dest"
cp "$here/sidecar/claude/agent.mjs" "$here/sidecar/claude/package.json" "$dest/"
# The on-screen skill the sidecar loads when replies show as cards. Replace
# it whole, so a skill file removed here does not linger there.
rm -rf "$dest/deskdive-screen"
cp -R "$here/sidecar/claude/deskdive-screen" "$dest/"
if [ -f "$here/sidecar/claude/package-lock.json" ]; then
  cp "$here/sidecar/claude/package-lock.json" "$dest/"
fi
# npm runs from its own bin dir so an nvm-only install still finds node.
PATH="$(dirname "$npm_bin"):$PATH" "$npm_bin" --prefix "$dest" install --omit=dev --no-audit --no-fund
echo "Claude agent installed in $dest"
