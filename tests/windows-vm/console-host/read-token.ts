// Copies the scratch server's auth token into token.txt without printing it.
import { Database } from "bun:sqlite";
import { writeFileSync } from "node:fs";
const db = new Database("C:\\Users\\ppm\\p89g2\\home\\ppm-rs.db", { readonly: true });
const row = db.query("SELECT token FROM auth").get() as { token?: string } | null;
console.log("token=" + (row?.token ? "found" : "missing"));
if (row?.token) writeFileSync("C:\\Users\\ppm\\p89g2\\token.txt", row.token);
