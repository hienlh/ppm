#!/usr/bin/env bun
// Disposable fake xclip backed by a scratch file — never touches real X11 clipboard.
import { existsSync, readFileSync, writeFileSync } from "node:fs";

const file = process.env.FAKE_CLIP_FILE || "/scratch/fake-clipboard.txt";
const args = process.argv.slice(2);

if (args.includes("-o")) {
  if (existsSync(file)) {
    process.stdout.write(readFileSync(file));
  }
  process.exit(0);
}

if (args.includes("-i")) {
  const chunks = [];
  for await (const chunk of Bun.stdin.stream()) {
    chunks.push(Buffer.from(chunk));
  }
  writeFileSync(file, Buffer.concat(chunks));
  process.exit(0);
}

process.exit(0);
