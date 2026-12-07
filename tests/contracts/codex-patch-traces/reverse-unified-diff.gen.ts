import { createPatch } from "diff";
import { reverseUnifiedDiff } from "/home/thawngho/Projects/ppm/src/services/session-file-baselines/reverse-unified-diff.ts";
const codexDiff = (b: string, a: string) => { const p = createPatch("f", b, a, "", "", { context: 1 }); return p.slice(p.indexOf("@@")); };
function rng(seed: number) { return () => ((seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff); }
const cases: { after: string; diff: string; before: string | null }[] = [];
const add = (after: string, diff: string) => cases.push({ after, diff, before: reverseUnifiedDiff(after, diff) });
add("intro\n\n**Viewer:** toolbar Home, Back, Disconnect\nend\n", ["@@ -2,3 +2,3 @@"," ","-**Viewer:** toolbar Home, Back, Screenshot, Disconnect","+**Viewer:** toolbar Home, Back, Disconnect"," end",""].join("\n"));
const pairs: [string, string][] = [
  [["a","b","c","d","e","f","g","h","i","j"].join("\n")+"\n", ["A","a","b","c","D","e","f","g","h","i"].join("\n")+"\n"],
  ["one\ntwo","one\nTWO"],["one\ntwo\n","one\ntwo"],["one\ntwo","one\ntwo\n"],["","now there is text\n"],["all of it goes\n",""],
  ["a\r\nb\r\nc\r\n","a\r\nB\r\nc\r\n"],["héllo\nwörld\n","héllo\nwörld 🌍\n"],
];
for (const [b, a] of pairs) add(a, codexDiff(b, a));
const rand = rng(7);
for (let n = 0; n < 300; n++) {
  const lines = Array.from({ length: 1 + Math.floor(rand() * 30) }, (_, i) => (rand() < 0.15 ? "" : "line " + i));
  const before = lines.join("\n") + (rand() < 0.8 ? "\n" : "");
  const edited = [...lines];
  for (let k = Math.floor(rand() * 5); k >= 0; k--) {
    const at = Math.floor(rand() * (edited.length + 1)); const roll = rand();
    if (roll < 0.33) edited.splice(at, 0, "inserted " + n + "." + k); else if (roll < 0.66) edited.splice(at, 1); else edited.splice(at, 1, "replaced " + n + "." + k);
  }
  const after = edited.join("\n") + (rand() < 0.8 ? "\n" : "");
  if (after === before) continue;
  add(after, codexDiff(before, after));
}
const d = codexDiff("a\nb\nc\n", "a\nB\nc\n");
add("a\nB, edited again\nc\n", d); add("", d);
add("a\n", ""); add("a\n", "just the new file content\n"); add("a\n", "@@ -1 +1 @@\n-a\n+b\n\n\nMoved to: /x\n");
add("x\n", "@@ -5,2 +5,2 @@\n-a\n+x\n"); add("b\n", "@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b\n");
add("b", "@@ -1 +1 @@\n-a\n+b\n\\ No newline at end of file\n"); add("keep\n", "@@ -0,0 +1 @@\n+keep\n"); add("", "@@ -1 +0,0 @@\n-gone\n");
add("a\n", "@@ -1 +1 @@\n*weird\n");
console.log(JSON.stringify(cases));
