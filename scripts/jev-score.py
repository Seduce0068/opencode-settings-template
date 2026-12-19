#!/usr/bin/env python3
"""Score markdown notes with Jev (OpenCode Go systemone endpoint).

The endpoint is a decision model, not a chat model:
  POST https://opencode.ai/inference/go/systemone/v1/systemone

Usage:
  export OPENCODE_GO_API_KEY=...   # or let the caller supply it
  jev-score.py notes/*.md
  jev-score.py --json notes/2026-12-05-*.md
  jev-score.py --no-cache docs/

Output is TSV by default: path, keep, kind, expand, quality, cost.
Results are cached under ~/.cache/jev-score/ keyed by model + content hash.
The API key is read from the environment only; it is never logged.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
import tempfile
import urllib.error
import urllib.request
from pathlib import Path

ENDPOINT = "https://opencode.ai/inference/go/systemone/v1/systemone"
DEFAULT_MODEL = "jev-1.14"
USER_AGENT = "opencode/1.0"
CACHE_DIR = Path.home() / ".cache" / "jev-score"

QUESTIONS = {
    "keep": {
        "type": "noul",
        "instructions": "Is this document worth keeping and expanding, rather than merging or deleting?",
    },
    "kind": {
        "type": "choice",
        "instructions": "Which document type fits best?",
        "criteria": {
            "note": "a thinking memo or investigation note",
            "chat": "a record of a conversation",
            "adr": "a decision record with options and consequences",
            "report": "a finished investigation or evaluation report",
            "reference": "stable reference material",
        },
    },
    "expand": {
        "type": "noul",
        "instructions": "Does this document need more work before it is usable?",
    },
    "quality": {
        "type": "score",
        "instructions": "How complete and usable is it now?",
        "criteria": ["stub", "partial", "complete", "exemplary"],
    },
}


def read_state(path: Path, limit: int) -> str:
    text = path.read_text(encoding="utf-8", errors="replace")
    if limit <= 0:
        return ""
    if len(text) <= limit:
        return text
    marker = "\n\n[...]\n\n"
    if limit <= len(marker):
        return text[:limit]
    budget = limit - len(marker)
    tail_len = budget // 5
    head_len = budget - tail_len
    tail = text[-tail_len:] if tail_len > 0 else ""
    return text[:head_len] + marker + tail


def cache_key(model: str, state: str) -> str:
    digest = hashlib.sha256(f"{model}\0{state}".encode()).hexdigest()
    return digest


def request(key: str, model: str, state: str, timeout: float) -> dict:
    body = json.dumps({"model": model, "state": state, "questions": QUESTIONS}).encode()
    req = urllib.request.Request(
        ENDPOINT,
        data=body,
        headers={
            "Authorization": f"Bearer {key}",
            "Content-Type": "application/json",
            "User-Agent": USER_AGENT,
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as response:
            return json.loads(response.read().decode())
    except urllib.error.HTTPError as error:
        detail = error.read().decode(errors="replace")[:300]
        raise SystemExit(f"jev-score: HTTP {error.code} for {ENDPOINT}: {detail}") from None
    except urllib.error.URLError as error:
        raise SystemExit(f"jev-score: network error: {error.reason}") from None


def score_file(path: Path, key: str, model: str, limit: int, timeout: float, cache: bool) -> dict:
    state = read_state(path, limit)
    key_hash = cache_key(model, state)
    cached = CACHE_DIR / f"{key_hash}.json"
    if cache and cached.exists():
        try:
            return json.loads(cached.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError):
            pass
    result = request(key, model, state, timeout)
    if cache:
        CACHE_DIR.mkdir(parents=True, exist_ok=True, mode=0o700)
        os.chmod(CACHE_DIR, 0o700)
        fd, tmp_name = tempfile.mkstemp(prefix=f".{key_hash}.", suffix=".tmp", dir=CACHE_DIR)
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                json.dump(result, fh, ensure_ascii=False)
            os.replace(tmp_name, cached)
        except Exception:
            try:
                os.unlink(tmp_name)
            except OSError:
                pass
            raise
    return result


def summarize(path: Path, result: dict) -> dict:
    answers = result.get("answers", {})
    usage = result.get("usage", {})

    def noul(name: str) -> str:
        value = answers.get(name, {}).get("noul")
        return f"{value:.3f}" if isinstance(value, (int, float)) else "-"

    kind = answers.get("kind", {})
    return {
        "path": str(path),
        "keep": noul("keep"),
        "kind": kind.get("choice", "-"),
        "kind_p": kind.get("probability"),
        "expand": noul("expand"),
        "quality": answers.get("quality", {}).get("score", "-"),
        "cost": usage.get("opencode", {}).get("list_cost", usage.get("cost", 0)),
    }


def expand_targets(targets: list[str]) -> list[Path]:
    files: list[Path] = []
    for target in targets:
        path = Path(target).expanduser()
        if path.is_dir():
            files.extend(sorted(path.rglob("*.md")))
        elif path.is_file():
            files.append(path)
        else:
            print(f"jev-score: not found: {target}", file=sys.stderr)
    return files


def main() -> int:
    parser = argparse.ArgumentParser(description="Score markdown notes with Jev.")
    parser.add_argument("targets", nargs="+", help="markdown files or directories")
    parser.add_argument("--model", default=DEFAULT_MODEL)
    parser.add_argument("--limit-chars", type=int, default=6000)
    parser.add_argument("--timeout", type=float, default=90.0)
    parser.add_argument("--json", action="store_true", help="emit JSON lines")
    parser.add_argument("--no-cache", action="store_true")
    args = parser.parse_args()

    key = os.environ.get("OPENCODE_GO_API_KEY", "").strip()
    if not key:
        print("jev-score: OPENCODE_GO_API_KEY is not set", file=sys.stderr)
        return 2

    files = expand_targets(args.targets)
    if not files:
        print("jev-score: no markdown files matched", file=sys.stderr)
        return 1

    total = 0.0
    header = ("path", "keep", "kind", "expand", "quality", "cost")
    if not args.json:
        print("\t".join(header))
    for path in files:
        result = score_file(path, key, args.model, args.limit_chars, args.timeout, not args.no_cache)
        row = summarize(path, result)
        total += float(row["cost"] or 0)
        if args.json:
            print(json.dumps(row, ensure_ascii=False))
        else:
            print("\t".join(str(row[name]) for name in header))
    if not args.json:
        print(f"# {len(files)} files, list_cost={total:.6f}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
