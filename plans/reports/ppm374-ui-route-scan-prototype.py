"""Which server routes does the web UI call, and which of those can the AI reach (CLI)?

Reads the worktree: ppm-server/src (routes, CLI calls), src/web (UI calls). Prints JSON for the audit report.
Matching is by path shape (params are wildcards), not by verb, so it says "the UI touches this URL".
"""
import json, os, re, sys

ROOT = sys.argv[1]
SRC = os.path.join(ROOT, "ppm-server", "src")
WEB = os.path.join(ROOT, "src", "web")
SHARED = os.path.join(ROOT, "src", "shared")

def files(base, exts):
    for d, dirs, fs in os.walk(base):
        dirs[:] = [x for x in dirs if x not in ("node_modules", "target", "dist")]
        for f in fs:
            if f.endswith(exts):
                yield os.path.join(d, f)

VERBS = ("get", "post", "put", "patch", "delete", "any")

# ---- server routes -------------------------------------------------------
routes = {}  # (path) -> {"verbs": set, "file": str}
route_re = re.compile(r'\.route\(\s*"([^"]+)"\s*,')
for f in files(SRC, (".rs",)):
    if f.endswith(("_tests.rs", "tests.rs")):
        continue
    text = open(f, encoding="utf-8", errors="replace").read()
    marks = [(m.start(), m.group(1)) for m in route_re.finditer(text)]
    for i, (pos, path) in enumerate(marks):
        end = marks[i + 1][0] if i + 1 < len(marks) else min(len(text), pos + 600)
        chunk = text[pos:min(end, pos + 700)]
        chunk = chunk.split(";")[0]
        verbs = {v for v in VERBS if re.search(r"\b" + v + r"\(", chunk)}
        rel = os.path.relpath(f, SRC).replace("\\", "/")
        r = routes.setdefault(path, {"verbs": set(), "file": rel})
        r["verbs"] |= verbs

def segs(p):
    return [s for s in p.strip("/").split("/") if s]

def wild(s):
    return s.startswith("{") or s == "{}" or s.startswith(":")

def norm_route(p):
    s = segs(p)
    if s[:1] == ["api"]:
        s = s[1:]
    return s

# ---- UI literals ---------------------------------------------------------
lit_re = re.compile(r"""(`[^`\n]*`|"[^"\n]*"|'[^'\n]*')""")
ui_lits = {}  # normalized segment tuple -> first file
for f in files(WEB, (".ts", ".tsx")):
    rel = os.path.relpath(f, WEB).replace("\\", "/")
    text = open(f, encoding="utf-8", errors="replace").read()
    for m in lit_re.finditer(text):
        raw = m.group(1)[1:-1]
        if "/" not in raw or " " in raw.strip() or len(raw) > 200:
            continue
        s = re.sub(r"\$\{[^}]*\}", "{}", raw)
        s = s.split("?")[0]
        if not re.match(r"^(\{\}|/)", s):
            continue
        if s.startswith("{}") and not s.startswith("{}/"):
            continue
        parts = segs(s.replace("{}/", "{}/", 1))
        if not parts:
            continue
        if parts[0] == "api":
            parts = parts[1:]
        ui_lits.setdefault(tuple(parts), rel)

def seg_eq(a, b):
    return a == b or wild(a) or wild(b)

def ui_hit(route_segs):
    # Project routes: UI writes `${projectUrl(x)}/rest`, which normalizes to ("{}", rest...).
    cand = []
    if route_segs[:1] == ["project"] and len(route_segs) > 2:
        cand.append(["{}"] + route_segs[2:])
    cand.append(route_segs)
    for lit, f in ui_lits.items():
        if lit[0] == "{}" and route_segs[:1] != ["project"]:
            continue
        if all(wild(x) for x in lit):
            continue
        for c in cand:
            if len(lit) == len(c) and all(seg_eq(x, y) for x, y in zip(lit, c)):
                return f
        # a literal that is a prefix helper, e.g. base + "/shares"
    return None

# ---- CLI literals --------------------------------------------------------
cli_lits = set()
cli_dir = os.path.join(SRC, "cli")
cli_files = list(files(cli_dir, (".rs",))) + [os.path.join(SRC, "cli.rs")] if os.path.exists(os.path.join(SRC, "cli.rs")) else list(files(cli_dir, (".rs",)))
str_re = re.compile(r'"([^"\n]{2,160})"')
for f in cli_files:
    text = open(f, encoding="utf-8", errors="replace").read()
    for m in str_re.finditer(text):
        s = m.group(1)
        if s.startswith("/") or re.match(r"^[a-z][a-z-]+(/[\w{}.-]*)+$", s) or s.startswith("designs") or "/shares" in s:
            s = re.sub(r"\{[^}]*\}", "{}", s).split("?")[0]
            parts = tuple(p for p in s.strip("/").split("/") if p)
            if parts and parts[0] == "api":
                parts = parts[1:]
            if parts:
                cli_lits.add(parts)

def cli_hit(route_segs):
    cand = [route_segs]
    if route_segs[:1] == ["project"] and len(route_segs) > 2:
        cand.append(route_segs[2:])  # project_api_path("designs/…") style
    for lit in cli_lits:
        for c in cand:
            if len(lit) == len(c) and all(seg_eq(x, y) for x, y in zip(lit, c)):
                return True
    return False

out = []
for path, info in sorted(routes.items()):
    rs = norm_route(path)
    if not rs:
        continue
    f = ui_hit(rs)
    out.append({
        "path": path, "verbs": sorted(info["verbs"]), "file": info["file"],
        "ui": f, "cli": cli_hit(rs),
        "family": ("project/" + rs[2] if rs[:1] == ["project"] and len(rs) > 2 else rs[0]),
    })
json.dump(out, sys.stdout, indent=1)
