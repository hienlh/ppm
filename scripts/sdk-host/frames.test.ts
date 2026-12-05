// bun test scripts/sdk-host/ (from a scratch copy: Bun runs only in scratch folders on the shared PC).
import { describe, expect, test } from "bun:test";

import { Callbacks } from "./callbacks.ts";
import { FrameWriter, LineReader, MAX_LINE, PIECE, ProtocolError, Reassembler, streamKey } from "./frames.ts";

function collector() {
  const lines: Buffer[] = [];
  const writer = new FrameWriter(async (line) => {
    lines.push(line);
  });
  return { lines, writer };
}

/** Feeds written lines back through a reader in odd-sized chunks, as a pipe delivers them. */
function readBack(lines: Buffer[], chunk = 1_000_003): any[] {
  const all = Buffer.concat(lines);
  const reader = new LineReader();
  const re = new Reassembler();
  const out: any[] = [];
  for (let off = 0; off < all.length; off += chunk) {
    for (const line of reader.push(all.subarray(off, off + chunk))) {
      const got = re.push(line);
      if (got && "frame" in got) out.push(got.frame);
      else if (got) out.push({ tooLarge: got.tooLarge });
    }
  }
  return out;
}

/** A `res` frame whose string `result` puts `char` across the first PIECE boundary, `into` bytes before it. */
function frameAcrossCut(char: string, into: number) {
  const head = Buffer.byteLength('{"t":"res","id":1,"ok":true,"result":"');
  const pad = "a".repeat(PIECE - into - head);
  return { t: "res", id: 1, ok: true, result: `${pad}${char}${"b".repeat(PIECE)}` };
}

describe("fragments", () => {
  test("a cut inside a surrogate pair (emoji) is joined intact", async () => {
    const { lines, writer } = collector();
    for (const into of [1, 2, 3]) {
      const frame = frameAcrossCut("😀", into);
      expect(Buffer.from(JSON.stringify(frame)).subarray(PIECE - into, PIECE + 4 - into).toString()).toBe("😀");
      writer.send(frame, "id:1");
      await writer.flushed();
      const back = readBack(lines.splice(0));
      expect(back).toEqual([frame]);
    }
  });

  test("a cut inside a 3-byte UTF-8 character is joined intact", async () => {
    const { lines, writer } = collector();
    for (const into of [1, 2]) {
      const frame = frameAcrossCut("ệ", into);
      writer.send(frame, "id:1");
      await writer.flushed();
      expect(readBack(lines.splice(0))).toEqual([frame]);
    }
  });

  test("a frame of PIECE bytes or less is one plain line", async () => {
    const { lines, writer } = collector();
    writer.send({ t: "ev", q: "a", kind: "message", msg: { s: "x".repeat(1000) } }, "q:a");
    await writer.flushed();
    expect(lines.length).toBe(1);
    expect(JSON.parse(lines[0].toString()).t).toBe("ev");
  });

  test("every line stays under MAX_LINE", async () => {
    const { lines, writer } = collector();
    writer.send({ t: "res", id: 2, ok: true, result: "€".repeat(4 * PIECE) }, "id:2");
    await writer.flushed();
    expect(lines.length).toBeGreaterThan(4);
    for (const line of lines) expect(line.length).toBeLessThan(MAX_LINE);
  });

  test("a line over MAX_LINE is refused before it is buffered whole", () => {
    const reader = new LineReader();
    reader.push(Buffer.alloc(MAX_LINE - 10, 97));
    expect(() => reader.push(Buffer.alloc(20, 97))).toThrow(ProtocolError);
    // Exactly MAX_LINE is still a line.
    const ok = new LineReader();
    ok.push(Buffer.alloc(MAX_LINE, 97));
    expect(ok.push(Buffer.from("\n"))[0].length).toBe(MAX_LINE);
  });

  test("a frame at the size limit is refused by the writer and by the reader (too_large)", async () => {
    const limit = 10 * PIECE;
    const lines: Buffer[] = [];
    const writer = new FrameWriter(async (line) => void lines.push(line), limit);
    const big = (n: number) => Buffer.from(JSON.stringify({ t: "res", id: 9, ok: true, result: "x".repeat(n) }));
    const overhead = big(0).length;
    expect(writer.sendBytes(big(limit - overhead), "id:9")).toBe(false);
    expect(writer.sendBytes(big(limit - overhead - 1), "id:9")).toBe(true);
    await writer.flushed();
    // Read back under the same limit: the largest frame passes.
    const reader = new LineReader();
    const re = new Reassembler(limit);
    const got = reader.push(Buffer.concat(lines)).map((l) => re.push(l)).filter(Boolean);
    expect(got.length).toBe(1);
    expect((got[0] as any).frame.result.length).toBe(limit - overhead - 1);
    // A sender with a larger limit: the reader says too_large once, naming the key, and keeps nothing.
    const wide = collector();
    wide.writer.sendBytes(big(limit), "id:9");
    await wide.writer.flushed();
    const small = new Reassembler(limit);
    const results = new LineReader().push(Buffer.concat(wide.lines)).map((l) => small.push(l)).filter(Boolean);
    expect(results).toEqual([{ tooLarge: "id:9" }]);
  });
});

describe("interleaving", () => {
  test("a key's queued small frames go out in one turn, behind at most one fragment, each key in order", async () => {
    const { lines, writer } = collector();
    writer.send({ t: "res", id: 5, ok: true, result: "z".repeat(20 * PIECE) }, "id:5");
    const sent: any[] = [];
    for (let n = 1; n <= 6; n++) {
      const frame = n === 4 ? { t: "call", gen: 1, q: "a", id: "u", kind: "canUseTool" } : { t: "ev", q: "a", kind: "message", msg: { n } };
      sent.push(frame);
      writer.send(frame, streamKey(frame));
    }
    await writer.flushed();
    let fragsBefore = 0;
    const small: any[] = [];
    const fragsBeforeEach: number[] = [];
    for (const line of lines) {
      const obj = JSON.parse(line.toString());
      if (obj.t === "frag") fragsBefore++;
      else {
        small.push(obj);
        fragsBeforeEach.push(fragsBefore);
      }
    }
    expect(small).toEqual(sent);
    // Queued together, the query's six frames share one turn: one fragment ahead of each, not i + 1.
    fragsBeforeEach.forEach((frags) => expect(frags).toBeLessThanOrEqual(1));
    expect(readBack(lines).filter((f) => f.t === "res")[0].result.length).toBe(20 * PIECE);
  });

  test("a round of small frames stops at a PIECE", async () => {
    const { lines, writer } = collector();
    writer.send({ t: "res", id: 2, ok: true, result: "z".repeat(4 * PIECE - 100) }, "id:2");
    for (let n = 0; n < 4; n++) writer.send({ t: "ev", q: "c", n, s: "x".repeat(PIECE / 2) }, "q:c");
    await writer.flushed();
    const kinds = lines.map((l) => (JSON.parse(l.toString()).t === "frag" ? "F" : "s")).join("");
    expect(kinds).toBe("FssFssFF");
  });

  test("two large frames of one key are sent one after the other, never mixed", async () => {
    const { lines, writer } = collector();
    writer.send({ t: "ev", q: "b", n: 1, s: "1".repeat(2 * PIECE) }, "q:b");
    writer.send({ t: "ev", q: "b", n: 2, s: "2".repeat(2 * PIECE) }, "q:b");
    await writer.flushed();
    const ids = lines.map((l) => JSON.parse(l.toString()).f);
    expect(ids).toEqual([...ids].sort((a, b) => a - b));
    expect(readBack(lines).map((f) => f.n)).toEqual([1, 2]);
  });
});

describe("callbacks", () => {
  function registry() {
    const sent: any[] = [];
    const logged: string[] = [];
    return { sent, logged, calls: new Callbacks(7, (f) => sent.push(f), (l) => logged.push(l)) };
  }

  test("a reply settles its call only when gen, q and id all match", async () => {
    const { sent, logged, calls } = registry();
    const answer = calls.call("q1", { kind: "canUseTool", tool: "Bash" });
    const id = sent[0].id;
    expect(sent[0]).toMatchObject({ t: "call", gen: 7, q: "q1", kind: "canUseTool" });
    expect(calls.settle({ t: "reply", gen: 6, q: "q1", id, ok: true, result: { behavior: "allow" } })).toBe(false);
    expect(calls.settle({ t: "reply", gen: 7, q: "q2", id, ok: true, result: { behavior: "allow" } })).toBe(false);
    expect(calls.settle({ t: "reply", gen: 7, q: "q1", id: "other", ok: true, result: {} })).toBe(false);
    expect(calls.pending()).toBe(1);
    expect(calls.settle({ t: "reply", gen: 7, q: "q1", id, ok: true, result: { behavior: "deny" } })).toBe(true);
    expect(await answer).toEqual({ behavior: "deny" });
    // Settled once: the same reply again is stale.
    expect(calls.settle({ t: "reply", gen: 7, q: "q1", id, ok: true, result: {} })).toBe(false);
    expect(logged.filter((l) => l.startsWith("stale reply dropped")).length).toBe(4);
  });

  test("closing a query rejects its calls; a late reply for it is dropped", async () => {
    const { sent, calls } = registry();
    const a = calls.call("q1", { kind: "hook" });
    const b = calls.call("q2", { kind: "hook" });
    calls.closeQuery("q1");
    await expect(a).rejects.toThrow("closed");
    expect(calls.settle({ t: "reply", gen: 7, q: "q1", id: sent[0].id, ok: true, result: {} })).toBe(false);
    await expect(calls.call("q1", { kind: "hook" })).rejects.toThrow("closed");
    expect(calls.settle({ t: "reply", gen: 7, q: "q2", id: sent[1].id, ok: true, result: { ok: 1 } })).toBe(true);
    expect(await b).toEqual({ ok: 1 });
  });

  test("an aborted call sends cancel and its reply is then stale", async () => {
    const { sent, calls } = registry();
    const controller = new AbortController();
    const a = calls.call("q1", { kind: "canUseTool" }, controller.signal);
    controller.abort();
    await expect(a).rejects.toThrow("aborted");
    expect(sent[1]).toEqual({ t: "cancel", gen: 7, q: "q1", id: sent[0].id });
    expect(calls.settle({ t: "reply", gen: 7, q: "q1", id: sent[0].id, ok: true, result: {} })).toBe(false);
  });

  test("call ids are fresh UUIDs", () => {
    const { sent, calls } = registry();
    calls.call("q", {}).catch(() => {});
    calls.call("q", {}).catch(() => {});
    expect(sent[0].id).not.toBe(sent[1].id);
    expect(sent[0].id).toMatch(/^[0-9a-f-]{36}$/);
  });
});

describe("pump restart", () => {
  // The host answered `query.close` right after the CLI's `exit` event, in the microtasks between the pump's last
  // write and the moment it counted as stopped; that answer sat queued until the next frame (Rust's 10 s ping) woke
  // the pump, and every reopen of a stopped chat waited for it (docs/design/sdk-host-perf.md).
  test("a frame sent in the microtasks after the last write is still written", async () => {
    for (let hops = 0; hops <= 12; hops++) {
      const lines: Buffer[] = [];
      let writer!: FrameWriter;
      let first = true;
      writer = new FrameWriter(
        (line) =>
          new Promise<void>((done) =>
            setTimeout(() => {
              lines.push(line);
              done();
              if (!first) return;
              first = false;
              let p = Promise.resolve();
              for (let i = 0; i < hops; i++) p = p.then(() => {});
              void p.then(() => writer.send({ t: "res", id: 2 }, "id:2"));
            }, 0),
          ),
      );
      writer.send({ t: "ev", q: "a", kind: "exit" }, "q:a");
      await Bun.sleep(50);
      expect({ hops, frames: readBack(lines).map((f) => f.t) }).toEqual({ hops, frames: ["ev", "res"] });
    }
  });
});
