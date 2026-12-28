#!/usr/bin/env python3
"""Digest of Huss's recent voice commands, for the huss-review skill. Only reads.

Usage: digest.py [DAYS]   (default 7)

Prints each command given to the director with what it did, what failed and what it answered, then
the sessions it started that failed, and totals. Sound and dictation are never saved, so neither
is here.
"""
import collections
import datetime
import json
import re
import sys
from pathlib import Path

DATA = Path.home() / "Library/Application Support/huss"
UNABLE = re.compile(
    r"\b(can't|cannot|can not|unable to|no way to|don't have (a|any|the|access)|not able to)\b", re.I
)
SECRET = re.compile(
    r"(sk-[\w-]{12,}|gh[pousr]_\w{20,}|xox\w-[\w-]{10,}|AKIA\w{16}|Bearer\s+\S{12,}"
    r"|(?:password|passwd|secret|token|api[_-]?key)\s*[=:]\s*\S+)",
    re.I,
)
LONG = 60  # seconds


def clip(text, most):
    text = SECRET.sub("[hidden]", " ".join(str(text).split()))
    return text if len(text) <= most else text[: most - 1] + "…"


def words(content):
    if isinstance(content, str):
        return content
    return " ".join(b.get("text", "") for b in content or [] if isinstance(b, dict))


def entries(path):
    with open(path, errors="replace") as lines:
        for line in lines:
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            if isinstance(entry, dict) and not entry.get("isSidechain"):
                yield entry


def turns(path):
    """The commands in one director transcript, in order."""
    turn, calls = None, {}
    for entry in entries(path):
        kind, content = entry.get("type"), (entry.get("message") or {}).get("content")
        if kind == "user" and isinstance(content, str) and not entry.get("isMeta"):
            if content.startswith("<"):  # a hand-back or a local command, not the user
                continue
            turn = {"at": entry.get("timestamp", ""), "said": content, "calls": [], "failed": [],
                    "asked": [], "answer": "", "seconds": None, "stopped": False}
            yield turn
        elif turn is None:
            continue
        elif kind == "system" and entry.get("subtype") == "turn_duration":
            turn["seconds"] = entry.get("durationMs", 0) / 1000
        elif isinstance(content, list):
            for block in content:
                what = block.get("type")
                if what == "tool_use":
                    name = block["name"].replace("mcp__huss__", "").replace("mcp__earshot__", "").replace("mcp__", "")
                    calls[block["id"]] = name, block.get("input") or {}
                    turn["calls"].append(name)
                elif what == "tool_result":
                    name, given = calls.get(block.get("tool_use_id"), ("?", {}))
                    said = words(block.get("content"))
                    if name == "ask_user":
                        turn["asked"].append((given.get("question", ""), said))
                    if block.get("is_error"):
                        turn["failed"].append((name, json.dumps(given), said))
                elif what == "text" and kind == "assistant":
                    turn["answer"] = block["text"]
                elif what == "text" and block["text"].startswith("[Request interrupted"):
                    turn["stopped"] = True


def main():
    days = float(sys.argv[1]) if len(sys.argv) > 1 else 7
    since = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(days=days)
    # Also from before the rename, when the folder was called earshot.
    folders = [re.sub(r"[^A-Za-z0-9]", "-", str(DATA.with_name(n) / "director")) for n in ("huss", "earshot")]
    # Whichever login the director runs under, which need not be the one reviewing it.
    files = [p for folder in folders for p in Path.home().glob(f".claude*/projects/{folder}/*.jsonl")]
    files.sort(key=lambda p: p.stat().st_mtime)
    files = [p for p in files if p.stat().st_mtime >= since.timestamp()]
    print(f"# Director commands, last {days:g} days ({len(files)} transcripts)")
    tools, failed, flags = collections.Counter(), collections.Counter(), collections.Counter()
    times, count = [], 0
    for path in files:
        print(f"\n## {path}")
        for turn in list(turns(path)):
            at = turn["at"]
            try:
                when = datetime.datetime.fromisoformat(at.replace("Z", "+00:00"))
            except ValueError:
                continue
            if when < since:
                continue
            count += 1
            tools.update(turn["calls"])
            failed.update(name for name, _, _ in turn["failed"])
            marks = []
            if turn["failed"]:
                marks.append("FAILED TOOL")
            if UNABLE.search(turn["answer"]):
                marks.append("SAID IT COULD NOT")
            if turn["stopped"]:
                marks.append("INTERRUPTED")
            if any("dismissed" in answer for _, answer in turn["asked"]):
                marks.append("QUESTION DISMISSED")
            if turn["seconds"] is not None:
                times.append(turn["seconds"])
                if turn["seconds"] > LONG:
                    marks.append("SLOW")
            flags.update(marks)
            took = "?" if turn["seconds"] is None else f"{turn['seconds']:.0f} s"
            print(f"\n- {when.astimezone():%m-%d %H:%M} ({took}) {' '.join(f'[{m}]' for m in marks)}")
            print(f"  heard: {clip(turn['said'], 400)}")
            if turn["calls"]:
                used = collections.Counter(turn["calls"])
                print("  tools: " + ", ".join(f"{n} x{c}" if c > 1 else n for n, c in used.items()))
            for question, answer in turn["asked"]:
                print(f"  asked: {clip(question, 200)} -> {clip(answer, 160)}")
            for name, given, why in turn["failed"]:
                print(f"  failed: {name} {clip(given, 160)} -> {clip(why, 240)}")
            print(f"  answered: {clip(turn['answer'], 400)}")
    print("\n# Sessions it started (kept for a day)")
    for path in sorted((DATA / "sessions").glob("*.json")):
        try:
            record = json.loads(path.read_text())
        except (OSError, ValueError):
            continue
        print(f"- {record['id']}: {record['state']}; task: {clip(record['task'], 200)}")
        print(f"  last: {clip(record['said'], 300)}\n  transcript: {record['transcript']}")
    print(f"\n# Totals\ncommands: {count}")
    if times:
        times.sort()
        print(f"time to answer: median {times[len(times) // 2]:.0f} s, longest {times[-1]:.0f} s")
    print(f"flags: {dict(flags)}\ntools: {dict(tools.most_common())}\nfailed tools: {dict(failed)}")


if __name__ == "__main__":
    main()
