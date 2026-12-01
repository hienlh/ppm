// Paired fixture: event loop, resources, hardware, host, app icons and the Services page, on both servers.
// systemctl, journalctl, findmnt and xdg-user-dir are stand-ins (fake-host-tools.sh, first on PATH for both servers).
import { mkdirSync, writeFileSync, readFileSync } from "node:fs";
import { call, check, finish, tokens, PORTS } from "/contracts/basic-lib.mjs";

const canon = (v) => (Array.isArray(v) ? v.map(canon) : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canon(v[k])])) : v);
const same = (label, a, b) => check(label, JSON.stringify(canon(a)) === JSON.stringify(canon(b)), { ts: canon(a), rs: canon(b) });
const both = async (path, method = "GET", body, opts) => ({ ts: await call("ts", path, method, body, opts), rs: await call("rs", path, method, body, opts) });
const compare = async (label, path, method = "GET", body, opts, view = (r) => ({ s: r.status, t: r.type, b: r.body })) => {
  const r = await both(path, method, body, opts);
  same(label + " -> " + r.ts.status, view(r.ts), view(r.rs));
  return r;
};

const home = "/scratch/home";
const put = (path, text) => { mkdirSync(path.slice(0, path.lastIndexOf("/")), { recursive: true }); writeFileSync(path, text); };

// ---- the machine's folders, before anything reads them
for (const d of ["Desktop", "Documents", "Downloads", "Videos"]) mkdirSync(`${home}/${d}`, { recursive: true });
for (const d of ["one", "two words", "kde dir", "gone-not"]) mkdirSync(`/scratch/pins/${d}`, { recursive: true });
put(`${home}/.config/user-dirs.dirs`, [
  "# comment", `XDG_DESKTOP_DIR="$HOME/Elsewhere"`, `XDG_VIDEOS_DIR="$HOME/Videos"`, `XDG_PICTURES_DIR="$HOME/Pictures"`, "XDG_BROKEN_DIR=nope", `XDG_MUSIC_DIR="$HOME/Music"`,
].join("\n"));
put(`${home}/.config/gtk-3.0/bookmarks`, [
  "file:///scratch/pins/one", "file:///scratch/pins/two%20words Two%20Words", `file://${home}/Desktop Desk`, "smb://host/share Share", "file:///scratch/pins/missing Missing", "", "not a bookmark",
].join("\n"));
put(`${home}/.local/share/user-places.xbel`, `<?xml version="1.0"?><xbel>
<bookmark href="file:///scratch/pins/kde%20dir"><title>KDE%20Dir</title></bookmark>
<bookmark href="file:///scratch/pins/one"><title>Duplicate</title></bookmark>
<bookmark href="trash:/"><title>Trash</title></bookmark>
</xbel>`);

// ---- desktop entries and icons
const entry = (lines) => ["[Desktop Entry]", ...lines].join("\n");
const apps = `${home}/.local/share/applications`;
put(`${apps}/appone.desktop`, entry(["Type=Application", "Name=App One", "Icon=appone-icon"]));
put(`${apps}/abs.desktop`, entry(["Type=Application", "Name=Abs", `Icon=${home}/abs-icon.png`]));
put(`${apps}/absmissing.desktop`, entry(["Type=Application", "Name=Missing", `Icon=${home}/nothere.png`]));
put(`${apps}/abstext.desktop`, entry(["Type=Application", "Name=Text", `Icon=${home}/file.txt`]));
put(`${apps}/absupper.desktop`, entry(["Type=Application", "Name=Upper", `Icon=${home}/UPPER.PNG`]));
put(`${apps}/hidden.desktop`, entry(["Type=Application", "Name=Hidden", "Hidden=true", "Icon=appone-icon"]));
put(`${apps}/link.desktop`, entry(["Type=Link", "Name=Link", "Icon=appone-icon"]));
put(`${apps}/noname.desktop`, entry(["Type=Application", "Icon=appone-icon"]));
put(`${apps}/blankname.desktop`, entry(["Type=Application", "Name=   ", "Icon=appone-icon"]));
put(`${apps}/filename.desktop`, entry(["Type=Application", "Name=File name", "Icon=file-icon.png"]));
put(`${apps}/translated.desktop`, entry(["Name[de]=Deutsch", "Icon[de]=other", "Type=Application", "Name=Plain", "Icon=appone-icon", "Icon=ignored-later"]));
put(`${apps}/noicon.desktop`, entry(["Type=Application", "Name=No icon"]));
put(`${apps}/withaction.desktop`, entry(["Type=Application", "Name=With action", "Icon=appone-icon"]) + "\n\n[Desktop Action x]\nName=X\nIcon=action-icon\n");
put(`${apps}/pix.desktop`, entry(["Type=Application", "Name=Pix", "Icon=pix-icon"]));
put(`${apps}/dup.desktop`, entry(["Type=Application", "Name=Dup", "Icon=dup"]));
put(`${apps}/tie.desktop`, entry(["Type=Application", "Name=Tie", "Icon=tie"]));
put(`${apps}/spaced.desktop`, entry(["  Type = Application  ", "  Name = Spaced  ", "  Icon = appone-icon  "]));
put(`${apps}/nogroup.desktop`, "Type=Application\nName=Nogroup\nIcon=appone-icon\n");
put(`${home}/.local/share/icons/hicolor/48x48/apps/appone-icon.png`, "PNG-48");
put(`${home}/.local/share/icons/hicolor/scalable/apps/appone-icon.svg`, "<svg>one</svg>");
put(`${home}/.local/share/icons/hicolor/48x48/apps/file-icon.png`, "PNG-file");
put(`${home}/.local/share/icons/hicolor/48x48/apps/action-icon.png`, "PNG-action");
put(`${home}/.icons/pix-icon.xpm`, "/* XPM */");
put(`${home}/.icons/dup.png`, "DUP-from-dot-icons");
put(`${home}/.local/share/icons/hicolor/scalable/apps/dup.svg`, "<svg>dup</svg>");
put(`${home}/.local/share/icons/hicolor/16x16/apps/tie.png`, "TIE-16");
put(`${home}/.local/share/icons/hicolor/32x32/apps/tie.png`, "TIE-32");
put(`${home}/.local/share/icons/hicolor/24x24/apps/tie.png`, "TIE-24");
put(`${home}/abs-icon.png`, "PNG-abs");
put(`${home}/file.txt`, "text");
put(`${home}/UPPER.PNG`, "PNG-upper");

// ---- event loop
{
  const r = await both("/api/system/event-loop");
  const shape = (x) => ({ s: x.status, keys: Object.keys(x.body.data ?? {}).sort(), running: x.body.data?.running, by: Object.keys(x.body.data?.byCause ?? {}).sort(), types: Object.values(x.body.data ?? {}).map((v) => typeof v).sort(), ok: x.body.ok });
  same("event loop report shape", shape(r.ts), shape(r.rs));
  await compare("event loop without the login", "/api/system/event-loop", "GET", undefined, { login: false });
}

// ---- resources: nothing measured until somebody subscribes
await compare("resources with nobody subscribed", "/api/system/resources");
await compare("resources full tier with nobody subscribed", "/api/system/resources?processes=1");
{
  const open = async (side) => {
    const ctl = new AbortController();
    const res = await fetch(`http://127.0.0.1:${PORTS[side]}/api/system/resources/stream`, { headers: { Authorization: "Bearer " + tokens[side] }, signal: ctl.signal });
    const reader = res.body.getReader();
    let text = "";
    while (!/event: session/.test(text)) text += new TextDecoder().decode((await reader.read()).value);
    return { ctl, sid: /"sid":"([^"]+)"/.exec(text)[1] };
  };
  const subs = { ts: await open("ts"), rs: await open("rs") };
  await Bun.sleep(7000);
  const r = await both("/api/system/resources");
  const view = (x) => ({ s: x.status, platform: x.body.data?.platform, tier: x.body.data?.tier, hasTs: typeof x.body.data?.ts, system: Object.keys(x.body.data?.system ?? {}).sort() });
  same("resources while subscribed", view(r.ts), view(r.rs));
  for (const side of ["ts", "rs"]) { subs[side].ctl.abort(); await call(side, "/api/system/resources/stream/" + subs[side].sid, "DELETE"); }
}

// ---- hardware
{
  const r = await both("/api/system/hardware");
  const view = (x) => ({ s: x.status, b: { ...x.body, data: { ...x.body.data, ts: typeof x.body.data?.ts } } });
  same("hardware", view(r.ts), view(r.rs));
  await compare("hardware without the login", "/api/system/hardware", "GET", undefined, { login: false });
}

// ---- host
const hostView = (x) => ({ s: x.status, b: { ...x.body, data: x.body.data && { ...x.body.data, warnings: [...(x.body.data.warnings ?? [])].sort() } } });
const host = async (label, path) => { const r = await both(path); same(label, hostView(r.ts), hostView(r.rs)); return r; };
const first = await host("host", "/api/system/host");
check("host lists the stand-in drives", (first.ts.body.data?.drives ?? []).length === 5, first.ts.body.data?.drives);
await host("host again (cached)", "/api/system/host");
await host("host refreshed straight away (floor)", "/api/system/host?refresh=true");
put(`${home}/.config/gtk-3.0/bookmarks`, "file:///scratch/pins/two%20words Renamed\n");
await host("host after the bookmarks changed (still cached)", "/api/system/host");
await Bun.sleep(5300);
await host("host refreshed after the floor", "/api/system/host?refresh=true");
await host("host refresh with another value", "/api/system/host?refresh=yes");
await compare("host without the login", "/api/system/host", "GET", undefined, { login: false });

// ---- app icons
const iconView = (x) => ({ s: x.status, t: x.type, cc: x.headers["cache-control"], b: x.body });
const icon = async (label, id, opts) => { const r = await both("/api/system/app-icon/" + id, "GET", undefined, opts); same(label + " -> " + r.ts.status, iconView(r.ts), iconView(r.rs)); return r; };
await icon("an app with a theme icon (svg beats png)", "appone");
await icon("an app with an absolute icon", "abs");
await icon("an absolute icon that is missing", "absmissing");
await icon("an absolute icon that is not an image", "abstext");
await icon("an absolute icon with a capital extension", "absupper");
await icon("a hidden entry", "hidden");
await icon("a link entry", "link");
await icon("an entry with no name", "noname");
await icon("an entry with a blank name", "blankname");
await icon("an icon named by its file", "filename");
await icon("a translated entry", "translated");
await icon("an entry with no icon", "noicon");
await icon("an entry whose action has an icon", "withaction");
await icon("a pixmap icon", "pix");
await icon("a name found in two roots", "dup");
await icon("a name found at three sizes", "tie");
await icon("an entry with spaces around its keys", "spaced");
await icon("an entry with no group", "nogroup");
await icon("an app nobody knows", "nothing-here");
await icon("an id with a slash", "x%2Fy");
await icon("an id with two dots", "a..b");
{
  const r = { ts: await call("ts", "/api/system/app-icon/appone?token=" + tokens.ts, "GET", undefined, { login: false }), rs: await call("rs", "/api/system/app-icon/appone?token=" + tokens.rs, "GET", undefined, { login: false }) };
  same("an icon with the token in the query -> " + r.ts.status, iconView(r.ts), iconView(r.rs));
  const w = { ts: await call("ts", "/api/system/app-icon/appone?token=wrong", "GET", undefined, { login: false }), rs: await call("rs", "/api/system/app-icon/appone?token=wrong", "GET", undefined, { login: false }) };
  same("an icon with a wrong token -> " + w.ts.status, { s: w.ts.status, b: w.ts.body }, { s: w.rs.status, b: w.rs.body });
  const n = await both("/api/system/app-icon/appone", "GET", undefined, { login: false });
  same("an icon with no login -> " + n.ts.status, { s: n.ts.status, b: n.ts.body }, { s: n.rs.status, b: n.rs.body });
}

// ---- services
const cgroup = readFileSync("/proc/self/cgroup", "utf8");
const selfUnit = [...cgroup.matchAll(/\/([^/\n]+\.(?:scope|service))(?=\n|\/|$)/g)].map((m) => m[1]).pop();
// The scratch run sits in the root cgroup ("0::/"), so PPM has no unit of its own here and that refusal is not exercised.
console.log("self unit in this sandbox:", selfUnit ?? "none (cgroup " + JSON.stringify(cgroup) + ")");
await compare("the services list", "/api/system/services");
await compare("the services list without the login", "/api/system/services", "GET", undefined, { login: false });
const d = (scope, unit) => compare(`details of ${scope}/${unit.slice(0, 40)}`, `/api/system/services/${scope}/${unit}`);
for (const unit of ["ok.service", "failing.service", "nodesc.service", "quiet.service", "nope.service", "noid.service", "error.service", "dbus.service", "-.mount", "other.socket", encodeURIComponent(selfUnit ?? "none.scope")]) await d("system", unit);
await d("user", "user-ok.service");
await d("user", "ok.service");
for (const [scope, unit] of [["root", "ok.service"],["System", "ok.service"], ["system", "x"], ["system", "A.Service"], ["system", "a%20b.service"], ["system", "a.service.b1"], ["system", "a".repeat(250) + ".service"], ["system", "a".repeat(260) + ".service"]]) await d(scope, unit);

const act = async (label, scope, unit, action, { type = "application/json", header = { "X-PPM-Request": "1" }, login = true } = {}) => {
  const r = {};
  for (const side of ["ts", "rs"]) r[side] = await call(side, `/api/system/services/${scope}/${unit}/${action}`, "POST", type === null ? undefined : { raw: "{}", type }, { login, headers: header });
  const v = (x) => ({ s: x.status, b: x.body });
  same(`action ${label} -> ${r.ts.status}`, v(r.ts), v(r.rs));
};
await act("without a content type", "system", "ok.service", "start", { type: null });
await act("with a text content type", "system", "ok.service", "start", { type: "text/plain" });
await act("with a capital content type", "system", "ok.service", "start", { type: "APPLICATION/JSON; charset=utf-8" });
await act("without the header", "system", "ok.service", "start", { header: {} });
await act("with the header set to 2", "system", "ok.service", "start", { header: { "X-PPM-Request": "2" } });
await act("without the login", "system", "ok.service", "start", { login: false });
await act("with a scope that is wrong", "x", "ok.service", "start");
await act("with a unit that is wrong", "system", "x", "start");
await act("with an action that is wrong", "system", "ok.service", "reload");
await act("with a capital action", "system", "ok.service", "Start");
await act("with a wrong scope and a wrong unit", "x", "y", "reload");
await act("with a wrong unit and a wrong action", "system", "y", "reload");
for (const action of ["start", "stop", "restart", "enable", "disable"]) await act(action + " on a unit that works", "system", "ok.service", action);
for (const action of ["start", "stop", "restart", "enable", "disable"]) await act(action + " on a critical unit", "system", "dbus.service", action);
await act("stop on the root mount", "system", "-.mount", "stop");
await act("stop on PPM's own unit", "system", encodeURIComponent(selfUnit ?? "none.scope"), "stop");
await act("start on PPM's own unit", "system", encodeURIComponent(selfUnit ?? "none.scope"), "start");
await act("a refusal from systemd in the system scope", "system", "auth.service", "start");
await act("a refusal from systemd in the user scope", "user", "auth.service", "start");
await act("a unit systemd does not know", "system", "bad.service", "stop");
await act("an exit with no text", "system", "silent.service", "restart");
await act("an exit with text on stdout", "system", "outonly.service", "enable");
finish("basic-system-info");
