#!/usr/bin/env bash
# Keep the local RAG index fresh when its dependencies are available.
# Runs ragcore doctor first and only ingests when Qdrant and the embedding
# endpoint are healthy, so the timer is a no-op instead of a failure otherwise.
set -uo pipefail
rag_dir="${RAG_DIR:-$HOME/document/deepseek-harness/default-workspace/rag_poc}"
log="${RAG_LOG:-$HOME/.local/share/rag-maintain.log}"
ragcore="${RAGCORE_BIN:-$HOME/.local/bin/ragcore}"
report=""
cleanup() {
	[ -n "${report:-}" ] && rm -f "$report"
}
trap cleanup EXIT

# Prefer the OpenCode Go embedding endpoint (OpenAI-compatible) when the
# console token is available; fall back to a local llama-server otherwise.
if [ -z "${OPENCODE_API_KEY:-}" ] && [ -r "$HOME/.dsh/.env" ]; then
	token="$(grep -m1 '^OPENCODE_CONSOLE_TOKEN=' "$HOME/.dsh/.env" | cut -d= -f2- | tr -d '\r')"
	case "$token" in
		\"*\") token="${token#\"}"; token="${token%\"}" ;;
		\'*\') token="${token#\'}"; token="${token%\'}" ;;
	esac
	[ -n "$token" ] && export OPENCODE_API_KEY="$token"
	unset token
fi
if [ -n "${OPENCODE_API_KEY:-}" ]; then
	export RAG_CLOUD_ENABLED="${RAG_CLOUD_ENABLED:-1}"
	export RAG_CLOUD_BASE_URL="${RAG_CLOUD_BASE_URL:-https://opencode.ai/inference/go/openai/v1}"
	export RAG_CLOUD_EMBED_MODEL="${RAG_CLOUD_EMBED_MODEL:-gemini-embedding-2}"
	export RAG_ALLOW_REMOTE_ENDPOINTS="${RAG_ALLOW_REMOTE_ENDPOINTS:-1}"
	export RAG_ALLOWED_ENDPOINT_HOSTS="${RAG_ALLOWED_ENDPOINT_HOSTS:-opencode.ai}"
	export RAG_VECTOR_SIZE="${RAG_VECTOR_SIZE:-3072}"
	export RAG_COLLECTION="${RAG_COLLECTION:-rag_cloud_3072}"
fi

mkdir -p "$(dirname "$log")"
{
	printf '[%s] start\n' "$(date -Is)"
	if ! cd "$rag_dir"; then
		printf 'rag dir missing: %s\n' "$rag_dir"
		exit 1
	fi
	report="$(mktemp)"
	# doctor exits non-zero when any check reports an error; the JSON report is
	# still complete, so parse it either way and fail only on unparsable output.
	"$ragcore" doctor --format json >"$report" 2>&1 || true
	if ! jq -e . "$report" >/dev/null 2>&1; then
		printf 'doctor produced no JSON:\n'
		cat "$report"
		exit 1
	fi
	status_of() { jq -r --arg n "$1" '.checks[] | select(.name == $n) | .status' "$report" 2>/dev/null | head -1; }
	qdrant="$(status_of qdrant)"
	embedding="$(status_of embedding)"
	rm -f "$report"
	report=""
	if [ "$qdrant" != "ok" ] || [ "$embedding" != "ok" ]; then
		printf 'skip: qdrant=%s embedding=%s\n' "${qdrant:-unknown}" "${embedding:-unknown}"
		exit 0
	fi
	"$ragcore" ingest --skip-unreadable
	rc=$?
	printf '[%s] ingest exit=%s\n' "$(date -Is)" "$rc"
	exit "$rc"
} >>"$log" 2>&1
