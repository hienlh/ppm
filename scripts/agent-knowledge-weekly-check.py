"""Weekly check of an agent's knowledge folder and how its chat used it (ppm/473 step 4). Read-only, no model call.

Reads only the agent's own Claude transcript files (~/.claude/projects/*/<session-id>*.jsonl) and the knowledge folder; never a database.
Measures, for the last N days:
- user turns, and corrections per 100 user turns (Vietnamese/English cue phrases, same family as ppm/404's counter);
- the corrected turns themselves (date + first 240 chars) so a Haiku reviewer can tell repeats and place each in one of the 5 failure points;
- knowledge searches: tool calls (Grep/Read/Glob) whose input names the knowledge folder, per user turn;
- tokens per user turn: new tokens (input + cache writes + output) and cached re-reads, each API reply counted once;
- lessons past their "Rà lại trước" date, and lessons added or changed in the window.
Writes <out>/<date>-<agent>.json and .md, and flags what got worse than the previous week's JSON.

Usage: python -I agent-knowledge-weekly-check.py --session e50bd7be --knowledge <dir> --agent rust-release --out <dir> [--days 7]
"""
import argparse
import datetime as dt
import glob
import json
import os
import re
import sys
import unicodedata
from pathlib import Path

sys.stdout.reconfigure(encoding="utf-8")
CUES = [r"\bsai roi\b", r"^sai\b", r"\bkhong (?:phai|dung) (?:vay|the|dau)\b", r"\bko (?:phai|dung)\b", r"\bchu (?:ko|khong|k) phai\b",
        r"\bnham\b", r"\bchua dung\b", r"\bdung ra\b", r"\bnoi (?:bao nhieu |may |)lan roi\b", r"\blai quen\b", r"\bda (?:noi|bao|dan) (?:roi|ma)\b",
        r"\broi ma\b", r"\bcu roi\b", r"\bwrong\b", r"\bnot true\b", r"\bthat's not\b", r"\bi told you\b", r"\bagain\b", r"\bkhong duoc\b", r"\bdung lai\b"]
CUE_RE = [re.compile(c) for c in CUES]


def fold(s):
    s = unicodedata.normalize("NFD", s.lower()).replace("đ", "d")
    return "".join(ch for ch in s if unicodedata.category(ch) != "Mn")


def user_text(rec):
    c = (rec.get("message") or {}).get("content")
    if isinstance(c, str):
        return c
    if any(isinstance(b, dict) and b.get("type") == "tool_result" for b in c or []):
        return None
    return "\n".join(b.get("text", "") for b in c or [] if isinstance(b, dict) and b.get("type") == "text")


def scan(paths, since, knowledge_dir):
    kd = fold(str(knowledge_dir)).replace("\\", "/")
    kname = fold(Path(knowledge_dir).name)
    turns, corrections, searches, last_role = 0, [], 0, None
    tokens = {"fresh": 0, "cached": 0}
    seen = set()  # one API reply is written as several records carrying the same usage: count it once
    for p in paths:
        for line in open(p, encoding="utf-8", errors="replace"):
            try:
                r = json.loads(line)
            except json.JSONDecodeError:
                continue
            ts = r.get("timestamp", "")
            if r.get("isSidechain") or ts[:10] < since:
                continue
            if r.get("type") == "assistant":
                msg = r.get("message") or {}
                u = msg.get("usage") or {}
                if msg.get("id") not in seen:
                    seen.add(msg.get("id"))
                    tokens["fresh"] += sum(u.get(k, 0) for k in ("input_tokens", "cache_creation_input_tokens", "output_tokens"))
                    tokens["cached"] += u.get("cache_read_input_tokens", 0)
                for b in msg.get("content") or []:
                    if isinstance(b, dict) and b.get("type") == "tool_use" and b.get("name") in ("Grep", "Read", "Glob"):
                        inp = fold(json.dumps(b.get("input", {}), ensure_ascii=False)).replace("\\\\", "/").replace("\\", "/")
                        if kd in inp or f"agent-knowledge/{kname}" in inp:
                            searches += 1
                    if isinstance(b, dict) and b.get("type") == "text" and b.get("text", "").strip():
                        last_role = "agent"
                continue
            if r.get("type") != "user" or r.get("isCompactSummary") or r.get("isMeta"):
                continue
            t = user_text(r)
            if t is None:
                continue
            body = re.sub(r"(?s)<ppm-shared-context>.*?</ppm-shared-context>\s*", "", t).strip()
            if not body or body.startswith("[PPM]") or body.startswith("<command") or body.startswith("<ppm-schedule-run"):
                continue
            turns += 1
            if last_role == "agent" and any(c.search(fold(body)) for c in CUE_RE):
                corrections.append({"at": ts[:16], "text": re.sub(r"\s+", " ", body)[:240]})
            last_role = "user"
    return turns, corrections, searches, tokens


def lessons(knowledge_dir, today, since):
    overdue, changed = [], []
    for f in sorted(Path(knowledge_dir).glob("*.md")):
        if f.name == "INDEX.md":
            continue
        text = f.read_text(encoding="utf-8")
        m = re.search(r"Rà lại trước:\s*(\d{4}-\d{2}-\d{2})", text)
        if m and m.group(1) < today:
            overdue.append(f.stem)
        d = re.search(r"- Ngày:\s*(\d{4}-\d{2}-\d{2})", text)
        if d and d.group(1) >= since:
            changed.append(f.stem)
    return overdue, changed


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--session", required=True)
    a.add_argument("--knowledge", required=True)
    a.add_argument("--agent", required=True)
    a.add_argument("--out", required=True)
    a.add_argument("--days", type=int, default=7)
    o = a.parse_args()
    today = dt.date.today().isoformat()
    since = (dt.date.today() - dt.timedelta(days=o.days)).isoformat()
    paths = glob.glob(os.path.join(os.path.expanduser("~"), ".claude", "projects", "*", f"{o.session}*.jsonl"))
    turns, corr, searches, tokens = scan(paths, since, o.knowledge)
    overdue, changed = lessons(o.knowledge, today, since)
    res = {"agent": o.agent, "date": today, "since": since, "transcripts": [os.path.basename(p) for p in paths], "user_turns": turns,
           "corrections": len(corr), "corrections_per_100": round(100 * len(corr) / turns, 1) if turns else None,
           "knowledge_searches": searches, "searches_per_turn": round(searches / turns, 2) if turns else None,
           "tokens_per_turn": round(tokens["fresh"] / turns) if turns else None, "cached_tokens_per_turn": round(tokens["cached"] / turns) if turns else None, "overdue_lessons": overdue, "changed_lessons": changed,
           "corrected_turns": corr}
    out = Path(o.out)
    out.mkdir(parents=True, exist_ok=True)
    prev = sorted(out.glob(f"*-{o.agent}.json"))
    worse = []
    if prev:
        p = json.loads(prev[-1].read_text(encoding="utf-8"))
        for k, factor in (("corrections_per_100", 1.0), ("tokens_per_turn", 1.3)):
            if res[k] is not None and p.get(k) is not None and res[k] > p[k] * factor:
                worse.append(f"{k}: {p[k]} → {res[k]}")
        if len(overdue) > len(p.get("overdue_lessons", [])):
            worse.append(f"overdue lessons: {len(p.get('overdue_lessons', []))} → {len(overdue)}")
        if res["searches_per_turn"] is not None and p.get("searches_per_turn") and res["searches_per_turn"] < 0.5 * p["searches_per_turn"]:
            worse.append(f"knowledge searches per turn: {p['searches_per_turn']} → {res['searches_per_turn']}")
    res["worse_than_last_week"] = worse
    (out / f"{today}-{o.agent}.json").write_text(json.dumps(res, ensure_ascii=False, indent=2), encoding="utf-8", newline="\n")
    md = [f"# Knowledge check {o.agent} — {today} (since {since})", "",
          f"- User turns: {turns}; corrections: {len(corr)} ({res['corrections_per_100']} per 100)",
          f"- Knowledge searches: {searches} ({res['searches_per_turn']} per turn); tokens per turn: {res['tokens_per_turn']} new + {res['cached_tokens_per_turn']} cached re-reads",
          f"- Lessons past review date: {len(overdue)} {overdue}", f"- Lessons added/changed this week: {len(changed)} {changed}",
          f"- Worse than last week: {worse or 'nothing'}", "", "## Corrected turns (for the reviewer)"] + [f"- {c['at']} {c['text']}" for c in corr]
    (out / f"{today}-{o.agent}.md").write_text("\n".join(md) + "\n", encoding="utf-8", newline="\n")
    print("\n".join(md[:8]))


if __name__ == "__main__":
    main()
