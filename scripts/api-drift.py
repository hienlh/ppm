#!/usr/bin/env python3
"""HTTP routes and WebSocket message types a TypeScript PPM ref has that ppm-rs may lack.

    python3 -I scripts/api-drift.py --ts ~/Projects/ppm --ref b22b8718 --target <ts-ref> [--all] [--out FILE]

Reads both TS refs straight from git (no checkout), and ppm-rs's own sources from this repository's
working tree. Static, so it is a list to check by hand, never a verdict:

* HTTP: every `<router>.<verb>("<pattern>"…)` under src/server (multi-line calls included). Without
  --all, only routes the target has and --ref does not (keyed by file, verb, pattern), i.e. what TS added
  since the ref. With --all, every route of the target. Each gets the full path when api-inventory.md
  (or the mount table below) gives its file a prefix, and a Rust verdict: `found` when the pattern (with
  `:x` written `{x}`) or the full path appears as a string literal in ppm-server/src, `missing` when
  neither does, `unclear` for a bare "/" or "*" pattern.
* WS: every `type: "<name>"` and `case "<name>"` in src/server/ws and in the web's socket hooks, new since
  --ref, `found` when the literal appears in ppm-server/src.

The report is Markdown: one row per route or message, sorted missing first.
"""
import argparse, os, re, subprocess, sys, collections

ROUTE_RE = re.compile(r"\b(\w+)\.(get|post|put|patch|delete|all)\(\s*([\"'`])([^\"'`]*)\3", re.S)
WS_TYPE_RE = re.compile(r"""(?:\btype\s*:\s*|case\s+)["']([a-z][a-z0-9_:.\-]{2,})["']""")
WS_FILES = ("src/server/ws/", "src/web/hooks/use-chat", "src/web/hooks/use-global-events",
            "src/web/lib/global-socket", "src/web/hooks/use-terminal")


def git(ts, *args):
    return subprocess.run(["git", "-C", ts, *args], check=True, capture_output=True, text=True).stdout


def files_at(ts, ref, prefix):
    return [f for f in git(ts, "ls-tree", "-r", "--name-only", ref, "--", prefix).splitlines()
            if f.endswith((".ts", ".tsx")) and ".test." not in f]


def blob(ts, ref, path):
    return git(ts, "show", f"{ref}:{path}")


def routes_at(ts, ref):
    out = {}
    for f in files_at(ts, ref, "src/server"):
        text = blob(ts, ref, f)
        for m in ROUTE_RE.finditer(text):
            router, verb, pattern = m.group(1), m.group(2).upper(), m.group(4)
            if router in ("c", "url", "headers", "searchParams", "map", "params", "query", "cache", "store", "args", "process", "env", "data", "body", "Bun", "fs", "path", "res", "req", "result", "response", "e"):
                continue
            if not (pattern.startswith("/") or pattern == "*"):
                continue
            line = text.count("\n", 0, m.start()) + 1
            out.setdefault((f, verb, pattern), (router, line))
    return out


def ws_types_at(ts, ref):
    out = {}
    for prefix in ("src/server/ws", "src/web/hooks", "src/web/lib"):
        for f in files_at(ts, ref, prefix):
            if not f.startswith(WS_FILES):
                continue
            for m in WS_TYPE_RE.finditer(blob(ts, ref, f)):
                out.setdefault(m.group(1), f)
    return out


def inventory_prefixes(inv_path, ts, inv_ref):
    """file stem -> most common mount prefix, from api-inventory.md rows like `| GET | `/api/x/:id` | x:12 | …`."""
    prefixes = collections.defaultdict(collections.Counter)
    if not os.path.exists(inv_path):
        return {}
    row = re.compile(r"^\| (GET|POST|PUT|PATCH|DELETE|ALL) \| `([^`]+)` \| ([\w./-]+):(\d+)")
    cache = {}
    for line in open(inv_path, encoding="utf-8"):
        m = row.match(line)
        if not m:
            continue
        verb, full, loc, ln = m.group(1), m.group(2), m.group(3), int(m.group(4))
        path = "src/server/index.ts" if loc == "index" else f"src/server/routes/{loc}.ts"
        if path not in cache:
            try:
                cache[path] = blob(ts, inv_ref, path).splitlines()
            except subprocess.CalledProcessError:
                cache[path] = []
        lines = cache[path]
        window = "\n".join(lines[ln - 1: ln + 3]) if 0 < ln <= len(lines) else ""
        pm = ROUTE_RE.search(window)
        if not pm:
            continue
        pattern = pm.group(4)
        if pattern == "/" and full.endswith("/") is False:
            prefixes[path][full] += 1
        elif full.endswith(pattern):
            prefixes[path][full[: len(full) - len(pattern)]] += 1
    return {k: c.most_common(1)[0][0] for k, c in prefixes.items()}


IMPORT_RE = re.compile(r"import\s*\{([^}]*)\}\s*from\s*[\"'](\.[^\"']+)[\"']")
MOUNT_RE = re.compile(r"\b(\w+)\.route\(\s*[\"'`]([^\"'`]*)[\"'`]\s*,\s*(\w+)\b(?!\s*\.)")
CALL_RE = re.compile(r"\b(\w+)\(\s*(\w+)\s*[,)]")


def mount_prefixes(ts, ref):
    """(file, router variable) -> mounted path prefix, from `x.route("/p", y)` chains rooted at the
    server's `app`, and `registerX(router, …)` calls that hand a router to another file."""
    files = files_at(ts, ref, "src/server")
    texts = {f: blob(ts, ref, f) for f in files}

    def resolve(frm, spec):
        p = os.path.normpath(os.path.join(os.path.dirname(frm), spec))
        for c in (p, p + ".ts", p + "/index.ts"):
            if c in texts:
                return c
        return None

    imports = {}
    for f, t in texts.items():
        m = {}
        for im in IMPORT_RE.finditer(t):
            target = resolve(f, im.group(2))
            if not target:
                continue
            for name in im.group(1).split(","):
                name = name.strip().replace("type ", "")
                if not name:
                    continue
                orig, _, alias = name.partition(" as ")
                m[(alias or orig).strip()] = (target, orig.strip())
        imports[f] = m

    def where(f, name):
        return imports[f].get(name, (f, name))

    prefix = {("src/server/index.ts", "app"): ""}
    changed = True
    while changed:
        changed = False
        for f, t in texts.items():
            for mm in MOUNT_RE.finditer(t):
                parent = (f, mm.group(1))
                if parent not in prefix:
                    continue
                child = where(f, mm.group(3))
                val = prefix[parent] + mm.group(2)
                if prefix.get(child) != val and child not in prefix:
                    prefix[child] = val
                    changed = True
            for cm in CALL_RE.finditer(t):
                fn, arg = cm.group(1), cm.group(2)
                if (f, arg) not in prefix or fn not in imports[f]:
                    continue
                callee = imports[f][fn][0]
                for rm in ROUTE_RE.finditer(texts.get(callee, "")):
                    key = (callee, rm.group(1))
                    if key not in prefix and not re.search(rf"\b{re.escape(rm.group(1))}\s*=\s*new Hono", texts[callee]):
                        prefix[key] = prefix[(f, arg)]
                        changed = True
    return prefix


def norm(p):
    """`:id`, `:id{[0-9]+}`, ``, `{id}`, `{*rest}` and `*` all become `{}`, so parameter names and
    constraints never decide a match."""
    p = p.replace("{{", "{").replace("}}", "}")  # Rust format! strings
    p = re.sub(r":\w+\{(?:[^{}]|\{[^{}]*\})*\}", "{}", p)
    p = re.sub(r"\$\{[^}]*\}", "{}", p)
    p = re.sub(r":\w+\??", "{}", p)
    p = re.sub(r"\{\*?\w*\}", "{}", p)
    return p.replace("*", "{}")


def rust_literals(rust_dir):
    """normalized string literal -> set of .rs files holding it, plus each file's text."""
    lits = collections.defaultdict(set)
    texts = {}
    lit = re.compile(r'"((?:[^"\\]|\\.)*)"')
    for dp, _, fs in os.walk(rust_dir):
        for f in fs:
            if f.endswith(".rs"):
                path = os.path.join(dp, f)
                with open(path, encoding="utf-8", errors="replace") as fh:
                    texts[path] = fh.read()
                for m in lit.finditer(texts[path]):
                    lits[norm(m.group(1))].add(path)
                    lits[m.group(1)].add(path)
    return lits, texts


def seg_match(rust, ts):
    """A Rust route `{}` segment stands for any one TS segment (Rust often takes `/{id}/{action}`)."""
    a, b = rust.split("/"), ts.split("/")
    return len(a) == len(b) and all(x == y or x == "{}" for x, y in zip(a, b))


def rust_has(rust, full, pattern):
    """`found` when the whole path is a literal (or a Rust literal with `{}` segments covers it); or
    when the router-local pattern is, in a file that also names the route's family (`/api/<family>/…`),
    which keeps "/status" from matching any router's "/status"."""
    lits, texts = rust
    wild = rust_has.wild = getattr(rust_has, "wild", None) or [l for l in lits if l.startswith("/") and "{}" in l]
    fam = re.match(r"/api/([^/]+)", full or "")
    if full:
        nf = norm(full)
        if nf in lits or any(seg_match(l, nf) for l in wild):
            return True
    if not pattern or pattern in ("/", "*"):
        return False
    np_ = norm(pattern)
    files = set(lits.get(np_, ()))
    for l in wild:
        if seg_match(l, np_):
            files |= lits[l]
    return any(not fam or fam.group(1) in texts[f] for f in files)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ts", required=True)
    ap.add_argument("--ref", default="b22b8718a85105537545ea20077409a2586a75a9")
    ap.add_argument("--target", required=True)
    ap.add_argument("--all", action="store_true")
    ap.add_argument("--rust", default=os.path.join(os.path.dirname(__file__), "..", "ppm-server", "src"))
    ap.add_argument("--inventory", default=os.path.join(os.path.dirname(__file__), "..", "docs", "api-inventory.md"))
    ap.add_argument("--out")
    a = ap.parse_args()
    ts = os.path.expanduser(a.ts)
    ref = git(ts, "rev-parse", "--short=9", a.ref).strip()
    target = git(ts, "rev-parse", "--short=9", a.target).strip()

    new_routes = routes_at(ts, target)
    old_routes = {} if a.all else routes_at(ts, ref)
    pref = inventory_prefixes(a.inventory, ts, "b22b8718a85105537545ea20077409a2586a75a9")
    mounts = mount_prefixes(ts, target)
    lits = rust_literals(a.rust)

    rows = []
    for key in sorted(set(new_routes) - set(old_routes)):
        f, verb, pattern = key
        router, line = new_routes[key]
        if (f, router) in mounts:
            full = mounts[(f, router)].rstrip("/") + pattern
        elif f in pref:
            full = pref[f].rstrip("/") + pattern
        else:
            full = ""
        if pattern in ("/", "*", ""):
            verdict = "found" if full and rust_has(lits, full, None) else "unclear"
        else:
            verdict = "found" if rust_has(lits, full, pattern) else "missing"
        rows.append((verdict, verb, full or f"(mount of {router}) {pattern}", f"{f}:{line}"))

    ws_new = ws_types_at(ts, target)
    ws_old = {} if a.all else ws_types_at(ts, ref)
    ws_rows = []
    for name in sorted(set(ws_new) - set(ws_old)):
        ws_rows.append(("found" if name in lits[0] else "missing", name, ws_new[name]))

    order = {"missing": 0, "unclear": 1, "found": 2}
    rows.sort(key=lambda r: (order[r[0]], r[3]))
    ws_rows.sort(key=lambda r: (order[r[0]], r[2], r[1]))
    count = collections.Counter(r[0] for r in rows)
    wcount = collections.Counter(r[0] for r in ws_rows)

    out = [f"# API drift: TS {target} vs ppm-rs ({'all routes' if a.all else 'new since TS ' + ref})", "",
           "Static check (scripts/api-drift.py): `found` means the path or pattern is a string literal in "
           "ppm-server/src, not that it behaves the same. Check `missing` and `unclear` rows by hand.", "",
           f"HTTP: {len(rows)} routes, missing {count['missing']}, unclear {count['unclear']}, found {count['found']}.  "
           f"WS message types: {len(ws_rows)}, missing {wcount['missing']}, found {wcount['found']}.", "",
           "## HTTP", "", "| Rust | Verb | Path | TS source |", "|---|---|---|---|"]
    out += [f"| {v} | {verb} | `{p}` | {src} |" for v, verb, p, src in rows]
    out += ["", "## WebSocket message types", "", "| Rust | Type | First TS file |", "|---|---|---|"]
    out += [f"| {v} | `{n}` | {src} |" for v, n, src in ws_rows]
    text = "\n".join(out) + "\n"
    if a.out:
        with open(a.out, "w", encoding="utf-8") as fh:
            fh.write(text)
        print(f"wrote {a.out}: HTTP missing {count['missing']} unclear {count['unclear']} found {count['found']}; "
              f"WS missing {wcount['missing']} found {wcount['found']}")
    else:
        sys.stdout.write(text)


if __name__ == "__main__":
    main()
