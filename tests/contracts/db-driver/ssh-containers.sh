#!/bin/sh
# A disposable sshd and the database behind it, for the SSH tunnel fixtures. Everything is started by this script, labelled with
# this run's own id, and removed by the id it recorded: nothing else on the machine is listed, stopped or removed.
#   ssh-containers.sh start <postgres|mysql> <state-dir> <authorized-keys-file> [tls-dir]   -> <state-dir>/ssh.env and <state-dir>/<engine>.env
#     With a tls-dir (ca.pem, server.crt, server.key) the database serves TLS on port <inner>+1 and a recorder (final-leg-relay.py)
#     takes <inner> inside the sshd container, so what the SSH server sends to the database is read off the wire; the sshd
#     container also resolves db.fixture.test to its own loopback, the one name the server certificate carries.
#   ssh-containers.sh stop  <state-dir>                                           -> removes every container and image recorded there
# The database shares the sshd container's network namespace, so `localhost:5432` (or 3306) is what the SSH server sees and the
# database has no address of its own: it is reached through the tunnel, or through the one loopback port published on the sshd
# container for the fixtures' own admin access. No volume is created; the credentials are scratch values made here.
set -eu
label=ppm-rs-p9h3.ssh-fixture
here=$(cd "$(dirname "$0")" && pwd)
# free_port <ports to skip>: the first loopback port in the scratch range that nothing listens on and the caller has not tried.
free_port() {
    for p in $(seq "${PPM_DB_PORT_FROM:-18713}" "${PPM_DB_PORT_TO:-18753}"); do
        case " $1 " in *" $p "*) continue ;; esac
        ss -Hltn "sport = :$p" | grep -q . || { echo "$p"; return; }
    done
    echo "no free scratch port" >&2; exit 1
}
case "${1:-}" in
start)
    engine=${2:?engine}; dir=${3:?state dir}; keys=${4:?authorized keys file}; tls=${5:-}
    mkdir -p "$dir"
    run=$(date +%s)-$(openssl rand -hex 3)
    # A start that fails halfway removes the containers it made, by their exact names; the image goes with `stop`.
    undo() {
        [ "$?" -eq 0 ] && return
        for n in "ppm-rs-p9h3-$engine-$run" "ppm-rs-p9h3-sshd-$run"; do
            [ "$(docker inspect -f "{{index .Config.Labels \"$label\"}}" "$n" 2>/dev/null)" = "$run" ] && docker rm -f "$n" >/dev/null 2>&1 || true
        done
    }
    trap undo EXIT
    ssh_password=$(openssl rand -hex 10)
    db_password=$(openssl rand -hex 12)
    case "$engine" in
    postgres) image=${PPM_PG_IMAGE:-postgres:17-alpine}; inner=5432 ;;
    mysql) image=${PPM_MYSQL_IMAGE:-mysql:8.4}; inner=3306 ;;
    *) echo "unknown engine $engine" >&2; exit 2 ;;
    esac
    # The sshd image: Alpine plus its own openssh-server, built here and removed with the rest.
    image_id=$(printf 'FROM alpine:latest\nRUN apk add --no-cache openssh-server python3\n' | docker build -q --label "$label=$run" -t "ppm-rs-p9h3-sshd:$run" -)
    printf 'IMAGE_ID=%s\nIMAGE_TAG=ppm-rs-p9h3-sshd:%s\nRUN=%s\n' "$image_id" "$run" "$run" > "$dir/ssh-image.env"
    chmod 600 "$dir/ssh-image.env"
    authorized=$(cat "$keys")
    # `tester` logs in by password or key; `nofwd` by password and may not forward ports.
    relay_up=; [ -n "$tls" ] && relay_up=$((inner+1))
    start_sshd() { sshd_cid=$(docker create --name "ppm-rs-p9h3-sshd-$run" --label "$label=$run" --memory 256m --cpus 1 --pids-limit 256 \
        ${tls:+--add-host db.fixture.test:127.0.0.1} \
        -p "127.0.0.1:$ssh_port:22" -p "127.0.0.1:$db_port:$inner" \
        -e SSH_PASSWORD="$ssh_password" -e AUTHORIZED_KEYS="$authorized" -e INNER="$inner" -e RELAY_UP="$relay_up" -e DBPW="$db_password" "$image_id" sh -ec '
            ssh-keygen -A >/dev/null
            for u in tester nofwd; do adduser -D -s /bin/sh $u; echo "$u:$SSH_PASSWORD" | chpasswd 2>/dev/null; done
            mkdir -p /etc/ssh/authorized; printf "%s\n" "$AUTHORIZED_KEYS" > /etc/ssh/authorized/tester; chmod 644 /etc/ssh/authorized/tester
            cat > /etc/ssh/sshd_config.ppm <<EOF
Port 22
HostKey /etc/ssh/ssh_host_ed25519_key
HostKey /etc/ssh/ssh_host_rsa_key
PasswordAuthentication yes
KbdInteractiveAuthentication no
PubkeyAuthentication yes
AuthorizedKeysFile /etc/ssh/authorized/%u
PermitRootLogin no
UsePAM no
AllowTcpForwarding yes
# The fixtures log in wrongly on purpose, many times from one address: neither the per-source penalty nor the start limit applies.
PerSourcePenalties no
MaxStartups 200:100:400
MaxAuthTries 6
LogLevel VERBOSE
Match User nofwd
    AllowTcpForwarding no
EOF
            if [ -n "$RELAY_UP" ]; then python3 /relay.py "$INNER" "$RELAY_UP" "$DBPW" & fi
            exec /usr/sbin/sshd -D -e -f /etc/ssh/sshd_config.ppm') || return 1
        if [ -n "$tls" ]; then docker cp "$here/final-leg-relay.py" "$sshd_cid:/relay.py" >/dev/null || return 1; fi
        docker start "$sshd_cid" >/dev/null || return 1
        echo "$sshd_cid"; }
    # A port Docker already holds (a stale allocation `ss` cannot see) is skipped: try the next pair.
    attempt=0; tried=
    while :; do
        ssh_port=$(free_port "$tried"); tried="$tried $ssh_port"
        db_port=$(free_port "$tried"); tried="$tried $db_port"
        if sshd_cid=$(start_sshd 2>"$dir/run.err"); then break; fi
        if grep -q "port is already allocated" "$dir/run.err" && [ "$attempt" -lt 8 ]; then
            docker rm -f "ppm-rs-p9h3-sshd-$run" >/dev/null 2>&1 || true
            attempt=$((attempt+1)); continue
        fi
        cat "$dir/run.err" >&2; exit 1
    done
    rm -f "$dir/run.err"
    printf 'CID=%s\nNAME=ppm-rs-p9h3-sshd-%s\nRUN=%s\nSSH_PORT=%s\nDB_PORT=%s\nSSH_USER=tester\nSSH_PASSWORD=%s\n' "$sshd_cid" "$run" "$run" "$ssh_port" "$db_port" "$ssh_password" > "$dir/ssh.env"
    chmod 600 "$dir/ssh.env"
    # With TLS the database listens one port above and the recorder owns the port the SSH server is asked for.
    case "$engine" in
    postgres)
        if [ -n "$tls" ]; then
            # The key must be 0600 and the postgres user's: fixed up as root before the image's own entrypoint drops privileges.
            cid=$(docker create --name "ppm-rs-p9h3-$engine-$run" --label "$label=$run" --network "container:$sshd_cid" --memory 1g --pids-limit 512 \
                --tmpfs /var/lib/postgresql/data:rw,size=1g -e POSTGRES_PASSWORD="$db_password" --entrypoint sh "$image" -ec \
                'chown 70:70 /tls/server.key; chmod 600 /tls/server.key; exec docker-entrypoint.sh postgres -c fsync=off -c max_connections=60 -c port='"$relay_up"' -c ssl=on -c ssl_cert_file=/tls/server.crt -c ssl_key_file=/tls/server.key')
            docker cp "$tls" "$cid:/tls" >/dev/null; docker start "$cid" >/dev/null
            ready="docker exec $cid pg_isready -h 127.0.0.1 -p $relay_up -U postgres"
        else
            cid=$(docker run -d --name "ppm-rs-p9h3-$engine-$run" --label "$label=$run" --network "container:$sshd_cid" --memory 1g --pids-limit 512 \
                --tmpfs /var/lib/postgresql/data:rw,size=1g -e POSTGRES_PASSWORD="$db_password" "$image" -c fsync=off -c max_connections=60)
            ready="docker exec $cid pg_isready -h 127.0.0.1 -U postgres"
        fi ;;
    mysql)
        if [ -n "$tls" ]; then
            cid=$(docker create --name "ppm-rs-p9h3-$engine-$run" --label "$label=$run" --network "container:$sshd_cid" --memory 1g --pids-limit 512 \
                --tmpfs /var/lib/mysql:rw,size=1g -e MYSQL_ROOT_PASSWORD="$db_password" "$image" --max-connections=60 --skip-log-bin \
                --port=$relay_up --ssl-ca=/tls/ca.pem --ssl-cert=/tls/server.crt --ssl-key=/tls/server.key)
            docker cp "$tls" "$cid:/tls" >/dev/null; docker start "$cid" >/dev/null
            ready="docker exec $cid mysqladmin ping -h 127.0.0.1 -P $relay_up -uroot -p$db_password --silent"
        else
            cid=$(docker run -d --name "ppm-rs-p9h3-$engine-$run" --label "$label=$run" --network "container:$sshd_cid" --memory 1g --pids-limit 512 \
                --tmpfs /var/lib/mysql:rw,size=1g -e MYSQL_ROOT_PASSWORD="$db_password" "$image" --max-connections=60 --skip-log-bin)
            ready="docker exec $cid mysqladmin ping -h 127.0.0.1 -uroot -p$db_password --silent"
        fi ;;
    esac
    printf 'CID=%s\nNAME=ppm-rs-p9h3-%s-%s\nRUN=%s\nIMAGE=%s\nPORT=%s\nPASSWORD=%s\n' "$cid" "$engine" "$run" "$run" "$image" "$db_port" "$db_password" > "$dir/$engine.env"
    chmod 600 "$dir/$engine.env"
    ok=0
    for i in $(seq 1 120); do
        if $ready >/dev/null 2>&1; then ok=$((ok+1)); [ "$ok" -ge 3 ] && break; else ok=0; fi
        sleep 1
    done
    [ "$ok" -ge 3 ] || { echo "$engine container did not become ready" >&2; docker logs "$cid" 2>&1 | tail -5 >&2; exit 1; }
    for i in $(seq 1 50); do ssh-keyscan -p "$ssh_port" 127.0.0.1 2>/dev/null | grep -q . && break; sleep 0.2; done
    ssh-keyscan -p "$ssh_port" 127.0.0.1 2>/dev/null | grep -q . || { echo "sshd did not answer" >&2; docker logs "$sshd_cid" 2>&1 | tail -5 >&2; exit 1; }
    echo "$engine behind sshd $ssh_port, database published on 127.0.0.1:$db_port (containers $run)"
    ;;
stop)
    dir=${2:?state dir}
    # The database first: it lives in the sshd container's namespace.
    for f in "$dir"/postgres.env "$dir"/mysql.env "$dir"/ssh.env; do
        [ -f "$f" ] || continue
        cid=$(sed -n 's/^CID=//p' "$f"); run=$(sed -n 's/^RUN=//p' "$f")
        [ -n "$cid" ] || continue
        # Only a container this run labelled is ever removed.
        if [ "$(docker inspect -f "{{index .Config.Labels \"$label\"}}" "$cid" 2>/dev/null)" = "$run" ]; then
            docker rm -f "$cid" >/dev/null && echo "removed $cid"
        fi
        rm -f "$f"
    done
    if [ -f "$dir/ssh-image.env" ]; then
        id=$(sed -n 's/^IMAGE_ID=//p' "$dir/ssh-image.env"); run=$(sed -n 's/^RUN=//p' "$dir/ssh-image.env")
        if [ -n "$id" ] && [ "$(docker image inspect -f "{{index .Config.Labels \"$label\"}}" "$id" 2>/dev/null)" = "$run" ]; then
            docker rmi "$id" >/dev/null 2>&1 && echo "removed image $id" || true
        fi
        rm -f "$dir/ssh-image.env"
    fi
    ;;
*) echo "usage: $0 start <postgres|mysql> <dir> <authorized-keys-file> | stop <dir>" >&2; exit 2 ;;
esac
