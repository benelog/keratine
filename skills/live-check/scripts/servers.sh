#!/usr/bin/env bash
# Starts and stops the database servers that the live checks talk to, as containers with the names, ports and
# passwords that the drivers' READMEs use.
#
#   servers.sh up NAME...      makes or starts each, waits until it takes connections, and says for each whether it
#                              was "started" by this call or "already running"
#   servers.sh down NAME...    stops each (it stays, with its data, for the next run)
#   servers.sh status          what exists, and each one's URL
#
# NAME is mysql, mysql-native, mariadb, postgres or libsql.
# Stop only what `up` reported as started: one that was already running belongs to whoever started it.
set -euo pipefail

url() {
    case "$1" in
        mysql) echo "mysql://kera:kerapw@127.0.0.1:3307/keratine?allow_public_key_retrieval=true" ;;
        mysql-native) echo "mysql://old:oldpw@127.0.0.1:3308/keratine" ;;
        mariadb) echo "mysql://kera:kerapw@127.0.0.1:3309/keratine" ;;
        postgres) echo "postgres://kera:kerapw@127.0.0.1:5433/keratine" ;;
        libsql) echo "http://127.0.0.1:8099" ;;
        *) echo "unknown server: $1 (mysql, mysql-native, mariadb, postgres or libsql)" >&2; exit 2 ;;
    esac
}

create() {
    case "$1" in
        mysql)
            docker run -d --name keratine-mysql -e MYSQL_ROOT_PASSWORD=rootpw -e MYSQL_DATABASE=keratine \
                -e MYSQL_USER=kera -e MYSQL_PASSWORD=kerapw -p 127.0.0.1:3307:3306 mysql:8.4 ;;
        mysql-native)
            docker run -d --name keratine-mysql-native -e MYSQL_ROOT_PASSWORD=rootpw -e MYSQL_DATABASE=keratine \
                -p 127.0.0.1:3308:3306 mysql:8.4 --mysql-native-password=ON ;;
        mariadb)
            docker run -d --name keratine-mariadb -e MARIADB_ROOT_PASSWORD=rootpw -e MARIADB_DATABASE=keratine \
                -e MARIADB_USER=kera -e MARIADB_PASSWORD=kerapw -p 127.0.0.1:3309:3306 mariadb:11 ;;
        postgres)
            docker run -d --name keratine-postgres -e POSTGRES_USER=kera -e POSTGRES_PASSWORD=kerapw \
                -e POSTGRES_DB=keratine -p 127.0.0.1:5433:5432 postgres:17 ;;
        libsql)
            docker run -d --name keratine-libsql -p 127.0.0.1:8099:8080 ghcr.io/tursodatabase/libsql-server:latest ;;
    esac >/dev/null
}

# Over TCP, since the images' first start runs a server that listens only on a socket, and stops it again.
ready() {
    case "$1" in
        mysql|mysql-native) docker exec "keratine-$1" mysqladmin ping -h127.0.0.1 --protocol=tcp -uroot -prootpw --silent ;;
        mariadb) docker exec keratine-mariadb mariadb-admin ping -h127.0.0.1 --protocol=tcp -uroot -prootpw --silent ;;
        postgres) docker exec keratine-postgres pg_isready -q -h 127.0.0.1 -U kera -d keratine ;;
        # The image has no client of its own, so the check is from this side of the port.
        libsql) curl -sf http://127.0.0.1:8099/health ;;
    esac >/dev/null 2>&1
}

# A missing container is asked about apart, since `docker inspect -f` prints an empty line for it before failing.
state() {
    if docker container inspect "keratine-$1" >/dev/null 2>&1; then
        docker container inspect -f '{{.State.Status}}' "keratine-$1"
    else
        echo "missing"
    fi
}

command=${1:-status}
[ $# -gt 0 ] && shift
case "$command" in
    up)
        [ $# -gt 0 ] || { echo "usage: servers.sh up NAME..." >&2; exit 2; }
        for name in "$@"; do
            url "$name" >/dev/null
            case "$(state "$name")" in
                running) how="already running" ;;
                missing) create "$name"; how="started (new)" ;;
                *) docker start "keratine-$name" >/dev/null; how="started" ;;
            esac
            for _ in $(seq 1 90); do
                ready "$name" && break
                sleep 2
            done
            ready "$name" || { echo "$name  NOT READY after 3 minutes: docker logs keratine-$name" >&2; exit 1; }
            if [ "$name" = "mysql-native" ]; then
                docker exec keratine-mysql-native mysql -uroot -prootpw -e \
                    "CREATE USER IF NOT EXISTS 'old'@'%' IDENTIFIED WITH mysql_native_password BY 'oldpw'; GRANT ALL ON keratine.* TO 'old'@'%'" 2>/dev/null
            fi
            echo "$name  $how  $(url "$name")"
        done ;;
    down)
        [ $# -gt 0 ] || { echo "usage: servers.sh down NAME..." >&2; exit 2; }
        for name in "$@"; do
            url "$name" >/dev/null
            if [ "$(state "$name")" = "running" ]; then
                docker stop "keratine-$name" >/dev/null
                echo "$name  stopped"
            else
                echo "$name  was not running"
            fi
        done ;;
    status)
        for name in mysql mysql-native mariadb postgres libsql; do
            echo "$name  $(state "$name")  $(url "$name")"
        done ;;
    *) echo "usage: servers.sh up|down NAME... | status" >&2; exit 2 ;;
esac
