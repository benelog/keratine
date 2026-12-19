# keratine-mysql

A `keratine_db` driver for MySQL and MariaDB, written in Rattle with no C library.
`src/lib.rs` says what it supports.

## Checking it against a live server

`live_check` creates a table, writes every kind of value, reads it back over both protocols, checks a unique violation and a rollback, and drops the table.
It prints `all checks passed`, or the error and exits with 1.

```sh
bazel run //keratine-mysql:live_check -- URL [server-key.pem]
```

These runs cover each authentication path, and all passed on 19 December 2026.

### MySQL 8.4, `caching_sha2_password`

```sh
docker run -d --name keratine-mysql -e MYSQL_ROOT_PASSWORD=rootpw -e MYSQL_DATABASE=keratine \
    -e MYSQL_USER=kera -e MYSQL_PASSWORD=kerapw -p 127.0.0.1:3307:3306 mysql:8.4
flush() { docker exec keratine-mysql mysql -uroot -prootpw -e "FLUSH PRIVILEGES"; }
URL=mysql://kera:kerapw@127.0.0.1:3307/keratine
```

| Path | Commands | Result |
|---|---|---|
| Full authentication, key from the server | `flush; live_check "$URL?allow_public_key_retrieval=true"` | passes |
| Full authentication, key given | `docker exec keratine-mysql cat /var/lib/mysql/public_key.pem > key.pem; flush; live_check $URL key.pem` | passes |
| Full authentication, wrong key | `flush; live_check $URL other-key.pem` | refused, code 1045 |
| Full authentication, no key | `flush; live_check $URL` | refused, naming both options |
| Fast path, password cached | `live_check $URL` right after a run that passed | passes |
| Wrong password | `live_check mysql://kera:wrong@127.0.0.1:3307/keratine` | refused, code 1045 |

`FLUSH PRIVILEGES` empties the server's cache of passwords, so the next login takes the full path.

### MySQL 8.4, `mysql_native_password`

The plugin is off by default on 8.4.
The server offers `caching_sha2_password` first, so this also covers switching plugins.

```sh
docker run -d --name keratine-mysql-native -e MYSQL_ROOT_PASSWORD=rootpw -e MYSQL_DATABASE=keratine \
    -p 127.0.0.1:3308:3306 mysql:8.4 --mysql-native-password=ON
docker exec keratine-mysql-native mysql -uroot -prootpw -e \
    "CREATE USER 'old'@'%' IDENTIFIED WITH mysql_native_password BY 'oldpw'; GRANT ALL ON keratine.* TO 'old'@'%'"
live_check mysql://old:oldpw@127.0.0.1:3308/keratine
```

### MariaDB 11

MariaDB 11.8 creates users with `mysql_native_password`.

```sh
docker run -d --name keratine-mariadb -e MARIADB_ROOT_PASSWORD=rootpw -e MARIADB_DATABASE=keratine \
    -e MARIADB_USER=kera -e MARIADB_PASSWORD=kerapw -p 127.0.0.1:3309:3306 mariadb:11
live_check mysql://kera:kerapw@127.0.0.1:3309/keratine
```
