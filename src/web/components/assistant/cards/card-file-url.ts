import { getAuthToken } from "@/lib/api-client";

/**
 * The bytes URL of a report-card file, with the session token for `<video>`, `<img>`, links and
 * the text view's fetch. The server takes `?token=` on this one route (`middleware/auth.ts`),
 * which names an id PPM made, never a path.
 */
export function cardFileUrl(id: string, opts: { download?: boolean; smooth?: boolean } = {}): string {
  const params = new URLSearchParams();
  if (opts.download) params.set("download", "1");
  if (opts.smooth) params.set("variant", "smooth");
  const token = getAuthToken();
  if (token) params.set("token", token);
  const q = params.toString();
  return `/api/card-files/${encodeURIComponent(id)}${q ? `?${q}` : ""}`;
}
