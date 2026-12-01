// Saved connections: create, list, edit, secrets, duplicate, folders, export/import, test, login, disconnect, drivers.
export default async function (ctx) {
  const { engine, step } = ctx;
  const other = engine === "postgres" ? "mysql" : "postgres";
  const base = "/api/db/connections";
  const cfg = (extra = {}, url = "%URL%") => ({ connectionString: url, ...extra });
  const create = (label, name, connectionConfig, more = {}, expect) =>
    step(label, "POST", base, { type: engine, name, connectionConfig, ...more }, { expect });

  await step("list is empty", "GET", base, undefined, { expect: 200 });
  await ctx.connect("main", { name: "  Main  ", color: "#3b82f6", groupName: "Fixtures" });
  await ctx.connect("plain", { name: "Plain", readonly: true });
  await step("list", "GET", base, undefined, { expect: 200 });
  await step("get", "GET", base + "/{main}", undefined, { expect: 200 });
  await step("get by unknown id", "GET", base + "/99999", undefined, { expect: 404 });
  await step("config has no password", "GET", base + "/{main}/config", undefined, { expect: 200 });
  await create("duplicate name", "Main", cfg(), {}, 409);
  await create("empty name", "   ", cfg(), {}, 400);
  await step("unknown type", "POST", base, { type: "oracle", name: "X", connectionConfig: cfg() }, { expect: 400 });
  await create("bad colour", "X", cfg(), { color: "blue" }, 400);
  await step("missing config", "POST", base, { type: engine, name: "X" }, { expect: 400 });
  await create("other engine url", "X", cfg({}, other + "://u:p@h:1/d"), {}, 400);
  await create("sqlite file path as url", "X", cfg({}, "/tmp/x.db"), {}, 400);
  await create("no server", "X", cfg({}, ""), {}, 400);
  await create("bad password mode", "X", cfg({ passwordMode: "never" }), {}, 400);
  await create("bad isolation level", "X", cfg({ isolationLevel: "CHAOS" }), {}, 400);
  await create("bad query timeout", "X", cfg({ queryTimeoutSec: -1 }), {}, 400);
  await create("with settings", "Settings", cfg({
    isolationLevel: "read committed", queryTimeoutSec: 30, allowedDatabases: ["%DB%", " ", "%DB%"], singleDatabase: false,
  }), { aiAccess: false }, 201);
  await step("list shows settings", "GET", base, undefined, { expect: 200 });

  await step("rename", "PUT", base + "/{main}", { name: "Main renamed", color: null, groupName: null }, { expect: 200 });
  await step("rename conflict", "PUT", base + "/{main}", { name: "Plain" }, { expect: 409 });
  await step("rename empty", "PUT", base + "/{main}", { name: " " }, { expect: 400 });
  await step("edit bad colour", "PUT", base + "/{main}", { color: "nope" }, { expect: 400 });
  await step("toggle readonly and ai access", "PUT", base + "/{main}", { readonly: true, aiAccess: false }, { expect: 200 });
  await step("edit keeps password", "PUT", base + "/{main}", { connectionConfig: cfg({ keepPassword: true }, "%URLNOPW%") }, { expect: 200 });
  await step("password still works after keep", "POST", base + "/{main}/test", undefined, { expect: 200 });
  await step("edit to another server drops secrets", "PUT", base + "/{plain}", {
    connectionConfig: cfg({ keepPassword: true }, engine + "://other:@127.0.0.1:1/zz"),
  }, { expect: 200 });
  await step("edit unknown", "PUT", base + "/99999", { name: "Z" }, { expect: 404 });
  await step("duplicate", "POST", base + "/{main}/duplicate", undefined, { expect: 201 });
  await step("duplicate again", "POST", base + "/{main}/duplicate", undefined, { expect: 201 });
  await step("duplicate unknown", "POST", base + "/99999/duplicate", undefined, { expect: 404 });
  await step("folder rename", "POST", base + "/folder", { from: "Fixtures", to: "Moved" }, { expect: 200 });
  await step("folder missing from", "POST", base + "/folder", { to: "x" }, { expect: 400 });
  await step("folder blank to", "POST", base + "/folder", { from: "Moved", to: "  " }, { expect: 400 });
  await step("folder too long", "POST", base + "/folder", { from: "Moved", to: "x".repeat(101) }, { expect: 400 });
  await step("folder delete", "POST", base + "/folder", { from: "Moved", to: null }, { expect: 200 });
  await step("list after edits", "GET", base, undefined, { expect: 200 });

  await step("export wrong password", "POST", base + "/export", { ppmPassword: "wrong" });
  await step("export without password", "POST", base + "/export", {});
  const exported = await step("export", "POST", base + "/export", { ppmPassword: "%TOKEN%" }, { expect: 200 });
  const payload = exported.ts.body?.data?.connections ?? [];
  await step("import", "POST", base + "/import", {
    connections: [
      ...payload.slice(0, 2),
      { type: "nosuch", name: "Bad type", connection_config: "{}" },
      { type: engine, name: "Bad json", connection_config: "{" },
      { type: engine, name: "No config" },
      { type: engine, name: "Imported readonly off", connection_config: JSON.stringify({ type: engine, connectionString: "%URL%" }), readonly: 0, ai_access: 0 },
    ],
  }, { expect: 201 });
  await step("import not a list", "POST", base + "/import", { connections: "no" }, { expect: 400 });
  await step("list after import", "GET", base, undefined, { expect: 200 });

  const unsaved = (label, body, expect) => step(label, "POST", "/api/db/test", body, { expect });
  await unsaved("test unsaved good config", { type: engine, connectionConfig: cfg() }, 200);
  await unsaved("test unsaved wrong password", { type: engine, connectionConfig: cfg({}, engine + "://" + ctx.user + ":wrong@127.0.0.1:15432/%DB%") }, 200);
  await unsaved("test unsaved unreachable", { type: engine, connectionConfig: cfg({}, engine + "://" + ctx.user + ":x@127.0.0.1:1/x") }, 200);
  await unsaved("test unsaved without config", { type: engine }, 400);
  await unsaved("test unsaved unknown type", { type: "oracle", connectionConfig: {} }, 400);
  await unsaved("test unsaved reusing saved password", { type: engine, connectionId: "{main}", connectionConfig: cfg({ keepPassword: true }, "%URLNOPW%") }, 200);
  await unsaved("test unsaved type mismatch", { type: other, connectionId: "{main}", connectionConfig: cfg({}, other + "://u@h/d") }, 400);
  await step("test saved", "POST", base + "/{main}/test", undefined, { expect: 200 });
  await step("test saved unknown", "POST", base + "/99999/test", undefined, { expect: 404 });

  await ctx.connect("asks", { name: "Asks", url: "%URLNOUSER%", extra: { passwordMode: "askUser" } });
  await step("asks: get shows password_mode", "GET", base + "/{asks}", undefined, { expect: 200 });
  await step("asks: test without a login", "POST", base + "/{asks}/test", undefined);
  await unsaved("asks: unsaved test needs a login", { type: engine, connectionConfig: cfg({ passwordMode: "askUser" }, "%URLNOUSER%") }, 428);
  await unsaved("asks: unsaved test with login", {
    type: engine, connectionConfig: cfg({ passwordMode: "askUser" }, "%URLNOUSER%"), login: { user: ctx.user, password: "%PW%" },
  }, 200);
  await step("asks: login needs a user", "POST", base + "/{asks}/login", { password: "%PW%" }, { expect: 400 });
  await step("asks: login not text", "POST", base + "/{asks}/login", { user: 5, password: 6 }, { expect: 400 });
  await step("asks: wrong login", "POST", base + "/{asks}/login", { user: ctx.user, password: "nope" }, { expect: 200 });
  await step("asks: still logged out", "GET", base + "/{asks}", undefined, { expect: 200 });
  await step("asks: login", "POST", base + "/{asks}/login", { user: ctx.user, password: "%PW%" }, { expect: 200 });
  await step("asks: logged in", "GET", base + "/{asks}", undefined, { expect: 200 });
  await step("asks: tables with the held login", "GET", base + "/{asks}/tables", undefined, { expect: 200 });
  await step("asks: reconnect keeps login", "POST", base + "/{asks}/disconnect", { keepLogin: true }, { expect: 200 });
  await step("asks: still logged in", "GET", base + "/{asks}", undefined, { expect: 200 });
  await step("asks: disconnect forgets login", "POST", base + "/{asks}/disconnect", {}, { expect: 200 });
  await step("asks: logged out again", "GET", base + "/{asks}", undefined, { expect: 200 });
  await step("login on a saved password", "POST", base + "/{main}/login", { user: ctx.user, password: "x" }, { expect: 400 });
  await step("disconnect unknown", "POST", base + "/99999/disconnect", {}, { expect: 404 });

  await step("drivers", "GET", "/api/db/drivers", undefined, { expect: 200 });
  if (engine === "mysql") {
    await step("uninstall mysql driver", "DELETE", "/api/db/drivers/mysql", undefined, { expect: 200 });
    await step("drivers after uninstall", "GET", "/api/db/drivers", undefined, { expect: 200 });
    await step("test needs the driver", "POST", base + "/{main}/test", undefined);
    await unsaved("unsaved test needs the driver", { type: "mysql", connectionConfig: cfg() });
    await step("tables need the driver", "GET", base + "/{main}/tables", undefined);
  }
  await step("delete", "DELETE", base + "/{main}", undefined, { expect: 200 });
  await step("delete again", "DELETE", base + "/{main}", undefined, { expect: 404 });
  await step("final list", "GET", base, undefined, { expect: 200 });

  // Five wrong guesses in a row lock every check for five minutes: the fifth already answers 429, and so does the right password.
  // Last on purpose: the lock outlives this suite's servers only, and nothing after it needs the password.
  for (let n = 1; n <= 4; n++) await step("export wrong password " + n + " of 5", "POST", base + "/export", { ppmPassword: "wrong-" + n });
  await step("export fifth wrong password locks", "POST", base + "/export", { ppmPassword: "wrong-5" });
  await step("export right password while locked", "POST", base + "/export", { ppmPassword: "%TOKEN%" });
}
