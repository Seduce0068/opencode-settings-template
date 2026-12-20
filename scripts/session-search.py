#!/usr/bin/env python3
"""Search past opencode sessions from the raw event log.

The source of truth is ~/.local/share/opencode/opencode.db (read-only).
This builds a separate FTS5 index so the raw log is never modified.
"""
from __future__ import annotations

import argparse
import json
import os
import sqlite3
import sys
import time
import urllib.parse
from pathlib import Path

SOURCE = Path(os.environ.get(
    "OPENCODE_DB", Path.home() / ".local/share/opencode/opencode.db"
))
INDEX = Path(os.environ.get(
    "OPENCODE_SESSION_INDEX", Path.home() / ".local/share/opencode/session-index.db"
))

SCHEMA = """
CREATE VIRTUAL TABLE IF NOT EXISTS docs USING fts5(
  text,
  session_id UNINDEXED,
  message_id UNINDEXED,
  role UNINDEXED,
  time_created UNINDEXED,
  tokenize='trigram'
);
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT);
"""


def connect_source() -> sqlite3.Connection:
    encoded = urllib.parse.quote(str(SOURCE.expanduser().resolve()), safe="/:")
    uri = f"file:{encoded}?mode=ro"
    con = sqlite3.connect(uri, uri=True)
    con.row_factory = sqlite3.Row
    return con


def connect_index() -> sqlite3.Connection:
    INDEX.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    if not INDEX.exists():
        fd = os.open(INDEX, os.O_RDWR | os.O_CREAT, 0o600)
        os.close(fd)
    os.chmod(INDEX, 0o600)
    con = sqlite3.connect(INDEX)
    con.row_factory = sqlite3.Row
    con.executescript(SCHEMA)
    return con


def text_of(data: str) -> str | None:
    try:
        obj = json.loads(data)
    except Exception:
        return None
    if not isinstance(obj, dict):
        return None
    if isinstance(obj.get("text"), str):
        return obj["text"]
    # Some message payloads nest content parts.
    content = obj.get("content")
    if isinstance(content, list):
        chunks = [c.get("text") for c in content if isinstance(c, dict) and isinstance(c.get("text"), str)]
        if chunks:
            return "\n".join(chunks)
    return None


def rebuild(idx: sqlite3.Connection) -> int:
    src = connect_source()
    idx.execute("DELETE FROM docs")
    rows = 0
    for row in src.execute(
        "SELECT session_id, id, type, time_created, data FROM session_message "
        "WHERE type IN ('user','system','synthetic')"
    ):
        t = text_of(row["data"])
        if not t:
            continue
        idx.execute(
            "INSERT INTO docs(text, session_id, message_id, role, time_created) VALUES (?,?,?,?,?)",
            (t, row["session_id"], row["id"], row["type"], row["time_created"]),
        )
        rows += 1
    for row in src.execute(
        "SELECT session_id, message_id, type, time_created, data FROM session_part "
        "WHERE type = 'text'"
    ):
        t = text_of(row["data"])
        if not t:
            continue
        idx.execute(
            "INSERT INTO docs(text, session_id, message_id, role, time_created) VALUES (?,?,?,?,?)",
            (t, row["session_id"], row["message_id"], "assistant", row["time_created"]),
        )
        rows += 1
    idx.execute("INSERT OR REPLACE INTO meta(key,value) VALUES('built_at',?)", (str(int(time.time())),))
    idx.commit()
    src.close()
    return rows


def _escape_like(text: str) -> str:
    return text.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


def search(idx: sqlite3.Connection, query: str, limit: int) -> list[sqlite3.Row]:
    # Trigram needs >= 3 characters; fall back to LIKE for shorter queries.
    if len(query.strip()) < 3:
        pattern = f"%{_escape_like(query)}%"
        return idx.execute(
            "SELECT session_id, role, time_created, text FROM docs "
            "WHERE text LIKE ? ESCAPE '\\' ORDER BY time_created DESC LIMIT ?",
            (pattern, limit),
        ).fetchall()
    sql = (
        "SELECT session_id, role, time_created, "
        "snippet(docs, 0, '[', ']', '…', 24) AS text "
        "FROM docs WHERE docs MATCH ? ORDER BY rank LIMIT ?"
    )
    try:
        return idx.execute(sql, (query, limit)).fetchall()
    except sqlite3.OperationalError:
        quoted = '"' + query.replace('"', '""') + '"'
        return idx.execute(sql, (quoted, limit)).fetchall()


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("query", nargs="?", help="FTS query (3+ chars) or substring")
    ap.add_argument("-n", "--limit", type=int, default=10)
    ap.add_argument("--rebuild", action="store_true")
    ap.add_argument("--stats", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()

    if not SOURCE.exists():
        print(f"source not found: {SOURCE}", file=sys.stderr)
        return 1

    idx = connect_index()
    if args.rebuild or idx.execute("SELECT count(*) FROM docs").fetchone()[0] == 0:
        n = rebuild(idx)
        print(f"indexed {n} documents into {INDEX}", file=sys.stderr)

    if args.stats:
        n = idx.execute("SELECT count(*) FROM docs").fetchone()[0]
        print(f"documents: {n}")
        print(f"index: {INDEX}")
        return 0

    if not args.query:
        ap.print_help()
        return 2

    rows = search(idx, args.query, args.limit)
    titles = {}
    src = connect_source()
    for r in rows:
        sid = r["session_id"]
        if sid not in titles:
            t = src.execute("SELECT title FROM session_v2 WHERE id = ?", (sid,)).fetchone()
            titles[sid] = t["title"] if t else ""
    src.close()

    out = []
    for r in rows:
        item = {
            "session_id": r["session_id"],
            "title": titles.get(r["session_id"], ""),
            "role": r["role"],
            "time": time.strftime("%Y-%m-%d %H:%M", time.localtime((r["time_created"] or 0) / 1000)),
            "snippet": r["text"],
        }
        out.append(item)

    if args.json:
        print(json.dumps(out, ensure_ascii=False, indent=2))
    else:
        for i, item in enumerate(out, 1):
            print(f"{i}. {item['time']} [{item['role']}] {item['title']}")
            print(f"   {item['snippet'].replace(chr(10), ' ')}")
            print(f"   session: {item['session_id']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
