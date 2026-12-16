#!/usr/bin/env bash
# mcp-relay をビルドして ~/.local/bin に置く。
set -euo pipefail
SRC="$(cd "$(dirname "$0")" && pwd)"
cd "$SRC"
cargo build --release
mkdir -p "$HOME/.local/bin"
TARGET_DIR="${CARGO_TARGET_DIR:-$SRC/target}"
install -m 0755 "$TARGET_DIR/release/mcp-relay" "$HOME/.local/bin/mcp-relay"
echo "installed: $HOME/.local/bin/mcp-relay"
