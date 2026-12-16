import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { inflateSync, crc32 as zlibCrc32 } from "node:zlib";
import { convertToWebImage, conversionKind, decodeTiff, encodePngBytes, shrinkRgba, type Rgba } from "../../src/web/lib/image-convert";

const fixture = () => readFileSync(join(import.meta.dir, "..", "fixtures", "images", "mac-screenshot-paste.tiff"));
// What the fixture was written from: a 96x64 gradient, red by column, green by row, blue 128, a transparent 8x8 corner.
const expectedPixel = (x: number, y: number) => [Math.round((x / 95) * 255), Math.round((y / 63) * 255), 128, x < 8 && y < 8 ? 0 : 255];

/** A PNG's chunks, each checked against its own CRC. */
function chunks(png: Uint8Array): Array<{ type: string; body: Uint8Array }> {
  expect([...png.subarray(0, 8)]).toEqual([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const view = new DataView(png.buffer, png.byteOffset, png.byteLength);
  const out: Array<{ type: string; body: Uint8Array }> = [];
  for (let at = 8; at < png.length;) {
    const length = view.getUint32(at);
    const type = String.fromCharCode(...png.subarray(at + 4, at + 8));
    const body = png.subarray(at + 8, at + 8 + length);
    expect(view.getUint32(at + 8 + length)).toBe(zlibCrc32(png.subarray(at + 4, at + 8 + length)) >>> 0);
    out.push({ type, body });
    at += 12 + length;
  }
  return out;
}

test("a TIFF or a HEIC is recognised by its type or, when the browser gave none, by its extension; nothing else is", () => {
  for (const f of [{ type: "image/tiff", name: "file-af42ccf6.tiff" }, { type: "", name: "Screenshot.TIF" }, { type: "image/x-tiff", name: "a" }]) expect(conversionKind(f)).toBe("tiff");
  for (const f of [{ type: "image/heic", name: "IMG_0001.HEIC" }, { type: "", name: "IMG_0001.heif" }, { type: "image/heif", name: "x" }]) expect(conversionKind(f)).toBe("heic");
  for (const f of [{ type: "image/png", name: "a.png" }, { type: "image/jpeg", name: "a.jpg" }, { type: "image/webp", name: "a.webp" }, { type: "application/pdf", name: "a.pdf" }, { type: "", name: "notes.txt" }]) expect(conversionKind(f)).toBeNull();
});

test("the TIFF fixture decodes to the pixels it was written from", async () => {
  const bytes = fixture();
  expect(String.fromCharCode(bytes[0]!, bytes[1]!)).toBe("MM"); // the byte order a Mac writes
  const image = await decodeTiff(bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer);
  expect([image.width, image.height]).toEqual([96, 64]);
  for (const [x, y] of [[0, 0], [10, 10], [95, 0], [0, 63], [95, 63], [50, 30]] as const) {
    expect([...image.data.subarray((y * 96 + x) * 4, (y * 96 + x) * 4 + 4)]).toEqual(expectedPixel(x, y));
  }
});

test("encodePngBytes writes a valid PNG: signature, header, a checked CRC on every chunk, and pixels that inflate back unchanged", async () => {
  const image: Rgba = { width: 5, height: 3, data: new Uint8Array(5 * 3 * 4).map((_, i) => (i * 37) % 256) };
  const png = await encodePngBytes(image);
  const parts = chunks(png);
  expect(parts.map(p => p.type)).toEqual(["IHDR", "IDAT", "IEND"]);
  const header = new DataView(parts[0]!.body.buffer, parts[0]!.body.byteOffset, 13);
  expect([header.getUint32(0), header.getUint32(4), parts[0]!.body[8], parts[0]!.body[9]]).toEqual([5, 3, 8, 6]);
  const raw = inflateSync(parts[1]!.body);
  expect(raw.length).toBe((5 * 4 + 1) * 3);
  for (let y = 0; y < 3; y++) {
    expect(raw[y * 21]).toBe(0); // filter type: none
    expect([...raw.subarray(y * 21 + 1, y * 21 + 21)]).toEqual([...image.data.subarray(y * 20, y * 20 + 20)]);
  }
});

test("a pasted Mac TIFF converts to a PNG with the same picture, named for the original", async () => {
  const file = new File([fixture()], "file-af42ccf6b127ff6338733c94ac92db62.tiff", { type: "image/tiff" });
  const result = await convertToWebImage(file);
  expect("file" in result).toBe(true);
  if (!("file" in result)) return;
  expect(result.file.type).toBe("image/png");
  expect(result.file.name).toBe("file-af42ccf6b127ff6338733c94ac92db62.png");
  const png = new Uint8Array(await result.file.arrayBuffer());
  const parts = chunks(png);
  const raw = inflateSync(parts.find(p => p.type === "IDAT")!.body);
  const at = (x: number, y: number) => [...raw.subarray(y * (96 * 4 + 1) + 1 + x * 4, y * (96 * 4 + 1) + 1 + x * 4 + 4)];
  expect(at(10, 10)).toEqual(expectedPixel(10, 10));
  expect(at(95, 63)).toEqual(expectedPixel(95, 63));
  expect(at(2, 2)).toEqual(expectedPixel(2, 2)); // the transparent corner stays transparent
});

test("a TIFF with no usable picture is said so, by name, and never throws", async () => {
  const broken = new File([new Uint8Array([0x4d, 0x4d, 0x00, 0x2a, 0xff, 0xff, 0xff, 0xff, 1, 2, 3])], "file-broken.tiff", { type: "image/tiff" });
  const result = await convertToWebImage(broken);
  expect(result).toEqual({ message: "file-broken.tiff could not be converted. Try a PNG or JPEG." });
  const empty = await convertToWebImage(new File([], "empty.tif", { type: "" }));
  expect("message" in empty).toBe(true);
});

test("a HEIC is not converted: it is named and told to be converted to JPEG first, and no decoder runs", async () => {
  const heic = new File([new Uint8Array([0, 0, 0, 24, 0x66, 0x74, 0x79, 0x70])], "IMG_0042.HEIC", { type: "image/heic" });
  const never = async () => { throw new Error("must not run"); };
  const said = await convertToWebImage(heic, { decodeTiff: never, encodePng: never });
  expect(said).toEqual({ message: "IMG_0042.HEIC is a HEIC photo. Convert it to JPEG first." });
  // By extension alone, with no type from the browser
  const bare = await convertToWebImage(new File([new Uint8Array([1])], "photo.heif", { type: "" }), { decodeTiff: never, encodePng: never });
  expect(bare).toEqual({ message: "photo.heif is a HEIC photo. Convert it to JPEG first." });
});

test("pictures that need no conversion pass through untouched", async () => {
  const png = new File([new Uint8Array([0x89, 0x50])], "a.png", { type: "image/png" });
  const result = await convertToWebImage(png, { decodeTiff: async () => { throw new Error("must not run"); }, encodePng: async () => { throw new Error("must not run"); } });
  expect("file" in result && result.file === png).toBe(true);
});

test("a very large decoded picture is averaged down before it is encoded, in whole factors", () => {
  const image: Rgba = { width: 8, height: 4, data: new Uint8Array(8 * 4 * 4).fill(100) };
  expect(shrinkRgba(image, 8)).toBe(image); // already small enough
  const small = shrinkRgba(image, 4);
  expect([small.width, small.height]).toEqual([4, 2]);
  expect([...small.data.subarray(0, 4)]).toEqual([100, 100, 100, 100]);
  // the mean of a 2x2 block of 0 and 200
  const half: Rgba = { width: 2, height: 2, data: Uint8Array.from([0, 0, 0, 0, 200, 200, 200, 200, 200, 200, 200, 200, 0, 0, 0, 0]) };
  expect([...shrinkRgba(half, 1).data]).toEqual([100, 100, 100, 100]);
});
