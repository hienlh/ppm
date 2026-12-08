// Every field a client sends on /ws/chat and /ws/global (tests/contracts/ws-client-fields.json, generated from the
// TypeScript source by ws-client-fields-gen.ts) must be sent, with a value that is not null, by at least one paired
// suite: a tests/contracts/*.mjs the full gate runs against both servers (run-full-gate.sh --list), or a *-lib.mjs
// one of them imports. Written for ppm/73: the Reply gap of ppm/71 went unseen from 12-05 to 12-08 because no case
// sent `replyTo`.
//
// A suite sends a field when an object literal whose `type` is that frame's literal name sits inside a call to
// `…send…(…)` (`ws.send(JSON.stringify({ … }))`, `ev.send({ … })`, `sock.sendRaw(…)`) and names the field with a
// value other than `null`, `undefined`, `void …`, `""` or `[]` (the server reads those as absent). Spreads of
// literals are followed (`...(x ? { replyTo } : {})`). A frame built in a variable first is not seen: send it
// inline. A frame's own name is listed as the field `(frame)`.
//
// A frame that spreads what the check cannot read (`{ type: "tab_open_result", requestId, ...a }`, `a` an answer a
// callback gave) leaves its fields open; the same file is then credited with every object literal without a `type`
// that is an answer (given back by a function, or a value of an answer table passed to a call) and whose keys are all fields of that frame and include
// one of its required ones other than `requestId` (`() => ({ opened: false, error: "no such panel" })`). Required
// comes from the TypeScript declaration.
//
// Limits: the check proves a field is *sent* with a non-empty value by a paired suite, not that its effect is
// compared; a case whose check is a KNOWN deviation still counts as covering its fields. Clients outside src/web are
// out of scope of the list (ws-client-fields-gen.ts).
//
// tests/contracts/ws-client-fields-baseline.json names the fields no suite sends yet, each with its reason.
// Red when: a field is sent by no suite and is not in the baseline; a baseline entry is sent by a suite now
// (remove it); a baseline entry names a field the list no longer has.
//
//   bun tests/contracts/ws-client-fields-coverage.ts [--verbose]
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";

export type Field = { socket: string; type: string; field: string; required?: boolean };
export type Source = { name: string; text: string };
export type Baseline = Record<string, string>;
export const keyOf = (f: Field) => f.socket + " " + f.type + " " + f.field;

const here = dirname(new URL(import.meta.url).pathname);
const repo = resolve(here, "../..");

export function loadTypescript(): typeof import("typescript") {
  const main = (() => {
    try { return execFileSync("git", ["-C", repo, "worktree", "list", "--porcelain"], { encoding: "utf8" }).split("\n")[0]!.slice(9); } catch { return repo; }
  })();
  for (const dir of [repo, main, process.env.PPM_REFERENCE, join(repo, "../ppm")]) {
    if (dir && existsSync(join(dir, "node_modules/typescript/package.json"))) return createRequire(join(dir, "package.json"))("typescript");
  }
  throw Error("typescript not found (looked in this checkout, the main worktree, PPM_REFERENCE and ../ppm)");
}

/** Where each field is sent: `key -> ["file:line", …]`. */
export function sentFields(ts: typeof import("typescript"), fields: Field[], sources: Source[]) {
  const socketsOf = new Map<string, Set<string>>();
  for (const f of fields) (socketsOf.get(f.type) ?? socketsOf.set(f.type, new Set()).get(f.type)!).add(f.socket);
  const known = new Set(fields.map(keyOf));
  const found = new Map<string, string[]>();
  const note = (key: string, where: string) => { if (known.has(key)) (found.get(key) ?? found.set(key, []).get(key)!).push(where); };
  const empty = (e: import("typescript").Expression): boolean => {
    while (ts.isParenthesizedExpression(e) || ts.isAsExpression(e)) e = e.expression;
    return e.kind === ts.SyntaxKind.NullKeyword || ts.isVoidExpression(e) || (ts.isIdentifier(e) && e.text === "undefined")
      || ((ts.isStringLiteral(e) || ts.isNoSubstitutionTemplateLiteral(e)) && e.text === "")
      || (ts.isArrayLiteralExpression(e) && e.elements.length === 0);
  };
  for (const src of sources) {
    const file = ts.createSourceFile(src.name, src.text, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
    const lineOf = (n: import("typescript").Node) => src.name + ":" + (file.getLineAndCharacterOfPosition(n.getStart(file)).line + 1);
    const unwrap = (e: import("typescript").Node): import("typescript").Node => {
      while (ts.isParenthesizedExpression(e) || ts.isAsExpression(e) || ts.isAwaitExpression(e)) e = e.expression;
      return e;
    };
    const calleeName = (c: import("typescript").CallExpression) => {
      const e = unwrap(c.expression);
      return ts.isIdentifier(e) ? e.text : ts.isPropertyAccessExpression(e) ? e.name.text : undefined;
    };
    // `JSON.stringify(x)` is x on the wire.
    const sentValue = (arg: import("typescript").Expression): import("typescript").Node => {
      const a = unwrap(arg);
      return ts.isCallExpression(a) && a.expression.getText(file) === "JSON.stringify" && a.arguments[0] ? unwrap(a.arguments[0]) : a;
    };
    // Functions of this file that put an argument on a socket: `send…` itself, then whatever passes one of its own
    // parameters on to a sender (`raw(frame) { ws.send(JSON.stringify(frame)) }`, `ask(chat, frame) { chat.raw(frame) }`).
    const named: { name: string; fn: import("typescript").SignatureDeclaration }[] = [];
    const collect = (n: import("typescript").Node) => {
      if ((ts.isFunctionDeclaration(n) || ts.isMethodDeclaration(n)) && n.name) named.push({ name: n.name.getText(file), fn: n });
      if ((ts.isVariableDeclaration(n) || ts.isPropertyAssignment(n)) && n.initializer && (ts.isArrowFunction(n.initializer) || ts.isFunctionExpression(n.initializer))) named.push({ name: n.name.getText(file), fn: n.initializer });
      n.forEachChild(collect);
    };
    collect(file);
    const senders = new Map<string, Set<number> | "any">();
    const sentArg = (c: import("typescript").CallExpression, i: number) => {
      const name = calleeName(c);
      if (!name) return false;
      if (/send\w*$/i.test(name)) return true;
      const s = senders.get(name);
      return s === "any" || !!s?.has(i);
    };
    for (let changed = true; changed;) {
      changed = false;
      for (const { name, fn } of named) {
        if (/send\w*$/i.test(name)) continue;
        fn.parameters.forEach((p, i) => {
          if (!ts.isIdentifier(p.name)) return;
          const param = p.name.text;
          const s = senders.get(name);
          if (s === "any" || s?.has(i)) return;
          let passes = false;
          const visit = (n: import("typescript").Node) => {
            if (passes) return;
            if (ts.isCallExpression(n)) n.arguments.forEach((a, j) => { const v = sentValue(a); if (ts.isIdentifier(v) && v.text === param && sentArg(n, j)) passes = true; });
            n.forEachChild(visit);
          };
          if (fn.body) visit(fn.body);
          if (passes) { const set = senders.get(name); (set instanceof Set ? set : senders.set(name, new Set()).get(name) as Set<number>).add(i); changed = true; }
        });
      }
    }
    // Whether a node is (part of) an argument a sender puts on the wire.
    const isSent = (n: import("typescript").Node) => {
      for (let child = n, a = n.parent; a; child = a, a = a.parent) {
        if (ts.isCallExpression(a)) { const i = a.arguments.indexOf(child as import("typescript").Expression); if (i >= 0 && sentArg(a, i)) return true; }
      }
      return false;
    };
    // A builder (`const sub = (subId, extra) => ({ type: "…", subId, ...extra })`) counts where a call of it is sent;
    // what the call site passes for a spread parameter counts as fields too.
    const builderOf = (lit: import("typescript").ObjectLiteralExpression) => {
      let n: import("typescript").Node = lit;
      while (n.parent && (ts.isParenthesizedExpression(n.parent) || ts.isReturnStatement(n.parent) || ts.isBlock(n.parent))) n = n.parent;
      const fn = n.parent;
      return fn && (ts.isArrowFunction(fn) || ts.isFunctionExpression(fn) || ts.isFunctionDeclaration(fn)) ? named.find((x) => x.fn === fn) : undefined;
    };
    const names = (n: import("typescript").Expression, spreadArgs?: Map<string, import("typescript").Expression>): string[] => {
      if (ts.isParenthesizedExpression(n)) return names(n.expression, spreadArgs);
      if (ts.isConditionalExpression(n)) return [...names(n.whenTrue, spreadArgs), ...names(n.whenFalse, spreadArgs)];
      if (ts.isBinaryExpression(n) && [ts.SyntaxKind.AmpersandAmpersandToken, ts.SyntaxKind.BarBarToken, ts.SyntaxKind.QuestionQuestionToken].includes(n.operatorToken.kind)) return names(n.right, spreadArgs);
      if (ts.isIdentifier(n) && spreadArgs?.has(n.text)) return names(spreadArgs.get(n.text)!);
      if (!ts.isObjectLiteralExpression(n)) return [];
      return n.properties.flatMap((p) => {
        if (ts.isSpreadAssignment(p)) return names(p.expression, spreadArgs);
        if (ts.isShorthandPropertyAssignment(p)) return [p.name.text];
        if (ts.isPropertyAssignment(p)) return empty(p.initializer) ? [] : [p.name.getText(file).replace(/^["']|["']$/g, "")];
        return [];
      });
    };
    // A spread the check cannot read: anything but literals, conditionals of them and a builder's parameter.
    const opensSpread = (n: import("typescript").Expression, spreadArgs?: Map<string, import("typescript").Expression>): boolean => {
      if (ts.isParenthesizedExpression(n)) return opensSpread(n.expression, spreadArgs);
      if (ts.isConditionalExpression(n)) return opensSpread(n.whenTrue, spreadArgs) || opensSpread(n.whenFalse, spreadArgs);
      if (ts.isBinaryExpression(n) && [ts.SyntaxKind.AmpersandAmpersandToken, ts.SyntaxKind.BarBarToken, ts.SyntaxKind.QuestionQuestionToken].includes(n.operatorToken.kind)) return opensSpread(n.right, spreadArgs);
      if (ts.isIdentifier(n) && spreadArgs?.has(n.text)) return opensSpread(spreadArgs.get(n.text)!);
      if (ts.isObjectLiteralExpression(n)) return n.properties.some((p) => ts.isSpreadAssignment(p) && opensSpread(p.expression, spreadArgs));
      return true;
    };
    const open = new Set<string>();
    const record = (type: string, fields: string[], where: string) => {
      for (const socket of socketsOf.get(type)!) {
        note(keyOf({ socket, type, field: "(frame)" }), where);
        for (const field of fields) if (field !== "type") note(keyOf({ socket, type, field }), where);
      }
    };
    const callsOf = (name: string) => {
      const out: import("typescript").CallExpression[] = [];
      const visit = (n: import("typescript").Node) => { if (ts.isCallExpression(n) && calleeName(n) === name && ts.isIdentifier(unwrap(n.expression))) out.push(n); n.forEachChild(visit); };
      visit(file);
      return out;
    };
    const visit = (n: import("typescript").Node) => {
      if (ts.isObjectLiteralExpression(n)) {
        const typeProp = n.properties.find((p) => ts.isPropertyAssignment(p) && p.name.getText(file) === "type") as import("typescript").PropertyAssignment | undefined;
        const init = typeProp?.initializer;
        const type = init && (ts.isStringLiteral(init) || ts.isNoSubstitutionTemplateLiteral(init)) ? init.text : undefined;
        if (type && socketsOf.has(type)) {
          if (isSent(n)) {
            record(type, names(n), lineOf(n));
            // A spread of a parameter of the function the frame is built in (`send(content, extra) { ws.send(…{ …, ...extra }) }`):
            // what each call of that function passes there.
            let fn: import("typescript").Node | undefined = n.parent;
            while (fn && !ts.isFunctionLike(fn)) fn = fn.parent;
            const owner = named.find((x) => x.fn === fn);
            const params = new Map<string, number>();
            owner?.fn.parameters.forEach((p, i) => { if (ts.isIdentifier(p.name)) params.set(p.name.text, i); });
            const fromParams = new Set<string>();
            for (const p of n.properties) {
              if (!ts.isSpreadAssignment(p) || !ts.isIdentifier(p.expression) || !params.has(p.expression.text)) continue;
              fromParams.add(p.expression.text);
              const i = params.get(p.expression.text)!;
              const visitCalls = (c: import("typescript").Node) => {
                if (ts.isCallExpression(c) && calleeName(c) === owner!.name && c.arguments[i]) {
                  record(type, names(c.arguments[i]!), lineOf(c));
                  if (opensSpread(c.arguments[i]!)) open.add(type);
                }
                c.forEachChild(visitCalls);
              };
              visitCalls(file);
            }
            const others = n.properties.filter((p) => !(ts.isSpreadAssignment(p) && ts.isIdentifier(p.expression) && fromParams.has(p.expression.text)));
            if (others.some((p) => ts.isSpreadAssignment(p) && opensSpread(p.expression))) open.add(type);
          }
          const builder = builderOf(n);
          if (builder) {
            for (const call of callsOf(builder.name)) {
              if (!isSent(call)) continue;
              const spreadArgs = new Map<string, import("typescript").Expression>();
              builder.fn.parameters.forEach((p, i) => { if (ts.isIdentifier(p.name) && call.arguments[i]) spreadArgs.set(p.name.text, call.arguments[i]!); });
              record(type, names(n, spreadArgs), lineOf(call));
              if (opensSpread(n, spreadArgs)) open.add(type);
            }
          }
        }
      }
      n.forEachChild(visit);
    };
    visit(file);
    if (open.size) {
      const keysOf = (lit: import("typescript").ObjectLiteralExpression) => lit.properties.map((p) => (ts.isSpreadAssignment(p) || !p.name ? null : p.name.getText(file).replace(/^["']|["']$/g, "")));
      // Only an answer can be what the frame spreads: a literal a function gives back (an arrow's body or a `return`,
      // through parentheses, `?:` and the elements of a returned list, `[a, b][n++]` included), or a value of an answer table handed to a call
      // (`run(steps, { open_tab: { ok: false, error: "…" } })`). One kept in a variable or passed on its own is not.
      const returned = (n: import("typescript").Node): boolean => {
        const p = n.parent;
        if (!p) return false;
        if (ts.isParenthesizedExpression(p) || ts.isArrayLiteralExpression(p)) return returned(p);
        if (ts.isConditionalExpression(p) && p.condition !== n) return returned(p);
        if (ts.isElementAccessExpression(p) && p.expression === n) return returned(p);
        if (ts.isPropertyAssignment(p) && p.initializer === n) return ts.isCallExpression(p.parent.parent) && p.parent.parent.arguments.includes(p.parent as import("typescript").Expression);
        return (ts.isArrowFunction(p) && p.body === n) || ts.isReturnStatement(p);
      };
      const answers = (n: import("typescript").Node) => {
        if (ts.isObjectLiteralExpression(n) && returned(n)) {
          const keys = keysOf(n);
          if (keys.length && !keys.includes(null) && !keys.includes("type")) {
            for (const type of open) {
              const of = fields.filter((f) => f.type === type);
              const allowed = new Set(of.map((f) => f.field));
              const anchors = of.filter((f) => f.required && f.field !== "(frame)" && f.field !== "requestId").map((f) => f.field);
              if (keys.every((k) => allowed.has(k!)) && keys.some((k) => anchors.includes(k!))) record(type, names(n), lineOf(n));
            }
          }
        }
        n.forEachChild(answers);
      };
      answers(file);
    }
  }
  return found;
}

/** The verdict: what is sent, what waits in the baseline, and every reason to fail. */
export function coverage(ts: typeof import("typescript"), fields: Field[], baseline: Baseline, sources: Source[]) {
  const found = sentFields(ts, fields, sources);
  const failures: string[] = [];
  const covered: string[] = [];
  const waiting: string[] = [];
  for (const f of fields) {
    const key = keyOf(f);
    const at = found.get(key);
    if (at && key in baseline) failures.push(`BASELINE STALE: ${key} is sent now (${at.slice(0, 3).join(", ")}); remove it from ws-client-fields-baseline.json`);
    else if (at) covered.push(key);
    else if (key in baseline) waiting.push(key);
    else failures.push(`NOT COVERED: ${key} is sent by no paired suite with a value other than null; add a case (or, with a reason, a baseline entry)`);
  }
  const keys = new Set(fields.map(keyOf));
  for (const key of Object.keys(baseline)) {
    if (!keys.has(key)) failures.push(`BASELINE UNKNOWN: ${key} is not in ws-client-fields.json; remove it`);
    else if (!baseline[key]?.trim()) failures.push(`BASELINE NO REASON: ${key}`);
  }
  return { found, covered, waiting, failures };
}

/** The paired suites the full gate runs, plus the *-lib.mjs files they import. */
function pairedSources(): Source[] {
  const listed = execFileSync("bash", [join(here, "run-full-gate.sh"), "--list"], { encoding: "utf8" }).split("\n").filter(Boolean);
  const files = new Set(listed.map((s) => s + ".mjs").filter((f) => existsSync(join(here, f))));
  for (const f of [...files]) {
    for (const m of readFileSync(join(here, f), "utf8").matchAll(/["'](?:\/contracts\/|\.\/)([\w.-]+-lib\.mjs)["']/g)) files.add(m[1]!);
  }
  return [...files].filter((f) => existsSync(join(here, f))).sort().map((name) => ({ name, text: readFileSync(join(here, name), "utf8") }));
}

if (import.meta.main) {
  const ts = loadTypescript();
  const fields = (JSON.parse(readFileSync(join(here, "ws-client-fields.json"), "utf8")).fields as Field[]).map(({ socket, type, field, required }) => ({ socket, type, field, required }));
  const baseline = JSON.parse(readFileSync(join(here, "ws-client-fields-baseline.json"), "utf8")) as Baseline;
  delete (baseline as Record<string, string>)["//"];
  const sources = pairedSources();
  const { found, covered, waiting, failures } = coverage(ts, fields, baseline, sources);
  if (process.argv.includes("--verbose")) for (const key of covered) console.log("SENT    " + key + "  <- " + found.get(key)!.slice(0, 3).join(", "));
  for (const key of waiting) console.log("BASELINE " + key + "  (" + baseline[key] + ")");
  for (const f of failures) console.log("FAIL " + f);
  console.log(`SUMMARY ws-client-fields: ${covered.length}/${fields.length} sent by a paired suite (${sources.length} files read), ${waiting.length} in the baseline, ${failures.length} failure(s)`);
  process.exit(failures.length ? 1 : 0);
}
