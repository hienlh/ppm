//! The real worker on small checkouts, with the TypeScript this repository installs, and the text an answer becomes.
use super::*;
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

const TSCONFIG: &str = r#"{"compilerOptions":{"strict":true,"module":"esnext","moduleResolution":"bundler","jsx":"preserve","target":"es2022"},"include":["src"]}"#;

struct Fixture {
    tmp: tempfile::TempDir,
    pool: Pool,
}

impl Fixture {
    /// `src` of a checkout with a `tsconfig.json`, unless the files bring their own.
    fn new(files: &[(&str, &str)]) -> Self {
        let f = Self::bare(files);
        fs::create_dir_all(f.root().join("node_modules")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(typescript(), f.root().join("node_modules/typescript")).unwrap();
        f
    }
    fn bare(files: &[(&str, &str)]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let limits = pool::Limits { no_room: |_| None, ..Default::default() };
        let f = Self { pool: Pool::with(tmp.path(), limits), tmp };
        f.write("tsconfig.json", TSCONFIG);
        files.iter().for_each(|(name, text)| f.write(name, text));
        f
    }
    fn root(&self) -> PathBuf {
        let root = self.tmp.path().join("app");
        fs::create_dir_all(&root).unwrap();
        fs::canonicalize(root).unwrap()
    }
    fn write(&self, name: &str, text: &str) {
        let path = self.root().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    async fn try_ask(&self, symbol: &str) -> Result<Value, String> {
        let root = self.root();
        let mut reads = vec![root.clone()];
        reads.extend(["node_modules", "node_modules/typescript"].iter().filter_map(|n| fs::canonicalize(root.join(n)).ok()));
        self.pool.ask(pool::Question { root, reads, symbol: symbol.into(), block_free_gb: 0.0 }).await
    }
    async fn ask(&self, symbol: &str) -> Value {
        self.try_ask(symbol).await.unwrap_or_else(|e| panic!("{symbol}: {e}"))
    }
    /// `declarations / calls`, then every use as `kind@file:line`.
    async fn seen(&self, symbol: &str) -> (u64, Vec<String>) {
        let found = self.ask(symbol).await;
        let uses = ["uses", "tests"].iter().flat_map(|s| rows(&found[*s]).to_vec()).map(|r| format!("{}@{}", r["kind"].as_str().unwrap(), place(&r))).collect();
        (found["declarations"]["total"].as_u64().unwrap(), uses)
    }
    async fn calls(&self, symbol: &str) -> Vec<String> {
        let (declared, uses) = self.seen(symbol).await;
        assert_eq!(declared, 1, "{symbol}");
        uses.iter().filter_map(|u| u.strip_prefix("call@")).map(str::to_owned).collect()
    }
}

fn typescript() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../node_modules/typescript")).expect("this checkout's node_modules has TypeScript")
}

#[tokio::test]
async fn a_method_is_found_by_its_class_and_told_apart_from_its_namesake() {
    let f = Fixture::new(&[
        ("src/a.ts", "export class Invoice {\n  constructor(private readonly tax: number) {}\n  pay() { return this.tax; }\n}\nexport class Bill {\n  pay() {}\n}\n"),
        ("src/b.ts", "import { Invoice, Bill } from './a';\nexport class Desk {\n  run() {\n    new Invoice(1).pay();\n    [1].forEach(() => new Bill().pay());\n  }\n}\n"),
        ("src/a.spec.ts", "import { Invoice } from './a';\nnew Invoice(1).pay();\n"),
    ]);
    assert_eq!(f.calls("Invoice.pay").await, ["src/b.ts:4", "src/a.spec.ts:2"]);
    let both = f.ask("pay").await;
    assert_eq!((&both["declarations"]["total"], &both["uses"]["total"], &both["tests"]["total"]), (&json!(2), &json!(2), &json!(1)));
    let second = &rows(&both["uses"])[1];
    assert_eq!((&second["to"], &second["in"]), (&json!([2]), &json!("Desk.run")), "a callback goes by the method around it");
    assert_eq!(f.seen("Invoice.tax").await, (1, vec!["ref@src/a.ts:3".into()]));

    // Three answers that must not read alike.
    let unknown = f.ask("Invoice.nope").await;
    assert_eq!((&unknown["declarations"]["total"], unknown["holders"].as_array().unwrap().len()), (&json!(0), 1));
    assert_eq!(f.ask("nothingHere").await["holders"], json!([]));
    f.write("src/c.ts", "export function unused() {}\n");
    assert_eq!(f.seen("unused").await, (1, vec![]));
    f.pool.stop().await;
}

#[tokio::test]
async fn functions_in_returned_and_exported_objects_are_declarations() {
    let f = Fixture::new(&[
        ("src/a.ts", "export default { payAll() {} };\nexport const makeApi = () => ({ openIt() {} });\nexport const useFoo = () => { return { closeIt: () => 1 } };\n"),
        ("src/b.ts", "import d, { makeApi, useFoo } from './a';\nd.payAll();\nmakeApi().openIt();\nuseFoo().closeIt();\nexport function two() {\n  const { closeIt: c } = useFoo();\n  c();\n}\n"),
        ("src/b.test.ts", "declare const jest: any;\njest.mock('./a', () => ({ closeIt: () => 2 }));\n"),
    ]);
    assert_eq!(f.calls("payAll").await, ["src/b.ts:2"]);
    assert_eq!(f.calls("makeApi.openIt").await, ["src/b.ts:3"]);
    assert_eq!(f.calls("useFoo.closeIt").await, ["src/b.ts:4", "src/b.ts:7"]);
    assert_eq!(f.calls("closeIt").await.len(), 2, "the mock's key is not a declaration");
    assert_eq!(f.ask("closeIt").await["mocks"]["total"], 1);
    f.pool.stop().await;
}

/// Each step gives the function a name TypeScript keeps apart from it, so a plain search answers "no calls".
#[tokio::test]
async fn a_function_a_hook_hands_on_is_followed_to_its_callers() {
    let f = Fixture::new(&[
        (
            "src/h.ts",
            "declare function useMemo<T>(f: () => T, deps: unknown[]): T;\n\
             declare function useCallback<T>(f: T, deps: unknown[]): T;\n\
             export interface FooApi { close(): void }\n\
             export const useBar = () => { const hide = () => 1; return { hide } };\n\
             export const useWrap = () => { const { hide } = useBar(); return { hide } };\n\
             export const useMemoed = () => { const shut = () => 1; return useMemo(() => ({ shut }), [shut]) };\n\
             export const useRenamed = () => { const inner = () => 1; return { outer: inner } };\n\
             export const useTyped = (): FooApi => { const close = () => {}; return { close } };\n\
             export const useBoth = (): FooApi => { const close = () => {}; return useMemo(() => ({ close }), [close]) };\n\
             export const plain: FooApi = { close() {} };\n\
             export const useTuple = () => { const go = () => {}; return [1, go] as const };\n\
             export const useDeps = () => { const dep = () => {}; return useCallback(() => dep(), [dep]) };\n",
        ),
        (
            "src/use.ts",
            "import * as h from './h';\n\
             export function all() {\n\
             const { hide } = h.useBar();\n\
             hide();\n\
             const wrapped = h.useWrap();\n\
             wrapped.hide();\n\
             const { shut } = h.useMemoed();\n\
             shut();\n\
             h.useMemoed().shut();\n\
             const { outer } = h.useRenamed();\n\
             outer();\n\
             const typed = h.useTyped();\n\
             typed.close();\n\
             const { close: shutTyped } = h.useTyped();\n\
             shutTyped();\n\
             const [, go] = h.useTuple();\n\
             go();\n\
             }\n\
             export const child = (api: h.FooApi) => api.close();\n",
        ),
    ]);
    assert_eq!(f.calls("useBar.hide").await, ["src/use.ts:4", "src/use.ts:6"]);
    assert_eq!(f.calls("useMemoed.shut").await, ["src/use.ts:8", "src/use.ts:9"]);
    assert_eq!(f.calls("useRenamed.inner").await, ["src/use.ts:11"]);
    // The type's property is everyone's: its callers are listed, marked, with how many others are given under that name.
    // `others` is a floor: TypeScript does not tell of the object `useBoth` gives inside a generic call.
    for (symbol, others) in [("useTyped.close", 1), ("useBoth.close", 2)] {
        assert_eq!(f.calls(symbol).await, ["src/use.ts:13", "src/use.ts:15", "src/use.ts:19"], "{symbol}");
        let found = f.ask(symbol).await;
        assert!(rows(&found["uses"]).iter().filter(|r| r["kind"] == "call").all(|r| r["via"] == "FooApi.close"), "{found}");
        assert_eq!((&found["through"], &found["handedOn"]["total"]), (&json!([{"name": "FooApi.close", "others": others}]), &json!(0)), "{symbol}");
    }
    let tuple = f.ask("useTuple.go").await;
    assert_eq!((&tuple["uses"]["calls"], &rows(&tuple["handedOn"])[0]["as"]), (&json!(0), &json!("in an array")));
    assert_eq!(f.ask("useBar.hide").await["through"], json!([]));
    assert_eq!(f.ask("useBar.hide").await["handedOn"]["total"], 0);
    assert_eq!(f.ask("useDeps.dep").await["handedOn"]["total"], 0, "a hook's dependency list hands nothing on");
    f.pool.stop().await;
}

/// Every shape in which a function reaches a declared type. TypeScript joins some of them by itself and says nothing of it, and
/// misses the others, so a use that names the type's member has to be there, and to be marked as possibly another function's.
#[tokio::test]
async fn a_function_given_to_a_declared_type_is_followed_and_every_use_through_it_is_marked() {
    let f = Fixture::new(&[
        (
            "src/h.tsx",
            r#"
declare namespace JSX { interface Element {} interface ElementChildrenAttribute { children: {} } }
declare function useMemo<T>(f: () => T, deps: unknown[]): T;
declare function createContext<T>(d: T): { Provider(p: { value: T; children?: unknown }): JSX.Element; now: T };
export interface FooApi { close(): void }
export interface BarApi { shut(): void }
export interface Outer { api: FooApi }
export const useBlock = (): FooApi => { const inBlock = () => {}; return useMemo(() => { return { close: inBlock }; }, []); };
export const useShort = (): FooApi => { const close = () => {}; return useMemo(() => { return { close }; }, [close]); };
export function useArrow(): FooApi { return useMemo(() => { const n = 1; return { close: () => { n; } }; }, []); }
export const useNull = (x: boolean): FooApi | null => { const inNull = () => {}; return x ? { close: inNull } : null; };
export const useAsync = async (): Promise<FooApi> => { const inAsync = () => {}; return { close: inAsync }; };
export const useDirect = (): FooApi => ({ close: () => {} });
export const useVar = (): FooApi => { const inVar = () => {}; const api = { close: inVar }; return api; };
export const useSpread = (): FooApi => { const inSpread = () => {}; const api = { close: inSpread }; return { ...api }; };
export const useDeep = (): Outer => { const inDeep = () => {}; return useMemo(() => ({ api: { close: inDeep } }), []); };
function build() { const inBuild = () => {}; return { close: inBuild }; }
export const useBuild = (): FooApi => build();
export const checked = { close: () => {} } satisfies FooApi;
const Ctx = createContext<BarApi | null>(null);
export function Prov() { const shut = () => {}; return <Ctx.Provider value={{ shut }}>{1}</Ctx.Provider>; }
export function ProvVar() { const shut2 = () => {}; const value = useMemo(() => ({ shut: shut2 }), []); return <Ctx.Provider value={value}>{1}</Ctx.Provider>; }
export const useShut = () => { const c = Ctx.now; if (!c) throw 1; return c; };
export class Impl implements FooApi { close() {} }
export class Sub extends Impl { close() {} }
export const base = () => ({ fire: () => 1 });
export const lost = { nobody: () => 1 };
"#,
        ),
        (
            "src/use.ts",
            r#"
import * as h from './h';
export async function all() {
  h.useBlock().close();
  const { close } = h.useArrow();
  close();
  h.useNull(true)?.close();
  (await h.useAsync()).close();
  h.checked.close();
  h.useShut().shut();
  h.useDeep().api.close();
  new h.Impl().close();
  new h.Sub().close();
  h.useBlock()['close']();
}
export const typed = (): { fire(): number } => h.base();
typed().fire();
"#,
        ),
    ]);
    // Line of `use.ts` and the member it names.
    let foo = ["4 FooApi.close", "6 FooApi.close", "7 FooApi.close", "8 FooApi.close", "11 FooApi.close", "12 Impl.close", "13 Sub.close"];
    let ways = [
        "useBlock.inBlock", "useShort.close", "useArrow.close", "useNull.inNull", "useAsync.inAsync", "useDirect.close", "useVar.inVar", "useSpread.inSpread", "useDeep.inDeep",
        "build.inBuild",
    ];
    let calls = |found: &Value| -> Vec<String> {
        let said = |r: &Value| format!("{} {}", r["line"], r["via"].as_str().unwrap_or("itself"));
        rows(&found["uses"]).iter().filter(|r| r["kind"] == "call").map(said).collect()
    };
    for symbol in ways {
        let found = f.ask(symbol).await;
        assert_eq!(calls(&found), foo, "{symbol}");
        let others = found["through"].as_array().unwrap().iter().find(|t| t["name"] == "FooApi.close").unwrap()["others"].as_u64().unwrap();
        assert!(others >= 5, "{symbol}: {others}");
    }
    for symbol in ["Prov.shut", "ProvVar.shut2"] {
        assert_eq!(calls(&f.ask(symbol).await), ["10 BarApi.shut"], "{symbol}");
    }
    // `satisfies` keeps the object's own type: its own call is this function's for certain.
    assert!(calls(&f.ask("checked.close").await).contains(&"9 itself".to_owned()));
    // A class's own method, beside those of the interface it implements and the class that overrides it.
    let class = calls(&f.ask("Impl.close").await);
    assert!(class.contains(&"12 itself".to_owned()) && class.contains(&"13 Sub.close".to_owned()) && class.contains(&"4 FooApi.close".to_owned()), "{class:?}");
    // Where the trail is lost, the answer says so instead of a bare "0 uses".
    for (symbol, says) in [("base.fire", "as `fire` of an object"), ("lost.nobody", "as `nobody` of an object")] {
        let found = f.ask(symbol).await;
        assert_eq!((&found["uses"]["total"], &rows(&found["handedOn"])[0]["as"]), (&json!(0), &json!(says)), "{symbol}");
    }
    f.pool.stop().await;
}

#[tokio::test]
async fn overloads_are_one_declaration_and_a_shorthand_is_a_reference() {
    let f = Fixture::new(&[
        ("src/a.ts", "export function over(a: string): void;\nexport function over(a: number): void;\nexport function over(a: unknown) {}\nexport class Box { get val() { return 1 } set val(x) {} }\nexport function sendIt() {}\nexport const api = { sendIt };\n"),
        ("src/b.ts", "import { over, api, Box } from './a';\nover(1);\napi.sendIt();\nnew Box().val;\n"),
    ]);
    let over = f.ask("over").await;
    assert_eq!((&over["declarations"]["total"], &rows(&over["declarations"])[0]["signatures"], &over["uses"]["calls"]), (&json!(1), &json!(2), &json!(1)));
    assert_eq!(rows(&over["uses"])[0]["to"], json!([1]));
    assert_eq!(rows(&f.ask("Box.val").await["declarations"])[0]["kind"], "getter and setter");
    let (declared, uses) = f.seen("sendIt").await;
    assert_eq!((declared, uses), (1, vec!["call@src/b.ts:3".into(), "ref@src/a.ts:6".into()]));
    f.pool.stop().await;
}

#[tokio::test]
async fn an_answer_follows_every_change_on_disk() {
    let f = Fixture::new(&[("src/a.ts", "export function go() {}\n"), ("src/b.ts", "import { go } from './a';\ngo();\n")]);
    assert_eq!(f.calls("go").await, ["src/b.ts:2"]);
    f.write("src/b.ts", "import { go } from './a';\n\n\ngo();\n");
    assert_eq!(f.calls("go").await, ["src/b.ts:4"], "an edited file");
    f.write("src/new/c.ts", "import { go } from '../a';\ngo();\n");
    assert_eq!(f.calls("go").await, ["src/b.ts:4", "src/new/c.ts:2"], "a new file");
    fs::remove_file(f.root().join("src/b.ts")).unwrap();
    assert_eq!(f.calls("go").await, ["src/new/c.ts:2"], "a deleted file");
    f.write("src/d.ts", "import { go } from '@lib/a';\ngo();\n");
    assert_eq!(f.calls("go").await.len(), 1, "an alias nothing defines yet");
    f.write("tsconfig.json", &TSCONFIG.replace("\"strict\":true", "\"strict\":true,\"paths\":{\"@lib/*\":[\"./src/*\"]}"));
    assert_eq!(f.calls("go").await, ["src/d.ts:2", "src/new/c.ts:2"], "a changed tsconfig");
    f.pool.stop().await;
}

#[tokio::test]
async fn packages_with_their_own_paths_and_files_no_tsconfig_lists_are_searched_and_what_is_not_is_said() {
    let package = r#"{"compilerOptions":{"module":"esnext","moduleResolution":"bundler","allowJs":true,"paths":{"~/*":["./src/*"]}},"include":["src"]}"#;
    let f = Fixture::new(&[
        ("src/a.ts", "export const root = 1;\n"),
        ("packages/one/tsconfig.json", package),
        ("packages/one/src/lib.ts", "export function ship() {}\n"),
        ("packages/one/src/use.ts", "import { ship } from '~/lib';\nship();\n"),
        ("packages/one/src/old.js", "import { ship } from './lib';\nship();\n"),
        ("packages/one/test/ship.ts", "import { ship } from '../src/lib';\nship();\n"),
        ("packages/two/tsconfig.json", package),
        ("packages/two/src/lib.ts", "export function other() {}\n"),
        ("packages/two/src/use.ts", "import { other } from '~/lib';\nimport { built } from '../../lib/dist/index';\nother();\nbuilt();\n"),
        ("packages/lib/dist/index.d.ts", "export declare function built(): void;\n"),
        ("scripts/loose.js", "x();\n"),
        (".storybook/main.ts", "export const sb = 1;\n"),
        ("vendored/.git/HEAD", "ref: x\n"),
        ("vendored/v.ts", "export function ship() {}\n"),
        ("dist/copy.ts", "export function ship() {}\n"),
    ]);
    let ship = f.ask("ship").await;
    let at = |s: &str| rows(&ship[s]).iter().filter(|r| r["kind"] == "call").map(place).collect::<Vec<_>>();
    assert_eq!(ship["declarations"]["total"], 1, "{}", ship["declarations"]);
    assert_eq!(at("uses"), ["packages/one/src/old.js:2", "packages/one/src/use.ts:2"]);
    assert_eq!(at("tests"), ["packages/one/test/ship.ts:2"]);
    assert_eq!(f.calls("other").await, ["packages/two/src/use.ts:3"], "`~/lib` is the package's own");
    let text = render("ship in /app", &ship);
    for line in [
        "Folders not searched (2): .storybook, vendored (another checkout).",
        "Not searched: 1 JavaScript file no tsconfig takes in.",
        "Imported as built files, so uses through them may be missing: packages/lib/dist.",
        "Searched too: 1 file no tsconfig lists.",
    ] {
        assert!(text.contains(line), "{line}\n---\n{text}");
    }
    f.write("src/quiet.ts", "export function quiet() {}\n");
    let quiet = render("quiet in /app", &f.ask("quiet").await);
    assert!(quiet.contains("0 uses") && quiet.contains(".storybook") && quiet.ends_with(NOTE), "{quiet}");
    f.pool.stop().await;
}

#[tokio::test]
async fn a_checkout_typescript_cannot_answer_for_says_why() {
    let f = Fixture::bare(&[("src/a.ts", "export const a = 1;\n")]);
    let missing = f.try_ask("a").await.unwrap_err();
    assert!(missing.contains("not installed") && missing.contains(&format!("{} (missing)", f.root().join("node_modules").display())), "{missing}");
    #[cfg(unix)]
    {
        // A worktree linked to a main checkout whose own packages were never installed.
        let store = f.tmp.path().join("main/node_modules");
        fs::create_dir_all(&store).unwrap();
        std::os::unix::fs::symlink(&store, f.root().join("node_modules")).unwrap();
        let linked = f.try_ask("a").await.unwrap_err();
        assert!(linked.contains(&format!("-> {}", fs::canonicalize(&store).unwrap().display())), "{linked}");
        fs::remove_file(f.root().join("node_modules")).unwrap();
    }
    f.write("node_modules/typescript/package.json", r#"{"version":"7.0.0","main":"index.js"}"#);
    f.write("node_modules/typescript/index.js", "exports.version = '7.0.0';\n");
    let seven = f.try_ask("a").await.unwrap_err();
    assert!(seven.contains("7.0.0") && seven.contains("no LanguageService"), "{seven}");
    f.pool.stop().await;

    let f = Fixture::new(&[]);
    fs::remove_file(f.root().join("tsconfig.json")).unwrap();
    assert!(f.try_ask("a").await.unwrap_err().contains("No tsconfig.json"));
    f.pool.stop().await;
}

#[test]
fn only_a_name_is_taken_for_a_symbol() {
    for good in ["pay", "Invoice.pay", " a.B.c ", "$x", "_y", "Box.#v", "Hóa"] {
        assert_eq!(symbol_arg(&json!(good)).unwrap(), good.trim());
    }
    for bad in [json!(null), json!(""), json!("pay()"), json!("a..b"), json!("a b"), json!("src/a.ts"), json!("1a"), json!("x".repeat(201))] {
        assert!(symbol_arg(&bad).is_err(), "{bad}");
    }
}

fn many(n: usize, file: &str) -> Value {
    let rows: Vec<Value> = (0..n).map(|i| json!({"file": format!("{file}/{}.ts", "d".repeat(100)), "line": i, "kind": "call", "in": "Class.method", "code": "c".repeat(160), "to": [1]})).collect();
    json!({"total": n * 5, "calls": n * 5, "inFiles": n, "rows": rows})
}

#[test]
fn a_long_answer_is_cut_from_its_least_important_end_and_keeps_its_note() {
    let found = json!({"declarations": many(50, "src"), "uses": many(200, "src"), "tests": many(100, "test"), "skipped": {"total": 1, "rows": [".storybook"]}, "js": 3});
    let text = render("pay in /app", &found);
    assert!(text.chars().count() <= MAX_ANSWER_CHARS, "{}", text.chars().count());
    assert!(text.contains(" of 1000)") && text.contains(".storybook") && text.ends_with(NOTE));
    let (uses, tests) = (text.find("Uses outside tests (showing").unwrap(), text.find("Test files (showing").unwrap());
    assert!(uses < tests);
    // Room the first sections do not need goes to the last one.
    let few = json!({"declarations": many(1, "src"), "uses": many(1, "src"), "tests": many(100, "test")});
    assert!(render("x", &few).matches("\ntest/").count() > tests_shown(&text));
}

fn tests_shown(text: &str) -> usize {
    text.matches("\ntest/").count()
}

#[test]
fn the_text_tells_declared_unused_and_unknown_apart() {
    let row = |more: Value| {
        let mut r = json!({"file": "src/a.ts", "line": 3, "code": "pay() {}"});
        r.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        r
    };
    let found = json!({
        "declarations": {"total": 2, "rows": [row(json!({"kind": "method", "of": "Invoice", "signatures": 3})), row(json!({"kind": "method", "of": "Bill"}))]},
        "uses": {"total": 1, "calls": 1, "inFiles": 1, "rows": [row(json!({"kind": "call", "in": "Desk.run", "to": [1, 2], "via": "Api.pay"}))]},
        "tests": {"total": 0, "inFiles": 0, "rows": []},
        "through": [{"name": "Api.pay", "others": 2}, {"name": "Own.pay", "others": 0}],
        "handedOn": {"total": 12, "rows": [row(json!({"as": "in an array"}))]},
    });
    let text = render("pay in /app", &found);
    assert!(text.starts_with("pay in /app\n2 declarations, 1 use in 1 file (1 call), 0 uses in 0 test files\n\nDeclarations\n#1  src/a.ts:3  method of Invoice, 3 signatures  pay() {}\n#2  "), "{text}");
    assert!(text.contains("\nsrc/a.ts:3  call of #1,#2  through Api.pay  in Desk.run  pay() {}\n"), "{text}");
    assert!(text.contains("so some may call another function given under that name (at least 2 seen).\nUses marked `through Own.pay` go through that declared member, so some may call another function given under that name.\n"), "{text}");
    assert!(text.contains("Handed on at src/a.ts:3 (in an array) and 11 more: callers past these places are not listed."), "{text}");

    let none = render("x", &json!({"declarations": {"total": 0}, "holders": []}));
    assert!(none.starts_with("x: no declaration") && none.contains("not the same as no uses") && none.ends_with(NOTE), "{none}");
    let inherited = render("x", &json!({"declarations": {"total": 0}, "holders": [row(json!({}))]}));
    assert!(inherited.lines().next().unwrap().contains("does not declare that member itself") && inherited.contains("src/a.ts:3"), "{inherited}");
    let crowd = render("x", &json!({"declarations": {"total": 80, "rows": [row(json!({"kind": "method"}))]}, "tooMany": true}));
    assert!(crowd.contains("80 declarations: too many") && crowd.contains("(showing 1 of 80)"), "{crowd}");
}

#[test]
fn a_chat_uses_it_unasked() {
    let claude = "mcp__ppm-tabs__find_references";
    assert!(crate::chat::allowed_tools::CLAUDE_TAB_TOOLS.contains(&claude));
    for name in [claude, "ppm_tabs:find_references"] {
        assert!(crate::smart_approval::read_only_tools::is_read_only_tool(name), "{name}");
    }
}

#[tokio::test]
async fn a_call_outside_every_project_runs_nothing() {
    let home = tempfile::tempdir().unwrap();
    let s = crate::test_server(home.path());
    let folder = typescript();
    let said = call(&s, &json!({}), &json!({"folder": folder, "symbol": "pay"})).await.unwrap();
    assert_eq!(said["isError"], true);
    assert!(said["content"][0]["text"].as_str().unwrap().starts_with("Refused"), "{said}");
    let said = call(&s, &json!({}), &json!({"folder": folder, "symbol": "pay()"})).await.unwrap();
    assert!(said["content"][0]["text"].as_str().unwrap().starts_with("`symbol`"), "{said}");
}
