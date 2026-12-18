// A stand-in Console Host that speaks PPM's protocol (native/ppm-console-host/protocol/PROTOCOL.md), for the end-to-end
// runs: no service, no SYSTEM, no screen capture and no OS input. It is two things:
//   - the CONTROL PIPE `<prefix>-control` (hello, status, admin-unlock, off), served on a real named pipe so the
//     scratch PPM (a build with the console-host-test-pipes feature) talks to it exactly as it talks to the service;
//   - the DIRECT door's WebSocket, handed to Playwright (`socketHandler`): the real handshake (ECDH P-256, HKDF,
//     AES-256-GCM, the signed static key) and a session that carries no picture.
// `noDirect: true`: the service's own address is not reachable (a device off the tailnet).
// `old: true` is a service older than the admin-unlock setting: no `adminUnlock` in status, no `relay.rights`, and
// `admin-unlock` is an unknown command.
import { createServer } from 'node:net';
import { createECDH, createHash, createCipheriv, createDecipheriv, generateKeyPairSync, hkdfSync, randomBytes, sign } from 'node:crypto';

const b64u = (b) => Buffer.from(b).toString('base64url');
const unb64u = (s) => Buffer.from(s, 'base64url');
const LABEL = (s) => Buffer.concat([Buffer.from(s, 'ascii'), Buffer.from([0])]);

export function startFakeConsoleHost({ prefix, origin, ceiling = 'passkey', preference = 'passkey', old = false, noDirect = false, deviceName = 'e2e-phone' }) {
  const state = { ceiling, preference, old };
  const log = { control: [], viewer: [], signedInAs: [], passkeyAttempts: 0 };
  const effective = () => (state.ceiling === 'tailscale-device' && state.preference === 'tailscale-device' ? 'tailscale-device' : 'passkey');
  const view = () => ({ ceiling: state.ceiling, preference: state.preference, effective: effective() });
  const status = () => ({
    ok: true, mode: 'real', expiresAt: null, runEndsAt: null,
    direct: noDirect ? { listening: false, url: null } : { listening: true, url: origin },
    relay: state.old ? { enabled: true, pipe: 'x' } : { enabled: true, pipe: 'x', rights: 'user' },
    session: null, tunnel: null, lockout: { direct: false, relay: false, tunnel: false }, passkeys: { direct: 0, relay: 0, tunnel: 0 },
    ...(state.old ? {} : { adminUnlock: view() }),
  });
  const answer = (req) => {
    log.control.push(req.cmd === 'admin-unlock' ? `admin-unlock:${req.mode}` : String(req.cmd));
    switch (req.cmd) {
      case 'hello': return { ok: true, coreVersion: '2.0.0-fake', uiVersion: '2.0.0-fake', protocolVersion: 1, minProtocol: 1, relay: true };
      case 'status': return status();
      case 'admin-unlock': {
        if (state.old || (req.mode !== 'passkey' && req.mode !== 'tailscale-device')) return { ok: false, error: 'unknown command' };
        state.preference = req.mode;
        return { ok: true, adminUnlock: view(), endedSession: false };
      }
      case 'off': return { ok: true };
      default: return { ok: false, error: 'unknown command' };
    }
  };
  const pipe = createServer((sock) => {
    let buf = '';
    sock.on('data', (d) => {
      buf += d.toString('utf8');
      const nl = buf.indexOf('\n');
      if (nl < 0) return;
      let req = {};
      try { req = JSON.parse(buf.slice(0, nl)); } catch { /* answered as unknown */ }
      sock.end(`${JSON.stringify(answer(req))}\n`);
    });
    sock.on('error', () => {});
  });

  // ---- the direct door's protocol ------------------------------------------------------------------------------------
  const { privateKey: staticKey, publicKey: staticPub } = generateKeyPairSync('ec', { namedCurve: 'P-256' });
  const staticRaw = (() => { const jwk = staticPub.export({ format: 'jwk' }); return Buffer.concat([Buffer.from([4]), unb64u(jwk.x), unb64u(jwk.y)]); })();

  function socketHandler(socket) {
    const rec = { messages: [], closed: false };
    log.viewer.push(rec);
    socket.onClose(() => { rec.closed = true; });
    let keys = null;
    let sendCounter = 0n;
    let recvCounter = 0n;
    const seal = (kind, plain) => {
      const ctr = Buffer.alloc(8); ctr.writeBigUInt64BE(sendCounter++);
      const c = createCipheriv('aes-256-gcm', keys.s2c, Buffer.concat([Buffer.alloc(4), ctr]));
      c.setAAD(Buffer.from([kind]));
      const ct = Buffer.concat([c.update(plain), c.final()]);
      return Buffer.concat([Buffer.from([kind]), ctr, ct, c.getAuthTag()]);
    };
    const sendJson = (m) => socket.send(seal(0x10, Buffer.from(JSON.stringify(m))));
    const open = (frame) => {
      const kind = frame[0]; const ctr = frame.subarray(1, 9);
      if (ctr.readBigUInt64BE() !== recvCounter++) throw new Error('bad counter');
      const d = createDecipheriv('aes-256-gcm', keys.c2s, Buffer.concat([Buffer.alloc(4), ctr]));
      d.setAAD(Buffer.from([kind]));
      d.setAuthTag(frame.subarray(frame.length - 16));
      return JSON.parse(Buffer.concat([d.update(frame.subarray(9, frame.length - 16)), d.final()]).toString('utf8'));
    };
    const offered = () => effective() === 'tailscale-device' && !state.old;
    const session = () => ({
      t: 'session', sessionId: b64u(randomBytes(16)), path: 'direct', passkeyId: null, auth: 'tailscale-device', device: deviceName,
      capped: false, control: false,
      displays: [{ id: '\\\\.\\DISPLAY1', label: 'Display 1', primary: true, x: 0, y: 0, width: 1280, height: 720 }], display: 0,
      caps: { codecs: ['jpeg'], audio: false, clipboard: false, privacy: false, sas: true, cursor: false, enrollCode: false, confirm: false, lock: false },
      quality: { tier: 'balanced', fps: 30 }, expiresAt: Date.now() + 8 * 3600_000, coreVersion: '2.0.0-fake', uiVersion: '2.0.0-fake',
    });
    socket.onMessage((raw) => {
      const frame = Buffer.from(raw);
      try {
        if (frame[0] === 0x01) {
          const hello = JSON.parse(frame.subarray(1).toString('utf8'));
          if (hello.t !== 'hello' || hello.path !== 'direct') return socket.close();
          const eph = createECDH('prime256v1'); eph.generateKeys();
          const serviceEph = eph.getPublicKey(); const clientEph = unb64u(hello.clientEph); const nonce = randomBytes(32);
          const th = createHash('sha256').update(Buffer.concat([LABEL('ppm-console-host/1 transcript'), Buffer.from([1]), clientEph, serviceEph, staticRaw, nonce])).digest();
          const staticSig = sign('sha256', Buffer.concat([LABEL('ppm-console-host/1 static-sig'), th]), { key: staticKey, dsaEncoding: 'ieee-p1363' });
          const shared = eph.computeSecret(clientEph);
          keys = { c2s: Buffer.from(hkdfSync('sha256', shared, th, 'ppm-console-host/1 c2s', 32)), s2c: Buffer.from(hkdfSync('sha256', shared, th, 'ppm-console-host/1 s2c', 32)) };
          const challenge = { t: 'challenge', v: 1, serviceEph: b64u(serviceEph), serviceStatic: b64u(staticRaw), staticSig: b64u(staticSig), nonce: b64u(nonce),
            rpId: new URL(origin).hostname, origin, active: false, coreVersion: '2.0.0-fake', ...(offered() ? { tailscaleDevice: true } : {}) };
          socket.send(Buffer.concat([Buffer.from([0x01]), Buffer.from(JSON.stringify(challenge))]));
          rec.offered = offered();
          return;
        }
        const m = open(frame);
        rec.messages.push(m.t);
        if (m.t === 'auth-tailscale') {
          if (!offered()) { sendJson({ t: 'bye', reason: 'protocol' }); return; }
          log.signedInAs.push(deviceName);
          sendJson(session());
          sendJson({ t: 'surface', kind: 'desktop', desktop: 'Default' });
        } else if (m.t === 'auth') { log.passkeyAttempts++; sendJson({ t: 'bye', reason: 'auth-unknown-credential' }); }
        else if (m.t === 'control') sendJson({ t: 'control', enabled: m.enabled });
        else if (m.t === 'ping') sendJson({ t: 'pong', n: m.n });
      } catch (e) { rec.error = String(e); socket.close(); }
    });
  }

  return {
    state, log, socketHandler,
    listen: () => new Promise((resolve, reject) => { pipe.once('error', reject); pipe.listen(`${prefix}-control`, resolve); }),
    close: () => new Promise((r) => pipe.close(() => r())),
  };
}
