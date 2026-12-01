import { createHash, timingSafeEqual } from "node:crypto";

/**
 * Whether a token someone sent is PPM's token, in time that does not depend on where they differ.
 * Both sides are hashed first, so tokens of different lengths are compared as two 32-byte digests
 * and the length of the right one does not show either. An empty token never matches, on either
 * side: an unset configuration must not be opened by an empty `?token=`.
 */
const digest = (value: string): Buffer => createHash("sha256").update(value, "utf8").digest();

export function tokensEqual(given: string | null | undefined, expected: string | null | undefined): boolean {
  if (!given || !expected || given.length > 4096) return false;
  return timingSafeEqual(digest(given), digest(expected));
}
