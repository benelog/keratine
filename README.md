# Keratine

Thin layers, proven strong.

Keratine is a web framework written in [Rattle](https://github.com/anthropics/rattle), the Rust-like language whose compiler proves memory safety, and functional contracts where they are written.
Its design follows [Spider Silk](https://github.com/benelog/spider-silk): a handler is a plain function, nothing is scanned or reflected over, and the call stack from the socket to a handler is short enough to read.

The name follows Spider Silk's too.
A rattlesnake's rattle is made of keratin, segment by segment, as silk is what a spider makes.

## Why Keratine

* **Proven memory safe.**
  Every crate is checked by Rattle's prover, so a request can't make the server read or write memory it shouldn't, even through the HTTP parser or the MySQL protocol reader.
* **No hidden control flow.**
  A handler is `Fn(&Request) -> Result<Response, HttpError>`, registered as a closure or a function name.
  There is no annotation scanning, no reflection and no lookup by name at run time.
* **Failures are values.**
  A panic in Rattle aborts the process, so every method that reads request input returns a `Result`, and `?` turns any error into an error response.
* **A database layer of its own.**
  SQLite comes linked from source, and the MySQL driver speaks MySQL's protocol in Rattle, with no C client library.
* **Standalone pieces.**
  JSON (`kera-json`), SHA-1/SHA-256/HMAC (`kera-sha`) and RSA-OAEP (`kera-rsa`) depend on nothing but std, so any Rattle program can take them alone.

## Modules

| Module | Crate | What it is |
|---|---|---|
| `keratine-core` | `keratine` | The HTTP/1.1 server, routing, requests, responses and filters |
| `keratine-db` | `keratine_db` | Values, rows, the `Connection` trait, a connection pool and transactions |
| `keratine-sqlite` | `keratine_sqlite` | The SQLite driver, over SQLite's C library |
| `keratine-mysql` | `keratine_mysql` | The MySQL driver, in Rattle |
| `keratine-test` | `keratine_test` | A test client that calls an app without a network |
| `kera-json` | `kera_json` | JSON values, parsing and writing |
| `kera-sha` | `kera_sha` | SHA-1, SHA-256 and HMAC-SHA-256 |
| `kera-rsa` | `kera_rsa` | RSA public keys (PEM, DER) and OAEP encryption |
| `example-todo` | | A todo list with a JSON API, on SQLite or MySQL |

## Requirements

Rattle runs only on x86-64 Linux with AVX2, and its programs are x86-64 Linux executables.
On Windows use WSL2, and on macOS a Linux virtual machine.

Rattle has no releases yet, so its compiler is built from source, which takes several hours:

```sh
git clone git@github.com:anthropics/rattle.git
cd rattle/rattle && ./bootstrap.sh
```

Then tell Bazel where the checkout is, in `user.bazelrc` at the root of this repository:

```
common --override_module=rattle=/path/to/rattle/rattle
```

## Hello, world

```rust
use keratine::{App, Request, Response};

fn main() {
    let mut app = App::new();
    app.get("/hello/{name}", |req: &Request| Ok(Response::text(format!("Hello, {}", req.path_param("name")?))));
    app.start(8080).unwrap().join();
}
```

```sh
$ curl localhost:8080/hello/keratine
Hello, keratine
```

## A database

```rust
use keratine_db::params;
use keratine_sqlite::SqliteOptions;

let db = SqliteOptions::file("todo.db").pool(10);
// or: let db = MySqlOptions::from_url("mysql://user:password@127.0.0.1:3306/todo")?.pool(10);

db.execute_batch("CREATE TABLE IF NOT EXISTS todo (id INTEGER PRIMARY KEY, title TEXT NOT NULL)")?;
db.execute("INSERT INTO todo (title) VALUES (?)", params!["write the manual"])?;
let titles = db.query_map("SELECT title FROM todo ORDER BY id", params![], |row| row.get::<String>("title"))?;
```

## Building and testing

```sh
bazel test //...                          # build, prove and test
bazel run //example-todo:todo             # the example, on http://localhost:8080
```

The first build also proves Rattle's standard library, which took 10 minutes on 8 cores.

## Status

Every crate builds, and every test passes, with the compiler bootstrapped from Rattle's main branch on 19 December 2026.
Every library crate is proved memory safe, and so is the MySQL live check, as an executable with a verdict.
`keratine-sqlite`'s tests and `example-todo` link C, so they are built with `proved = False` until the C functions' contracts are written as axioms.
No crate has a functional contract yet.
The MySQL driver passes its live check against MySQL 8.4, with both of `caching_sha2_password`'s paths, and the example serves its API on SQLite and on MySQL.

`notes/decisions.md` explains each piece and what was rejected.
