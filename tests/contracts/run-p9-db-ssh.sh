#!/bin/sh
# Paired SSH tunnel fixtures: TypeScript oracle on PPM_TS_PORT (8375) against Rust on PPM_RS_PORT (8373).
#   PPM_RS_BINARY=<own target>/ppm-server PPM_REFERENCE=<ppm checkout> tests/contracts/run-p9-db-ssh.sh <postgres|mysql> <suite|all> [oracle|paired|check]
# Suites: ssh-driver (424 before install, install, password and key logins, failures, teardown) ssh-agent (the agent method).
# The only external things it touches are ONE disposable sshd container with ONE database container behind it, both started by
# db-driver/ssh-containers.sh, labelled with this run's id and removed by the ids it recorded on every exit, and one ssh-agent
# it starts itself and stops by its saved PID. The servers run in a private network namespace and reach the sshd through unix-socket
# relays (one per server, so each side's open connections to the sshd can be counted), so neither can see the host's loopback.
# Every credential is a scratch value made here: keys, passphrase and password.
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
engine=${1:?postgres|mysql}; want=${2:-all}; mode=${3:-oracle}
repo=$(cd "$(dirname "$0")/../.." && pwd)
here=$repo/tests/contracts/db-driver
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:?set PPM_RS_BINARY}
rust_port=${PPM_RS_PORT:-8373}
ts_port=${PPM_TS_PORT:-8375}
all_suites="ssh-driver ssh-agent"
[ "$want" = all ] && want=$all_suites
# ssh-tls needs a database that serves TLS and a recorder on the last leg: it runs alone, against containers of its own.
tls=0
case "$want" in
ssh-tls) tls=1 ;;
*ssh-tls*) echo "ssh-tls runs alone: it starts different containers" >&2; exit 2 ;;
esac
[ -x "$binary" ] || { echo "no binary" >&2; exit 1; }
"$here/preflight.sh"
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | grep -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done
scratch=$(mktemp -d); chmod 700 "$scratch"
mkdir -p "$scratch/home" "$scratch/sock" "$scratch/state" "$scratch/out" "$scratch/source" "$scratch/web" "$scratch/ssh" "$scratch/ssh-driver"
chmod 700 "$scratch/ssh"
relay_pids=
agent_pid=
tlspriv=
cleanup() {
    for p in $relay_pids $agent_pid; do kill "$p" 2>/dev/null || true; done
    "$here/ssh-containers.sh" stop "$scratch/state" || true
    python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$scratch"
    [ -z "$tlspriv" ] || python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$tlspriv"
}
trap cleanup EXIT
# Scratch keys: one without a passphrase, one with, an RSA one, and one the sshd does not know.
passphrase=$(openssl rand -hex 8)
ssh-keygen -q -t ed25519 -N '' -C ppm-fixture -f "$scratch/ssh/id_ed25519"
ssh-keygen -q -t ed25519 -N "$passphrase" -C ppm-fixture-pass -f "$scratch/ssh/id_ed25519_pass"
ssh-keygen -q -t rsa -b 2048 -N '' -C ppm-fixture-rsa -f "$scratch/ssh/id_rsa"
ssh-keygen -q -t ed25519 -N '' -C ppm-fixture-stranger -f "$scratch/ssh/id_unauthorized"
cat "$scratch/ssh/id_ed25519.pub" "$scratch/ssh/id_ed25519_pass.pub" "$scratch/ssh/id_rsa.pub" > "$scratch/ssh/authorized"
chmod 600 "$scratch"/ssh/id_*
tlsdir=
if [ "$tls" = 1 ]; then
    # Throwaway CAs and a server certificate that names db.fixture.test and nothing else (the sshd container resolves it to
    # itself): a client that verifies the tunnel's own 127.0.0.1 or `localhost` finds no match. The CAs' certificates go to the
    # sandbox as the SSL tab's files; the server's key goes only to the database container.
    tlspriv=$(mktemp -d); chmod 700 "$tlspriv"; tlsdir=$tlspriv/db; mkdir -p "$tlsdir" "$scratch/ssh-tls"
    (cd "$tlspriv" &&
        for ca in ca ca2; do
            openssl genrsa -out "$ca.key" 2048 2>/dev/null
            openssl req -x509 -new -key "$ca.key" -sha256 -days 2 -subj "/CN=ppm-rs ssh-tls fixture $ca" -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign -out "$ca.pem" 2>/dev/null
        done
        openssl genrsa -out server.key 2048 2>/dev/null
        openssl req -new -key server.key -subj /CN=ppm-fixture-db -out server.csr 2>/dev/null
        printf 'subjectAltName=DNS:db.fixture.test\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\nkeyUsage=digitalSignature,keyEncipherment\n' > server.ext
        openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -sha256 -days 2 -extfile server.ext -out server.crt 2>/dev/null
        cp ca.pem server.crt server.key "$tlsdir/"; chmod 644 "$tlsdir"/*; chmod 755 "$tlsdir"
        cp ca.pem ca2.pem "$scratch/ssh-tls/"; chmod 644 "$scratch/ssh-tls"/*)
fi
"$here/ssh-containers.sh" start "$engine" "$scratch/state" "$scratch/ssh/authorized" $tlsdir
. "$scratch/state/ssh.env"
if [ "$tls" = 1 ]; then
    # The recorder's lines (stdout of the sshd container; sshd itself logs to stderr), followed into a file the sandbox reads.
    docker logs -f "$CID" 2>/dev/null > "$scratch/final.events" &
    relay_pids="$relay_pids $!"
fi
db_port=$(sed -n 's/^PORT=//p' "$scratch/state/$engine.env")
db_password=$(sed -n 's/^PASSWORD=//p' "$scratch/state/$engine.env")
db_image=$(sed -n 's/^IMAGE=//p' "$scratch/state/$engine.env")
printf '{"engine":"%s","port":%s,"password":"%s","image":"%s"}\n' "$engine" "$db_port" "$db_password" "$db_image" > "$scratch/db.json"
printf '{"user":"%s","nofwdUser":"nofwd","password":"%s","passphrase":"%s","relayTs":15022,"relayRs":15023}\n' "$SSH_USER" "$SSH_PASSWORD" "$passphrase" > "$scratch/ssh.json"
chmod 600 "$scratch/db.json" "$scratch/ssh.json"
# One agent of our own, holding the unprotected key: the agent suite points both servers at it.
ssh-agent -D -a "$scratch/ssh/agent.sock" >/dev/null 2>&1 &
agent_pid=$!
for i in $(seq 1 50); do [ -S "$scratch/ssh/agent.sock" ] && break; sleep 0.1; done
SSH_AUTH_SOCK="$scratch/ssh/agent.sock" ssh-add -q "$scratch/ssh/id_ed25519"
python3 "$here/relay.py" unix2tcp "$scratch/sock/db.sock" "$db_port" & relay_pids="$relay_pids $!"
python3 "$here/relay.py" unix2tcp "$scratch/sock/ssh-ts.sock" "$SSH_PORT" "$scratch/ssh-ts.count" & relay_pids="$relay_pids $!"
python3 "$here/relay.py" unix2tcp "$scratch/sock/ssh-rs.sock" "$SSH_PORT" "$scratch/ssh-rs.count" & relay_pids="$relay_pids $!"
for i in $(seq 1 50); do [ -S "$scratch/sock/db.sock" ] && [ -S "$scratch/sock/ssh-ts.sock" ] && [ -S "$scratch/sock/ssh-rs.sock" ] && break; sleep 0.1; done
git -C "$reference" archive b22b8718a85105537545ea20077409a2586a75a9 src packages package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web"
echo '<!doctype html>' > "$scratch/web/index.html"
# The drivers are installed the way PPM would, from the pinned packages, but without the network: bundled once here. MySQL's is
# placed before the servers start (it is not the driver under test); SSH's waits in ssh-driver/ for the suite's own install step.
(cd "$reference" && bun build node_modules/mysql2/promise.js --target bun --format esm --outfile "$scratch/mysql-driver.js" >/dev/null)
sha=$(sha256sum "$scratch/mysql-driver.js" | cut -d' ' -f1)
bytes=$(stat -c %s "$scratch/mysql-driver.js")
(cd "$reference" && bun build node_modules/ssh2/lib/index.js --target bun --format esm --external cpu-features --outfile "$scratch/ssh2-driver.js" >/dev/null)
ssha=$(sha256sum "$scratch/ssh2-driver.js" | cut -d' ' -f1)
sbytes=$(stat -c %s "$scratch/ssh2-driver.js")
cp "$scratch/ssh2-driver.js" "$scratch/ssh-driver/driver-$(echo "$ssha" | cut -c1-12).js"
printf '{"id":"ssh","package":"ssh2","version":"1.17.0","file":"driver-%s.js","sha256":"%s","bytes":%s,"installedAt":"2026-01-01T00:00:00.000Z"}\n' "$(echo "$ssha" | cut -c1-12)" "$ssha" "$sbytes" > "$scratch/ssh-driver/driver.json"
status=0
for suite in $want; do
    echo "=== $engine/$suite ($mode)"
    rm -rf "$scratch/reference" "$scratch/rust"
    mkdir -p "$scratch/reference" "$scratch/rust"
    if [ "$engine" = mysql ]; then
        d=$scratch/reference/db-drivers/mysql; mkdir -p "$d"
        cp "$scratch/mysql-driver.js" "$d/driver-$(echo "$sha" | cut -c1-12).js"
        printf '{"id":"mysql","package":"mysql2","version":"3.24.4","file":"driver-%s.js","sha256":"%s","bytes":%s,"installedAt":"2026-01-01T00:00:00.000Z"}\n' "$(echo "$sha" | cut -c1-12)" "$sha" "$bytes" > "$d/driver.json"
    fi
    set --
    # Only the agent suite has an agent for the servers to find; every other suite proves there is none.
    [ "$suite" = ssh-agent ] && set -- --setenv SSH_AUTH_SOCK /scratch/ssh/agent.sock
    bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
        --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
        --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
        --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
        --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$reference/node_modules" /node_modules --ro-bind "$scratch/web" /oracle/dist/web \
        --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
        --ro-bind "$here" /contracts/db-driver --ro-bind "$repo/scripts/converters" /oracle/scripts/converters \
        --ro-bind "$scratch/web" /app/dist/web --ro-bind "$repo/src" /app/src --ro-bind "$repo/packages" /app/packages --ro-bind "$repo/scripts" /app/scripts --ro-bind "$reference/node_modules" /app/node_modules \
        --chdir /oracle \
        --setenv SHELL /bin/bash --setenv PATH /tools:/usr/bin --setenv HOME /scratch/home --setenv USER "$(id -un)" \
        --setenv PPM_RS_PORT "$rust_port" --setenv PPM_TS_PORT "$ts_port" --setenv PPM_HOME /scratch/reference --setenv PPM_RS_HOME /scratch/rust \
        --setenv DB_RELAY_PORT 15432 \
        "$@" /bin/sh -ec '
        python3 /contracts/db-driver/relay.py tcp2unix $DB_RELAY_PORT /scratch/sock/db.sock &
        r1=$!
        python3 /contracts/db-driver/relay.py tcp2unix 15022 /scratch/sock/ssh-ts.sock &
        r2=$!
        python3 /contracts/db-driver/relay.py tcp2unix 15023 /scratch/sock/ssh-rs.sock &
        r3=$!
        bun src/server/index.ts __serve__ $PPM_TS_PORT 127.0.0.1 >/scratch/reference.log 2>&1 &
        old=$!
        cd /app
        /tools/ppm-server >/scratch/rust.log 2>&1 &
        new=$!
        trap "kill $old $new $r1 $r2 $r3 2>/dev/null || true" EXIT
        for i in $(seq 1 150); do
          if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
          sleep 0.2
        done
        cd /oracle
        bun /contracts/db-driver/harness.mjs '"$engine $suite $mode"'
      ' || status=1
    if [ "$mode" = oracle ]; then cp "$scratch"/out/*.json "$here/oracle/" 2>/dev/null || true; fi
    [ "$status" = 0 ] || { tail -n 20 "$scratch/reference.log" "$scratch/rust.log" 2>/dev/null | cut -c1-300 || true; }
done
exit $status
