// RFC 8291 / RFC 8188 (one aes128gcm record) opened with node:crypto alone, the same steps as the app's Tink
// WebPushHybridDecrypt. Shares no code with ppm-rs.
import { createECDH, createDecipheriv, hkdfSync } from "node:crypto";

export const b64 = (s) => Buffer.from(s, "base64url");
const hkdf = (salt, ikm, info, len) => Buffer.from(hkdfSync("sha256", ikm, salt, info, len));

/** The receiver's keys as the app holds them: private scalar, public point and auth secret, all base64url. */
export function receiver(privateKey, p256dh, auth) {
  const ecdh = createECDH("prime256v1");
  ecdh.setPrivateKey(b64(privateKey));
  const publicKey = b64(p256dh);
  if (!ecdh.getPublicKey().equals(publicKey)) throw new Error("p256dh is not the private key's");
  if (b64(auth).length !== 16) throw new Error("auth is not 16 bytes");
  return { ecdh, publicKey, auth: b64(auth) };
}

export function openWebPush(body, { ecdh, publicKey: receiverPublic, auth }) {
  const salt = body.subarray(0, 16);
  const recordSize = body.readUInt32BE(16);
  const idLen = body[20];
  if (recordSize !== 4096 || idLen !== 65) throw new Error("header: rs=" + recordSize + " idlen=" + idLen);
  const senderPublic = body.subarray(21, 21 + idLen);
  const sealed = body.subarray(21 + idLen);
  if (sealed.length > recordSize) throw new Error("more than one record");
  const shared = ecdh.computeSecret(senderPublic);
  const ikm = hkdf(auth, shared, Buffer.concat([Buffer.from("WebPush: info\0"), receiverPublic, senderPublic]), 32);
  const key = hkdf(salt, ikm, Buffer.from("Content-Encoding: aes128gcm\0"), 16);
  const nonce = hkdf(salt, ikm, Buffer.from("Content-Encoding: nonce\0"), 12);
  const d = createDecipheriv("aes-128-gcm", key, nonce);
  d.setAuthTag(sealed.subarray(sealed.length - 16));
  const record = Buffer.concat([d.update(sealed.subarray(0, sealed.length - 16)), d.final()]);
  let end = record.length;
  while (end > 0 && record[end - 1] === 0) end--;
  if (record[end - 1] !== 0x02) throw new Error("last record is not marked 0x02");
  return record.subarray(0, end - 1);
}

