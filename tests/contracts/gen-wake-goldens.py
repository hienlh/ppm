#!/usr/bin/env python3
"""Regenerates wake-traces/*.golden.json by running every scenario through the pinned TypeScript queue."""
import glob, os, subprocess, tempfile
here = os.path.dirname(os.path.abspath(__file__))
for f in sorted(glob.glob(os.path.join(here, "wake-traces", "*.json"))):
    if f.endswith(".golden.json"):
        continue
    env = dict(os.environ, PPM_HOME=tempfile.mkdtemp())
    r = subprocess.run(["timeout", "120", "bun", os.path.join(here, "wake-trace.ts"), f], env=env, capture_output=True, text=True, cwd=here)
    if r.returncode:
        raise SystemExit(f"{f}: {r.stderr[-400:]}")
    lines = r.stdout.splitlines()
    body = "\n".join(lines[lines.index("["):])
    open(f[:-5] + ".golden.json", "w").write(body + "\n")
    print(f[:-5] + ".golden.json")
