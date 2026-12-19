#!/usr/bin/env python3
"""Export the links that appeared in an OpenCode session.

Reads the read-only session database and writes two TSV files plus a summary:

  x-links.tsv     one row per unique X/Twitter post or article
  documents.tsv   one row per unique non-X URL (search/internal URLs filtered)
  summary.json    counts and the session id

The archive is meant for later triage, not for redistribution. Snippets are
short context fragments from the session, not copies of the linked pages.

Usage:
  session-links-export.py [--session ses_...] [--out DIR]
"""

from __future__ import annotations

import argparse
import collections
import datetime as dt
import json
import os
import re
import sqlite3
import sys
import urllib.parse
from pathlib import Path

DB = Path.home() / ".local" / "share" / "opencode" / "opencode.db"
DEFAULT_OUT = Path.home() / ".local" / "share" / "session-archive"
URL_RE = re.compile(r"https?://[^\s\"'<>\\)\]]+")
X_RE = re.compile(r"https?://(?:www\.)?(?:x|twitter)\.com/")
POST_RE = re.compile(r"/(status|article)/(\d+)")

# Hosts that are session plumbing, search pages, or asset CDNs, not documents.
SKIP_HOSTS = {
    "127.0.0.1",
    "localhost",
    "t.co",
    "pbs.twimg.com",
    "abs.twimg.com",
    "video.twimg.com",
    "www.gstatic.com",
    "ssl.gstatic.com",
    "duckduckgo.com",
    "html.duckduckgo.com",
    "lite.duckduckgo.com",
    "www.bing.com",
    "www.google.com",
    "google.com",
    "search.example.invalid",
}
SKIP_SUFFIXES = (".example.invalid",)


def walk(value: object):
    if isinstance(value, dict):
        for item in value.values():
            yield from walk(item)
    elif isinstance(value, list):
        for item in value:
            yield from walk(item)
    elif isinstance(value, str):
        yield value


def snippet(text: str, url: str, width: int = 180) -> str:
    index = text.find(url)
    if index < 0:
        return ""
    return re.sub(r"\s+", " ", text[max(0, index - 100) : index + width]).strip()


def is_document(url: str) -> bool:
    if X_RE.match(url):
        return False
    host = re.sub(r"^https?://", "", url).split("/", 1)[0].split(":", 1)[0].lower()
    if host in SKIP_HOSTS:
        return False
    if any(host.endswith(suffix) for suffix in SKIP_SUFFIXES):
        return False
    if re.fullmatch(r"\d+\.\d+\.\d+\.\d+", host):
        return False
    return True


def write_private_text(path: Path, content: str) -> None:
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as handle:
        handle.write(content)
    os.chmod(path, 0o600)


def main() -> int:
    parser = argparse.ArgumentParser(description="Export session links for triage.")
    parser.add_argument("--session", default=os.environ.get("OPENCODE_SESSION_ID"))
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--db", type=Path, default=DB)
    args = parser.parse_args()

    if not args.session:
        print("session-links-export: no session id (pass --session)", file=sys.stderr)
        return 2
    if not args.db.exists():
        print(f"session-links-export: database not found: {args.db}", file=sys.stderr)
        return 2

    db_uri = f"file:{urllib.parse.quote(str(args.db.resolve()), safe='/')}?mode=ro"
    connection = sqlite3.connect(db_uri, uri=True)
    x_links: dict[tuple[str, str], dict] = {}
    documents: dict[str, dict] = {}

    def add_x(url: str, ts: int, source: str, text: str) -> None:
        if not X_RE.match(url):
            return
        match = POST_RE.search(url)
        if not match:
            return
        key = (match.group(1), match.group(2))
        record = x_links.setdefault(
            key,
            {
                "kind": key[0],
                "id": key[1],
                "urls": set(),
                "first": ts,
                "last": ts,
                "count": 0,
                "sources": collections.Counter(),
                "snippet": "",
                "author": "",
            },
        )
        record["urls"].add(url.rstrip(".,;:"))
        record["first"] = min(record["first"], ts)
        record["last"] = max(record["last"], ts)
        record["count"] += 1
        record["sources"][source] += 1
        author = re.search(r"(?:x|twitter)\.com/([^/]+)/", url, re.IGNORECASE)
        if author and author.group(1) not in {"i", "intent", "hashtag", "search"}:
            record["author"] = author.group(1)
        if not record["snippet"]:
            record["snippet"] = snippet(text, url)

    def add_document(url: str, ts: int, source: str, text: str) -> None:
        clean = url.rstrip(".,;:")
        if not is_document(clean):
            return
        record = documents.setdefault(
            clean, {"url": clean, "first": ts, "last": ts, "count": 0, "sources": collections.Counter(), "snippet": ""}
        )
        record["first"] = min(record["first"], ts)
        record["last"] = max(record["last"], ts)
        record["count"] += 1
        record["sources"][source] += 1

    for ts, data in connection.execute(
        "select time_created, data from session_message where session_id=? and type='user'", (args.session,)
    ):
        try:
            payload = json.loads(data)
        except ValueError:
            continue
        text = json.dumps(payload, ensure_ascii=False)
        for url in URL_RE.findall(text):
            add_x(url, ts, "user", text)
            add_document(url, ts, "user", text)

    # Only tool *inputs* are links the session chose to open. Tool outputs are
    # page content and would flood the archive with asset and navigation URLs.
    for ts, kind, data in connection.execute(
        "select time_created, type, data from session_part where session_id=? and type='tool'", (args.session,)
    ):
        try:
            payload = json.loads(data)
        except ValueError:
            continue
        name = payload.get("name", kind)
        inputs = (payload.get("state") or {}).get("input") or {}
        urls: list[str] = []
        if name == "webfetch" and isinstance(inputs.get("url"), str):
            urls.append(inputs["url"])
        command = inputs.get("command") if isinstance(inputs, dict) else None
        if isinstance(command, str) and ("curl" in command or "x_thread" in command):
            urls.extend(URL_RE.findall(command))
        for url in urls:
            add_x(url, ts, name, command or url)
            add_document(url, ts, name, command or url)

    def stamp(ms: int) -> str:
        return dt.datetime.fromtimestamp(ms / 1000).astimezone().strftime("%Y-%m-%d %H:%M")

    x_rows = []
    for record in x_links.values():
        x_rows.append(
            {
                "first": stamp(record["first"]),
                "last": stamp(record["last"]),
                "author": record["author"],
                "kind": record["kind"],
                "id": record["id"],
                "url": f"https://x.com/{record['author'] or 'i'}/{record['kind']}/{record['id']}",
                "count": record["count"],
                "sources": ",".join(sorted(record["sources"])),
                "snippet": record["snippet"],
            }
        )
    x_rows.sort(key=lambda row: (row["first"], row["kind"], row["id"]))

    doc_rows = []
    for record in documents.values():
        doc_rows.append(
            {
                "first": stamp(record["first"]),
                "last": stamp(record["last"]),
                "host": re.sub(r"^https?://", "", record["url"]).split("/", 1)[0],
                "url": record["url"],
                "count": record["count"],
                "sources": ",".join(sorted(record["sources"])),
            }
        )
    doc_rows.sort(key=lambda row: row["first"])

    out = args.out / dt.date.today().isoformat()
    out.mkdir(parents=True, exist_ok=True)
    os.chmod(out, 0o700)

    def write_tsv(path: Path, rows: list[dict], fields: list[str]) -> None:
        lines = ["\t".join(fields)]
        for row in rows:
            lines.append("\t".join(re.sub(r"[\t\r\n]+", " ", str(row[field])) for field in fields))
        write_private_text(path, "\n".join(lines) + "\n")

    write_tsv(out / "x-links.tsv", x_rows, ["first", "last", "author", "kind", "id", "url", "count", "sources", "snippet"])
    write_tsv(out / "documents.tsv", doc_rows, ["first", "last", "host", "url", "count", "sources"])
    summary = {
        "session": args.session,
        "generated_at": dt.datetime.now().astimezone().isoformat(timespec="seconds"),
        "x_links": len(x_rows),
        "documents": len(doc_rows),
        "user_pasted_x": sum(1 for row in x_rows if "user" in row["sources"].split(",")),
    }
    write_private_text(out / "summary.json", json.dumps(summary, ensure_ascii=False, indent=2) + "\n")
    print(json.dumps(summary, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
