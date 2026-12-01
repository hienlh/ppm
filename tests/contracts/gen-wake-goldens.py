#!/usr/bin/env python3
"""Regenerates the golden traces by running every scenario through the pinned TypeScript service.

wake-traces/*.json   -> wake-trace.ts   (the Assistant wake queue)
digest-traces/*.json -> digest-trace.ts (the morning digest)
voice-traces/*.json  -> voice-trace.ts  (Telegram photos and voice messages, through the pinned bridge)

Optional arguments name the directories to regenerate (default: all).
"""
import glob, os, subprocess, sys, tempfile
here = os.path.dirname(os.path.abspath(__file__))
only = set(sys.argv[1:])
for directory, runner in (("wake-traces", "wake-trace.ts"), ("digest-traces", "digest-trace.ts"), ("voice-traces", "voice-trace.ts")):
    if only and directory not in only:
        continue
    for f in sorted(glob.glob(os.path.join(here, directory, "*.json"))):
        if f.endswith(".golden.json"):
            continue
        env = dict(os.environ, PPM_HOME=tempfile.mkdtemp())
        r = subprocess.run(["timeout", "300", "bun", os.path.join(here, runner), f], env=env, capture_output=True, text=True, cwd=here)
        if r.returncode:
            raise SystemExit(f"{f}: {r.stderr[-600:]}")
        lines = r.stdout.splitlines()
        body = "\n".join(lines[lines.index("["):])
        open(f[:-5] + ".golden.json", "w").write(body + "\n")
        print(f[:-5] + ".golden.json")
