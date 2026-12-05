// The SDK host's Worker for `session.*` (docs/design/sdk-host.md §5, "Event loop and pipe"): transcript reads run
// here, off the loop that carries live chats, and each answer comes back as the `res` frame's UTF-8 bytes,
// transferred rather than copied, so the main thread only cuts it into fragments.
//
// Step 1 has the plumbing only: `session.messages/list/info/fork/rename` arrive with steps 2 and 3.
declare const self: Worker;

const TEST_OPS = process.env.PPM_SDK_HOST_TEST_OPS === "1";

function encode(frame: unknown): ArrayBuffer {
  const bytes = Buffer.from(JSON.stringify(frame), "utf8");
  return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
}

self.onmessage = (event: MessageEvent<{ id: number; op: string; args: any }>) => {
  const { id, op, args } = event.data;
  let frame: unknown;
  if (TEST_OPS && op === "test.big") {
    // A large answer for the interleaving test: `bytes` of padding inside an ordinary `res`.
    frame = { t: "res", id, ok: true, result: { pad: "x".repeat(Math.max(0, Number(args?.bytes) || 0)) } };
  } else {
    frame = { t: "res", id, ok: false, error: { code: "unsupported", message: `${op} is not in this build yet` } };
  }
  const bytes = encode(frame);
  self.postMessage({ id, bytes }, [bytes]);
};
