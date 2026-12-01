/**
 * Wire constants of the console host protocol, taken from the service's own definition
 * (`native/ppm-console-host/protocol/console-host-protocol.ts`, owned by the Rust core) so the
 * viewer cannot drift from it. Only the derived numbers the viewer needs are added here.
 */
export {
  CONSOLE_HOST_PROTOCOL_VERSION, FrameKind, FRAME_LIMITS, LABELS, PATH_BYTE,
  VIDEO_HEADER_BYTES, AUDIO_HEADER_BYTES, VideoCodec, VIDEO_FLAG_KEY, VIDEO_FLAG_RESET, AUDIO_CODEC_OPUS,
  CONFIRM_SURFACE_BYTE, SENSITIVE_SURFACES,
} from "../../../../native/ppm-console-host/protocol/console-host-protocol";
export type * from "../../../../native/ppm-console-host/protocol/console-host-protocol";

export const SEALED_FRAME = {
  /** kind (1) + counter (8). */
  headerBytes: 9,
  /** AES-GCM tag. */
  tagBytes: 16,
  /** A session ends long before this; the margin keeps a nonce from ever repeating. */
  maxCounter: (1n << 62n),
} as const;

/** Bytes backed by a plain ArrayBuffer, the only kind WebCrypto and WebAuthn accept. */
export type Bytes = Uint8Array<ArrayBuffer>;
