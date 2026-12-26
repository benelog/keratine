---
name: live-check
description: Run Keratine's live checks against real servers - the MySQL, PostgreSQL and libSQL drivers against containers, and kera-tls, keratine-client and kera-otlp against real hosts - starting the database containers they need and stopping only the ones this run started. Use whenever the user asks to check a driver, TLS or the HTTP client against a live server ("live check 돌려줘", "실제 DB로 확인해줘", "MariaDB에서도 확인해줘"), and before landing any change to keratine-mysql, keratine-postgres, keratine-libsql, keratine-db, keratine-client, kera-otlp, kera-tls or the crypto crates under them, since `bazel test //...` doesn't run these.
argument-hint: "[all | mysql | mariadb | postgres | libsql | tls | client | otlp ...]"
---

# Live checks

The tests replay recorded traces and talk to servers written for the test.
A live check talks to the real thing, a MySQL that picks its own key exchange or a CA chain that a real site serves, and that is where the drivers and TLS have failed before.
`bazel test //...` leaves them out, because they need Docker and the network.

## 1. Which checks

With `all`, or names, from the user, run those.
Otherwise run the ones that the change reaches:

```sh
skills/live-check/scripts/affected.sh          # the change is origin/main to the working tree
```

It prints the `live_check` targets that depend on a package the change touches, and nothing when there is none.

## 2. The servers

```sh
skills/live-check/scripts/servers.sh up mysql mariadb postgres
```

It makes or starts each container, waits until it takes connections, and prints its URL and whether it was `started` by this call or `already running`.
Note which were started: at the end, stop those and no others, since one that was already running is in use by whoever started it.

| Name | Server | For |
|---|---|---|
| `mysql` | MySQL 8.4, `caching_sha2_password`, port 3307 | every change to `keratine-mysql` |
| `mariadb` | MariaDB 11, port 3309 | the same; its replies differ from MySQL's |
| `mysql-native` | MySQL 8.4 with `mysql_native_password`, port 3308 | a change to authentication or to switching plugins |
| `postgres` | PostgreSQL 17, SCRAM-SHA-256, port 5433 | every change to `keratine-postgres` |
| `libsql` | `sqld`, libSQL's server, over HTTP with no token, port 8099 | every change to `keratine-libsql`, and to `keratine-client` |

## 3. Run them

Run each from the worktree that holds the change, one at a time, since Bazel takes one command at a time.

| Target | Command after `bazel run` | Passes when it prints |
|---|---|---|
| `//keratine-mysql:live_check` | `-- URL`, once for each MySQL and MariaDB URL that `servers.sh` printed; it runs over the plain half and the async one, or with `plain` or `async` before the URL over that one alone | `all checks passed` |
| `//keratine-postgres:live_check` | `-- URL`, which runs over the plain half and the async one | `all checks passed` |
| `//keratine-libsql:live_check` | `-- URL [TOKEN]` | `all checks passed` |
| `//keratine-migrate:live_check` | `-- URL [READER_URL]`, once for each server that `servers.sh` printed; it drops `keratine_migration`, which an `example-todo` on the same database writes again at its next start | `all checks passed` |
| `//kera-tls:live_check` | `-- HOST 443`, for `www.google.com`, `github.com`, `example.com` and `www.rfc-editor.org` | `live check passed` |
| `//keratine-client:live_check` | nothing, or `-- URL...` | `live check passed` |
| `//kera-otlp:live_check` | `-- URL [CA_FILE]`, the base URL of a collector | the trace that the collector took |

- Each exits with 1 on a failure and prints the error, so judge by the exit code and the last line, and keep the output for the report.
- The four TLS hosts are not the same check: between them they need P-256 and P-384 chains and different key exchanges.
- `kera-otlp` needs a collector that is running; `AGENTS.md` says how to start Spider Sense.
  If none is, say that the check was skipped, and don't start one on your own.
- Quote a URL that has `?` in it.

## 4. The MySQL paths that one run doesn't cover

`servers.sh` gives a URL for the common path.
`keratine-mysql/README.md` has a table for each authentication path and for TLS: the full path after `FLUSH PRIVILEGES`, the key given as a file, the wrong key, `tls=required` against the container's own CA, and the server refusing plain connections.
Run those tables again when the change touches the handshake, authentication or TLS in the driver, or `kera-tls` itself, with the commands that the README gives, which run each half by itself: only the first login after a `FLUSH PRIVILEGES` takes the full path, and only the first refusal is seen.
A run that sets `require_secure_transport=ON` sets it `OFF` again afterwards, or the next session's plain checks fail for no reason of their own.

## 5. When one fails

- **Tell a network failure from a refusal.**
  A host that can't be reached, a DNS failure or a sandbox that blocks the network says nothing about the code; say so, and try once more.
  A handshake that the peer refuses, or a check inside `live_check` that fails, is a finding.
- **Never report a check that didn't run as passed.**
  "Skipped: no collector" is a result.

## 6. Afterwards

Stop the containers that this run started:

```sh
skills/live-check/scripts/servers.sh down mariadb
```

When the run is part of a change that lands, update the sentence in the crate's `README.md` that says what passed against which server and when, with today's date from `date` and the server's version, such as from `docker exec keratine-postgres postgres --version`, or `curl -s http://127.0.0.1:8099/version` for `sqld`.

Report a line per check: the target, the server or host, passed, failed or skipped, and the line that says so.
