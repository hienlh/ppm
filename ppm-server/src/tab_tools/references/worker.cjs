'use strict';
// One TypeScript language service for one checkout, asked over stdin and answering on stdout, a JSON object a line.
// PPM starts `node --permission … -e <BOOT> <root> [folder a node_modules link leads to]…` and sends this file as the first line of stdin, which keeps it off the
// command line (Windows allows 32,767 characters there). BOOT hands over `require` and the reader of the lines after it.
const fs = require('node:fs');
const path = require('node:path');
const { createRequire } = require('node:module');

const root = process.argv[1];
const readable = process.argv.slice(1); // Node follows a link out of what it may read, so where TypeScript really is gets checked here
const MAX_DECLARATIONS = 50;
const MAX_USES = 200;
const MAX_TESTS = 100;
const MAX_CODE = 160;
const MAX_THROUGH = 10; // types a function is followed through in one answer
const SKIP_DIRS = new Set(['node_modules', 'dist', 'coverage', 'bower_components']);
const TS_FILE = /\.[cm]?tsx?$/;
const JS_FILE = /\.[cm]?jsx?$/;
const TEST_FILE = /(^|\/)(__tests__|__mocks__|tests?|e2e|spec)\/|[.-](test|spec)\.[cm]?[jt]sx?$/i;

// Calls whose object keys stand in for a declaration: `jest.mock('./x', () => ({ name: … }))`, `fn.mockReturnValue({ … })`.
const MOCK_CALL = /^(do)?mock(Module)?$|^unstable_mockModule$|^mock(Return|Resolved)Value(Once)?$|^mockImplementation(Once)?$/;

class Refusal extends Error {}

/** PPM's own process. A server that was killed cannot stop this one, so it looks at every file it reads. */
const server = process.ppid;
const orphaned = () => process.ppid !== server;

const slashed = (p) => (path.sep === '/' ? p : p.split(path.sep).join('/'));
const inside = (file, dir) => file === dir || file.startsWith(dir.endsWith('/') ? dir : dir + '/');
const base = slashed(root);
const rel = (file) => (inside(file, base) ? file.slice(base.length + 1) : file);

/** ctime cannot be set back by a tool that keeps the modification time (`cp -p`, `rsync -t`), so it is in the stamp. */
function stamp(file) {
  try {
    const s = fs.statSync(file);
    return `${s.ctimeMs}:${s.mtimeMs}:${s.size}:${s.ino}`;
  } catch {
    return undefined;
  }
}

/** Every source file of the checkout. Links are not followed, and a folder that is another checkout is not this one. */
function walk() {
  const found = { ts: [], js: [], configs: [], skipped: [] };
  const dirs = [base];
  while (dirs.length) {
    const dir = dirs.pop();
    let entries;
    try {
      entries = fs.readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    if (dir !== base && entries.some((e) => e.name === '.git')) {
      found.skipped.push(rel(dir) + ' (another checkout)');
      continue;
    }
    for (const e of entries) {
      const full = dir + '/' + e.name;
      if (e.isDirectory()) {
        if (e.name.startsWith('.')) {
          if (holdsTypeScript(full)) found.skipped.push(rel(full));
        } else if (!SKIP_DIRS.has(e.name)) dirs.push(full);
      } else if (e.isFile()) {
        if (TS_FILE.test(e.name)) found.ts.push(full);
        else if (JS_FILE.test(e.name)) found.js.push(full);
        else if (e.name === 'tsconfig.json') found.configs.push(full);
      }
    }
  }
  found.ts.sort();
  found.js.sort();
  found.skipped.sort();
  found.configs.sort((a, b) => a.length - b.length || (a < b ? -1 : 1));
  return found;
}

/** Whether a dot folder (`.storybook`) has TypeScript right in it: such folders are not searched, and the answer says so. */
function holdsTypeScript(dir) {
  try {
    return fs.readdirSync(dir).some((n) => TS_FILE.test(n));
  } catch {
    return false;
  }
}

/** Where a node_modules folder really is: checkouts often link it to another one, which is the one to install into. */
function lookedIn(modules) {
  let real;
  try {
    real = slashed(fs.realpathSync(modules));
  } catch (e) {
    return e.code === 'ENOENT' ? `${modules} (missing${isLink(modules) ? ', a link to a folder that is gone' : ''})` : `${modules} (${e.code})`;
  }
  return real === modules ? modules : `${modules} -> ${real}`;
}

function isLink(p) {
  try {
    return fs.lstatSync(p).isSymbolicLink();
  } catch {
    return false;
  }
}

/** The checkout's own TypeScript: at its root, else beside one of its tsconfig files. */
function loadTypeScript(configs) {
  const looked = [];
  for (const dir of new Set([base, ...configs.map((c) => path.posix.dirname(c))])) {
    const pkg = dir + '/node_modules/typescript/package.json';
    if (!fs.existsSync(pkg)) {
      looked.push(lookedIn(dir + '/node_modules'));
      continue;
    }
    const real = slashed(fs.realpathSync(pkg));
    if (!readable.some((r) => inside(real, slashed(r)))) throw new Refusal(`${rel(dir) || '.'}/node_modules/typescript leads to ${path.posix.dirname(real)}, outside the folders this tool may read.`);
    const ts = createRequire(pkg)(dir + '/node_modules/typescript');
    if (typeof ts.createLanguageService !== 'function') {
      throw new Refusal(`TypeScript ${ts.version ?? JSON.parse(fs.readFileSync(pkg, 'utf8')).version} in ${rel(dir) || '.'}/node_modules has no LanguageService API (TypeScript 7 dropped it), so references cannot be looked up here.`);
    }
    return { ts, pkg };
  }
  throw new Refusal(`TypeScript is not installed for this checkout, so references cannot be looked up. Looked for a "typescript" package in:\n${looked.slice(0, 5).map((l) => '  ' + l).join('\n')}${looked.length > 5 ? `\n  and ${looked.length - 5} more` : ''}\nInstall the dependencies there, or use rg.`);
}

let ts;
let tsPackage;
let tsStamp;
let service;
let now = 0; // the request being answered; every file is looked at once per request
let stamps = new Map();
let layout = { key: '' };

const stampOf = (file) => {
  if (!stamps.has(file)) stamps.set(file, stamp(file));
  return stamps.get(file);
};

/** A tsconfig and the ones it references, parsed. `read` collects every config file that had a say. */
function parseConfigs(files, read) {
  const parsed = new Map();
  const host = {
    ...ts.sys,
    readFile: (f) => {
      read.add(slashed(f));
      return ts.sys.readFile(f);
    },
    onUnRecoverableConfigFileDiagnostic: () => {},
  };
  const queue = [...files];
  while (queue.length) {
    const file = queue.shift();
    if (parsed.has(file)) continue;
    const config = ts.getParsedCommandLineOfConfigFile(file, {}, host);
    if (!config) continue;
    parsed.set(file, config);
    for (const ref of config.projectReferences ?? []) {
      const target = slashed(ts.resolveProjectReferencePath(ref));
      if (inside(target, base)) queue.push(target);
    }
  }
  return parsed;
}

/** Which files there are and which tsconfig speaks for each: redone when a file came or went, or a config changed. */
function readLayout() {
  const files = walk();
  if (!ts) {
    ({ ts, pkg: tsPackage } = loadTypeScript(files.configs));
    tsStamp = stampOf(tsPackage);
  }
  const installed = [base + '/node_modules', base + '/node_modules/.package-lock.json', base + '/node_modules/.modules.yaml', base + '/node_modules/.yarn-integrity', tsPackage];
  const watched = [...(layout.configFiles ?? files.configs), ...installed, base + '/package.json'];
  const keyOf = (list) => files.ts.join('\n') + '\0' + files.js.join('\n') + '\0' + files.configs.join('\n') + '\0' + list.map(stampOf).join('\n');
  if (layout.key && keyOf(watched) === layout.key) return;

  const read = new Set(files.configs);
  const parsed = parseConfigs(files.configs, read);
  if (!parsed.size) throw new Refusal('No tsconfig.json in this checkout, so TypeScript cannot say what refers to what.');
  const owner = new Map();
  // The nearest tsconfig wins, as in an editor, and the ones it references come before the ones above it.
  const byDepth = [...parsed.keys()].sort((a, b) => b.split('/').length - a.split('/').length);
  for (const config of byDepth) {
    for (const f of parsed.get(config).fileNames) {
      const file = slashed(f);
      if (!owner.has(file)) owner.set(file, config);
    }
  }
  // JavaScript counts where a tsconfig lists it (`allowJs`); the rest is reported as not searched.
  const js = files.js.filter((f) => owner.has(f));
  const known = new Set([...files.ts, ...js]);
  const outside = files.ts.filter((f) => !owner.has(f) && !/\.d\.[cm]?ts$/.test(f));
  const counts = new Map();
  for (const [file, config] of owner) if (known.has(file)) counts.set(config, (counts.get(config) ?? 0) + 1);
  const main = [...counts].sort((a, b) => b[1] - a[1])[0]?.[0] ?? byDepth[byDepth.length - 1];
  // A file no tsconfig lists (a test it excludes) goes by the nearest one above it.
  for (const f of outside) {
    owner.set(f, byDepth.find((c) => inside(f, path.posix.dirname(c)) && counts.has(c)) ?? main);
  }
  const configFiles = [...read];
  layout = {
    configFiles,
    key: keyOf([...configFiles, ...installed, base + '/package.json']),
    roots: [...owner.keys()].filter((f) => known.has(f)),
    own: known,
    outside: outside.length,
    js: files.js.length - js.length,
    skipped: files.skipped,
    owner,
    options: { ...parsed.get(main).options, noEmit: true, skipLibCheck: true, composite: false, incremental: false, allowJs: js.length > 0, jsx: parsed.get(main).options.jsx ?? ts.JsxEmit.Preserve },
    optionsOf: (file) => parsed.get(owner.get(file) ?? main)?.options ?? parsed.get(main).options,
    caches: new Map(),
    moved: now,
  };
  layout.options.configFilePath = undefined;
}

function createService() {
  const resolution = { ...ts.sys, getCurrentDirectory: () => base };
  const host = {
    getProjectVersion: () => String(now),
    getScriptFileNames: () => layout.roots,
    getScriptVersion: (f) => stampOf(f) ?? '',
    getCancellationToken: () => ({ isCancellationRequested: orphaned }),
    getScriptSnapshot: (f) => {
      if (orphaned()) process.exit(0);
      if (stampOf(f) === undefined) return undefined; // looked at before it is read, so a later write shows next time
      const text = ts.sys.readFile(f);
      return text === undefined ? undefined : ts.ScriptSnapshot.fromString(text);
    },
    getCurrentDirectory: () => base,
    getCompilationSettings: () => layout.options,
    getDefaultLibFileName: (o) => ts.getDefaultLibFilePath(o),
    useCaseSensitiveFileNames: () => ts.sys.useCaseSensitiveFileNames,
    fileExists: ts.sys.fileExists,
    readFile: ts.sys.readFile,
    readDirectory: ts.sys.readDirectory,
    directoryExists: ts.sys.directoryExists,
    getDirectories: ts.sys.getDirectories,
    realpath: ts.sys.realpath,
    // A file that came or went can change where any import leads.
    hasInvalidatedResolutions: () => layout.moved === now,
    // Each file's imports are followed with its own tsconfig's `paths`, so one program holds every package.
    resolveModuleNameLiterals: (literals, from, redirected, options, source) => {
      const own = layout.optionsOf(slashed(from));
      let cache = layout.caches.get(own);
      if (!cache) layout.caches.set(own, (cache = ts.createModuleResolutionCache(base, (x) => x, own)));
      return literals.map((l) => ts.resolveModuleName(l.text, from, own, resolution, cache, redirected, ts.getModeForUsageLocation(source, l, own)));
    },
  };
  return ts.createLanguageService(host, ts.createDocumentRegistry(ts.sys.useCaseSensitiveFileNames, base));
}

const nameText = (n) => (n && (ts.isIdentifier(n) || ts.isPrivateIdentifier(n) || ts.isStringLiteral(n)) ? n.text : undefined);
const functionLike = (n) => {
  while (n && (ts.isParenthesizedExpression(n) || ts.isAsExpression(n))) n = n.expression;
  // `memo(() => …)`, `forwardRef(…)`, `useCallback(…)`: a function handed to a wrapper.
  if (n && ts.isCallExpression(n)) return n.arguments.some(functionLike);
  return !!n && (ts.isArrowFunction(n) || ts.isFunctionExpression(n) || ts.isClassExpression(n));
};

/** What kind of declaration of `name` a node is, or undefined. `asked` is true when a container was named too. */
function declarationKind(node, asked) {
  if (ts.isFunctionDeclaration(node)) return 'function';
  if (ts.isClassDeclaration(node) || ts.isClassExpression(node)) return 'class';
  if (ts.isInterfaceDeclaration(node)) return 'interface';
  if (ts.isTypeAliasDeclaration(node)) return 'type';
  if (ts.isEnumDeclaration(node)) return 'enum';
  if (ts.isEnumMember(node)) return 'enum member';
  if (ts.isMethodDeclaration(node) || ts.isMethodSignature(node)) return 'method';
  if (ts.isGetAccessor(node)) return 'getter';
  if (ts.isSetAccessor(node)) return 'setter';
  if (ts.isPropertyDeclaration(node) || ts.isPropertySignature(node)) return 'property';
  if (ts.isParameter(node) && ts.isParameterPropertyDeclaration(node, node.parent)) return 'property';
  // `{ name: value }` is everywhere, so without a container only a function counts.
  if (ts.isPropertyAssignment(node)) return functionLike(node.initializer) ? 'method' : asked ? 'property' : undefined;
  if (ts.isShorthandPropertyAssignment(node)) return asked ? 'property' : undefined;
  if (ts.isVariableDeclaration(node) || ts.isBindingElement(node)) {
    if (ts.isVariableDeclaration(node) && functionLike(node.initializer)) return 'function';
    let at = node.parent;
    while (at && !ts.isVariableStatement(at)) {
      if (ts.isFunctionLike(at) || ts.isBlock(at)) return undefined; // a local of some function
      at = at.parent;
    }
    return at && (ts.isSourceFile(at.parent) || ts.isModuleBlock(at.parent)) ? 'variable' : undefined;
  }
  return undefined;
}

/** The name a function or class without one is given: `const useFoo = () => …`, `x: function () {…}`, `const A = memo(() => …)`. */
function givenName(node) {
  let at = node.parent;
  let wrapped = false; // handed to a call first, which may be `memo(…)` or `rows.map(…)`
  while (ts.isParenthesizedExpression(at) || ts.isAsExpression(at) || ts.isSatisfiesExpression?.(at) || ts.isCallExpression(at)) {
    wrapped ||= ts.isCallExpression(at);
    at = at.parent;
  }
  const names = ts.isVariableDeclaration(at) || ts.isPropertyAssignment(at) || ts.isPropertyDeclaration(at);
  return { name: names ? nameText(at.name) : undefined, wrapped, holder: at };
}

/** The names around a declaration, nearest first, up to the function that holds it. */
function containers(node) {
  const names = [];
  for (let at = ts.isParameter(node) ? node.parent.parent : node.parent; at && !ts.isSourceFile(at); at = at.parent) {
    const holds = ts.isFunctionLike(at) || ts.isClassLike(at) || ts.isInterfaceDeclaration(at);
    const name = nameText(at.name) ?? (holds ? givenName(at).name : undefined);
    if (name && !ts.isParameter(at)) names.push(name);
    if (holds && (name || ts.isClassLike(at))) break;
  }
  return names;
}

function mocked(node) {
  if (!ts.isObjectLiteralExpression(node.parent)) return false;
  for (let at = node.parent; at && !ts.isSourceFile(at); at = at.parent) {
    if (!ts.isCallExpression(at)) continue;
    const called = at.expression;
    if (MOCK_CALL.test(nameText(called.name) ?? nameText(called) ?? '')) return true;
    if (called.getText() === 'mock.module') return true; // bun:test
  }
  return false;
}

/** Overloads are one function, and a getter with its setter is one property: the one with a body speaks for them. */
function merged(found, checker) {
  const bySymbol = new Map();
  const out = [];
  for (const d of found) {
    const symbol = /^(function|method|getter|setter)$/.test(d.kind) && !ts.isPropertyAssignment(d.node) ? checker.getSymbolAtLocation(d.node.name) : undefined;
    const first = symbol && bySymbol.get(symbol);
    if (!first || first.node.parent !== d.node.parent) {
      if (symbol) bySymbol.set(symbol, d);
      out.push(Object.assign(d, { also: [], signatures: 1 }));
      continue;
    }
    first.also.push(d.at);
    if (d.kind !== first.kind) first.kind += ' and ' + d.kind;
    else first.signatures++;
    if (d.node.body && !first.node.body) {
      first.also.push(first.at);
      first.at = d.at;
      first.node = d.node;
      first.signatures--; // the implementation is not one callers see
    } else if (d.kind === first.kind && first.node.body) first.signatures--;
  }
  return out;
}

function findDeclarations(program, member, container) {
  const found = [];
  const holders = [];
  const mocks = [];
  const checker = program.getTypeChecker();
  for (const file of program.getSourceFiles()) {
    if (!layout.own.has(slashed(file.fileName)) || !file.text.includes(container ?? member)) continue;
    const visit = (node) => {
      const name = nameText(node.name);
      if (name === member) {
        const kind = declarationKind(node, container !== undefined);
        const around = kind && containers(node);
        if (kind && mocked(node)) mocks.push({ file, at: node.name.getStart(file) });
        else if (kind && (container === undefined || around.includes(container))) {
          found.push({ file, node, at: node.name.getStart(file), kind, of: around[0] });
        }
      }
      if (container !== undefined && name === container && (ts.isClassLike(node) || ts.isInterfaceDeclaration(node))) holders.push({ file, node });
      ts.forEachChild(node, visit);
    };
    visit(file);
  }
  // `useFoo.close` with `const close = …; return { close }`: the function itself is the declaration.
  const nodes = new Set(found.map((d) => d.node));
  const own = found.filter((d) => !ts.isShorthandPropertyAssignment(d.node) || !checker.getShorthandAssignmentValueSymbol(d.node)?.declarations?.some((n) => nodes.has(n)));
  return { found: merged(own, checker), holders, mocks };
}

function tokenAt(file, position) {
  let node = file;
  for (;;) {
    const next = ts.forEachChild(node, (c) => (c.getStart(file) <= position && position < c.end ? c : undefined));
    if (!next) return node;
    node = next;
  }
}

/** The function or method a place is in, as `Class.method`; empty at the top of a file. */
function enclosing(node) {
  let outer;
  for (let at = node.parent; at && !ts.isSourceFile(at); at = at.parent) {
    if (!ts.isFunctionLike(at)) continue;
    const own = ts.isConstructorDeclaration(at) ? 'constructor' : nameText(at.name);
    const given = own ? { holder: at } : givenName(at);
    const name = own ?? given.name;
    if (!name) continue; // a callback: the function around it says more
    const owner = ts.isClassLike(given.holder.parent) ? nameText(given.holder.parent.name) : undefined;
    const full = owner ? `${owner}.${name}` : name;
    if (!given.wrapped) return full;
    outer = full; // `const rows = items.map(() => …)`: only when no function is around it
  }
  return outer;
}

/** How a reference uses the name. */
function useKind(file, position) {
  let node = tokenAt(file, position);
  let up = node.parent;
  if (!up) return 'ref';
  if (up.name === node && !ts.isShorthandPropertyAssignment(up) && (ts.isClassElement(up) || ts.isTypeElement(up) || ts.isObjectLiteralElement(up) || ts.isFunctionDeclaration(up) || ts.isVariableDeclaration(up))) return 'declaration'; // it implements, overrides or stands behind one
  if (ts.isImportSpecifier(up) || ts.isImportClause(up) || ts.isExportSpecifier(up) || ts.isNamespaceImport(up)) return 'import';
  if (ts.isPropertyAccessExpression(up) && up.name === node) [node, up] = [up, up.parent];
  while (up && (ts.isNonNullExpression(up) || ts.isParenthesizedExpression(up))) [node, up] = [up, up.parent];
  if ((ts.isCallExpression(up) || ts.isNewExpression(up)) && up.expression === node) return 'call';
  if (ts.isTaggedTemplateExpression(up) && up.tag === node) return 'call';
  if ((ts.isJsxOpeningElement(up) || ts.isJsxSelfClosingElement(up)) && up.tagName === node) return 'call';
  if (ts.isJsxClosingElement(up)) return 'closing';
  if (ts.isTypeNode(up) || ts.isQualifiedName(up) || ts.isExpressionWithTypeArguments(up)) return 'type';
  return 'ref';
}

/** What a function put in an object or an array becomes: its callers then go through a property TypeScript keeps apart from it. */
function handedOn(file, position) {
  const node = tokenAt(file, position);
  let up = node.parent;
  if (!up) return undefined;
  if (ts.isShorthandPropertyAssignment(up) || (ts.isPropertyAssignment(up) && up.initializer === node)) {
    return nameText(up.name) === undefined || mocked(up) ? undefined : { prop: up };
  }
  if (!ts.isArrayLiteralExpression(up)) return undefined;
  while (ts.isAsExpression(up.parent) || ts.isParenthesizedExpression(up.parent) || ts.isSatisfiesExpression?.(up.parent)) up = up.parent;
  // `useCallback(…, [close])` lists what it depends on; it hands nothing to a caller.
  return ts.isCallExpression(up.parent) ? undefined : { as: 'in an array' };
}

/** `FooApi.close` for a type's or a class's member; `close` when what holds it has no name. */
function memberName(declaration) {
  const holder = nameText(declaration.parent?.name) ?? nameText(declaration.parent?.parent?.name);
  const key = nameText(declaration.name);
  return holder ? `${holder}.${key}` : key;
}

/** The members at `path` of a type, looked for in every part of a union (`FooApi | null`, what an async function returns). */
function membersAt(type, path, node, checker) {
  let types = [type];
  for (const [i, key] of path.entries()) {
    const props = types.flatMap((t) => (t ? (t.isUnion() ? t.types : [t]) : [])).flatMap((t) => t.getProperty(key) ?? []);
    if (i === path.length - 1) return props.flatMap((p) => p.declarations ?? []);
    types = props.map((p) => checker.getTypeOfSymbolAtLocation(p, node));
  }
  return [];
}

/**
 * The declared members an object's property is used as. Who calls the `close` of `(): FooApi => ({ close })` calls
 * `FooApi.close`, which everyone of that type shares. The object is followed to where a type is asked of it: out of the
 * functions and calls around it (`useMemo(() => { return { close }; })`), through a name it is given in this file, and into
 * the objects it is put in.
 */
function typedAs(prop, checker) {
  const members = new Set();
  const work = [{ from: prop.parent, path: [nameText(prop.name)] }];
  const tried = new Set();
  const named = (name, path) => {
    const file = name.getSourceFile();
    const at = name.getStart(file);
    for (const found of service.getDocumentHighlights(file.fileName, at, [file.fileName]) ?? []) {
      for (const h of found.highlightSpans) if (h.textSpan.start !== at) work.push({ from: tokenAt(file, h.textSpan.start), path });
    }
  };
  for (let { from: node, path } of work) {
    while (node && !tried.has(node)) {
      tried.add(node);
      const asked = ts.isFunctionLike(node) ? [] : membersAt(checker.getContextualType(node), path, node, checker).filter((d) => d !== prop && d.name);
      for (const d of asked) members.add(d);
      if (asked.length) break;
      const up = node.parent;
      if (!up) break;
      if (ts.isReturnStatement(up)) {
        do node = node.parent; while (node && !ts.isFunctionLike(node));
        if (!node || ts.isArrowFunction(node) || ts.isFunctionExpression(node)) continue;
        if (ts.isFunctionDeclaration(node) && node.name) named(node.name, path);
        break;
      }
      if (ts.isVariableDeclaration(up) && up.initializer === node && ts.isIdentifier(up.name)) {
        named(up.name, path);
        break;
      }
      if (ts.isObjectLiteralElement(up) && ts.isObjectLiteralExpression(up.parent)) {
        if (!ts.isSpreadAssignment(up)) path = [nameText(up.name), ...path];
        node = up.parent;
      } else if (
        (ts.isArrowFunction(up) && up.body === node) ||
        ts.isCallExpression(up) ||
        (ts.isConditionalExpression(up) && up.condition !== node) ||
        (ts.isBinaryExpression(up) && [ts.SyntaxKind.BarBarToken, ts.SyntaxKind.AmpersandAmpersandToken, ts.SyntaxKind.QuestionQuestionToken].includes(up.operatorToken.kind)) ||
        ts.isParenthesizedExpression(up) || ts.isAsExpression(up) || ts.isSatisfiesExpression?.(up) || ts.isNonNullExpression(up)
      ) node = up;
      else break;
    }
  }
  return [...members];
}

/**
 * Whose member a use names. `foo.close()` on a `FooApi` calls whatever function was given to `FooApi.close`, so it says
 * `via` that member unless it is one of `own`. Nothing when the use is not a member of an object.
 */
function memberUsed(file, position, own, checker) {
  const node = tokenAt(file, position);
  const up = node.parent;
  let symbol;
  if (ts.isBindingElement(up) && (up.propertyName ?? up.name) === node && ts.isObjectBindingPattern(up.parent)) symbol = checker.getTypeAtLocation(up.parent).getProperty(node.text);
  else if ((ts.isPropertyAccessExpression(up) && up.name === node) || (ts.isElementAccessExpression(up) && up.argumentExpression === node)) symbol = checker.getSymbolAtLocation(node);
  const declarations = symbol?.declarations ?? [];
  if (declarations.some((d) => own.has(d))) return { via: undefined };
  const member = declarations.find((d) => ts.isTypeElement(d) || ts.isClassElement(d) || ts.isObjectLiteralElement(d));
  return member && { via: memberName(member) };
}

/** Whether a place gives a property its value (`{ close: … }`, `{ close }`, a class's method) rather than reading it. */
function givesValue(file, position) {
  const node = tokenAt(file, position);
  const up = node.parent;
  return !!up && up.name === node && (ts.isObjectLiteralElement(up) || ts.isClassElement(up));
}

/** `const { close } = useFoo()`, `const { close: c } = …`: the name the function goes by from here on, which TypeScript keeps apart too. */
function takenAs(file, position) {
  const up = tokenAt(file, position).parent;
  return up && ts.isBindingElement(up) && ts.isIdentifier(up.name) ? up : undefined;
}

function insideFunction(node) {
  for (let at = node.parent; at; at = at.parent) if (ts.isFunctionLike(at)) return true;
  return false;
}

/** Packages of this checkout that others import as built `.d.ts` files: uses across that border are not seen. */
function builtPackages(program) {
  const dirs = new Set();
  for (const f of program.getSourceFiles()) {
    const name = slashed(f.fileName);
    if (!f.isDeclarationFile || layout.own.has(name) || !inside(name, base) || name.includes('/node_modules/')) continue;
    const dir = rel(name).split('/');
    const built = dir.findIndex((d) => SKIP_DIRS.has(d));
    if (built >= 0) dirs.add(dir.slice(0, built + 1).join('/'));
  }
  return [...dirs].sort();
}

const codeAt = (file, line) => {
  const starts = file.getLineStarts();
  const text = file.text.slice(starts[line], starts[line + 1] ?? file.text.length).trim();
  return text.length > MAX_CODE ? text.slice(0, MAX_CODE) + '…' : text;
};

function answer(symbol) {
  const parts = symbol.split('.');
  const member = parts.pop();
  const container = parts.pop();
  const started = Date.now();
  readLayout();
  service ??= createService();
  const program = service.getProgram();
  const loadMs = Date.now() - started;
  const checker = program.getTypeChecker();
  const { found, holders, mocks } = findDeclarations(program, member, container);
  const row = (file, at, more) => {
    const line = file.getLineAndCharacterOfPosition(at).line;
    return { file: rel(slashed(file.fileName)), line: line + 1, code: codeAt(file, line), ...more };
  };
  const result = {
    typescript: ts.version,
    files: layout.own.size,
    outside: layout.outside,
    js: layout.js,
    skipped: { total: layout.skipped.length, rows: layout.skipped.slice(0, 10) },
    built: builtPackages(program).slice(0, 10),
    loadMs,
    declarations: { total: found.length, rows: found.slice(0, MAX_DECLARATIONS).map((d) => row(d.file, d.at, { kind: d.kind, of: d.of, signatures: d.signatures > 1 ? d.signatures : undefined, test: TEST_FILE.test(rel(slashed(d.file.fileName))) })) },
    mocks: { total: mocks.length, rows: mocks.slice(0, 5).map((d) => row(d.file, d.at)) },
    holders: found.length ? [] : holders.slice(0, 10).map((h) => row(h.file, h.node.name.getStart(h.file), { extends: h.node.heritageClauses?.map((c) => c.getText(h.file)).join(' ') })),
  };
  const uses = new Map();
  const handed = new Map();
  const through = new Map(); // `FooApi.close` → where functions are given under that name
  const mine = new Set(); // every place that is one of the functions asked about
  if (found.length <= MAX_DECLARATIONS) {
    const declared = new Set(found.flatMap((d) => [d.at, ...d.also].map((at) => slashed(d.file.fileName) + ':' + at)));
    found.forEach((d, i) => {
      const starts = [];
      const seen = new Set();
      const own = new Set([d.at, ...d.also].map((at) => tokenAt(d.file, at).parent)); // the members that are this very function
      const handedAt = (file, at, as) => handed.set(slashed(file.fileName) + ':' + at, row(file, at, { as, to: i + 1 }));
      /** The function is a property of an object now: asks for that property, and for the declared members it is used as. */
      const give = (prop, file, at) => {
        own.add(prop);
        const names = [];
        let outside;
        for (const member of typedAs(prop, checker)) {
          const name = memberName(member);
          const where = member.getSourceFile();
          const place = slashed(where.fileName) + ':' + member.name.getStart(where);
          if (!layout.own.has(slashed(where.fileName)) || (through.size >= MAX_THROUGH && !through.has(name))) {
            outside = name;
            continue;
          }
          names.push(name);
          if (!through.has(name)) through.set(name, new Set());
          if (declared.has(place) || seen.has(place)) continue;
          seen.add(place); // the type's own line is no use
          starts.push({ fileName: where.fileName, at: member.name.getStart(where), names: [name], via: name });
        }
        if (outside) handedAt(file, at, `through ${outside}`);
        const key = prop.name.getStart(file);
        // Nothing found past it is said: the object may be passed on where it is not followed.
        const lost = !names.length && !outside && (() => handedAt(file, at, `as \`${nameText(prop.name)}\` of an object`));
        if (!outside || declared.has(slashed(file.fileName) + ':' + key)) starts.push({ fileName: file.fileName, at: key, names, outside, lost });
      };
      // `from.names`: the members the search went through. `from.via`: the member a use goes through when it does not say so itself.
      const add = (fileName, at, from) => {
        const name = slashed(fileName);
        const place = name + ':' + at;
        if (seen.has(place) || !layout.own.has(name)) return;
        const file = program.getSourceFile(fileName);
        // Another function given under the same name: a call through the type may reach it instead.
        if ((from.names?.length || from.outside) && !declared.has(place) && givesValue(file, at)) return from.names.forEach((n) => through.get(n).add(place));
        seen.add(place);
        const isDeclared = declared.has(place);
        const used = isDeclared ? undefined : memberUsed(file, at, own, checker);
        const via = used ? used.via : from.via;
        if (via && !through.has(via)) through.set(via, new Set());
        const on = isDeclared ? undefined : handedOn(file, at);
        if (on?.as) handedAt(file, at, on.as);
        else if (on) {
          seen.add(name + ':' + on.prop.name.getStart(file)); // the property's own name is no use of it
          give(on.prop, file, at);
        }
        const taken = takenAs(file, at);
        if (taken) {
          const local = taken.name.getStart(file);
          if (!insideFunction(taken)) starts.push({ fileName, at: local, via });
          // A local name is used in this file alone; asking the whole checkout for each of a hook's callers takes minutes.
          else for (const found of service.getDocumentHighlights(fileName, local, [fileName]) ?? []) for (const h of found.highlightSpans) add(fileName, h.textSpan.start, { via });
        }
        if (isDeclared) return;
        const kind = useKind(file, at);
        if (kind === 'closing') return;
        const line = file.getLineAndCharacterOfPosition(at).line;
        const key = `${name}:${line}:${kind}:${via}`;
        const use = uses.get(key);
        if (!use) uses.set(key, { ...row(file, at, { kind, in: kind === 'import' ? undefined : enclosing(tokenAt(file, at)), via }), to: [i + 1] });
        else if (!use.to.includes(i + 1)) use.to.push(i + 1);
      };
      const node = tokenAt(d.file, d.at).parent;
      if (ts.isObjectLiteralElement(node) && !mocked(node)) give(node, d.file, d.at);
      else starts.push({ fileName: d.file.fileName, at: d.at });
      for (const start of starts) {
        const before = uses.size;
        for (const group of service.findReferences(start.fileName, start.at) ?? []) for (const ref of group.references) add(ref.fileName, ref.textSpan.start, start);
        if (start.lost && uses.size === before) start.lost();
      }
      for (const place of seen) mine.add(place);
    });
  } else {
    result.tooMany = true;
  }
  const order = { call: 0, declaration: 1, ref: 2, type: 3, import: 4 };
  const all = [...uses.values()].sort((a, b) => order[a.kind] - order[b.kind] || (a.file < b.file ? -1 : a.file > b.file ? 1 : a.line - b.line));
  const section = (rows, max) => ({ total: rows.length, calls: rows.filter((r) => r.kind === 'call').length, inFiles: new Set(rows.map((r) => r.file)).size, rows: rows.slice(0, max) });
  result.uses = section(all.filter((r) => !TEST_FILE.test(r.file)), MAX_USES);
  result.tests = section(all.filter((r) => TEST_FILE.test(r.file)), MAX_TESTS);
  result.through = [...through].map(([name, others]) => ({ name, others: [...others].filter((place) => !mine.has(place)).length }));
  // Said in the answer: callers past these places are not listed.
  result.handedOn = { total: handed.size, rows: [...handed.values()].slice(0, 10) };
  result.totalMs = Date.now() - started;
  return result;
}

lines.on('line', (line) => {
  const { id, symbol } = JSON.parse(line);
  now++;
  stamps = new Map();
  let out;
  try {
    // Another TypeScript was installed: one process loads one, so PPM starts a new process and asks it instead.
    if (ts && stampOf(tsPackage) !== tsStamp) return void process.stdout.write(JSON.stringify({ id, restart: true }) + '\n');
    out = { id, ok: true, result: answer(symbol), rssMb: Math.round(process.memoryUsage().rss / 1048576) };
  } catch (e) {
    out = { id, ok: false, refused: e instanceof Refusal, error: e instanceof Refusal ? e.message : String(e?.stack ?? e).slice(0, 2000) };
  }
  process.stdout.write(JSON.stringify(out) + '\n');
});
// PPM went, whichever way: this process holds a gigabyte for nobody.
lines.on('close', () => process.exit(0));
