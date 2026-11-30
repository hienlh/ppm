// The worker keeps extension console output off the framed RPC pipe.
import { stdin, stdout } from "node:process";
import { once } from "node:events";

const maxBytes = 64 * 1024 * 1024;
const worker = new Worker(new URL("../../src/services/extension-host-worker.ts", import.meta.url).href);
worker.onerror = () => process.exit(1);
worker.onclose = () => process.exit(1);

// Record locations separately so an extension's JSON can contain any object keys.
function encode(value: unknown): Buffer {
  const binary: (string | number)[][] = [];
  function visit(node: unknown, path: (string | number)[]): unknown {
    if (node instanceof Uint8Array) {
      binary.push(path);
      return Buffer.from(node).toString("base64");
    }
    if (Array.isArray(node)) return node.map((item, index) => visit(item, [...path, index]));
    if (node && typeof node === "object") return Object.fromEntries(
      Object.entries(node).map(([key, item]) => [key, visit(item, [...path, key])]));
    return node;
  }
  const message = visit(value, []);
  const bytes = Buffer.from(JSON.stringify({ message, binary }));
  if (bytes.length > maxBytes) throw Error("Extension RPC frame too large");
  const length = Buffer.alloc(4);
  length.writeUInt32BE(bytes.length);
  return Buffer.concat([length, bytes]);
}

function decode(bytes: Buffer): unknown {
  const { message, binary } = JSON.parse(bytes.toString("utf8"));
  for (const path of binary) {
    let node = message;
    if (!Array.isArray(path) || !path.length) throw Error("Invalid binary path");
    for (const key of path.slice(0,-1)) {
      if (!Object.hasOwn(node,key)) throw Error("Unknown binary field");
      node=node[key];
    }
    const key=path.at(-1);
    if (!Object.hasOwn(node,key) || typeof node[key]!=="string") throw Error("Invalid binary field");
    node[key]=Uint8Array.from(Buffer.from(node[key],"base64"));
  }
  return message;
}

worker.onmessage = ({data}) => {
  if (stdout.writableLength > maxBytes) process.exit(1);
  stdout.write(encode(data));
};
let header=Buffer.alloc(4), headerSize=0, body: Buffer | null=null, offset=0;
for await (const chunk of stdin) {
  let at=0;
  while(at<chunk.length) {
    if (!body) {
      const n=Math.min(4-headerSize,chunk.length-at);
      chunk.copy(header,headerSize,at,at+n);
      at+=n; headerSize+=n;
      if(headerSize<4) continue;
      const size=header.readUInt32BE();
      if (!size || size>maxBytes) throw Error("Invalid extension RPC length");
      headerSize=0; body=Buffer.alloc(size); offset=0;
    }
    const n=Math.min(body.length-offset,chunk.length-at);
    chunk.copy(body,offset,at,at+n);
    offset+=n; at+=n;
    if(offset===body.length) {
      worker.postMessage(decode(body));
      body=null;
    }
  }
}
worker.terminate();
if (stdout.writableNeedDrain) await once(stdout,"drain");
