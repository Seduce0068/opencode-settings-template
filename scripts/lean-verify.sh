#!/usr/bin/env bash
# Lean 4 formal verification for policy-guard (run from a systemd timer).
# Rebuilds the prover and re-checks that no `sorryAx` / custom axioms slipped in.
# Deprecated: prefer scripts/lean-verify.rs (kept for compatibility).
set -uo pipefail
repo="${POLICY_GUARD_REPO:-$HOME/work/repos/policy-guard}"
log="${LEAN_VERIFY_LOG:-$HOME/.local/share/lean-verify.log}"
lake="$HOME/.elan/bin/lake"

mkdir -p "$(dirname "$log")"
{
	printf '[%s] start\n' "$(date -Is)"
	if ! cd "$repo"; then
		printf 'repo missing: %s\n' "$repo"
		exit 1
	fi
	"$lake" build --wfail && "$lake" env lean CheckAxioms.lean
	rc=$?
	printf '[%s] exit=%s\n' "$(date -Is)" "$rc"
	exit "$rc"
} >>"$log" 2>&1
