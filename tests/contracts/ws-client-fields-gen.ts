// Regenerates tests/contracts/ws-client-fields.json: every frame type a client sends to the TypeScript server on
// /ws/chat (the project chat socket, /ws/project/:name/chat/:id) and /ws/global, with every field of it. Read from
// the TypeScript source with its own compiler, never written by hand:
//
//   1. the declared unions: `ChatWsClientMessage` (src/types/api.ts) and `AgentTranscriptClientMsg`
//      (src/shared/agent-transcript-protocol.ts), followed through imports (`TabOpenResult`, `AssistantUiResult`);
//   2. the handlers, src/server/ws/global.ts (`msg`) and src/server/ws/chat.ts (`parsed`): each frame type a branch
//      answers (`v.type === X`, also inside `||` / `&&`, and `case X:` of `switch (v.type)`), with the fields that
//      branch reads off the frame and the fields of a type it casts the frame to;
//   3. what the web client really puts on the wire: every object literal with a known `type` inside a send call
//      under src/web, its fields read from the checker (spreads such as `...turnSettings()` included). A field
//      the browser sends but no type declares (`approval_response.answersById`) is listed too.
//
// A frame the chat handler answers that no declared union has fails the run.
//
// Out of scope: clients other than src/web (the CLI, extensions, the Android and native apps, PPM's own server-side
// sockets), and fields a handler reads only inside a function it hands the frame to.
//
//   bun tests/contracts/ws-client-fields-gen.ts [--reference <ppm checkout>] [--ref <git rev>] [--check]
//
// --reference defaults to $PPM_REFERENCE, else ../ppm beside this checkout; --ref to HEAD of it (read with
// `git archive`, so uncommitted edits there are never read). --check writes nothing and exits 1 when the file
// in the repository differs from what the source gives.
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve } from "node:path";

const here = dirname(new URL(import.meta.url).pathname);
const repo = resolve(here, "../..");
const args = process.argv.slice(2);
const opt = (name: string) => { const i = args.indexOf(name); return i >= 0 ? args[i + 1] : undefined; };
const reference = resolve(opt("--reference") ?? process.env.PPM_REFERENCE ?? join(repo, "../ppm"));
const ref = opt("--ref") ?? "HEAD";
const checkOnly = args.includes("--check");
const out = join(here, "ws-client-fields.json");

const ts = createRequire(join(reference, "package.json"))("typescript") as typeof import("typescript");
const sha = execFileSync("git", ["-C", reference, "rev-parse", ref], { encoding: "utf8" }).trim();
const work = mkdtempSync(join(tmpdir(), "ws-client-fields-"));
try {
  execFileSync("sh", ["-c", `git -C "$1" archive "$2" src | tar -x -C "$3"`, "sh", reference, sha, work]);
  // Packages (React's types above all) resolve from the reference's own install, so spreads like `...turnSettings()`
  // (a `useCallback`) have a type.
  symlinkSync(join(reference, "node_modules"), join(work, "node_modules"));
  const result = generate(work);
  const text = JSON.stringify({ reference: sha, ...result }, null, 2) + "\n";
  if (checkOnly) {
    const now = readFileSync(out, "utf8");
    // The commit it was read from may move; only the fields matter.
    const strip = (t: string) => JSON.stringify({ ...JSON.parse(t), reference: undefined });
    if (strip(now) !== strip(text)) {
      console.log("ws-client-fields.json is out of date with " + sha + "; run bun tests/contracts/ws-client-fields-gen.ts");
      process.exit(1);
    }
    console.log("ws-client-fields.json matches " + sha);
  } else {
    writeFileSync(out, text);
    console.log("wrote " + relative(repo, out) + ": " + result.fields.length + " fields from " + sha);
  }
} finally {
  rmSync(work, { recursive: true, force: true });
}

type Entry = { socket: string; type: string; field: string; required: boolean; sources: string[] };

function generate(root: string) {
  const files: string[] = [];
  const walk = (dir: string) => {
    for (const name of readdirSync(dir)) {
      const p = join(dir, name);
      if (statSync(p).isDirectory()) walk(p);
      else if (/\.tsx?$/.test(name) && !/\.test\.tsx?$/.test(name)) files.push(p);
    }
  };
  walk(join(root, "src"));
  const program = ts.createProgram(files, {
    target: ts.ScriptTarget.ESNext, module: ts.ModuleKind.ESNext, moduleResolution: ts.ModuleResolutionKind.Bundler,
    jsx: ts.JsxEmit.Preserve, allowImportingTsExtensions: true, noEmit: true, skipLibCheck: true, types: [], strict: true,
  });
  const checker = program.getTypeChecker();
  const src = (p: string) => {
    const f = program.getSourceFile(join(root, p));
    if (!f) throw Error("missing " + p);
    return f;
  };
  const rel = (f: import("typescript").SourceFile) => relative(root, f.fileName);
  const entries = new Map<string, Entry>();
  // `required`: declared without `?` by a member of the declared union (in one member of AssistantUiResult `data` is
  // required, in the other `error`); a field only the browser or the handler names is not. The coverage check uses it
  // to recognise a frame's fields built apart from the frame.
  const add = (socket: string, type: string, field: string, source: string, required = false) => {
    const key = socket + "\0" + type + "\0" + field;
    const e = entries.get(key) ?? { socket, type, field, required: field === "(frame)", sources: [] };
    if (required) e.required = true;
    if (!e.sources.includes(source)) e.sources.push(source);
    entries.set(key, e);
  };
  const literalOf = (t: import("typescript").Type) => (t.isStringLiteral() ? t.value : undefined);
  const frameType = (t: import("typescript").Type) => {
    const p = t.getProperty("type");
    return p ? literalOf(checker.getTypeOfSymbol(p)) : undefined;
  };
  const aliasMembers = (file: string, name: string) => {
    const f = src(file);
    let found: import("typescript").Type | undefined;
    f.forEachChild((n) => { if (ts.isTypeAliasDeclaration(n) && n.name.text === name) found = checker.getTypeAtLocation(n.name); });
    if (!found) throw Error(name + " not found in " + file);
    return found.isUnion() ? found.types : [found];
  };
  const fromUnion = (socket: string, file: string, name: string) => {
    for (const member of aliasMembers(file, name)) {
      const type = frameType(member);
      if (!type) throw Error("a member of " + name + " has no literal type");
      add(socket, type, "(frame)", "type:" + file + "#" + name, true);
      for (const p of checker.getPropertiesOfType(member)) if (p.name !== "type") add(socket, type, p.name, "type:" + file + "#" + name, !(p.flags & ts.SymbolFlags.Optional));
    }
  };
  fromUnion("/ws/chat", "src/types/api.ts", "ChatWsClientMessage");
  fromUnion("/ws/global", "src/shared/agent-transcript-protocol.ts", "AgentTranscriptClientMsg");

  // A handler's branches: inside its `message` method, each `if` whose condition compares `<variable>.type` with a
  // literal — alone, in `a === "x" || a === "y"`, or beside other tests in `&&` — and each `case "x":` of a
  // `switch (<variable>.type)`. A branch is its condition and its own body (never the `else` that follows, which is
  // another branch), so the fields read there are that frame's.
  const handled = (file: import("typescript").SourceFile, method: string, variable: string) => {
    const out: { type: string; parts: import("typescript").Node[] }[] = [];
    const isTypeOf = (e: import("typescript").Expression) => ts.isPropertyAccessExpression(e) && e.expression.getText(file) === variable && e.name.text === "type";
    const typesIn = (c: import("typescript").Expression): string[] => {
      if (ts.isParenthesizedExpression(c)) return typesIn(c.expression);
      if (!ts.isBinaryExpression(c)) return [];
      const op = c.operatorToken.kind;
      if (op === ts.SyntaxKind.BarBarToken || op === ts.SyntaxKind.AmpersandAmpersandToken) return [...typesIn(c.left), ...typesIn(c.right)];
      if (op !== ts.SyntaxKind.EqualsEqualsEqualsToken) return [];
      const value = isTypeOf(c.left) ? c.right : isTypeOf(c.right) ? c.left : undefined;
      const lit = value ? literalOf(checker.getTypeAtLocation(value)) : undefined;
      return lit ? [lit] : [];
    };
    const visit = (n: import("typescript").Node, inside: boolean) => {
      const enter = inside || ((ts.isMethodDeclaration(n) || ts.isPropertyAssignment(n)) && n.name.getText(file) === method);
      if (enter && ts.isIfStatement(n)) {
        for (const type of new Set(typesIn(n.expression))) out.push({ type, parts: [n.expression, n.thenStatement] });
      }
      if (enter && ts.isSwitchStatement(n) && isTypeOf(n.expression)) {
        for (const clause of n.caseBlock.clauses) {
          if (!ts.isCaseClause(clause)) continue;
          const lit = literalOf(checker.getTypeAtLocation(clause.expression));
          if (lit) out.push({ type: lit, parts: [...clause.statements] });
        }
      }
      n.forEachChild((c) => visit(c, enter));
    };
    visit(file, false);
    return out;
  };
  // The fields a handler branch reads off the frame: `<variable>.<x>`, and the fields of a type it casts it to.
  const readFields = (socket: string, file: import("typescript").SourceFile, variable: string) => {
    for (const { type, parts } of handled(file, "message", variable)) {
      add(socket, type, "(frame)", "handler:" + rel(file));
      const visit = (n: import("typescript").Node) => {
        if (ts.isPropertyAccessExpression(n) && n.expression.getText(file) === variable && n.name.text !== "type") add(socket, type, n.name.text, "handler:" + rel(file));
        if (ts.isAsExpression(n) && n.expression.getText(file) === variable) {
          for (const p of checker.getPropertiesOfType(checker.getTypeFromTypeNode(n.type))) if (p.name !== "type") add(socket, type, p.name, "handler:" + rel(file));
        }
        n.forEachChild(visit);
      };
      for (const part of parts) visit(part);
    }
  };
  const global = src("src/server/ws/global.ts");
  readFields("/ws/global", global, "msg");

  // The names an object literal puts on the wire: its own properties, and those of what it spreads (followed through
  // `cond ? {…} : {}` and `x && {…}`; anything else is asked of the checker, e.g. `...turnSettings()`).
  const literalFields = (n: import("typescript").Expression, f: import("typescript").SourceFile): string[] => {
    if (ts.isParenthesizedExpression(n)) return literalFields(n.expression, f);
    if (ts.isConditionalExpression(n)) return [...literalFields(n.whenTrue, f), ...literalFields(n.whenFalse, f)];
    if (ts.isBinaryExpression(n) && [ts.SyntaxKind.AmpersandAmpersandToken, ts.SyntaxKind.BarBarToken, ts.SyntaxKind.QuestionQuestionToken].includes(n.operatorToken.kind)) return literalFields(n.right, f);
    if (ts.isObjectLiteralExpression(n)) {
      return n.properties.flatMap((p) => {
        if (ts.isSpreadAssignment(p)) return literalFields(p.expression, f);
        return p.name ? [p.name.getText(f).replace(/^["']|["']$/g, "")] : [];
      });
    }
    const names = checker.getTypeAtLocation(n).getProperties().map((p) => p.name);
    if (!names.length) throw Error("cannot tell the fields of " + n.getText(f) + " in " + rel(f));
    return names;
  };

  // What the browser sends. Other sockets that share a frame name are left out by file.
  const otherSockets = [/^src\/web\/hooks\/use-group-chat\.ts$/, /^src\/web\/components\/remote-desktop\//];
  const typesOf = (socket: string) => new Set([...entries.values()].filter((e) => e.socket === socket).map((e) => e.type));
  const known = { "/ws/chat": typesOf("/ws/chat"), "/ws/global": typesOf("/ws/global") };
  const sendCall = /(^|\.)(send|sendIfOpen)$|^sendRef\.current$/;
  for (const f of program.getSourceFiles()) {
    const path = rel(f);
    if (!path.startsWith("src/web/") || otherSockets.some((r) => r.test(path))) continue;
    const visit = (n: import("typescript").Node) => {
      if (ts.isObjectLiteralExpression(n)) {
        const typeProp = n.properties.find((p) => ts.isPropertyAssignment(p) && p.name.getText(f) === "type") as import("typescript").PropertyAssignment | undefined;
        const lit = typeProp ? literalOf(checker.getTypeAtLocation(typeProp.initializer)) : undefined;
        let sent = false;
        for (let a = n.parent; a && !ts.isFunctionLike(a); a = a.parent) if (ts.isCallExpression(a) && sendCall.test(a.expression.getText(f))) { sent = true; break; }
        if (lit && sent) {
          const sockets = (Object.keys(known) as (keyof typeof known)[]).filter((s) => known[s].has(lit));
          if (sockets.length > 1) throw Error("frame " + lit + " is on both sockets: " + path);
          for (const socket of sockets) {
            add(socket, lit, "(frame)", "web:" + path);
            for (const name of literalFields(n, f)) if (name !== "type") add(socket, lit, name, "web:" + path);
          }
        }
      }
      n.forEachChild(visit);
    };
    visit(f);
  }

  // The chat handler: every frame it answers must be declared, and the fields it reads off `parsed` are listed.
  const chat = src("src/server/ws/chat.ts");
  const chatTypes = typesOf("/ws/chat");
  const missing = handled(chat, "message", "parsed").map((h) => h.type).filter((t) => !chatTypes.has(t));
  if (missing.length) throw Error("src/server/ws/chat.ts answers frames no list declares: " + [...new Set(missing)].join(", "));
  readFields("/ws/chat", chat, "parsed");

  const fields = [...entries.values()]
    .map((e) => ({ ...e, sources: e.sources.sort() }))
    .sort((a, b) => a.socket.localeCompare(b.socket) || a.type.localeCompare(b.type) || (a.field === "(frame)" ? -1 : b.field === "(frame)" ? 1 : a.field.localeCompare(b.field)));
  return { note: "Generated by tests/contracts/ws-client-fields-gen.ts. Do not edit by hand. A field '(frame)' is the frame itself.", fields };
}
