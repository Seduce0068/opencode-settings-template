#!/usr/bin/env bash
# Audit the lint / CI gate of local git repositories.
# Usage: repo-gate-audit.sh [root ...]
# Output: TSV with repo path, markdownlint, markdownlint-cli2, .githooks,
# core.hooksPath, CI workflow count, AGENTS.md, and the pre-commit hook state.
set -euo pipefail
: "${HOME:?repo-gate-audit: HOME is not set}"

roots=("$@")
if [ ${#roots[@]} -eq 0 ]; then
  roots=("$HOME/document" "$HOME/work" "$HOME/repos" "$HOME/work/repos")
fi

printf 'repo\tmarkdownlint\tcli2\tgithooks\thookspath\tci\tagents\tprecommit\n'
while IFS= read -r repo; do
  md=no; cli2=no; hooks=no; agents=no; precommit=-
  compgen -G "$repo/.markdownlint*" >/dev/null && md=yes
  compgen -G "$repo/.markdownlint-cli2*" >/dev/null && cli2=yes
  [ -d "$repo/.githooks" ] && hooks=yes
  [ -f "$repo/AGENTS.md" ] && agents=yes
  if [ -f "$repo/.githooks/pre-commit" ]; then
    if [ -x "$repo/.githooks/pre-commit" ]; then precommit="exec"; else precommit="noexec"; fi
  fi
  hookspath=$(git -C "$repo" config core.hooksPath 2>/dev/null || true)
  ci=$(find "$repo/.github/workflows" -maxdepth 1 \( -name '*.yml' -o -name '*.yaml' \) 2>/dev/null | wc -l) || ci=0
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "${repo#"$HOME"/}" "$md" "$cli2" "$hooks" "${hookspath:--}" "$ci" "$agents" "$precommit"
done < <(find "${roots[@]}" -maxdepth 4 -type d -name .git -prune -printf '%h\n' 2>/dev/null | sort)
