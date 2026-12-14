import { createHash } from 'node:crypto';
import { createReadStream, readdirSync } from 'node:fs';
import { join, relative } from 'node:path';

async function digest(path) {
  const hash = createHash('sha256');
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return hash.digest('hex');
}
export async function evidence(rig) {
  const assets = [];
  function files(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) files(path); else assets.push(path);
    }
  }
  const web = join(rig.out, 'bin', 'web');
  files(web);
  const hashes = [];
  for (const path of assets.sort()) hashes.push(`${relative(web, path)}:${await digest(path)}`);
  return { revision: process.env.PPM_MATRIX_REVISION ?? 'unspecified', exeSha256: await digest(join(rig.out, 'bin', 'ppm.exe')),
    webSha256: createHash('sha256').update(hashes.join('\n')).digest('hex'), startedAt: new Date().toISOString(),
    memoryFloorGb: Number(process.env.RULES_MATRIX_MIN_FREE_GB ?? 10) };
}
