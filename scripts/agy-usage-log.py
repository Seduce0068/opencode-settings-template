#!/usr/bin/env python3
"""Record Antigravity quota from `agy usage --json` as one JSONL line.

Usage:
  agy-usage-log.py            # record now and print a summary
  agy-usage-log.py --show     # print the last record only

The log lives in $AGY_USAGE_LOG (default ~/.local/share/agy-usage-log/usage.jsonl).
Only quota fractions and reset times are stored. conversation_id, tokens and any
account identifier are dropped on purpose.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import subprocess
import sys
from pathlib import Path

DEFAULT_LOG = Path.home() / ".local" / "share" / "agy-usage-log" / "usage.jsonl"


def fetch() -> dict:
    result = subprocess.run(
        ["agy", "usage", "--json"],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    if result.returncode != 0:
        raise SystemExit(f"agy usage failed ({result.returncode}): {result.stderr.strip()[:400]}")
    try:
        payload = json.loads(result.stdout)
    except json.JSONDecodeError as exc:
        raise SystemExit(f"agy usage returned invalid JSON: {exc}") from None
    if payload.get("status") != "SUCCESS":
        raise SystemExit(f"agy usage status={payload.get('status')!r}")
    return payload


def extract(payload: dict) -> list[dict]:
    groups = (
        payload.get("command", {})
        .get("data", {})
        .get("groups", [])
    )
    buckets: list[dict] = []
    for group in groups:
        for bucket in group.get("buckets", []):
            if bucket.get("remaining_fraction") is None:
                continue
            buckets.append(
                {
                    "group": group.get("name"),
                    "bucket": bucket.get("id"),
                    "window": bucket.get("window"),
                    "remaining_fraction": bucket.get("remaining_fraction"),
                    "reset_time": bucket.get("reset_time"),
                }
            )
    return buckets


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--show", action="store_true", help="print the last record and exit")
    args = parser.parse_args()

    log_path = Path(os.environ.get("AGY_USAGE_LOG", DEFAULT_LOG)).expanduser()

    if args.show:
        if not log_path.exists():
            print(f"no log at {log_path}", file=sys.stderr)
            return 1
        lines = [line for line in log_path.read_text(encoding="utf-8").splitlines() if line.strip()]
        if not lines:
            print(f"empty log at {log_path}", file=sys.stderr)
            return 1
        print(json.dumps(json.loads(lines[-1]), ensure_ascii=False, indent=2))
        return 0

    payload = fetch()
    buckets = extract(payload)
    record = {
        "captured_at": dt.datetime.now().astimezone().isoformat(timespec="seconds"),
        "buckets": buckets,
    }
    log_path.parent.mkdir(parents=True, exist_ok=True)
    with log_path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(record, ensure_ascii=False) + "\n")

    for item in buckets:
        pct = item["remaining_fraction"] * 100
        group = str(item.get("group") or "-")
        window = str(item.get("window") or "-")
        reset = str(item.get("reset_time") or "-")
        print(f"{group:<26} {window:<7} remaining {pct:5.1f}%  reset {reset}")
    print(f"appended: {log_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
