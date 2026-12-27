# keratine-mysql

A `keratine_db` driver for MySQL and MariaDB, written in Rattle with no C library, with a plain half for a `Database` and an async one for an `AsyncDatabase`.
`src/lib.rs` says what it supports.

## Checking it against a live server

`live_check` runs everything below twice, by plain calls and by futures, each through its own pool.
It creates a table, writes every kind of value, reads it back over both protocols, checks a unique violation and a rollback, and drops the table.
It calls `insert` on a table with no `AUTO_INCREMENT` too, which is an error with the row written, as MySQL tells the driver nothing of the key before (#128, seen on 22 December 2026 on MySQL 8.4.11).
It prints `all checks passed`, or the error and exits with 1.

```sh
bazel run //keratine-mysql:live_check -- [plain|async] URL [server-key.pem]
```

`plain` or `async` before the URL runs that half alone, which the runs below on how a login goes need: only the first login after a `FLUSH PRIVILEGES` takes the full path, and a login that is refused ends the check.

One of those values is a JSON column's, read as a `String` over both protocols (#113, passed on 22 December 2026 against MySQL 8.4.11 and MariaDB 11.8.10; before, MySQL's came as a `Blob`).

Then it checks transactions: a nested one that fails, and one marked to roll back, undone to their savepoints with the outer one committed; `READ COMMITTED` seeing another connection's commit where `REPEATABLE READ` doesn't; and a change refused in a read-only transaction (error 1792).
By the session's counters, 50 statements and a transaction through a pool of one take no COM_PING and no COM_SET_OPTION, and one `Com_begin` and one `Com_commit`; it also times 2,000 statements with the pool's check at every use and after a rest only.
These passed against MySQL 8.4 and MariaDB 11 on 20 December 2026 (#27), and again that day with one statement of the nested transactions written with `:name`s (#31).
Every check of the live check passed again against MySQL 8.4.11 and MariaDB 11.8.10 on 20 December 2026, after the pool's default size came to follow the processors (#66).
Every check passed again against MySQL 8.4.11 and MariaDB 11.8.10 on 21 December 2026, after the driver came to copy its text with `String::from` in place of `to_string()` (#83).

It sets two connections against each other and checks that the one that loses gets `ErrorKind::Concurrency`: a deadlock (1213), whose victim passes when it runs again, and a lock wait of one second that runs out (1205).
A row changed since it was read at `REPEATABLE READ` is let through by MySQL 8.4 and refused by MariaDB 11.8 with 1020, and the check takes either.
These passed against MySQL 8.4 and MariaDB 11.8 on 20 December 2026 (#30).
In two more deadlocks the victim swallows its error and goes on, once with the losing statement in a savepoint: its next statement is refused, its `transaction` returns `Concurrency`, and nothing after the deadlock is written.
These passed against MySQL 8.4.11 and MariaDB 11.8.10 on 22 December 2026 (#108).

It leaves transactions open on a pool of one, by a script that fails before its `COMMIT`, a procedure that fails after its `START TRANSACTION`, a `BEGIN` alone and a script without a `COMMIT`, and checks after each that the next caller's row is seen by another connection, on the same session.
These passed against MySQL 8.4.11 and MariaDB 11.8.10 on 22 December 2026 (#96); without the rollback on return, the first of them failed on MySQL, where the other connection saw nothing.

It gives up two UPDATEs with `read_timeout=1` in the URL, each waiting for a row that another transaction holds: both callers get `ErrorKind::Connection` after about a second, and the pool opens another connection.
The one on its own is run by the server all the same once the row is free, and the one in a transaction is rolled back with what its transaction wrote before (#150).
Every check passed with it against MySQL 8.4.11 and MariaDB 11.8.10 on 24 December 2026, after unknown options in the URL came to be refused (#149); the paths over TLS were not run again.
Every check passed again against the same two that day, and against MySQL over TLS 1.3 with `tls=required` and with `tls=preferred`, after a URL's secrets came to be kept out of errors (#160) and a TLS option with no TLS to be refused (#161), as `?tls_ca=…` alone was before connecting.
Every check passed again against the same two on 24 December 2026, and every run over TLS below but those with `require_secure_transport=ON` gave the same results against MySQL 8.4.11, after a wait that runs out came to name its limit (#162): the two UPDATEs get `the MySQL server sent nothing for 1 s (read_timeout), and may still finish the statement`, over TLS too.
Every check passed again against the same two on 25 December 2026, over plain TCP, after the driver got its lock by name (#184), which `keratine-migrate`'s own live check covers.
They passed once more that day, with `require_secure_transport=ON` as well, after `read_timeout` came to bound a write too (#163), with a parameter of 8 MiB that goes out under `read_timeout=1`, in plain TCP and over TLS.
After `kera-tls`'s client became a state machine (#206), every run of the tables below for `caching_sha2_password` over TLS, with `require_secure_transport=ON` as well, gave the same results against MySQL 8.4.11 on 25 December 2026, and the plain runs with the key from the server, with the key given and on the fast path passed, as did MariaDB 11.8.10; the wrong key and no key were not run again.
`read_timeout` holds each wait of a statement for the server, to read and to write, and `connect_timeout` each wait of a login; that a server which takes no more bytes is given up in time is checked by the crate's tests, against a server that reads nothing.

Two connections ask for one lock by name, and the second gets it only once the first has let it go, whatever rolled back meanwhile.

Then it checks the options for large volumes on a table of 100,001 rows: `execute_many` a row at a time and with `rewrite_batched_statements`, which has to take 5 executions for 98,000 rows of three parameters, an upsert, and `query_each` streamed and from a cursor, counting the session's `Com_stmt_execute` and `Com_stmt_fetch`, and a callback that stops early.
These passed against MySQL 8.4 and MariaDB 11 on 20 December 2026.

At the end it drops futures at each of their waits in turn, on a pool of one: of a query, of one from a cursor, of a procedure that fails in its transaction, after which the pool asks the server what is open, and of a transaction.
The pool keeps no such connection, the next statement gets its own row, no transaction holds a row afterwards, and only transactions that had come to their COMMIT were committed.

Every check passed over both halves on 26 December 2026, against MySQL 8.4.11 and MariaDB 11.8.10, when the driver got its async one (#209).
Every row of the tables below gave its result over each half by itself that day, those over TLS, with `require_secure_transport=ON` and with `mysql_native_password` too, all over TLS 1.3 with `TLS_AES_128_GCM_SHA256` where they use it.
So did MariaDB 11.8.10 over TLS, with `tls=required`, the host checked, a certificate for `localhost` from a CA made for the run and `--require-secure-transport=ON`: each half passed over TLS 1.3, and a login without TLS was refused with 3159.
Every check passed again over both halves on 27 December 2026, after the blocking socket moved from `keratine-db` into `keratine-db-wire` (#219): against MySQL 8.4.11 in plain TCP and with `tls=required` over TLS 1.3, and against MariaDB 11.8.10 in plain TCP.
Every check passed over both halves that day against the same two, in plain TCP, after a future's reads came to have a budget (#215).
Every check passed once more over both halves that day, against MySQL 8.4.11 with `require_secure_transport=ON`, over TLS 1.3 with `tls=required` and `tls=preferred`, after the CA's file came to be read once and again when it changes (#218); another CA's file and the system bundle were refused as `UnknownIssuer`, and a file that doesn't exist with `cannot read the certificates to trust`.
Every check passed again over both halves that day, after the message that names a limit came to be made in one place for both (#223): against MySQL 8.4.11 in plain TCP and with `tls=required` over TLS 1.3, and against MariaDB 11.8.10 in plain TCP.
Every check passed once more over both halves that day against MySQL 8.4.11 and MariaDB 11.8.10, in plain TCP, after a server that takes a statement a little at a time came not to be given up (#233).
Every check passed once more over both halves that day, after the CA's file moved to `kera_tls::CaFile` (#229), against the same two and in the same ways; the system bundle was refused as `UnknownIssuer`, and a file that doesn't exist with `cannot read the certificates to trust`.

It also prints the session's `Ssl_version` and `Ssl_cipher`, which are empty on a plain connection, and checks on one connection, by the session's `Com_stmt_prepare`, that a statement used twice is prepared once, and twice with `statement_cache=0`.

These runs cover each authentication path, and all passed on 19 December 2026; the runs over TLS passed on 20 December 2026.
After the parsing moved into proved modules (`frame.rt`, `fields.rt`, `rows.rt` and `replies.rt`), the runs with the key from the server, with the key given, over TLS and on MariaDB 11 passed again on 20 December 2026.
After `kera-tls` moved its certificate checks to rustls-webpki (#25), the runs over TLS against MySQL 8.4.11 gave the same results on 20 December 2026: `tls=required` and `tls=preferred` with the container's CA passed over TLS 1.3, and the host checked and the system bundle were refused, as `CertNotValidForName` and `UnknownIssuer`.
After the trust anchors moved from `kera-x509` into `kera-tls` (#32), the same runs against MySQL 8.4.11 gave the same results on 20 December 2026, with the full path and the fast path over TLS 1.3 and the wrong password refused with code 1045; a `tls_ca` that doesn't exist is refused before connecting, with `cannot read the certificates to trust`.
After webpki was taken again at 0.104.0-alpha.9, which checks KeyUsage (#34), the runs over TLS against MySQL 8.4.11 gave the same results on 20 December 2026: the full path and the fast path with the container's CA and `tls=preferred` passed over TLS 1.3, the host checked and the system bundle were refused as `CertNotValidForName` and `UnknownIssuer`, and the wrong password with code 1045; the container's CA and server certificate carry no KeyUsage, so the new checks pass them by.
After `kera-tls` came to keep a stream usable on `WouldBlock` (#45), every run of the table below over TLS against MySQL 8.4.11 gave the same results on 20 December 2026, with `require_secure_transport=ON` as well, and the plain runs passed against MySQL 8.4.11 and MariaDB 11.
Until 22 December 2026, the deadlock check failed in 3 of 10 runs with `tls=preferred`, as `both transactions of the deadlock passed`, where 6 runs on the commit before passed; the check raced, since nothing made the second thread wait until the first held its row, so it could take both rows in turn before the first started; each now waits until the other holds its row (#108).
After the driver came to refuse an RSA key that it hadn't asked for (#97), every run of the two tables below but those with `require_secure_transport=ON` gave the same results against MySQL 8.4.11 on 22 December 2026, and MariaDB 11.8.10 passed; the wrong password needs `allow_public_key_retrieval=true` to reach the server's 1045, since a password that misses the server's cache takes the full path.

### MySQL 8.4, `caching_sha2_password`

```sh
docker run -d --name keratine-mysql -e MYSQL_ROOT_PASSWORD=rootpw -e MYSQL_DATABASE=keratine \
    -e MYSQL_USER=kera -e MYSQL_PASSWORD=kerapw -p 127.0.0.1:3307:3306 mysql:8.4
flush() { docker exec keratine-mysql mysql -uroot -prootpw -e "FLUSH PRIVILEGES"; }
live_check() { bazel run //keratine-mysql:live_check -- $HALF "$@"; }   # with HALF=plain, and then with HALF=async
URL=mysql://kera:kerapw@127.0.0.1:3307/keratine
```

| Path | Commands | Result |
|---|---|---|
| Full authentication, key from the server | `flush; live_check "$URL?allow_public_key_retrieval=true"` | passes |
| Full authentication, key given | `docker exec keratine-mysql cat /var/lib/mysql/public_key.pem > key.pem; flush; live_check $URL key.pem` | passes |
| Full authentication, wrong key | `flush; live_check $URL other-key.pem` | refused, code 1045 |
| Full authentication, no key | `flush; live_check $URL` | refused, naming both options |
| Fast path, password cached | `live_check $URL` right after a run that passed | passes |
| Wrong password | `live_check "mysql://kera:wrong@127.0.0.1:3307/keratine?allow_public_key_retrieval=true"` | refused, code 1045 |

`FLUSH PRIVILEGES` empties the server's cache of passwords, so the next login takes the full path.

### MySQL 8.4 over TLS 1.3

The same container makes its own CA and server certificate at its first start, in `/var/lib/mysql`.
The server's certificate has the common name `MySQL_Server_8.4.11_Auto_Generated_Server_Certificate` and no subjectAltName, so it names no host, and these runs check the chain against the container's CA with `tls_verify_host=false`.
MySQL 8.4 takes P-256 and not X25519 for the key exchange, so each of these connections also goes through a HelloRetryRequest.

```sh
docker exec keratine-mysql cat /var/lib/mysql/ca.pem > ca.pem
TLS="$URL?tls=required&tls_ca=$PWD/ca.pem&tls_verify_host=false"
```

| Path | Commands | Result |
|---|---|---|
| Full authentication, password sent inside TLS | `flush; live_check "$TLS"` | passes, `Ssl_version = "TLSv1.3"`, `Ssl_cipher = "TLS_CHACHA20_POLY1305_SHA256"` |
| Fast path, password cached | `live_check "$TLS"` right after | passes, over TLS 1.3 |
| `tls=preferred` | `live_check "$URL?tls=preferred&tls_ca=$PWD/ca.pem&tls_verify_host=false"` | passes, over TLS 1.3 |
| Host name checked | `live_check "$URL?tls=required&tls_ca=$PWD/ca.pem"` | refused: the certificate does not name the host |
| System bundle | `live_check "$URL?tls=required&tls_verify_host=false"` | refused: no path leads to a trusted certificate |
| Wrong password | `live_check "mysql://kera:wrong@127.0.0.1:3307/keratine?tls=required&tls_ca=$PWD/ca.pem&tls_verify_host=false"` | refused, code 1045 |

The server takes the client's first suite, which was ChaCha20-Poly1305 in these runs.
Since `kera-tls` offers AES-128-GCM first, the fast path over TLS passes with `Ssl_cipher = "TLS_AES_128_GCM_SHA256"` (20 December 2026).

Then with the server refusing plain connections, which proves that the passing runs use TLS:

```sh
docker exec keratine-mysql mysql -uroot -prootpw -e "SET GLOBAL require_secure_transport=ON"
```

| Path | Commands | Result |
|---|---|---|
| Plain | `live_check "$URL?allow_public_key_retrieval=true"` | refused, code 3159: insecure transport is prohibited |
| Full authentication over TLS | `flush; live_check "$TLS"` | passes, over TLS 1.3 |
| Fast path over TLS | `live_check "$TLS"` | passes, over TLS 1.3 |

```sh
docker exec keratine-mysql mysql -uroot -prootpw -e "SET GLOBAL require_secure_transport=OFF"
```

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
