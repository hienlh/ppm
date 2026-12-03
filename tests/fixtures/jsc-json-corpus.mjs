// Records what Bun's JSON.parse answers for a corpus of documents, for the Rust parser in
// ppm-server/src/cli/slice_d/jsc_json.rs to match (its unit test replays the result).
// Run: bun tests/fixtures/jsc-json-corpus.mjs [cases-per-message] > tests/fixtures/jsc-json-corpus.json
// Recorded with Bun 1.3.11. A larger run (e.g. 100000) is a deeper check of the same rules.
const perShape = Number(process.argv[2] ?? 6);
// A message naming half of an emoji holds a lone surrogate; written to a pipe it is U+FFFD.
const ask = (t) => { try { JSON.parse(t); return null; } catch (e) { return e.message.toWellFormed(); } };
const seeds = [
  '{"mcpServers":{"a":{"command":"x","args":["1","2"],"env":{"K":"v"}},"b":{"type":"http","url":"https://e.x","headers":{"H":"v"}}}}',
  '[1,2,{"a":[true,false,null]}]', '{"a":-1.5e+3,"b":"x\\n\\u00e9","c":{}}', '{}', '[]', '"str"', '123', 'null', '{"a":[1,2,3],"b":{"c":"d"}}',
];
const alphabet = ['{','}','[',']',',',':','"',"'",'\\','a','n','t','f','u','e','E','.','-','+','0','1','9',' ','\n','\t','\r','/','*','#','é','\u0000',' ',' ','x','N','_','$','(',')',';','<','>','=','😀','\ud800','﻿','\u007f','\u000b'];
let seed = 20261204;
const rnd = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff;
const pick = (xs) => xs[Math.floor(rnd() * xs.length)];
const shape = (m) => m.replace(/"[^"]*"/g, '"…"').replace(/'[^']*'/g, "'c'").replace(/(character|token) .*$/, "$1 …");
const buckets = new Map();
const out = [];
const add = (t) => {
  // A lone surrogate cannot travel in the JSON fixture; the Rust test covers it with a real emoji.
  if (!t.isWellFormed()) return;
  const m = ask(t);
  const key = m === null ? "OK" : shape(m);
  const n = buckets.get(key) ?? 0;
  if (n >= (m === null ? 40 : perShape)) return;
  buckets.set(key, n + 1);
  out.push([t, m]);
};
// Every ASCII character alone, and in the places the parser looks at a token.
for (let c = 0; c < 0x80; c++) {
  const ch = String.fromCharCode(c);
  for (const t of [ch, "[" + ch, "{" + ch, '{"a":' + ch, '{"a":1,' + ch, "[1," + ch, "1" + ch, "[1" + ch, '{"a"' + ch]) out.push([t, ask(t)]);
}
for (const t of ['"\\u"', '"\\u1"', '"\\u123"', '"\\u123g"', '"\\u12\\u1234"', '"\\', '"\\é"', '"\\\n"', "-", "-a", "-.5", "1.", "1.e5", "1e", "1e+", "01", "-01", "1e999", "0x10", "tRue", "nul", "falsey", "[1e]", '{"a":01}', "12345678901234567890123", " \n\t\r[ 1 , 2 ] \n"]) out.push([t, ask(t)]);
for (let i = 0; i < 120000; i++) {
  let s = pick(seeds);
  const n = 1 + Math.floor(rnd() * 3);
  for (let k = 0; k < n; k++) {
    const op = Math.floor(rnd() * 3), pos = Math.floor(rnd() * (s.length + 1));
    if (op === 0) s = s.slice(0, pos) + pick(alphabet) + s.slice(pos);
    else if (op === 1) s = s.slice(0, pos) + s.slice(pos + 1);
    else s = s.slice(0, pos);
  }
  add(s);
}
process.stdout.write(JSON.stringify(out) + "\n");
