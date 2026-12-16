/**
 * Pictures a browser cannot draw, turned into ones it can, before they are attached.
 *
 * macOS puts a screenshot on the clipboard as TIFF, and a TIFF is not a type the chat, a card reply or the
 * model takes: the paste used to end in "could not be read. Try a PNG or JPEG". A TIFF is decoded here, in the
 * browser, where the picture already is, and handed on as a PNG, so what is uploaded, previewed and sent is a
 * picture every later step already handles.
 *
 * The decoder (`utif`, 22 KB) is not in the main bundle: it is loaded the first time a TIFF is attached. The
 * PNG is written by `encodePngBytes` below rather than by a canvas, which keeps the whole path independent of
 * the DOM (and testable without one) and has no canvas size limit to hit.
 *
 * A HEIC photo (an iPhone's own format) is not converted: no HEIC decoder is shipped. It is said so, by name,
 * with the way out ("Convert it to JPEG first"). iOS Safari already hands a JPEG to a file picker that does not
 * list HEIC, which is why the picker's accept list leaves it out.
 *
 * A file that cannot be converted comes back as a message, never as a throw: the caller shows it and the text
 * of the reply or message still goes.
 */
import { MAX_IMAGE_DIMENSION } from "../../shared/image-limits";

export type ConvertKind = "tiff" | "heic";

/** A picture that needs converting (TIFF) or cannot be (HEIC), by its type or, when the browser gave none, by its extension. */
export function conversionKind(file: { type: string; name: string }): ConvertKind | null {
  const type = file.type.toLowerCase();
  const ext = /\.([a-z0-9]+)$/i.exec(file.name)?.[1]?.toLowerCase() ?? "";
  if (type === "image/tiff" || type === "image/tif" || type === "image/x-tiff" || ext === "tif" || ext === "tiff") return "tiff";
  if (type === "image/heic" || type === "image/heif" || type === "image/heic-sequence" || type === "image/heif-sequence" || ext === "heic" || ext === "heif") return "heic";
  return null;
}

export type ConvertResult = { file: File } | { message: string };

export interface Rgba { width: number; height: number; data: Uint8Array }

/** What the converter leans on, injectable so the routing and the failures can be tested without a decoder. */
export interface ConvertDeps {
  decodeTiff: (bytes: ArrayBuffer) => Promise<Rgba>;
  encodePng: (image: Rgba) => Promise<Blob>;
}

/** A picture this many pixels or more is refused rather than decoded: the decoded copy alone would be gigabytes. */
export const MAX_DECODE_PIXELS = 120_000_000;
/** A decoded picture longer than this on either side is averaged down before it is encoded (the chat shrinks it to 1600 anyway). */
const ENCODE_MAX_SIDE = 3200;

const base = (name: string) => name.replace(/\.[^.]+$/, "") || "picture";
const failure = (file: { name: string }) => ({ message: `${file.name || "The picture"} could not be converted. Try a PNG or JPEG.` });
const heicMessage = (file: { name: string }) => ({ message: `${file.name || "This picture"} is a HEIC photo. Convert it to JPEG first.` });

/** TIFF → RGBA, the first full-size page. */
export async function decodeTiff(bytes: ArrayBuffer): Promise<Rgba> {
  const mod = await import("utif");
  const UTIF = (mod as unknown as { default?: typeof mod.default }).default ?? mod.default;
  const pages = UTIF.decode(bytes);
  // A TIFF may hold thumbnails and other pages beside the picture: the one with the most pixels is the picture.
  const area = (p: (typeof pages)[number]) => (Number(p.t256?.[0]) || 0) * (Number(p.t257?.[0]) || 0);
  const page = [...pages].sort((a, b) => area(b) - area(a))[0];
  if (!page || area(page) === 0) throw new Error("no picture in this TIFF");
  if (area(page) >= MAX_DECODE_PIXELS) throw new Error("this TIFF is too large to decode");
  UTIF.decodeImage(bytes, page, pages);
  const data = UTIF.toRGBA8(page);
  if (!page.width || !page.height || data.length < page.width * page.height * 4) throw new Error("the TIFF could not be decoded");
  return { width: page.width, height: page.height, data };
}

/** Averages `image` down by a whole factor, so its longest side is at most `max`. */
export function shrinkRgba(image: Rgba, max: number): Rgba {
  const factor = Math.ceil(Math.max(image.width, image.height) / max);
  if (factor <= 1) return image;
  const width = Math.max(1, Math.floor(image.width / factor)), height = Math.max(1, Math.floor(image.height / factor));
  const out = new Uint8Array(width * height * 4);
  const n = factor * factor;
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      let r = 0, g = 0, b = 0, a = 0;
      for (let dy = 0; dy < factor; dy++) {
        let i = ((y * factor + dy) * image.width + x * factor) * 4;
        for (let dx = 0; dx < factor; dx++, i += 4) { r += image.data[i]!; g += image.data[i + 1]!; b += image.data[i + 2]!; a += image.data[i + 3]!; }
      }
      const o = (y * width + x) * 4;
      out[o] = r / n; out[o + 1] = g / n; out[o + 2] = b / n; out[o + 3] = a / n;
    }
  }
  return { width, height, data: out };
}

let crcTable: Uint32Array | null = null;
function crc32(bytes: Uint8Array, seed = 0xffffffff): number {
  if (!crcTable) {
    crcTable = new Uint32Array(256);
    for (let n = 0; n < 256; n++) { let c = n; for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1; crcTable[n] = c >>> 0; }
  }
  let c = seed;
  for (let i = 0; i < bytes.length; i++) c = crcTable[(c ^ bytes[i]!) & 0xff]! ^ (c >>> 8);
  return c >>> 0;
}

function chunk(type: string, body: Uint8Array): Uint8Array {
  const out = new Uint8Array(12 + body.length);
  const view = new DataView(out.buffer);
  view.setUint32(0, body.length);
  for (let i = 0; i < 4; i++) out[4 + i] = type.charCodeAt(i);
  out.set(body, 8);
  const crc = crc32(out.subarray(4, 8 + body.length)) ^ 0xffffffff;
  view.setUint32(8 + body.length, crc >>> 0);
  return out;
}

/** zlib-compresses `bytes` with the platform's own deflate. */
async function deflate(bytes: Uint8Array): Promise<Uint8Array> {
  if (typeof CompressionStream !== "function") throw new Error("this browser cannot compress");
  const stream = new Blob([bytes as BlobPart]).stream().pipeThrough(new CompressionStream("deflate"));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

/** RGBA → an 8-bit PNG (truecolour with alpha, no filtering): a valid file every decoder reads. */
export async function encodePngBytes(image: Rgba): Promise<Uint8Array> {
  const { width, height, data } = image;
  const stride = width * 4;
  const raw = new Uint8Array((stride + 1) * height);
  for (let y = 0; y < height; y++) raw.set(data.subarray(y * stride, (y + 1) * stride), y * (stride + 1) + 1);
  const header = new Uint8Array(13);
  const view = new DataView(header.buffer);
  view.setUint32(0, width); view.setUint32(4, height);
  header[8] = 8; header[9] = 6; // 8 bits, RGBA
  const parts = [new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]), chunk("IHDR", header), chunk("IDAT", await deflate(raw)), chunk("IEND", new Uint8Array(0))];
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let at = 0;
  for (const p of parts) { out.set(p, at); at += p.length; }
  return out;
}

const encodePng = async (image: Rgba): Promise<Blob> => new Blob([await encodePngBytes(image) as BlobPart], { type: "image/png" });

const defaults: ConvertDeps = { decodeTiff: decodeTiff as ConvertDeps["decodeTiff"], encodePng };

/**
 * Converts a TIFF `file` to a PNG one; a HEIC is said not to be supported (convert it to JPEG first), and a TIFF that
 * cannot be read is said so, by name. Anything else comes back unchanged. Never throws.
 */
export async function convertToWebImage(file: File, deps: Partial<ConvertDeps> = {}): Promise<ConvertResult> {
  const { decodeTiff: decode, encodePng: encode } = { ...defaults, ...deps };
  const kind = conversionKind(file);
  if (!kind) return { file };
  if (kind === "heic") return heicMessage(file);
  try {
    const decoded = await decode(await file.arrayBuffer());
    const image = shrinkRgba(decoded, Math.min(ENCODE_MAX_SIDE, MAX_IMAGE_DIMENSION - 1));
    const png = await encode(image);
    return { file: new File([png], `${base(file.name)}.png`, { type: "image/png" }) };
  } catch {
    return failure(file);
  }
}
