# Setup: taking a `kera-*` crate into a Rattle program

What a program needs before it calls one of these crates: Rattle, a Bazel module that takes Keratine, and the crate's label.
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

## The project's files

```
mytool/
├── MODULE.bazel
├── .bazelrc
├── .bazelversion        # a copy of Keratine's
├── BUILD.bazel
└── src/
    └── main.rs
```

`MODULE.bazel`: the crates come with the Bazel module `keratine`, whichever of them the program uses.

```starlark
module(name = "mytool")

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
A crate is built only if something depends on it, so taking the module costs nothing for the crates a program leaves out, the web framework included.

`.bazelrc`:

```
common --override_module=rattle=/path/to/rattle/rattle
```

Only the root module may say where Rattle is.
A team keeps the path out of git by writing `try-import %workspace%/user.bazelrc` in `.bazelrc` and the line above in `user.bazelrc`, which `.gitignore` names.

`BUILD.bazel`:

```starlark
load("@rattle//bazel:rules.bzl", "rattle_binary", "rattle_library", "rattle_test")

rattle_binary(
    name = "mytool",
    deps = [
        "@keratine//kera-json:kera_json",
        "@keratine//kera-log:kera_log",
        "@rattle//library/std",
    ],
)

rattle_test(
    name = "mytool_test",
    size = "small",
    crate = ":mytool",
)
```

- The target's name is the crate's name, so keep it a valid identifier. A library is `rattle_library`, with `src/lib.rs` as its root.
- `@rattle//library/std` goes in every `deps`, even if only a dependency uses it.
- A crate that only tests use goes in `test_deps`.
- A `kera-*` crate's own dependencies come with its label. List a label for each crate that the program's code names in a `use`.

## The labels

| Crate | Label | In code | Depends on |
|---|---|---|---|
| `kera-json` | `@keratine//kera-json:kera_json` | `kera_json` | std |
| `kera-multipart` | `@keratine//kera-multipart:kera_multipart` | `kera_multipart` | std |
| `kera-log` | `@keratine//kera-log:kera_log` | `kera_log` | `kera_time` |
| `kera-time` | `@keratine//kera-time:kera_time` | `kera_time` | std |
| `kera-template` | `@keratine//kera-template:kera_template` | `kera_template` | std; and `template_sources` from `@keratine//kera-template:templates.bzl` |
| `kera-embed` | `@keratine//kera-embed:kera_embed` | `kera_embed` | std; and `embedded_files` from `@keratine//kera-embed:embed.bzl` |
| `kera-cgroup` | `@keratine//kera-cgroup:kera_cgroup` | `kera_cgroup` | std |
| `kera-wipe` | `@keratine//kera-wipe:kera_wipe` | `kera_wipe` | std |
| `kera-sha` | `@keratine//kera-sha:kera_sha` | `kera_sha` | `kera_wipe` |
| `kera-aead` | `@keratine//kera-aead:kera_aead` | `kera_aead` | `kera_wipe` |
| `kera-ecc` | `@keratine//kera-ecc:kera_ecc` | `kera_ecc` | `kera_sha`, `kera_wipe` |
| `kera-rsa` | `@keratine//kera-rsa:kera_rsa` | `kera_rsa` | `kera_sha` |
| `kera-webpki-algs` | `@keratine//kera-webpki-algs:kera_webpki_algs` | `kera_webpki_algs` | `kera_ecc`, `kera_rsa`, `kera_sha`, pki-types |
| `kera-tls` | `@keratine//kera-tls:kera_tls` | `kera_tls` | the crypto crates, `kera_webpki_algs`, webpki, pki-types |
| `kera-otlp` | `@keratine//kera-otlp:kera_otlp` | `kera_otlp` | `kera_json`, `kera_tls` |
| `kera-hpack` | `@keratine//kera-hpack:kera_hpack` | `kera_hpack` | std |
| `kera-h2` | `@keratine//kera-h2:kera_h2` | `kera_h2` | `kera_hpack` |
| `kera-async` | `@keratine//kera-async:kera_async` | `kera_async` | std |
| `kera-gzip` | `@keratine//kera-gzip:kera_gzip` | `kera_gzip` | std |
| rustls-webpki, ported | `@keratine//third_party/rustls-webpki:webpki` | `webpki` | pki-types, and shims under `third_party/` |
| rustls-pki-types, ported | `@keratine//third_party/rustls-pki-types:pki_types` | `pki_types` | a shim under `third_party/` |

None of them links C.
A program over them alone needs no `cc_deps`, no `axioms` and no `rules_rust` block, and its verdict is unconditional.

## Building and running

```sh
bazel build //:mytool         # compiles and proves
bazel run //:mytool -- args   # what follows -- goes to the program
bazel run --config=unproved //:mytool -- args   # the same without proving, while editing
bazel test //...              # every rattle_test, each #[test] in its own process
```

- The first build in a project proves Rattle's standard library in the project's own output base, about a quarter of an hour on 8 cores. Later builds reuse it.
- Do not start a build while files are still being written: a `mod` whose file does not exist yet fails the build.
- `bazel build` makes a dev build. A program that ships is built at O3 with `o3 = True` on its `rattle_binary`, or with `o3 = select({"@keratine//:release_build": True, "//conditions:default": False})` and `build:release --@keratine//:release` in `.bazelrc`, so that `bazel build --config=release //:mytool` builds it at O3 and other builds stay dev builds.
- The executable is `bazel-bin/mytool`, an x86-64 Linux binary, and the machine that runs it needs AVX2 too.
- `#[test] fn name()` passes if it returns, and may return a `Result`. A test that panics fails alone, so `unwrap()` is fine in tests.
- Tests are proved with their crate: one with undefined behaviour fails the build, not the run.

## Editing without the proof

`bazel run //:mytool` proves the program again after every edit, which is most of the wait.
`bazel run --config=unproved //:mytool` only compiles it, which takes a `select()` on the binary and a line in `.bazelrc`:

```starlark
rattle_binary(
    name = "mytool",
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
- A `rattle_test` is proved, so `bazel test --config=unproved` fails with `a proved crate can't depend on @@//:mytool.tests, which isn't proved`.
- Both builds write `bazel-bin/mytool`, so build without the config again before copying it anywhere. `--config=unproved --config=release` is the proved release build, if `o3` selects on `@keratine//:release_build` as above.
- A program that links C of its own can't select `proved`, since the package then stops loading: it takes a second `rattle_binary` with `proved = False`, no `axioms` and `tags = ["manual"]`. None of the `kera-*` crates links C.

## Rust habits that break in Rattle

Application code is written in Rattle's Rust dialect, as `.rs` files.
The dialect accepts most Rust and checks overflow and bounds at run time, and Rattle proves the result memory safe with no contracts to write.
It is still not Rust.

**A panic kills the process.**
There is no unwinding and no `catch_unwind`.
A panic, a failed `assert!`, `unwrap()` on `None`, an overflow and a bad index all end the whole process with `SIGILL`, without running destructors.
In anything long-lived:

- Return `Result` from every function that can fail on input, and use `?`.
- Use `get(i)`, `checked_add`, `split_once`, `parse` and friends where input decides the index or the size.
- Bound recursion on input: a stack overflow ends the process too.
- Keep `assert!` and `unwrap()` for what shows at startup, such as bad configuration.

**What does not exist.**

- No procedural macros, so no derive beyond the built-in ones (`Clone`, `Debug`, `PartialEq`, `Default` and their kind), and no serde.
- No crates.io, no build scripts, no `include_bytes!`.
- No tokio, and no executor, timer or reactor in std: `async fn`, `.await`, `Future` and `Waker` are there, and `kera_async` has what to wait for and `block_on`.
- No `static mut`, `union`, `asm!` or `core::arch`.
- The library cannot start a process, and has only some system calls.
- `env!` and `option_env!` read only the rule's `crate_env`, never the build's environment.

**What differs.**

- `HashMap::new()` has a fixed seed. If an adversary picks the keys, use `RandomState` or a `Vec` of pairs.
- Do not glob-import library modules (`use std::io::*`): the globs bring unchecked functions that hide your own. Import names one by one.
- The library's extra methods come first in method lookup. When a call has to reach your trait's method of the same name, write `Trait::method(&value)`.
- Dropping a `JoinHandle` detaches the thread.
- A constant or static that calls into the library, such as `static COUNT: AtomicUsize = AtomicUsize::new(0)`, or `thread_local!`, needs `const_eval = True` on the crate's rule.
- Elided lifetimes follow Rust's rules strictly: a function with two reference parameters that returns a reference names the lifetime.
- On secrets, a checked `+` or `*` is a branch on its operands. Code that must run in constant time uses `wrapping_add` and `wrapping_mul`, and wipes with `kera_wipe`, since a loop of zero stores before a value dies may be dropped.
- Not every rare method of Rust's std is there. Before relying on one, find it: `grep -rn "fn name" /path/to/rattle/rattle/library --include=*.rt --include=*.rs`.

**When the prover refuses code that compiles**, it is usually a call to a library function that has a `requires`, a function so large that it hits the prover's step limit (split it), or a construct the proof generator does not support yet.
`skills/rattle-coding/SKILL.md` in Keratine's repository records each refusal that Keratine's own builds met, with the error text and the fix.
Contracts and proofs (`.rt` files, `requires`, `ensures`) are another subject, with a skill of their own in the Rattle repository; a program that only calls these crates does not need them.
