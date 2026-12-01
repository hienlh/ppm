#!/bin/sh
# Disposable database containers for the driver fixtures. Every container is started by this script,
# named and labelled with this run's own id, and removed by the container id it recorded: nothing
# else on the machine is listed, stopped or removed.
#   containers.sh start <postgres|mysql> <state-dir>   -> <state-dir>/<engine>.env
#   containers.sh stop  <state-dir>                    -> removes every container recorded there
# No Docker volume is created or shared: the data directory is a tmpfs (the images declare VOLUME,
# which would otherwise make an anonymous one), and the published port is loopback-only.
set -eu
label=ppm-rs-p9h2.driver-fixture
free_port() {
    for p in $(seq "${PPM_DB_PORT_FROM:-18363}" "${PPM_DB_PORT_TO:-18463}"); do
        ss -Hltn "sport = :$p" | grep -q . || { echo "$p"; return; }
    done
    echo "no free scratch port" >&2; exit 1
}
case "${1:-}" in
start)
    engine=${2:?engine}; dir=${3:?state dir}
    mkdir -p "$dir"
    run=$(date +%s)-$(openssl rand -hex 3)
    name=ppm-rs-p9h2-$engine-$run
    port=$(free_port)
    password=$(openssl rand -hex 12)
    case "$engine" in
    postgres)
        image=${PPM_PG_IMAGE:-postgres:17-alpine}
        cid=$(docker run -d --name "$name" --label "$label=$run" --memory 1g --cpus 2 --pids-limit 512 \
            --tmpfs /var/lib/postgresql/data:rw,size=1g -p "127.0.0.1:$port:5432" \
            -e POSTGRES_PASSWORD="$password" "$image" -c fsync=off -c max_connections=60)
        ready="docker exec $cid pg_isready -h 127.0.0.1 -U postgres" ;;
    mysql)
        image=${PPM_MYSQL_IMAGE:-mysql:8.4}
        cid=$(docker run -d --name "$name" --label "$label=$run" --memory 1g --cpus 2 --pids-limit 512 \
            --tmpfs /var/lib/mysql:rw,size=1g -p "127.0.0.1:$port:3306" \
            -e MYSQL_ROOT_PASSWORD="$password" "$image" --max-connections=60 --skip-log-bin)
        ready="docker exec $cid mysqladmin ping -h 127.0.0.1 -uroot -p$password --silent" ;;
    *) echo "unknown engine $engine" >&2; exit 2 ;;
    esac
    printf 'CID=%s\nNAME=%s\nRUN=%s\nIMAGE=%s\nPORT=%s\nPASSWORD=%s\n' "$cid" "$name" "$run" "$image" "$port" "$password" > "$dir/$engine.env"
    chmod 600 "$dir/$engine.env"
    # Ready means answering over TCP twice in a row: the MySQL image restarts once after its init scripts.
    ok=0
    for i in $(seq 1 120); do
        if $ready >/dev/null 2>&1; then ok=$((ok+1)); [ "$ok" -ge 3 ] && break; else ok=0; fi
        sleep 1
    done
    [ "$ok" -ge 3 ] || { echo "$engine container did not become ready" >&2; docker logs "$cid" 2>&1 | tail -5 >&2; exit 1; }
    echo "$engine container $name ($cid) on 127.0.0.1:$port"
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
*) echo "usage: $0 start <postgres|mysql> <dir> | stop <dir>" >&2; exit 2 ;;
esac
