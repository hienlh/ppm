import assert from "node:assert/strict";
import {Database} from "bun:sqlite";

const id = "@ppm/ext-git-graph";
const results = [];
for (const [port, home, file, query] of [
  [8293, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') token FROM config WHERE key='auth'"],
  [8291, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file, {readonly:true});
  const {token} = db.query(query).get();
  db.close();
  const url = "http://127.0.0.1:" + port + "/api/extensions/contributions";
  assert.equal((await fetch(url)).status, 401);
  const result = await fetch(url, {headers:{Authorization:"Bearer " + token}});
  assert.equal(result.status, 200);
  const {ok, data} = await result.json();
  assert.equal(ok, true);
  const commands = data.commands.filter(c => c.extId === id);
  assert(commands.some(c => c.command === "git-graph.view"));
  results.push({commands, keys:data.keybindings.filter(c => c.extId === id),
    menu:data.menus.commandPalette.filter(c => c.extId === id), settings:data.configuration[id]});
}
assert.deepEqual(results[1], results[0]);
console.log("PASS paired extension contributions, Git Graph setting defaults and pre-login auth");
