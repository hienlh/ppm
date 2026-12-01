#!/usr/bin/env python3
"""Gives the TLS container of a run the certificate of a named scenario, on request of the sandboxed harness.

  tls-control.py apply <state-dir> <private-cert-dir> <engine> <scenario>
  tls-control.py serve <state-dir> <private-cert-dir> <engine> <unix-socket>

`serve` answers one line per request on the unix socket: `cert <scenario>` -> `ok` or `error: ...`. Only the scenarios
tls-containers.sh / certs.sh know are accepted, and only the container recorded in <state-dir>/<engine>-tls.env is touched.
A change is confirmed from the host with a TLS handshake straight to the container (the fingerprint must be the scenario's),
so a suite never runs against the previous certificate.
"""
import asyncio, os, subprocess, sys, time

SCENARIOS = ("good", "dnsonly", "wronghost", "expired", "clientauth","selfsigned", "selfsigned-leaf", "selfsigned-wronghost", "selfsigned-expired", "selfsigned-clientauth")
SHORT_LIVED = ("expired", "selfsigned-expired")

def read_env(state, engine, role="tls"):
    env = {}
    with open(os.path.join(state, f"{engine}-{role}.env")) as f:
        for line in f:
            k, _, v = line.rstrip("\n").partition("=")
            env[k] = v
    return env

def docker(*args, stdin=None, check=True):
    r = subprocess.run(["docker", *args], input=stdin, capture_output=True, timeout=60, env={k: v for k, v in os.environ.items() if k != "NOTIFY_SOCKET"})
    if check and r.returncode != 0:
        raise RuntimeError(f"docker {args[0]} failed: {r.stderr.decode(errors='replace')[:200]}")
    return r

def fingerprint(path_or_bytes, is_bytes=False):
    r = subprocess.run(["openssl", "x509", "-noout", "-fingerprint", "-sha256"] + ([] if is_bytes else ["-in", path_or_bytes]),
                       input=path_or_bytes if is_bytes else None, capture_output=True, timeout=20)
    return r.stdout.decode().strip()

def served_fingerprint(engine, port):
    start = "postgres" if engine == "postgres" else "mysql"
    s = subprocess.run(["openssl", "s_client", "-starttls", start, "-connect", f"127.0.0.1:{port}"], input=b"", capture_output=True, timeout=20)
    pem = s.stdout.decode(errors="replace")
    a, b = pem.find("-----BEGIN CERTIFICATE-----"), pem.find("-----END CERTIFICATE-----")
    if a < 0 or b < 0:
        return ""
    return fingerprint(pem[a:b + len("-----END CERTIFICATE-----")].encode(), is_bytes=True)

def mint_expiring(priv, scenario, seconds=6):
    """Re-sign an `expired` scenario's certificate so that it is valid when the server loads it and over `seconds` later.
    A self-signed one is also copied to the public directory (TLS_PUBLIC_DIR), where a suite reads it as the SSL tab's CA file."""
    fmt = "%Y%m%d%H%M%SZ"
    now = time.time()
    nb, na = time.strftime(fmt, time.gmtime(now - 3600)), time.strftime(fmt, time.gmtime(now + seconds))
    signer = ["-signkey", scenario + ".key"] if scenario.startswith("selfsigned") else ["-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial"]
    r = subprocess.run(["openssl", "x509", "-req", "-in", scenario + ".csr", *signer, "-sha256", "-not_before", nb, "-not_after", na,
                        "-extfile", scenario + ".ext", "-out", scenario + ".crt"], cwd=priv, capture_output=True, timeout=20)
    if r.returncode != 0:
        raise RuntimeError("could not sign the expiring certificate")
    pub = os.environ.get("TLS_PUBLIC_DIR")
    if pub and scenario.startswith("selfsigned"):
        with open(os.path.join(priv, scenario + ".crt"), "rb") as f, open(os.path.join(pub, scenario + ".crt"), "wb") as g:
            g.write(f.read())
        os.chmod(os.path.join(pub, scenario + ".crt"), 0o644)
    return now + seconds

def apply(state, priv, engine, scenario):
    if scenario not in SCENARIOS:
        raise RuntimeError(f"unknown scenario {scenario}")
    expires = mint_expiring(priv, scenario) if scenario in SHORT_LIVED else None
    env = read_env(state, engine)
    cid, port, password = env["CID"], env["PORT"], env["PASSWORD"]
    crt, key = os.path.join(priv, scenario + ".crt"), os.path.join(priv, scenario + ".key")
    docker("exec", "-i", "-u", "0", cid, "sh", "-c", "mkdir -p /tls && cat > /tls/server.crt && chmod 644 /tls/server.crt", stdin=open(crt, "rb").read())
    docker("exec", "-i", "-u", "0", cid, "sh", "-c", "cat > /tls/server.key && chmod 600 /tls/server.key", stdin=open(key, "rb").read())
    if engine == "postgres":
        docker("exec", "-u", "0", cid, "chown", "-R", "70:70", "/tls")
        stmts = ["ALTER SYSTEM SET ssl_cert_file = '/tls/server.crt'", "ALTER SYSTEM SET ssl_key_file = '/tls/server.key'",
                 "ALTER SYSTEM SET ssl = on", "SELECT pg_reload_conf()"]
        docker("exec", "-e", f"PGPASSWORD={password}", cid, "psql", "-U", "postgres", "-h", "127.0.0.1", "-q",
               *[x for st in stmts for x in ("-c", st)])
    else:
        # MySQL checks the chain when it loads: its CA file is the authority that signed the certificate, or the certificate itself.
        ca = os.path.join(priv, scenario + ".crt") if scenario.startswith("selfsigned") else os.path.join(priv, "ca.pem")
        docker("exec", "-i", "-u", "0", cid, "sh", "-c", "cat > /tls/ca.pem && chmod 644 /tls/ca.pem", stdin=open(ca, "rb").read())
        docker("exec", "-u", "0", cid, "chown", "-R", "999:999", "/tls")
        docker("exec", "-e", f"MYSQL_PWD={password}", cid, "mysql", "-uroot", "-h", "127.0.0.1", "--get-server-public-key", "-e", "ALTER INSTANCE RELOAD TLS")
    want = fingerprint(crt)
    deadline = time.time() + 15
    while time.time() < deadline:
        if served_fingerprint(engine, port) == want:
            if expires and time.time() < expires + 1:
                time.sleep(expires + 1 - time.time())
            return
        time.sleep(0.3)
    raise RuntimeError(f"the container did not start serving the {scenario} certificate")

async def serve(state, priv, engine, sock):
    async def handle(r, w):
        try:
            line = (await r.readline()).decode().strip()
            verb, _, arg = line.partition(" ")
            if verb != "cert":
                w.write(b"error: unknown request\n")
            else:
                await asyncio.get_running_loop().run_in_executor(None, apply, state, priv, engine, arg)
                w.write(b"ok\n")
        except Exception as e:  # reported to the harness, never a stack with paths
            w.write(f"error: {e}\n".encode())
        await w.drain()
        w.close()
    if os.path.exists(sock):
        os.unlink(sock)
    server = await asyncio.start_unix_server(handle, sock)
    os.chmod(sock, 0o600)
    async with server:
        await server.serve_forever()

if __name__ == "__main__":
    cmd, state, priv, engine, last = sys.argv[1:6]
    if cmd == "apply":
        apply(state, priv, engine, last)
        print("ok")
    else:
        asyncio.run(serve(state, priv, engine, last))
