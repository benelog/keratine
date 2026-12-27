# Setup: the Bazel module, the crates, and Rattle's dialect

What a project needs before its first handler: Rattle, a Bazel module that takes Keratine, the label of each crate, and the three extra steps for SQLite.
The last section lists the Rust habits that break in Rattle.

## What has to be on the machine

- **x86-64 Linux with AVX2.**
  Rattle runs nowhere else, and its programs are x86-64 Linux executables.
  On Windows use WSL2, and on macOS a Linux virtual machine.
- **A Rattle checkout with a built compiler.**
  Rattle has no releases, so the compiler is bootstrapped from source, which takes several hours:

  ```sh
  git clone git@github.com:anthropics/rattle.git
  cd rattle/rattle && ./bootstrap.sh
  ```

  `build/rattle` under `rattle/rattle` is the result.
  Look for it, and ask the user where their checkout is, before starting a bootstrap.
- **Bazel**, in the version that Keratine's `.bazelversion` names.
  `bazelisk` reads that file.

## A new project: copy a starter

Keratine's checkout has two whole applications to start from, each a Bazel module of its own that its maintainers build against `main`:

- `starter/web`: one `POST` route with JSON both ways, a test, a logger, a stop on SIGTERM, and `--config=release` and `--config=unproved`.
- `starter/sqlite`: the same with a table in SQLite made by `keratine_migrate`, the toolchain block, and `//:app_unproved` in place of `--config=unproved`.

```sh
git clone --depth 1 https://github.com/benelog/keratine.git
cp -r keratine/starter/web myapp          # with its dot files
git -C keratine rev-parse HEAD            # the value of KERATINE_COMMIT
```

Two values at the top of `myapp/MODULE.bazel` are empty and have to be filled in: `KERATINE_COMMIT`, in full, and `RATTLE`, the absolute path of `rattle/rattle` with its built compiler.
Until they are, a build stops with `KERATINE_COMMIT is empty: fill it in at the top of MODULE.bazel`, or the same of `RATTLE`.
On another machine, `common --override_module=rattle=/its/path` in `user.bazelrc`, which git ignores, wins over `RATTLE`.
To move `starter/sqlite` to a newer Keratine, change the commit and compare the end of `MODULE.bazel`, from `rules_rust` on, with Keratine's.

Prefer a copy over writing the files below from memory; they are explained here for a project that exists already, or that needs more than the starter has.

## The project's files

```
myapp/
├── MODULE.bazel
├── .bazelrc
├── .bazelversion        # a copy of Keratine's
├── BUILD.bazel
└── src/
    └── main.rs
```

`MODULE.bazel`:

```starlark
module(name = "myapp")

bazel_dep(name = "rattle")
bazel_dep(name = "keratine")

git_override(
    module_name = "keratine",
    remote = "https://github.com/benelog/keratine.git",
    commit = "...",  # a commit of main
)
# or, for a checkout on this machine:
# local_path_override(module_name = "keratine", path = "/path/to/keratine")
```

Keratine has no tags, so the commit is the version.
To move to a newer Keratine, change the commit, and read what changed in the crates the project uses.

`.bazelrc`:

```
common --override_module=rattle=/path/to/rattle/rattle
```

Only the root module may say where Rattle is, so this line is the project's own even though Keratine has the same one.
A team keeps the path out of git by writing `try-import %workspace%/user.bazelrc` in `.bazelrc` and the line above in `user.bazelrc`, which `.gitignore` names.
The starters name the path in `MODULE.bazel` instead, with `local_path_override(module_name = "rattle", path = RATTLE)`.

`BUILD.bazel`:

```starlark
load("@rattle//bazel:rules.bzl", "rattle_binary")

rattle_binary(
    name = "app",
    deps = [
        "@keratine//keratine-core:keratine",
        "@rattle//library/std",
    ],
)
```

- The target's name is the crate's name, so keep it a valid identifier.
- `@rattle//library/std` goes in every `deps`, even if only a dependency uses it.
- The crate root is `src/main.rs` unless `root` says otherwise.
- A crate that only tests use goes in `test_deps`.

## The crates

A crate is used in code by the name after the colon.

| To use | Add to `deps` |
|---|---|
| The web framework | `@keratine//keratine-core:keratine` |
| The test client, in `test_deps` | `@keratine//keratine-test:keratine_test` |
| Databases | `@keratine//keratine-db:keratine_db`, and each driver the program links |
| The MySQL driver | `@keratine//keratine-mysql:keratine_mysql` |
| The PostgreSQL driver | `@keratine//keratine-postgres:keratine_postgres` |
| The libSQL driver, for Turso and `sqld` | `@keratine//keratine-libsql:keratine_libsql` |
| The SQLite driver | `@keratine//keratine-sqlite:keratine_sqlite`, and the next section |
| Schema migrations | `@keratine//keratine-migrate:keratine_migrate` |
| An HTTP client, for `http` and `https` | `@keratine//keratine-client:keratine_client` |
| Tracing with OpenTelemetry | `@keratine//keratine-otel:keratine_otel`, `@keratine//kera-otlp:kera_otlp` |
| Responses sent as gzip, where no proxy compresses | `@keratine//keratine-gzip:keratine_gzip` |
| Calls from a page on another origin (CORS) | `@keratine//keratine-cors:keratine_cors` |
| HTTPS on the server, with HTTP/2 by ALPN | `@keratine//keratine-tls:keratine_tls` |
| JSON types named directly (`kera_json::Json`) | `@keratine//kera-json:kera_json`; `keratine` passes `Json`, `ToJson`, `FromJson`, `JsonError` and `json_fields!` on, so a handler needs no more |
| What an async handler waits for: timers, TCP sockets, names | `@keratine//kera-async:kera_async` |
| Logging | `@keratine//kera-log:kera_log` |
| Templates | `@keratine//kera-template:kera_template`, and `template_sources` (see [observability-and-pages.md](observability-and-pages.md)) |

A program lists only what its own code names with `use`.

## SQLite: three more steps

SQLite is C, built from source and linked into the program, so a program that uses `keratine-sqlite` says so in three places.

1. **`BUILD.bazel`**: the C library on the binary, and the crate whose foreign functions the verdict assumes.

   ```starlark
   rattle_binary(
       name = "app",
       cc_deps = ["@keratine//keratine-sqlite:sqlite_shim"],
       axioms = ["keratine_sqlite"],
       foreign_stack = 1048576,       # SQLite wants more than the default 100 KiB
       deps = [
           "@keratine//keratine-core:keratine",
           "@keratine//keratine-db:keratine_db",
           "@keratine//keratine-sqlite:keratine_sqlite",
           "@rattle//library/std",
       ],
   )
   ```

2. **`MODULE.bazel`**: C is linked with Rust's toolchain, and `rules_rust` reads only the root module's settings.
   Copy from Keratine's `MODULE.bazel` the `bazel_dep` on `rules_rust` and everything from `rust = use_extension(...)` through `register_toolchains("@rust_toolchains//:all")`.
   Copy it rather than retyping it: the block pins a nightly toolchain by date and by hash.

3. **`.bazelrc`**:

   ```
   build --@rules_rust//rust/toolchain/channel=nightly
   ```

Such a program can't take `--config=unproved` ("Editing without the proof" below): with a `select()` for `proved`, the package stops loading with ``app calls foreign code, so it needs either foreign `axioms` or `proved = False` ``.
It gets a second target instead, run with `bazel run //:app_unproved`:

```starlark
rattle_binary(
    name = "app_unproved",
    cc_deps = ["@keratine//keratine-sqlite:sqlite_shim"],
    foreign_stack = 1048576,
    proved = False,                # in place of `axioms`
    tags = ["manual"],             # keeps it out of //...
    deps = APP_DEPS,               # a list at the top of BUILD.bazel, which :app names too
)
```

A `rattle_test` over that binary needs the same `cc_deps`, and names the binary's own crate in `axioms` too, since the test's harness is a crate of its own:

```starlark
rattle_test(
    name = "app_test",
    size = "small",
    cc_deps = ["@keratine//keratine-sqlite:sqlite_shim"],
    axioms = ["keratine_sqlite", "app"],
    crate = ":app",
)
```

The verdict of such a program is conditional: Rattle proves it memory safe if SQLite's functions are, and `bazel build //:app` writes what it assumed to `bazel-bin/app.verdict.axioms`.
A program on MySQL or PostgreSQL alone links no C, needs none of these steps, and gets an unconditional verdict.
When the user wants "no C" or "fully proved", that is the answer: leave `keratine-sqlite` out.

## Building and running

```sh
bazel build //:app            # compiles and proves
bazel build --config=release //:app   # the same at O3, the build to deploy
bazel run //:app              # serves
bazel run --config=unproved //:app    # serves without proving, while editing
bazel run //:app -- --port 9090     # what follows -- goes to the program
bazel test //...              # every rattle_test
```

- The first build in a project proves Rattle's standard library in the project's own output base, about a quarter of an hour on 8 cores. Later builds reuse it.
- Do not start a build while files are still being written: a `mod` whose file does not exist yet fails the build.
- Deploy the release build, `bazel build --config=release //:app`, not the dev build that `bazel build` makes. It needs `o3 = select({"@keratine//:release_build": True, "//conditions:default": False})` on the `rattle_binary` and `build:release --@keratine//:release` in `.bazelrc`. Only the program's last step is compiled again, at O3, so the crates and their proofs are shared with the dev build, and `bazel test` stays on the dev build. `example-todo`'s server took a quarter to a third less processor time of its own for each request at O3 than in a dev build.
- The executable is `bazel-bin/app`, an x86-64 Linux binary. Rattle's library cannot start a process, and there is no cross-compilation, so the machine that runs it is x86-64 Linux with AVX2 too.
- The server listens on plain HTTP, and on HTTPS with `keratine-tls` (see [web.md](web.md#https)). In production a proxy in front may still terminate TLS, for what `keratine-tls` leaves out such as reloading certificates and ACME. Where the one in front doesn't compress, as Cloud Run's doesn't, `app.after(keratine_gzip::filter)` does (see [web.md](web.md#compression)).
- Large uploads from far away start slowly on Linux, whatever the server: the kernel grows a connection's receive buffer from `net.ipv4.tcp_rmem`'s default, 128 KiB, as the program reads, and is now and then late to. At a round trip of 100 ms most uploads of 10 MiB took 1.4 s, and a few several times that; with the default at 16 MiB, `sysctl -w net.ipv4.tcp_rmem='4096 16777216 33554432'`, all took 1.3 to 1.5 s. A buffer takes memory only for what waits in it, but a client may then have that much wait on each connection.
- Arguments and the environment are read with `std::env::args()` and `std::env::var(...)`, as `example-todo` does for `--port`, `--db` and `DATABASE_URL`.
- Cloud Run, Kubernetes, `docker stop` and systemd send SIGTERM and kill the program with SIGKILL after a grace period (10 s on Cloud Run and for `docker stop`, 30 s by default on Kubernetes), so a program they run calls `Shutdown::subscribe()` first in `main` and ends with `server.stop_on(shutdown)` rather than `join()` (see [web.md](web.md#stopping)). Without it, the program is killed with its requests in flight, and in a container, where it is PID 1, SIGTERM does nothing at all, so `docker stop` takes its whole 10 s. Kubernetes may still send new connections for some seconds after SIGTERM, while its proxies and load balancers learn that the pod is going, so a program it runs sets `drain_after_signal`, which keeps the port open and serves them, each told to go elsewhere, before the stop: `app.config(ServerConfig { drain_after_signal: Duration::from_secs(15), ..ServerConfig::default() })` fits the default `terminationGracePeriodSeconds` of 30 with `stop_timeout`'s 5 s and the flushes after (see [web.md](web.md#stopping)). On a kind cluster under load, a rollout of three pods failed 42 to 68 requests with no drain, each refused or closed before its answer, and none with 3 or 15 s; 15 leaves room for a cloud load balancer, which learns of a leaving pod later than kube-proxy does. That replaces the `preStop` hook that sleeps, which does the same from outside the program and counts against the same grace period; on Cloud Run, leave it at its default of 0.
- On Cloud Run, startup CPU boost, on by default, gives a revision of 1 vCPU 2 while its instance starts, which is when the server counts the processors, so it starts with `keratine: 8 workers in 2 shards`; with `gcloud run deploy --no-cpu-boost` it counts one.
- On Cloud Run, a program that looks up a host by name (a database, an API through `keratine_client`, an OpenTelemetry collector) needs the second-generation execution environment: `gcloud run deploy --execution-environment gen2`. The first generation, the default, runs containers under gVisor, where Rattle's std loses every name server's answer, and the program fails at its first lookup with `failed to lookup address information: no name server answered`, often after `cannot resolve HOST:`. A server that calls nothing by name runs on either.

## Editing without the proof

`bazel run //:app` proves the program again after every edit, 15.6 seconds on 8 cores for a hello world after one string changed.
`bazel run --config=unproved //:app` compiled and served the same edit in half a second.
It takes a `select()` on the binary and a line in `.bazelrc`:

```starlark
rattle_binary(
    name = "app",
    proved = select({
        "@keratine//:unproved_build": False,
        "//conditions:default": True,
    }),
    deps = [...],
)
```

```
build:unproved --@keratine//:unproved
```

- It skips the proof of the program and of every crate below it, so it says nothing about memory safety. Overflow and bounds are still checked at run time.
- Without the config the program is proved, so a forgotten flag costs time and never the proof. Do not write `proved = False` on the binary by hand, which is easily committed.
- Finish every change with the proved build and `bazel test //...` without the config: code that compiles and runs can still be refused by the prover.
- A `rattle_test` is proved, so `bazel test --config=unproved` fails with `a proved crate can't depend on @@//:app.tests, which isn't proved`.
- `--config=unproved --config=release` is the proved release build: the flag for a release wins.
- Both builds write `bazel-bin/app`. Before copying it anywhere, build `--config=release` again.
- The first build in a new project is shorter too, since nothing proves the standard library: 101 seconds on 2 busy cores with nothing cached, where the proved one takes about a quarter of an hour on 8.

## Rust habits that break in Rattle

Application code is written in Rattle's Rust dialect, as `.rs` files.
The dialect accepts most Rust and checks overflow and bounds at run time, and Rattle proves the result memory safe with no contracts to write.
It is still not Rust.

**A panic kills the process.**
There is no unwinding and no `catch_unwind`.
A panic, a failed `assert!`, `unwrap()` on `None`, an overflow and a bad index all end the whole process with `SIGILL`, without running destructors.
In a server:

- Return `Result` from every function that can fail on input, and use `?`.
- Use `get(i)`, `checked_add`, `split_once`, `parse` and friends where input decides the index or the size.
- Bound recursion on input, such as a parser's nesting depth: a stack overflow ends the process too.
- Keep `assert!` and `unwrap()` for what shows at startup, such as bad configuration.

**What does not exist.**

- No procedural macros, so no derive beyond the built-in ones (`Clone`, `Debug`, `PartialEq`, `Default` and their kind), no serde, no `#[tokio::main]`.
- No tokio and nothing in std that wakes a future: an `async fn` is a handler by `app.get_async`, and waits for what `kera_async` has. No crates.io, no build scripts, no `include_bytes!`.
- No `static mut`, `union`, `asm!` or `core::arch`.
- The library cannot start a process, and has only some system calls.
- `env!` and `option_env!` read only the rule's `crate_env`, never the build's environment.

**What differs.**

- `HashMap::new()` has a fixed seed. If a client picks the keys, use `RandomState` or a `Vec` of pairs, as `Headers` does.
- Do not glob-import library modules (`use std::io::*`): the globs bring unchecked functions that hide your own. Import names one by one.
- The library's extra methods come first in method lookup. When a call has to reach your trait's method of the same name, write `Trait::method(&value)`.
- Dropping a `JoinHandle` detaches the thread.
- A constant or static that calls into the library, such as `static COUNT: AtomicUsize = AtomicUsize::new(0)`, or `thread_local!`, needs `const_eval = True` on the crate's rule.
- Elided lifetimes follow Rust's rules strictly: a function with two reference parameters that returns a reference names the lifetime.
- Not every rare method of Rust's std is there. Before relying on one, find it: `grep -rn "fn name" /path/to/rattle/rattle/library --include=*.rt --include=*.rs`.

**When the prover refuses code that compiles**, it is usually a call to a library function that has a `requires`, a function so large that it hits the prover's step limit (split it), or a construct the proof generator does not support yet.
`skills/rattle-coding/SKILL.md` in Keratine's repository records each refusal that Keratine's own builds met, with the error text and the fix.
Contracts and proofs (`.rt` files, `requires`, `ensures`) are another subject, with a skill of their own in the Rattle repository; an application does not need them.
