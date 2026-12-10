/**
 * What a device remembers about a console host it enrolled with: the service's long-term key
 * (pinned only after the enrolment code proved the service genuine) and the RP ID its passkey
 * belongs to. Kept per path, because a relay passkey and a direct passkey are different
 * credentials on different origins.
 *
 * Storage is the page origin's `localStorage`, read only when asked (never at import), and every
 * access is guarded: a private window or blocked storage just means "not enrolled yet".
 */
import type { Path } from "./sealed-channel-format";

export interface ServicePin {
  serviceStatic: string;
  rpId: string;
  origin: string;
  enrolledAt: number;
}

export interface ServicePinStore {
  get(path: Path, scope: string): ServicePin | null;
  set(path: Path, scope: string, pin: ServicePin): void;
  clear(path: Path, scope: string): void;
}

const keyFor = (path: Path, scope: string) => `ppm-console-host.pin.${path}.${scope}`;

export function localStoragePinStore(): ServicePinStore {
  return {
    get(path, scope) {
      try {
        const raw = localStorage.getItem(keyFor(path, scope));
        const pin = raw ? JSON.parse(raw) as ServicePin : null;
        return pin && typeof pin.serviceStatic === "string" && typeof pin.rpId === "string" ? pin : null;
      } catch {
        return null;
      }
    },
    set(path, scope, pin) {
      try { localStorage.setItem(keyFor(path, scope), JSON.stringify(pin)); } catch { /* not remembered; enrol again next time */ }
    },
    clear(path, scope) {
      try { localStorage.removeItem(keyFor(path, scope)); } catch { /* nothing stored */ }
    },
  };
}

export function memoryPinStore(): ServicePinStore {
  const pins = new Map<string, ServicePin>();
  return {
    get: (path, scope) => pins.get(keyFor(path, scope)) ?? null,
    set: (path, scope, pin) => { pins.set(keyFor(path, scope), pin); },
    clear: (path, scope) => { pins.delete(keyFor(path, scope)); },
  };
}
