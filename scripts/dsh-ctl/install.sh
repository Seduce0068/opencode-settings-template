#!/usr/bin/env bash
# dsh-ctl をビルドし、バイナリと .desktop を配置する。
set -euo pipefail
SRC="$(cd "$(dirname "$0")" && pwd)"

echo "1/3 ビルド"
cd "$SRC"
cargo build --release

echo "2/3 バイナリを配置"
mkdir -p "$HOME/.local/bin"
TARGET_DIR="${CARGO_TARGET_DIR:-$SRC/target}"
install -m 0755 "$TARGET_DIR/release/dsh-ctl" "$HOME/.local/bin/dsh-ctl"

echo "3/3 .desktop を配置"
mkdir -p "$HOME/.local/share/applications"
home_esc="${HOME//\\/\\\\}"
home_esc="${home_esc//&/\\&}"
home_esc="${home_esc//|/\\|}"
for f in "$SRC"/desktop/dsh-*.desktop; do
  dest="$HOME/.local/share/applications/$(basename "$f")"
  sed "s|%h|${home_esc}|g" "$f" > "$dest"
  chmod 0644 "$dest"
done

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$HOME/.local/share/applications" || true
fi
if command -v kbuildsycoca6 >/dev/null 2>&1; then
  kbuildsycoca6 >/dev/null 2>&1 || true
fi

echo "done"
