/**
 * How an enrollment code is typed and shown, with no crypto attached: PPM's app reads codes out of
 * an enrolment link at start-up, and must not pull the sealed channel into its first bundle for it.
 * `service-protocol.ts` re-exports both.
 */
const CROCKFORD = /^[0-9ABCDEFGHJKMNPQRSTVWXYZ]{12}$/;

/** What was typed, as the 12-character code; null when it cannot be one. Non-ASCII is refused
 *  before upper-casing, because some letters upper-case *into* ASCII (`ı` becomes `I`). */
export function normalizeEnrollCode(typed: string): string | null {
  if (/[^\x20-\x7e]/.test(typed)) return null;
  const code = typed.toUpperCase().replace(/[-\s]/g, "").replace(/O/g, "0").replace(/[IL]/g, "1");
  return CROCKFORD.test(code) ? code : null;
}

/** `XXXX-XXXX-XXXX`, the way the installer shows it. */
export function formatEnrollCode(code: string): string {
  return code.replace(/(.{4})(?=.)/g, "$1-");
}
