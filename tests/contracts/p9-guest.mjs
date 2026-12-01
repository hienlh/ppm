import assert from "node:assert/strict";

for (const path of ["/s", "/s/", "/s/expired", "/s/expired/unknown"]) {
  const responses = await Promise.all([process.env.PPM_TS_PORT, process.env.PPM_RS_PORT].map(async port => {
    const res = await fetch(`http://127.0.0.1:${port}${path}`);
    const names = ["content-type", "content-security-policy", "cache-control", "referrer-policy", "x-robots-tag", "x-content-type-options"];
    return { status: res.status, headers: names.map(name => res.headers.get(name)), body: await res.text() };
  }));
  assert.equal(responses[0].status, 404);
  assert.deepEqual(responses[1], responses[0]);
  console.log("PASS", path);
}
