import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { Database } from "bun:sqlite";

for (const [port, home, file, sql] of [
  [8305, process.env.PPM_HOME, "ppm.db", "SELECT json_extract(value,'$.token') AS token FROM config WHERE key='auth'"],
  [8303, process.env.PPM_RS_HOME, "ppm-rs.db", "SELECT token FROM auth"],
]) {
  assert(home.startsWith("/scratch/"));
  const db = new Database(home + "/" + file, { readonly: true });
  const { token } = db.query(sql).get();
  db.close();
  const root = mkdtempSync("/tmp/git-contract-");
  const repo = root + "/nested";
  mkdirSync(repo);
  const git = (...args) => execFileSync("git", ["-C", repo, ...args], { encoding: "utf8" });
  git("init", "-q", "-b", "main");
  git("config", "user.name", "Fixture");
  git("config", "user.email", "fixture@example.invalid");
  writeFileSync(repo + "/tracked", "one\n");
  git("add", "tracked");
  git("commit", "-qm", "base");
  const request = async (path, body, method) => {
    const res = await fetch("http://127.0.0.1:" + port + path, {
      method: method ?? (body ? "POST" : "GET"),
      headers: { Authorization: "Bearer " + token, "Content-Type": "application/json" },
      body: body && JSON.stringify(body),
    });
    return [res.status, await res.json()];
  };
  assert.equal((await request("/api/projects", {name:"review",path:root}))[0], 201);
  const base = "/api/project/review/git/";
  const action = (name, body) => request(base + name + "?repo=" + encodeURIComponent(repo), body);

  assert.deepEqual(await action("commit-message",{}),[409,{ok:false,error:"Nothing is staged"}]);
  writeFileSync(repo+"/tracked","api_key=fixture-secret-marker\n");
  git("add","tracked");
  const before=git("rev-parse","HEAD");
  const [status,body]=await action("commit-message",{});
  assert.equal(status,200,JSON.stringify(body));
  assert(body.data.message.startsWith("Reply to: Write a git commit message"));
  assert.equal(git("rev-parse","HEAD"),before);
  const {redacted, leaked} = await (await fetch("http://127.0.0.1:8295")).json();
  assert.deepEqual({redacted, leaked}, {redacted:true, leaked:false});
  console.log("PASS port",port,"real Claude CLI drafts from staged diff through local fixture, HEAD preserved");
}
