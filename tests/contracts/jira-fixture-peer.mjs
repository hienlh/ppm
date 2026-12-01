import assert from "node:assert/strict";
import net from "node:net";
import http from "node:http";

assert.equal(process.env.HOME, "/scratch/home");

const ALLOWED_HOSTS = new Set(["jira.example.invalid:443", "jira-alt.example.invalid:443"]);
function isValidAuth(auth) {
  if (!auth.startsWith("Basic ")) return false;
  const decoded = Buffer.from(auth.slice(6), "base64").toString("utf8");
  const idx = decoded.indexOf(":");
  if (idx < 0) return false;
  const email = decoded.slice(0, idx).toLowerCase();
  const tok = decoded.slice(idx + 1);
  return (email === "dev@example.invalid" && (tok === "SYNTH-JIRA-API-TOKEN-01" || tok === "SYNTH-JIRA-API-TOKEN-02"))
    || (email === "alt@example.invalid" && tok === "SYNTH-JIRA-API-TOKEN-03");
}

const proxy = http.createServer();
proxy.on("connect", (req, socket, head) => {
  if (!ALLOWED_HOSTS.has(req.url ?? "")) {
    socket.destroy();
    return;
  }
  const upstream = net.connect(18447, "127.0.0.1", () => {
    socket.write("HTTP/1.1 200 Connection Established\r\n\r\n");
    if (head.length) upstream.write(head);
    upstream.pipe(socket).pipe(upstream);
  });
  upstream.on("error", () => socket.destroy());
  socket.on("error", () => upstream.destroy());
});
proxy.listen(18448, "127.0.0.1");

function makeIssue(key, summary, updated = "2026-06-01T10:00:00.000+0000") {
  return {
    key,
    id: `id-${key}`,
    fields: {
      summary,
      description: `Description for ${key}`,
      status: { name: "To Do", id: "10" },
      priority: { name: "High", id: "1" },
      assignee: { accountId: "acc-1", displayName: "Alice", emailAddress: "alice@example.invalid" },
      updated,
      created: "2026-06-01T09:00:00.000+0000",
    },
  };
}

const RL_HEADERS = {
  "x-ratelimit-remaining": "95",
  "x-ratelimit-limit": "100",
};

Bun.serve({
  hostname: "127.0.0.1",
  port: 18447,
  tls: {
    key: Bun.file("/scratch/jira.key"),
    cert: Bun.file("/scratch/jira.pem"),
  },
  async fetch(request) {
    const url = new URL(request.url);
    const path = url.pathname;
    if (path === "/health") return new Response("ok");

    const auth = request.headers.get("authorization") ?? "";
    if (!isValidAuth(auth)) {
      return Response.json({ errorMessages: ["Unauthorized synthetic Jira credential"] }, { status: 401, headers: RL_HEADERS });
    }

    if (path === "/rest/api/3/search/jql" && request.method === "POST") {
      const body = await request.json();
      const jql = String(body.jql ?? "");
      if (jql.includes("FORCE_ERR")) {
        return Response.json({ errorMessages: ["Invalid JQL syntax"] }, { status: 400, headers: RL_HEADERS });
      }
      if (jql.includes("FORCE_429")) {
        return Response.json({ errorMessages: ["Rate limit"] }, { status: 429, headers: { "retry-after": "1" } });
      }
      const issues = jql.includes("EXTRA_RESULTS")
        ? [
            makeIssue("PROJ-201", "Auth token expiry edge case"),
            makeIssue("PROJ-202", "Codex provider routing check"),
            makeIssue("PROJ-203", "Codex resume provider check"),
            makeIssue("PROJ-204", "Cursor provider routing check"),
            makeIssue("PROJ-205", "Cursor resume provider check"),
          ]
        : [
            makeIssue("PROJ-101", "Fix login crash"),
            makeIssue("PROJ-102", "Slow dashboard query"),
          ];
      return Response.json({ issues, total: issues.length, maxResults: body.maxResults ?? 50 }, { status: 200, headers: RL_HEADERS });
    }

    const issueMatch = /^\/rest\/api\/3\/issue\/([^/]+)$/.exec(path);
    if (issueMatch) {
      const key = issueMatch[1];
      if (key === "PROJ-404") {
        return Response.json({ errorMessages: ["Issue does not exist"] }, { status: 404, headers: RL_HEADERS });
      }
      if (request.method === "GET") {
        return Response.json(makeIssue(key, `Summary for ${key}`), { status: 200, headers: RL_HEADERS });
      }
      if (request.method === "PUT") {
        const body = await request.json();
        if (!body.fields || typeof body.fields !== "object") {
          return Response.json({ errorMessages: ["fields required"] }, { status: 400, headers: RL_HEADERS });
        }
        return new Response(null, { status: 204, headers: RL_HEADERS });
      }
    }

    const transMatch = /^\/rest\/api\/3\/issue\/([^/]+)\/transitions$/.exec(path);
    if (transMatch) {
      if (request.method === "GET") {
        return Response.json({
          transitions: [
            { id: "21", name: "In Progress", to: { name: "In Progress" } },
            { id: "31", name: "Done", to: { name: "Done" } },
          ],
        }, { status: 200, headers: RL_HEADERS });
      }
      if (request.method === "POST") {
        const body = await request.json();
        if (body?.transition?.id === "999") {
          return Response.json({ errorMessages: ["Transition not valid"] }, { status: 400, headers: RL_HEADERS });
        }
        return new Response(null, { status: 204, headers: RL_HEADERS });
      }
    }

    if (path === "/rest/api/3/project/search") {
      return Response.json({
        values: [
          { key: "PROJ", name: "Demo Project", id: "10000" },
          { key: "OPS", name: "Operations", id: "10001" },
        ],
      }, { status: 200, headers: RL_HEADERS });
    }

    if (path === "/rest/api/3/users/search") {
      return Response.json([
        { accountId: "acc-1", displayName: "Alice", accountType: "atlassian" },
        { accountId: "bot-1", displayName: "App Bot", accountType: "app" },
        { accountId: "acc-2", displayName: "Bob", accountType: "atlassian" },
      ], { status: 200, headers: RL_HEADERS });
    }

    if (path === "/rest/api/3/issuetype") {
      return Response.json([{ id: "1", name: "Bug" }, { id: "2", name: "Task" }], { status: 200, headers: RL_HEADERS });
    }
    if (path === "/rest/api/3/priority") {
      return Response.json([{ id: "1", name: "High" }, { id: "2", name: "Low" }], { status: 200, headers: RL_HEADERS });
    }
    if (path === "/rest/api/3/status") {
      return Response.json([
        { id: "10", name: "To Do", statusCategory: { key: "new" } },
        { id: "20", name: "Done", statusCategory: { key: "done" } },
      ], { status: 200, headers: RL_HEADERS });
    }

    return Response.json({ errorMessages: ["Not found"] }, { status: 404, headers: RL_HEADERS });
  },
});
