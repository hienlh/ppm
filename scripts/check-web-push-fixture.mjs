// Opens every case of a Web Push fixture file ({ privateKey, p256dh, auth, cases: [{ name, plaintext, body }] },
// the shape of ppm-android's ts-web-push-fixtures.json) with script../tests/contracts/web-push-open.mjs (RFC 8291 from node:crypto).
//   node scripts/check-web-push-fixture.mjs ppm-server/src/notifications/push/testdata/rs-fixtures.json
import { readFileSync } from "node:fs";
import { b64, openWebPush, receiver } from "../tests/contracts/web-push-open.mjs";

const fixture = JSON.parse(readFileSync(process.argv[2], "utf8"));
const keys = receiver(fixture.privateKey, fixture.p256dh, fixture.auth);
let failed = 0;
for (const c of fixture.cases) {
  try {
    const plain = openWebPush(b64(c.body), keys).toString("utf8");
    if (plain !== c.plaintext) throw new Error("plaintext differs");
    console.log("ok   " + c.name + " (" + c.body.length + " base64url chars -> " + Buffer.byteLength(plain) + " bytes)");
  } catch (e) {
    failed++;
    console.log("FAIL " + c.name + ": " + e.message);
  }
}
process.exit(failed ? 1 : 0);
