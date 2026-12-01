#!/bin/sh
# Disposable database containers for the TLS fixtures: per engine one that can serve TLS (its certificate is swapped
# by tls-control.py) and one that never offers it. Like db-driver/containers.sh, which this does not touch: every container
# is named and labelled with this run's own id, removed by the id it recorded, and no Docker volume is created (tmpfs data
# directory, loopback-only published port).
#   tls-containers.sh start <postgres|mysql> <state-dir> <private-cert-dir>  -> <state-dir>/<engine>-{tls,plain}.env
#   tls-containers.sh stop  <state-dir>
set -eu
label=ppm-rs-p9h1.tls-fixture
used=
free_port() {
    for p in $(seq "${PPM_DB_PORT_FROM:-28353}" "${PPM_DB_PORT_TO:-28399}"); do
        case " $used " in *" $p "*) continue ;; esac
        ss -Hltn "sport = :$p" | grep -q . || { used="$used $p"; echo "$p"; return; }
    done
    echo "no free scratch port" >&2; exit 1
}
start_one() { # engine role state priv
    engine=$1; role=$2; dir=$3; priv=$4
    run=$(date +%s)-$(openssl rand -hex 3)
    name=ppm-rs-p9h1-tls-$engine-$role-$run
    port=$(free_port)
    password=$5
    case "$engine" in
    postgres)
        image=${PPM_PG_IMAGE:-postgres:17-alpine}
        # ssl stays off until tls-control.py gives the container a certificate; the plain one never gets one.
        cid=$(env -u NOTIFY_SOCKET docker run -d --name "$name" --label "$label=$run" --memory 1g --cpus 2 --pids-limit 512 \
            --tmpfs /var/lib/postgresql/data:rw,size=1g -p "127.0.0.1:$port:5432" \
            -e POSTGRES_PASSWORD="$password" "$image" -c fsync=off -c max_connections=60) ;;
    mysql)
        image=${PPM_MYSQL_IMAGE:-mysql:8.4}
        # MySQL checks the chain of its certificate against --ssl-ca when it loads one, so tls-control.py swaps that file with the certificate.
        if [ "$role" = tls ]; then
            seed=$(mktemp -d); cp "$priv/ca.pem" "$seed/ca.pem"; cp "$priv/good.crt" "$seed/server.crt"; cp "$priv/good.key" "$seed/server.key"
            cid=$(env -u NOTIFY_SOCKET docker create --name "$name" --label "$label=$run" --memory 1g --cpus 2 --pids-limit 512 \
                --tmpfs /var/lib/mysql:rw,size=1g -p "127.0.0.1:$port:3306" -e MYSQL_ROOT_PASSWORD="$password" \
                "$image" --max-connections=60 --skip-log-bin --ssl-ca=/tls/ca.pem --ssl-cert=/tls/server.crt --ssl-key=/tls/server.key)
            docker cp "$seed" "$cid:/tls" >/dev/null; rm -rf "$seed"
            docker start "$cid" >/dev/null
        else
            # An empty tls_version is how MySQL 8.4 is told to offer no TLS at all (there is no --skip-ssl any more).
            cid=$(env -u NOTIFY_SOCKET docker run -d --name "$name" --label "$label=$run" --memory 1g --cpus 2 --pids-limit 512 \
                --tmpfs /var/lib/mysql:rw,size=1g -p "127.0.0.1:$port:3306" -e MYSQL_ROOT_PASSWORD="$password" \
                "$image" --max-connections=60 --skip-log-bin --tls-version=)
        fi ;;
    *) echo "unknown engine $engine" >&2; exit 2 ;;
    esac
    printf 'CID=%s\nNAME=%s\nRUN=%s\nIMAGE=%s\nPORT=%s\nPASSWORD=%s\n' "$cid" "$name" "$run" "$image" "$port" "$password" > "$dir/$engine-$role.env"
    chmod 600 "$dir/$engine-$role.env"
    ok=0
    for i in $(seq 1 120); do
        if [ "$engine" = postgres ]; then
            docker exec "$cid" pg_isready -h 127.0.0.1 -U postgres >/dev/null 2>&1 && r=1 || r=0
        else
            docker exec -e MYSQL_PWD="$password" "$cid" mysql -uroot -h 127.0.0.1 --get-server-public-key -e 'SELECT 1' >/dev/null 2>&1 && r=1 || r=0
        fi
        if [ "$r" = 1 ]; then ok=$((ok+1)); [ "$ok" -ge 3 ] && break; else ok=0; fi
        sleep 1
    done
    [ "$ok" -ge 3 ] || { echo "$engine $role container did not become ready" >&2; docker logs "$cid" 2>&1 | tail -5 >&2; exit 1; }
    for db in ppm_ts ppm_rs; do
        if [ "$engine" = postgres ]; then
            docker exec "$cid" psql -U postgres -h 127.0.0.1 -qc "CREATE DATABASE $db" >/dev/null 2>&1 || docker exec -e PGPASSWORD="$password" "$cid" psql -U postgres -h 127.0.0.1 -qc "CREATE DATABASE $db" >/dev/null
        else
            docker exec -e MYSQL_PWD="$password" "$cid" mysql -uroot -h 127.0.0.1 --get-server-public-key -e "CREATE DATABASE $db" >/dev/null
        fi
    done
    echo "$engine $role container $name on 127.0.0.1:$port"
}
case "${1:-}" in
start)
    engine=${2:?engine}; dir=${3:?state dir}; priv=${4:?private cert dir}
    mkdir -p "$dir"
    password=$(openssl rand -hex 12)
    start_one "$engine" tls "$dir" "$priv" "$password"
    start_one "$engine" plain "$dir" "$priv" "$password"
    ;;
stop)
    dir=${2:?state dir}
    for f in "$dir"/*.env; do
        [ -f "$f" ] || continue
        cid=$(sed -n 's/^CID=//p' "$f"); run=$(sed -n 's/^RUN=//p' "$f")
        [ -n "$cid" ] || continue
        # Only a container this run labelled is ever removed.
        if [ "$(docker inspect -f "{{index .Config.Labels \"$label\"}}" "$cid" 2>/dev/null)" = "$run" ]; then
            docker rm -f "$cid" >/dev/null && echo "removed $cid"
        fi
        rm -f "$f"
    done
    ;;
*) echo "usage: $0 start <postgres|mysql> <dir> <private cert dir> | stop <dir>" >&2; exit 2 ;;
esac
