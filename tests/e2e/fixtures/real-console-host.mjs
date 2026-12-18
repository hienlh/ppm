// The REAL Console Host core (native/ppm-console-host) in developer mode (PROTOCOL.md section 7), for the runs that
// must not trust a stand-in: it speaks the real handshake, session rules and control pipe, on loopback only, with a
// synthetic screen. No service, no SYSTEM, no screen capture and no OS input (dev mode prints input, never injects).
//   exe: ppm-console-host.exe built from branch feat/ppm382-console-host-two-doors (phase 2)
import { spawn } from 'node:child_process';
import { connect, createServer } from 'node:net';
import { mkdirSync } from 'node:fs';
import { createInterface } from 'node:readline';

/** One JSON line to a control pipe, one JSON line back. */
export function controlRequest(pipePath, request, ms = 5000) {
  return new Promise((resolve, reject) => {
    const sock = connect(pipePath);
    let buf = '';
    const timer = setTimeout(() => { sock.destroy(); reject(new Error('control pipe timed out')); }, ms);
    sock.on('connect', () => sock.write(JSON.stringify(request) + '\n'));
    sock.on('data', (d) => {
      buf += d.toString('utf8');
      const nl = buf.indexOf('\n');
      if (nl >= 0) { clearTimeout(timer); sock.destroy(); try { resolve(JSON.parse(buf.slice(0, nl))); } catch (e) { reject(e); } }
    });
    sock.on('error', (e) => { clearTimeout(timer); reject(e); });
  });
}

/**
 * Starts the dev core. `ceiling` is `--admin-unlock`, `peer` is `--peer owner|other`. `controlPipe` is the pipe PPM's
 * test build is pointed at (`<PPM_CONSOLE_HOST_TEST_PIPES>-control`). Returns the page origin, the ready event and a stop().
 */
export async function startRealConsoleHost({ exe, stateRoot, port, ui, pipePrefix, ceiling = 'tailscale-device', peer = 'owner' }) {
  mkdirSync(stateRoot, { recursive: true });
  // Developer mode answers only `admin-unlock` and the passkey-management commands on its control pipe, not `hello` and
  // `status`; PPM needs those, so `<prefix>-control` is the small proxy below and the real core listens on `-realctl`.
  const controlPipe = `${pipePrefix}-realctl`;
  const args = ['dev', '--state', stateRoot, '--port', String(port), '--pipe', `${pipePrefix}-relay`, '--control-pipe', controlPipe,
    '--admin-unlock', ceiling, '--peer', peer, '--screen', 'synthetic', '--codec', 'jpeg'];
  if (ui) args.push('--ui', ui);
  const child = spawn(exe, args, { stdio: ['pipe', 'pipe', 'pipe'], windowsHide: true });
  const events = [];
  let ready;
  createInterface({ input: child.stdout }).on('line', (line) => {
    try { const e = JSON.parse(line); events.push(e); if (e.event === 'ready') ready = e; } catch { /* not an event */ }
  });
  child.stderr.on('data', () => {});
  const end = Date.now() + 20000;
  while (!ready && Date.now() < end && child.exitCode === null) await new Promise((r) => setTimeout(r, 100));
  if (!ready) { try { child.kill(); } catch { /* gone */ } throw new Error('the dev core did not become ready'); }
  const host = {
    origin: `http://localhost:${port}`, ready, events, controlPipe, pid: child.pid,
    control: (request) => controlRequest(controlPipe, request),
    stop: () => { try { child.stdin.write('quit\n'); } catch { /* closed */ } setTimeout(() => { if (child.exitCode === null) child.kill(); }, 1500); },
  };
  return host;
}

/**
 * The control pipe PPM talks to: `hello` and `status` are answered here (what developer mode lacks), and `admin-unlock`
 * is passed to the REAL core, whose answer (the setting in force, `endedSession`) is what PPM gets back and what the
 * next `status` reports. So the setting and the session rules under test are the real service's.
 */
export function startControlProxy({ listenPath, host }) {
  let adminUnlock = host.ready.adminUnlock;
  const answer = async (req) => {
    if (req.cmd === 'hello') return { ok: true, coreVersion: 'dev', protocolVersion: 1, minProtocol: 1, relay: true };
    if (req.cmd === 'status') {
      return { ok: true, mode: 'test', expiresAt: null, runEndsAt: null, direct: { listening: true, url: null }, relay: { enabled: true, pipe: 'x', rights: 'user' },
        session: null, tunnel: null, lockout: { direct: false, relay: false, tunnel: false }, passkeys: { direct: 0, relay: 0, tunnel: 0 }, adminUnlock };
    }
    if (req.cmd === 'admin-unlock') {
      const reply = await controlRequest(host.controlPipe, req);
      if (reply.ok && reply.adminUnlock) adminUnlock = reply.adminUnlock;
      return reply;
    }
    return { ok: false, error: 'unknown command' };
  };
  const server = createServer((sock) => {
    let buf = '';
    sock.on('data', async (d) => {
      buf += d.toString('utf8');
      const nl = buf.indexOf('\n');
      if (nl < 0) return;
      let req = {};
      try { req = JSON.parse(buf.slice(0, nl)); } catch { /* unknown */ }
      sock.end(JSON.stringify(await answer(req).catch((e) => ({ ok: false, error: String(e) }))) + '\n');
    });
    sock.on('error', () => {});
  });
  return new Promise((resolve, reject) => { server.once('error', reject); server.listen(listenPath, () => resolve({ close: () => new Promise((r) => server.close(() => r())) })); });
}
