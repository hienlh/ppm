// The paired servers use different scratch database names in qualified SQL identifiers.
// Latin-1 is a one-to-one byte mapping, preserving BOMs and non-UTF-8 bytes.
import { createHash } from "node:crypto";

export function exportDigest(bytes, database) {
  const text = Buffer.from(bytes).toString("latin1").replaceAll(database, "<db>");
  return createHash("sha256").update(text, "latin1").digest("hex");
}
