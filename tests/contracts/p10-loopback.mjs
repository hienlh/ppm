import {compare,finish} from "./basic-lib.mjs";

const route="/api/loopback/callback";
for (const [label,url] of [
  ["empty",""],["too long","x".repeat(8193)],["external","https://example.invalid/"],
  ["credentials","http://user@localhost:8305/"],["scheme","ftp://127.0.0.1/"],
  ["invalid port","http://127.0.0.1:0/"],["malformed","[::1"],["empty after cleaning","“ ”"],
]) await compare(label,route,"POST",{url},{expectStatus:400});

// Both callbacks reach the same disposable TS listener, so even its instance ID must match.
for (const url of ["http://127.0.0.1:8305/api/health","“(127.0.0.1:8305/api/health).”","http:/localhost:8305/api/health"]) {
  const normalize=r=>{
    if(r.status!==200 || r.body.data.status!==200 || !r.body.data.body.includes("running")) throw Error("callback missed the fixture listener");
    return r;
  };
  await compare("deliver "+url,route,"POST",{url},{normalize,expectStatus:200});
}
finish("p10-loopback");
