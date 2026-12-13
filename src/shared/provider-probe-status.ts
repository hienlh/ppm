/**
 * What the server's last probe of a CLI provider concluded, as answered by
 * `GET /api/settings/ai/providers/status` and `POST /api/settings/ai/providers/:id/probe`.
 * Rendered in Settings → AI Provider.
 */
export interface ProviderProbeStatus {
  id: string;
  registered: boolean;
  /** Absent while registered. */
  reason?: string;
  /** Probes made so far in this process, successful or not. */
  attempts: number;
  lastProbeAt: string;
  /** Absent when nothing is scheduled: registered, or a failure retrying cannot fix. */
  nextProbeAt?: string;
}
