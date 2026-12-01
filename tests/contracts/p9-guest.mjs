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

for (const port of [process.env.PPM_TS_PORT, process.env.PPM_RS_PORT]) {
  const get = path => fetch("http://127.0.0.1:"+port+path);
  // The invalid reviewer page above consumed one read. Page and info share a budget.
  for (let i=1; i<120; i++) {
    const r = await get(i%2 ? "/s/expired/info" : "/s/expired");
    assert.equal(r.status,404);
    await r.arrayBuffer();
  }
  const refused = await get("/s/expired/info");
  assert.equal(refused.status,429);
  assert.deepEqual(await refused.json(),{ok:false,error:"Too many requests; wait a moment and try again"});
  assert(Number(refused.headers.get("retry-after"))>0);
  for (let i=0; i<1200; i++) {
    const r=await get("/s/expired/f/sample.css");
    assert.equal(r.status,404);
    await r.arrayBuffer();
  }
  const asset=await get("/s/expired/f/sample.css");
  assert.equal(asset.status,429);
  assert(Number(asset.headers.get("retry-after"))>0);
}
console.log("PASS independent asset budget and shared reviewer page/info budget");
