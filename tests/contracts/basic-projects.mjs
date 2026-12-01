// Paired fixture: project edits, colour, avatar, order, suggestions, last clone folder.
import { mkdirSync, writeFileSync, existsSync, symlinkSync, readdirSync } from "node:fs";
import { compare, compareSides, call, check, finish, globalEvents, HOMES } from "/contracts/basic-lib.mjs";

const root = "/scratch/basic-projects";
const mk = (p) => { mkdirSync(p, { recursive: true }); return p; };
for (const n of ["alpha", "beta", "gamma", "delta", "moved", "moved2"]) mk(`${root}/${n}`);
const events = await globalEvents();
const statusOnly = ({ status, type }) => ({ status, type });
const status = ({ status }) => status;

for (const n of ["alpha", "beta", "gamma"]) await compare("add " + n, "/api/projects", "POST", { path: `${root}/${n}`, name: n });
await compare("workspace saved", "/api/project/beta/workspace", "PUT", { layout: { panels: { x: 1 } } }, { normalize: status });

// ---- colour
await compare("color set", "/api/projects/alpha/color", "PATCH", { color: "#ff0000" });
await compare("list shows colour", "/api/projects");
await compare("color cleared with null", "/api/projects/alpha/color", "PATCH", { color: null });
await compare("color set again", "/api/projects/alpha/color", "PATCH", { color: "#00ff00" });
await compare("color cleared with empty string", "/api/projects/alpha/color", "PATCH", { color: "" });
await compare("color of unknown project", "/api/projects/nope/color", "PATCH", { color: "#fff" });
await compare("color invalid json", "/api/projects/alpha/color", "PATCH", { raw: "{not json", type: "application/json" }, { normalize: statusOnly });
await compare("color without content type", "/api/projects/alpha/color", "PATCH", { raw: JSON.stringify({ color: "#123456" }) });
await compare("colour survives", "/api/projects");
check("projects:changed after a write", await events.seen("projects:changed"));

// ---- reorder
await compare("reorder", "/api/projects/reorder", "PATCH", { order: ["gamma", "alpha"] });
await compare("list after reorder", "/api/projects");
await compare("reorder with unknown and duplicate names", "/api/projects/reorder", "PATCH", { order: ["beta", "zzz", "gamma", "beta"] });
await compare("list after second reorder", "/api/projects");
await compare("reorder empty", "/api/projects/reorder", "PATCH", { order: [] });
await compare("list after empty reorder keeps order", "/api/projects");
await compare("reorder not an array", "/api/projects/reorder", "PATCH", { order: "alpha" });
await compare("reorder missing field", "/api/projects/reorder", "PATCH", {});
await compare("reorder invalid json", "/api/projects/reorder", "PATCH", { raw: "[", type: "application/json" }, { normalize: statusOnly });
await compare("reorder needs login", "/api/projects/reorder", "PATCH", { order: [] }, { login: false });

// ---- rename / move
await compare("rename", "/api/projects/beta", "PATCH", { name: "beta2" });
await compare("workspace follows the rename", "/api/project/beta2/workspace");
await compare("old name gone", "/api/project/beta/workspace");
await compare("rename to existing", "/api/projects/beta2", "PATCH", { name: "alpha" });
await compare("rename to reserved assistant name", "/api/projects/beta2", "PATCH", { name: "__assistant__" });
await compare("rename to reorder", "/api/projects/beta2", "PATCH", { name: "reorder" });
await compare("rename with surrounding blanks", "/api/projects/beta2", "PATCH", { name: "  beta3  " });
await compare("blank name keeps the name", "/api/projects/beta3", "PATCH", { name: "   " });
await compare("move to a missing folder", "/api/projects/beta3", "PATCH", { path: `${root}/absent` });
await compare("move onto a registered folder", "/api/projects/beta3", "PATCH", { path: `${root}/alpha` });
await compare("tags before the move", "/api/project/beta3/tags", "GET", undefined, { normalize: ({ status, body }) => ({ status, names: body?.data?.tags?.map((t) => t.name) }) });
await compare("settings before the move", "/api/projects/beta3/settings", "PATCH", { files: { filesExclude: ["x"] } });
await compare("move", "/api/projects/beta3", "PATCH", { path: `${root}/moved` });
// Documented deviation (docs/deviations.md): the reference keys tags by folder, so a move orphans them;
// ppm-rs keys them by project name and they stay with the project.
const [tsTags, rsTags] = await Promise.all(["ts", "rs"].map((s) => call(s, "/api/project/beta3/tags")));
check("deviation: a move leaves the reference's tags behind", tsTags.body.data.tags.length === 0, tsTags.body);
check("deviation: ppm-rs keeps its tags through a move", rsTags.body.data.tags.length === 4, rsTags.body);
await compare("settings stay with the project through a move", "/api/projects/beta3/settings");
await compare("move with a dotted path", "/api/projects/beta3", "PATCH", { path: `${root}/moved2/../moved2/` });
await compare("move and rename together", "/api/projects/beta3", "PATCH", { name: "beta4", path: `${root}/moved` });
await compare("rename refused leaves the path alone", "/api/projects/beta4", "PATCH", { name: "alpha", path: `${root}/moved2` });
await compare("list after edits", "/api/projects");
await compare("empty body changes nothing", "/api/projects/beta4", "PATCH", {});
await compare("edit unknown project", "/api/projects/nope", "PATCH", { name: "x" });
await compare("edit invalid json", "/api/projects/beta4", "PATCH", { raw: "nope", type: "application/json" }, { normalize: statusOnly });
await compare("colour before a rename", "/api/projects/alpha/color", "PATCH", { color: "#abcdef" });
await compare("rename a coloured project", "/api/projects/alpha", "PATCH", { name: "alpha2" });
await compare("reorder still routes before :name", "/api/projects/reorder", "PATCH", { order: ["alpha2"] });

// ---- avatar
const png = Buffer.from("89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000d49444154789c6360f8cfc00000030101009c0cd1d90000000049454e44ae426082", "hex");
const form = (bytes, name = "file", filename = "a.webp") => { const f = new FormData(); f.append(name, new Blob([bytes], { type: "image/webp" }), filename); return f; };
await compare("image before upload", "/api/projects/alpha2/image");
await compare("image upload", "/api/projects/alpha2/image", "POST", form(png));
const keep = { binary: true, headers: ["content-type", "cache-control"] };
await compare("image served", "/api/projects/alpha2/image", "GET", undefined, keep);
await compare("list carries the image", "/api/projects");
await compare("same image on a second project", "/api/projects/gamma/image", "POST", form(png));
await compare("image replaced by other bytes", "/api/projects/alpha2/image", "POST", form(Buffer.concat([png, Buffer.from("x")])));
await compare("image of the other project still served", "/api/projects/gamma/image", "GET", undefined, keep);
const files = (side) => (existsSync(`${HOMES[side]}/avatars`) ? readdirSync(`${HOMES[side]}/avatars`).length : 0);
check("avatar files: same count on both", files("ts") === files("rs") && files("ts") === 2, [files("ts"), files("rs")]);
await compare("image delete", "/api/projects/alpha2/image", "DELETE");
await compare("image after delete", "/api/projects/alpha2/image");
check("unreferenced avatar removed, shared one kept", files("ts") === files("rs") && files("ts") === 1, [files("ts"), files("rs")]);
await compare("image delete when none", "/api/projects/alpha2/image", "DELETE");
await compare("image upload missing file", "/api/projects/alpha2/image", "POST", form(png, "other"));
await compare("image upload plain text part", "/api/projects/alpha2/image", "POST", (() => { const f = new FormData(); f.append("file", "text"); return f; })());
await compare("image upload too large", "/api/projects/alpha2/image", "POST", form(Buffer.alloc(2_000_001, 1)));
await compare("image upload at the limit", "/api/projects/alpha2/image", "POST", form(Buffer.alloc(2_000_000, 2)));
await compare("image upload not multipart", "/api/projects/alpha2/image", "POST", { image: 1 }, { normalize: status });
await compare("image upload unknown project", "/api/projects/nope/image", "POST", form(png));
await compare("image get unknown project", "/api/projects/nope/image");
await compare("image delete unknown project", "/api/projects/nope/image", "DELETE");

// ---- suggestions
const sg = `${root}/suggest`;
for (const d of ["a/proj1", "a/b/proj2", "node_modules/pkg", "c/d/e/f/deep", "c/d/e/proj5", ".hidden/proj3", "vendor/proj4", "Mixed/CaseRepo"]) { mk(`${sg}/${d}`); mk(`${sg}/${d}/.git`); }
mk(`${sg}/a/b/proj2/inner`); mk(`${sg}/a/b/proj2/inner/.git`);
mk(`${sg}/plain`); writeFileSync(`${sg}/file.txt`, "x"); symlinkSync(`${sg}/a`, `${sg}/link`);
const sorted = ({ status, type, body }) => ({ status, type, body: Array.isArray(body?.data) ? { ...body, data: [...body.data].sort((x, y) => x.path.localeCompare(y.path)) } : body });
const q = (p, extra = "") => "/api/projects/suggest-dirs?path=" + encodeURIComponent(p) + extra;
await compare("suggest under a root", q(sg), "GET", undefined, { normalize: sorted });
await compare("suggest filtered by name", q(sg, "&q=PROJ1"), "GET", undefined, { normalize: sorted });
await compare("suggest filtered by path", q(sg, "&q=a%2Fb"), "GET", undefined, { normalize: sorted });
await compare("suggest with no match", q(sg, "&q=zzzz"));
await compare("suggest on a repo root", q(sg + "/a/proj1"));
await compare("suggest on a missing folder", q(sg + "/missing"));
await compare("suggest on a file", q(sg + "/file.txt"));
await compare("suggest cached: first call", q(sg), "GET", undefined, { normalize: sorted });
mk(`${sg}/late/proj9/.git`);
await compare("suggest still cached after a new repo", q(sg), "GET", undefined, { normalize: sorted });
await compare("suggest a fresh root sees the new repo", q(sg + "/late"), "GET", undefined, { normalize: sorted });
await compare("suggest in the home folder by default", "/api/projects/suggest-dirs", "GET", undefined, { normalize: sorted });
await compare("suggest needs login", "/api/projects/suggest-dirs", "GET", undefined, { login: false });

// ---- last clone folder
await compare("last clone folder starts empty", "/api/projects/last-clone-dir");
const origin = `${root}/origin`;
mk(origin);
const sh = (cmd, cwd) => Bun.spawnSync(["sh", "-ec", cmd], { cwd, env: { ...process.env, GIT_CONFIG_GLOBAL: "/dev/null", GIT_CONFIG_SYSTEM: "/dev/null", GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@t", GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@t" } });
sh("git init -q -b main . && echo hi > f && git add f && git commit -q -m one", origin);
const cloneNormal = ({ status, body }) => ({ status, ok: body?.ok, hasProject: !!body?.data?.project, name: body?.data?.project?.name });
await compareSides("clone", "/api/projects/git/clone", "POST", { ts: { url: origin, targetDir: `${root}/clones-ts`, name: "o1" }, rs: { url: origin, targetDir: `${root}/clones-rs`, name: "o1" } }, { normalize: cloneNormal });
const after = await Promise.all(["ts", "rs"].map((s) => call(s, "/api/projects/last-clone-dir")));
check("last clone folder is the raw target", after[0].body.data.dir === `${root}/clones-ts` && after[1].body.data.dir === `${root}/clones-rs`, after.map((r) => r.body));
await compareSides("clone with ~ keeps the raw text", "/api/projects/git/clone", "POST", { ts: { url: origin, targetDir: "~/c-ts" }, rs: { url: origin, targetDir: "~/c-rs" } }, { normalize: cloneNormal });
const tilde = await Promise.all(["ts", "rs"].map((s) => call(s, "/api/projects/last-clone-dir")));
check("last clone folder keeps the tilde", tilde[0].body.data.dir === "~/c-ts" && tilde[1].body.data.dir === "~/c-rs", tilde.map((r) => r.body));

// ---- delete
await compare("delete by name", "/api/projects/gamma", "DELETE");
await compare("workspace of a deleted project", "/api/project/gamma/workspace");
check("delete dropped the avatar it alone used", files("ts") === files("rs"), [files("ts"), files("rs")]);
await compare("delete by path", "/api/projects/" + encodeURIComponent(`${root}/moved`), "DELETE");
await compare("delete unknown", "/api/projects/nope", "DELETE");
await compare("delete twice", "/api/projects/gamma", "DELETE");
await compare("delete needs login", "/api/projects/alpha2", "DELETE", undefined, { login: false });
const clones = ({ status, body }) => ({ status, body: JSON.parse(JSON.stringify(body).replace(/clones-(ts|rs)/g, "clones-X").replace(/c-(ts|rs)/g, "c-X")) });
await compare("final list", "/api/projects", "GET", undefined, { normalize: clones });
events.close();
finish("basic-projects");
