---
name: rattle-coding
description: Write, build and test ordinary Rattle code (.rs and .rt files) outside Rattle's own repository - project setup with Bazel, choosing the Rust dialect or plain Rattle, the Rust habits that break, calling C, and the build loop. Use when creating or editing a Rattle crate, its BUILD.bazel or MODULE.bazel, or when a Rattle build fails on something other than a proof. For contracts, invariants and proofs, use Rattle's own `rattle` skill instead.
---

# Writing Rattle code

Rattle looks like Rust and its Rust dialect accepts most Rust, but it is not Rust: a panic kills the process, several types and features are missing, and the library differs in places where it matters.
This skill is about code that compiles, runs and gets Rattle's memory-safety proof.
For contracts (`requires`, `ensures`), loop invariants and AnTT proofs, read `skills/rattle/SKILL.md` in the Rattle repository first.

Paths below that start with `rattle/` are inside the Rattle checkout.
When a rule here and Rattle's own docs disagree, the docs win: they change with the compiler, and this file is a summary.

## Before anything else

- **The compiler is built from source.** There are no releases. `cd rattle/rattle && ./bootstrap.sh` takes hours and leaves `build/rattle`. Check for that file before starting another build.
  On 8 cores with 32 GiB it took 6½ hours, 4¼ of them in stage 1. `build/stage2/rattle` appears about an hour before the end and already compiles at full speed, so `--unproved` checks can start with it; proving with it is slow, and Bazel redoes every proof once `build/rattle` changes.
- **A self-built compiler has no proof results to take,** so the first proved build in a project proves the standard library itself, about 5 minutes on 12 cores. Bazel keeps it after that.
- **Rattle runs on x86-64 Linux with AVX2 only,** and builds only x86-64 Linux executables. Use WSL2 on Windows and a Linux VM on macOS.
- **Look before you call.** The library has the common methods of Rust's std, but not all the rare ones. Before relying on a method, find it: `grep -rn "fn name" rattle/library --include=*.rt`. Rust's std code lives under `rattle/library/third_party/rust/`, Rattle's own under `rattle/library/{core,alloc,std}/src`.

## Setting up a project

A project is a Bazel module that depends on the `rattle` module.

`MODULE.bazel`:

```starlark
module(name = "myapp")

bazel_dep(name = "rattle")
bazel_dep(name = "rules_cc", version = "0.2.18")   # only for C dependencies
```

`.bazelrc` takes the checkout's path from a file that stays out of git:

```
try-import %workspace%/user.bazelrc
```

`user.bazelrc`:

```
common --override_module=rattle=/path/to/rattle/rattle
```

Copy `.bazelversion` from `rattle/tests/outside/`.

If any crate calls C, the program is linked with Rust's toolchain, and `rules_rust` reads only the root module's settings.
So copy the `rules_rust` dependency, the `rust.toolchain(...)` block, `use_repo` and `register_toolchains` from `rattle/MODULE.bazel` into yours (the whole block, through `versions = [...]` and its closing parenthesis; drop `dev_dependency = True` from `register_toolchains`), and add `build --@rules_rust//rust/toolchain/channel=nightly` to `.bazelrc`.

A crate is a Bazel package with `src/lib.rs` (or `.rt`) or `src/main.rs`:

```starlark
load("@rattle//bazel:rules.bzl", "rattle_binary", "rattle_library", "rattle_test")

rattle_library(
    name = "my_lib",               # the crate's name: letters, digits and underscores, no dots
    deps = ["//other:other_lib", "@rattle//library/std"],
)

rattle_test(name = "my_lib_test", size = "small", crate = ":my_lib")
```

- **The target's name is the crate's name,** which code uses in `use my_lib::..`. Name the package directory as you like, but keep the target a valid identifier.
- **List `@rattle//library/std` in every crate's `deps`,** and in every binary, even if only a dependency uses it: its prelude brings the allocator.
- **Crates that only tests need go in `test_deps`,** not `deps`.
- **`const_eval = True`** is needed when a constant or static calls into the library, such as `static COUNT: AtomicUsize = AtomicUsize::new(0)`, or the crate uses `thread_local!`.
  A `thread_local!` in the crate's tests alone asks for it on the library's rule too, and only the proof says so, with ``the codegen interfaces don't describe `std::thread::local_key::LocalKey` ``: with `proved = False` the same tests build and pass (`keratine-core`, #188).
- **`crate_edition = "2021"`** (or older) for code written to an older edition. The dialect defaults to 2024 rules, and a guard that is a temporary can be released at a different time.
- **`env!` and `option_env!` read only `crate_env`,** never the build's environment.

## Choosing the dialect

| | Rust dialect | Plain Rattle |
|---|---|---|
| How | a `.rs` file, or `#![dialect(Rust)]` | a `.rt` file |
| Overflow, division by zero, bad index | checked at run time; a failure panics | a proof obligation; nothing is checked at run time |
| `a as u8` | truncates | a proof obligation that it fits |
| Types | dropped as in Rust | linear unless `Drop` or `Copy` (`#[derive(Drop)]`) |
| Contracts and ghost code | not allowed | allowed |
| `Ord`, `==`, `HashMap`, `sort` | "loose" versions with no laws | lawful versions, which impls must prove |
| IO | allowed anywhere in a crate whose root is `.rs` | only in `#[unconfined]` functions or with `io` clauses |

Start in the dialect.
Rattle still proves dialect code memory safe, with no contracts and no proofs to write.
Move a module to `.rt` when a contract would say something worth proving, such as a parser's bounds, and read the `rattle` skill then.
A `.rs` module and a `.rt` module can call each other.

## Rust habits that break

### A panic kills the process

There is no unwinding.
A panic, a failed `assert!`, an `unwrap()` on `None`, and in the dialect an overflow or a bad index all end the whole process with `SIGILL`, without running destructors.
A stack overflow ends it with `SIGTRAP`.
There is no `catch_unwind`.

So in a server, a library, or anything long-lived:

- Return `Result` from every function that can fail on input; use `?`, not `unwrap()`.
- Use `get(i)`, `checked_add`, `split_once` and friends where input decides the index or the size.
- Keep `assert!` and `unwrap()` for bugs that show at startup, such as a bad configuration.
- Bound recursion on input, such as a parser's nesting depth.

### Types and features that don't exist

- `str`, `[T]` and `dyn Trait` are not types; `&str`, `&[T]` and `Box<dyn T>` are two-word library structs. In the dialect, `?Sized` mostly works through references, but an impl for `str` or `[T]` meets no bound (see `rattle/tests/dialect/README.md`, "What has no size").
- No `static mut`, `union`, `repr(packed)`, `repr(C)` on enums, `asm!`, `core::arch`, `include_bytes!`, procedural macros, build scripts or a package manager.
- The library can't start a process, and `os::linux` has only some system calls (no `mmap`, no `io_uring`).
- A `cfg` other than `test` works only in `.rs` files.

### Library differences

- **`HashMap::new()` has a fixed seed,** in the dialect too. If an adversary picks the keys, as a server's clients do, use `RandomState` or a `Vec` of pairs (fine for a few dozen entries, such as headers).
- **The library's extra methods come first in lookup.** A `Vec` has `try_push`, a `File` has `close`, and these run in place of your trait's method of the same name. When a call must reach your trait, write `Trait::method(&value)`.
- **Don't glob-import library modules.** `use std::vec::*`, `std::io::*`, `std::alloc::*`, `std::os::linux::*`, `core::slice::*` and others bring unchecked functions (`at`, `extend_from_own`) that hide yours, and globs of both `io` and `fs` make `read` and `write` ambiguous. Import names one by one.
- **In plain Rattle, `Mutex::lock()` and `JoinHandle::join()` return the value, not a `Result`.** In the dialect they work as in Rust, with `.unwrap()`.
- **Dropping a `JoinHandle` detaches the thread.**
- **`Arc` has no `new_cyclic`.** A value that holds a `Weak` of its own `Arc` keeps it in a `OnceLock<Weak<T>>`, set right after `Arc::new`, as the server's `Shared` does (#180).
- **`format!` options work,** but contracts say nothing about what a hole with options prints. That only matters in `.rt` code with contracts.
- **A loose collection is another type than the lawful one.** Convert between them with `from_native` and `into_native` when dialect code hands a map to `.rt` code.

`rattle/tests/dialect/README.md` lists every difference, with a long section of method-lookup gotchas. Read it when a call resolves to something unexpected.

## Calling C

Use this only for code that can't be written in Rattle, such as SQLite: Rattle proves nothing about it, and a proved program has to take its contracts as axioms.

```rust
unsafe extern "C" {
    pub safe fn ksq_open(path: &[u8], code: &mut i32) -> usize;
    pub safe fn ksq_errmsg(db: usize, out: &mut [u8]) -> usize;
}
```

- **A slice parameter is two C parameters:** a pointer and a `size_t` length. Declare both on the C side. C may get a null pointer for an empty slice, so check the length first.
- **References become pointers;** numbers, `bool`, `char`, raw pointers, `NonNull`, `extern "C" fn` and `#[repr(C)]` structs are allowed. A `bool` from C is masked; an enum is not, so prefer `bool` or `repr(u32)`.
- **Prefer integer handles and copy-out functions.** Have C return a handle as `uintptr_t` and copy text into a `&mut [u8]` that Rattle passes, returning the full length so that a call with an empty buffer measures. Then the Rattle side has no raw pointer, no `unsafe` block, and a struct that owns the handle can close it in `Drop`.
- **`safe fn` is a promise** that any arguments are fine. Make it true by construction, for example by keeping each handle inside one struct that is its only owner.
- **Bazel:** put the C code in a `cc_library`, and name it in `cc_deps` of the crate that has the `extern` block **and** of every binary and `rattle_test` above it. An empty `cc_deps = []` is enough for libc alone.
- **A binary that calls C** needs either `axioms = ["my_crate"]` (its verdict then assumes those contracts) or `proved = False`. A `rattle_test` passes its other arguments to the binary that runs the tests, so over such a crate it needs the same `cc_deps`, and `axioms` or `proved = False`. The test harness is a crate of its own, so a `rattle_test` over a binary that has `cc_deps` also names the binary's crate in `axioms` (see the lessons below).
- **Foreign code gets `foreign_stack` bytes of stack, 100 KiB by default.** Raise it on the binary (`foreign_stack = 1048576`) for a C library that recurses or keeps large locals.
- **No unwinding through Rattle frames,** no `longjmp` past them, and no calls from signal handlers. Callbacks from C have more rules: `rattle/compiler/backend/abi/ffi/README.md`.

## The build loop

From the project's root:

```sh
bazel build //pkg:crate                 # compiles and proves
bazel run //pkg:crate.dev               # rechecks only what changed; -- --only PREFIX narrows it
bazel test //pkg:crate_test             # runs its #[test] functions, each in its own process
bazel test //...                        # everything
```

For the fastest loop, skip proofs, either with `proved = False` on a rule or by calling the compiler directly (the `--library-crates` list and the `.rti` paths come from `bazel build --output_groups=code //library/...`; see `rattle/README.md`, "Building without proofs"):

```sh
rattle/rattle/build/rattle build --unproved --crate-name app --output build/app \
    --library-crates core,os,access,heap,global,alloc,std \
    $(for c in core os access heap global alloc std; do echo $c=bazel-bin/library/$c/$c.rti; done) \
    app=src/main.rs,core,std
```

Each `NAME=ROOT,DEP,...` lists the crate's direct dependencies, `core` and `std` included, and a crate comes after those it uses.
Name every crate under the program in one command; it compiles them all in a second or two.
A program that calls C stops at `needs an --image`, so to check crates that use C, build a program that doesn't, or use Bazel.

An unproved build gives no guarantee, even for safe code.
Get the code compiling and its tests passing unproved, then build it proved, and fix what the prover refuses.

When the prover refuses dialect code with no contracts, it is usually one of:

- code the proof generator doesn't support yet: `rattle/compiler/proving/proof-terms/README.md`, "What is unsupported";
- a call to a library function that has a `requires`, which dialect code still has to prove;
- a function so large that it hits AnTT's step limit; split it.

A module can be left out of a crate's proof with `unproved = ["module-name"]` (nested modules as `a-b`), and tests with `unproved_tests`.
Say so wherever the crate claims to be proved.

## Tests

- `#[test] fn name()` passes if it returns; `#[cfg(test)]` marks helpers. A test may return a `Result`.
- Each test runs in its own process, so one that panics fails alone.
- `assert!` and `assert_eq!` print their message only in an unconfined crate, which a crate with a `.rs` root is.
- A crate's tests are proved with it: a test with undefined behaviour fails the build, not the run.

## Lessons from Keratine's builds

Each of these came up while building and proving Keratine with the compiler bootstrapped on 19 December 2026, and each was checked against that compiler.
The first builds refused nothing in the dialect code: every lesson about the prover below came from `.rt` code with contracts, until a port from crates.io ("Porting a crate from crates.io").

### Bazel

- **A test over a binary that links C names the binary's crate in `axioms`.**
  `axioms = ["keratine_sqlite"]` on the `rattle_test` of `example-todo` failed analysis with `the crate `todo` adds foreign code to this program, so `axioms` needs a path in it`.
  The harness is a crate of its own, and `todo` brings C through its `cc_deps`, so the test lists both: `axioms = ["keratine_sqlite", "todo"]`.
  The binary itself needs only `["keratine_sqlite"]`, since a binary's own crate is always allowed.
- **`axioms` with no contracts states that every argument is safe.**
  The verdict prints each foreign function as an axiom with no `requires`, which says it is safe at any arguments; for C that takes a handle, that holds only of the handles the Rattle side made, so write down what makes it true (see `notes/decisions/drivers.md`).
- **Another module takes a Rattle crate by its label.**
  A scratch module with `bazel_dep(name = "keratine")` and `local_path_override` built `@keratine//keratine-core:keratine` proved, and ran; its root `.bazelrc` still had to point at Rattle with `--override_module`, since only the root module may.
  One that used `keratine-sqlite` also needed the `rules_rust` block in its own `MODULE.bazel`, `build --@rules_rust//rust/toolchain/channel=nightly`, and `cc_deps` and `axioms` on its binary.
  Its first build proved std again, in its own output base, and took 16 minutes on 8 cores.
- **Two crates of one name can't be in a program, whatever modules they are from.**
  A crate is known by its target's name alone, and a scratch module that took a copy of `kera_multipart` beside `keratine`, which uses the one here, failed analysis with ``… are both crates named `kera_multipart`, so rename one`` (#222).
- **`MODULE.bazel` can name Rattle's path too, and refuse an empty one.**
  `local_path_override(module_name = "rattle", path = RATTLE)` in the root module does what `--override_module=rattle=` does (#185), and the flag wins if both are there.
  There is no `if` in the file, but `RATTLE or fail("RATTLE is empty: …")` as a line of its own stops the build with `Error in fail: RATTLE is empty: …`.
- **Bazelisk doesn't pass SIGTERM on to what `bazel run` started.**
  Bazel becomes the program that it runs, but where `bazel` is Bazelisk, that stays as the parent and ignores the signal, so a script that sent SIGTERM to `$!` waited for ever (#185); `pgrep -P` finds the program, and Bazelisk then exits with its status.
- **Keep `.claude/` and other checkouts out of `//...`.**
  With git worktrees under `.claude/worktrees/`, `bazel test //...` stopped with `error loading package '.claude/worktrees/.../external/rules_shell+/tests/runfiles'`.
  A `.bazelignore` with the line `.claude` fixes it.
- **`proved = False` on a library needs it on its `rattle_test` too.**
  With it on `kera_tls` alone, `bazel test //kera-tls:kera_tls_test` failed analysis with `a proved crate can't depend on @@//kera-tls:kera_tls.tests, which isn't proved` (#48), so the unproved loop of a library's tests takes the flag on both rules.
- **Over a crate that calls C, the unproved loop drops `axioms` from the `rattle_test`.**
  With `proved = False` beside `axioms = ["keratine_sqlite"]` on `keratine_sqlite_test`, analysis failed with `keratine_sqlite_test_harness calls foreign code, so it needs either foreign `axioms` or `proved = False``, which it had both of (#72); with `axioms` commented out, the tests built and ran in seconds.
- **`proved = False` on a test over a crate that links C takes its `axioms` away too.**
  With `proved = False` beside `axioms = ["keratine_sqlite"]` on `keratine_sqlite_test` (#71), analysis failed with ``keratine_sqlite_test_harness calls foreign code, so it needs either foreign `axioms` or `proved = False` ``, though both were written; with the `axioms` line dropped for the unproved runs, and put back for the proof, it ran.
- **`proved = False` on a crate stops the proved crates above it at analysis.**
  With `proved = False` on a new `kera_time` that `kera_log` took, `bazel test //kera-log:kera_log_test` failed with `a proved crate can't depend on @@//kera-time:kera_time, which isn't proved`, so the fast loop covers the new crate's own tests, and its users wait for its proof.
  With the flag on `kera_rsa`, `bazel build //kera-webpki-algs:bench` failed the same way (#47), so a bench or a check of a crate further up waits until the flag is off.
- **`rattle_library(name = "x")` declares `x_files` too,** a filegroup of the crate's own files for tests that build an edited copy.
  A crate named `kera_embed_check_files` beside one named `kera_embed_check` stopped loading with `filegroup rule 'kera_embed_check_files' conflicts with existing _library rule` (#52), so a crate in a package with another doesn't take that one's name with `_files` after it.
- **Don't start a build while files are being written.**
  A build picked up a `mod` whose file didn't exist yet and stopped with `can't read kera-sha/src/hkdf.rt: No such file or directory`.
- **`proved = False` on a library stops every proved crate above it.**
  With it on `kera-h2` and `keratine-core` for a fast loop (#36), building `example-todo` failed analysis with `a proved crate can't depend on @@//keratine-core:keratine, which isn't proved`, from `keratine-test` far above.
  A crate in the middle of the graph is tried unproved through a scratch `rattle_binary` with `proved = False` that names it alone, which analyses nothing above it; the crates' own `rattle_test`s run unproved the same way.
- **`unproved = [...]` doesn't leave out what other modules call.**
  Its doc says the theorem leaves a module out "but for what the others use", and with `unproved = ["rules", "request"]` on `kera-h2`, whose `server.rs` calls both, `kera_h2.tests` still failed with `` `request-decimal` has goals that its tactic doesn't prove ``; it is no way to build above contracts that aren't proved yet.
- **A comment doesn't make a crate's proof cold again.**
  To time the cold build of a set of crates (#39), a comment appended to each root and a build with `--disk_cache=` still found 23 of 94 actions in the output base's action cache, which a comment had left with the same inputs; appending `#[allow(dead_code)] fn measure_three() -> u32 { 3 }` instead ran all 94.
  The first such build may also check the theorems of `core` and `std` again, about 18 minutes of action time, even after builds that took them from the disk cache, so time a second run, or count only the crates' own actions in `bazel info output_base`'s `command.profile.gz`.
- **`o3` can select on a Starlark flag, and then only the verdict is built again.**
  `o3 = select({"//:release_build": True, "//conditions:default": False})` on `example-todo`'s binary, with `bool_flag` `//:release` and `build:release --//:release` (#57), built at O3 after a dev build in 17.5 s, 4 actions run and 514 from the action cache, in the same `bazel-out/k8-fastbuild`; `-c opt` would rename that directory and prove every crate again.
  The `rattle_binary` macro takes a `select` for `o3`, and `rattle_test`'s harness doesn't take `o3`, so tests stay on the dev build.
- **`whole_program` selects on the same flag as `o3`, and needs it.**
  `whole_program = select({"//:release_build": True, "//conditions:default": False})` beside `o3`'s on `example-todo`, which links C (#88), built with `--config=release` in 25 s, 4 actions run and 521 from the action cache, and its `.rattle.text` was 2.29 MiB against O3's 2.61 MiB; `True` without the select would fail the dev build with ``fail("`whole_program` needs `o3`")`` from `bazel/rules.bzl`.
- **`proved` can select on a flag, unless the program has `cc_deps`.**
  `proved = select({"@keratine//:unproved_build": False, "//conditions:default": True})` on a `rattle_binary` that links no C built unproved with `--config=unproved` and proved without it (#167).
  On `example-todo` the package stopped loading, with the flag or without it, at ``todo calls foreign code, so it needs either foreign `axioms` or `proved = False` ``, since the macro chooses its rules from `proved` while the package loads, when a `select()` is neither `True` nor `False`; a `select()` for `axioms` gave `Error: type 'select' is not iterable`.
  Such a program takes a second `rattle_binary` with `proved = False`, no `axioms` and the tag `manual`, as `example-todo:todo_unproved` does, which is also the fast loop for working on `example-todo`.
- **A `BUILD` file takes no `**kwargs`.**
  Two targets that shared a dict of attributes failed with `**kwargs arguments are not allowed in BUILD files. Pass the arguments in explicitly.`, so they share constants, such as the list of `deps`.
- **`--test_filter` runs every test; one test runs by its id, from the harness.**
  `bazel test //keratine-core:keratine_core_test --test_filter=NAME` ran all 51 tests of the crate (#94), since `run_tests.sh` reads no filter.
  After `bazel build` of the test, `bazel-bin/PKG/CRATE.tests.test-list` gives each test's id before its name, and `bazel-bin/PKG/TEST_harness ID` runs that one, ending with status 50 when it passed, 132 when it panicked, and 52 when the test is in the other harness, `TEST_io_harness`; that is how a test was run 30 times in a row, and with a planted bug, in seconds.

### A `.rt` module in a `.rs` crate

- **It works as the docs say:** `mod wire;` in `lib.rs` with `src/wire.rt`, `specs/` and `proofs/` at the crate's root, and `bazel run //pkg:crate.dev` as the loop.
  Proofs name the module's functions with its prefix, as `wire-impl-Inbox-take_head-returns-clause-waits`, and the goal's type is `needs.NAME-goal` after `use Rattle.CRATE.crate.needs as needs`.
- **`#![targets("x86_64-linux")]` is accepted in a `.rs` crate root** and removes the 32-bit goals that otherwise come with every `usize` sum (`a usize may have 32 bits here`).
- **Keep `requires` off what dialect code calls.**
  Dialect code has to prove a callee's `requires` too, so give the API that `.rs` code uses no `requires`, and check at run time instead; keep functions with `requires` private to the `.rt` module.
- **Another crate's `.rt` code takes a dependency's contracts and specs.**
  `keratine-client`'s `response_head.rt` calls `keratine::head::parse_fields` and its neighbours, made `pub` in a `pub mod`, and its clauses name `keratine-core`'s definitions with `ghost { use Rattle.keratine.specs.Head as spec };`.
  Its contracts proved from the callees' `ensures` with no answer in `proofs/`, and four planted bugs were each refused by the clause they broke.
- **A binary beside the library takes the library's `specs/` and `proofs/` too.**
  `live_check` in `keratine-mysql`, a `rattle_binary` in the same package as the crate, failed with ``module `Rattle.keratine_mysql.crate`: not found`` once the package had `proofs/`; `proofs = []` and `specs = []` on the binary ended it.
- **A struct in a `.rt` module that dialect code drops needs `#[derive(Drop)]`.**
  `#[derive(Clone, Debug)]` alone left `replies.rt`'s `Column` linear, and every `.rs` line that let one go out of scope was refused with `a value that can't be dropped is lost here`.
- **A lifetime on an impl joins the names.**
  The methods of `impl<'a> Reader<'a>` are `fields-impl-Reader-a-take` and so on, in goals and in `Invariants.antt`.
- **A clause sees a modeled local as its model, and a reference field with `.now`.**
  `struct Reader<'a> { rest: &'a [u8] }` with the model `λ rest. rest.now` let `take` say `self.old ≡ part.now ++ self.new`, and a loop's invariant over `now.reader` read the bytes left; a measure needs `.now` on such a field too.
- **Dialect code proved without help; contracts on loops did not.**
  Every `while` and `for` in a contracted function needs an invariant in `proofs/Invariants.antt`, and every `while` or `loop` in total code a measure, before the tactic even tries the other goals: until then the error says `has goals that proofs/ doesn't answer`.

### Dialect code

- **`std::any::type_name` needs `T: Any`, which `T: 'static` doesn't give.**
  In the blanket `From` of `HttpError` (#158), `type_name::<E>()` with `E: std::error::Error + 'static` was refused with ``error: `E` doesn't implement `Any`, since `E` doesn't implement `Spelled` ``; `E: std::error::Error + Any` ended it, and that function proved with no answer.
  The bound then reaches the callers: a `?` on a `PoisonError` that holds a `MutexGuard` got `a lifetime may not live long enough`, and a generic function's `E` has to say `+ Any` itself.
  At a type with a parameter, such as `SendError<u32>` or `Box<io::Error>`, the call compiles and runs unproved, and the proved build refuses it with ``no proof can be generated yet for `Any` for a type that its `TypeId` doesn't determine in the logic``; the logic has the bound for a struct or an enum with no parameters, as the top of `core/src/any.rt` says.
  The name has the path that defines the type, private modules in it, as `kera_json::error::JsonError` and `std::io::error::Error`.
- **Elided lifetimes follow Rust's rules, not a guess.**
  `fn body_of(message: &[u8], expected: u8, name: &'static str) -> Result<&[u8], TlsError>` was refused with `error: a lifetime has to be written here`, since two inputs are references; `fn body_of<'m>(message: &'m [u8], …) -> Result<&'m [u8], TlsError>` fixed it.
- **Large dialect crates proved unchanged.**
  `kera-tls` and `kera-x509`, about 4,000 lines, compiled with that one error and proved with no change; `proved = False` on the rules during the first runs gave a loop of seconds, and the proved run took about 4 minutes once std was proved.
- **`std::os::linux::clock_gettime` has a `requires` that dialect code proves.**
  A timing binary in `kera-gzip/check` was refused with ``error: `cpu_seconds` has goals that proofs/ doesn't answer``, for `clock_gettime-requires-clause-buffer_2` (a 16-byte buffer) and `clock_gettime-requires-clause-may_pass`.
  A `proofs/Lib.antt` in the binary's package with `pub from Rattle.core.specs.Lemmas.Auto use auto as default_tactic` answered both, as `kera-aead/bench` does.
- **A `static` that the crate's own `const fn` computes needs `const_eval = True` too.**
  Rattle's reference asks for it when a constant runs another crate's `const fn`, but `static TABLE: [u32; 256] = table();` in `kera-gzip` (#85), whose `table` is a `const fn` of the same crate that fills an array in two `while` loops, stopped the theorem step with ``error: the codegen interfaces don't describe `generated_7f443bcd057b90f4`, so one is out of date, or a constant needs it and the crate's rule lacks `const_eval = True` ``.
  With the flag the crate proved as written, and the table was 1 KiB of read-only data, `kera_gzip::crc::TABLE` in `nm`, which the O3 loop reads.
- **A `&mut self` call can't take an argument that borrows the same value.**
  Rust's two-phase borrows don't exist: `random.bytes(random.below(90))`, with both methods on `&mut self`, was refused with `this is mutably borrowed while it is already borrowed` (#47).
  Compute the argument into a local first, or give the type a method that does both.
- **Under gVisor, `UdpSocket::recv` and `TcpStream::peek` can fail, and every lookup by name did.**
  They call `recvfrom` with five of its six arguments set, which Linux allows and gVisor doesn't: under `docker run --runtime=runsc`, `recv` failed with `Bad address (os error 14)` once the answer came, and `to_socket_addrs` with `failed to lookup address information: no name server answered` (#49).
  Whether `recv` fails depends on what the code before it left in `r9`, so a probe that works proves nothing; `recv_from` sets all six, and `notes/decisions/client.md` ("Names on Cloud Run's first generation (#49)") has the rest.
- **A signal is read, not handled, and only if every thread blocks it.**
  `std::signal::Signals::new` blocks the signals and gives a `signalfd`; a thread blocks what its parent blocked when it started, so it is called first in `main`, and it fails once any thread has started (#56).
  Its descriptor goes into an `epoll` set like any other, which is how a program waits for a second signal and something else at once.
- **A test that has to fill a socket makes its buffers small, on the listener for the server's side.**
  std has no method for `SO_SNDBUF` and `SO_RCVBUF`, but `std::os::linux::setsockopt_sndbuf(fd, 1, 7, Some(&bytes), 4)` and `setsockopt_rcvbuf(fd, 1, 8, …)` set them, and a socket takes over its listener's when it is accepted, so a test in the server's process finds the listener with `getsockname` by its port (#142).
  In `keratine-tls` that took a flood from about 200,000 records a client to about 8,000; the client's buffers alone, at 64 KiB, took it to 110,000.
  `getsockname` wants a 128-byte buffer and the size `[128, 0, 0, 0]`, and its goals and `setsockopt`'s, such as `getsockname-requires-clause-buffer_3_form`, were answered by a `proofs/Lib.antt` with the default tactic, as `clock_gettime`'s are.
- **A test can stand in for a vanished peer with one whose window is closed.**
  `unshare -Urn` failed on Ubuntu with `write failed /proc/self/uid_map: Operation not permitted`, and a test has no network to take away, but Linux's `TCP_USER_TIMEOUT` counts a peer that reads nothing as it does one that is gone (#187).
  `std::os::linux::setsockopt_user_timeout(fd, 6, 18, Some(&millis.to_le_bytes()), 4)` proved in `keratine-core` with no answer; `tools/vanish/run.sh` has the real case, with containers.
- **`/proc/net/tcp` shows that a socket is probed, and when next.**
  `setsockopt_keepalive`, `setsockopt_keepidle`, `setsockopt_keepintvl` and `setsockopt_keepcnt` on a listener hold for what it accepts, and proved in `keratine-core` with no answer (#195).
  The sixth field of the socket's line is `02:` and the hundredths of a second, in hexadecimal, until the next probe, which a test in the server's process reads.
- **A `write_all` under `set_write_timeout` can take several times the limit.**
  Linux gives a write that ran out of time as a short one, `Ok` with a smaller count, if a part of it went into the buffers first, and `write_all` then writes the rest with the whole limit again: 40 MiB to a server that read nothing, in writes of 64 KiB, took 6.3 s under a limit of 2 s (#163).
  To take a short write after the limit's length for the timeout, as `keratine-db-wire` did until #233, gives up a server that takes a little at a time, since Linux wakes a writer only once a third of its full buffer is free.
  The remedy is slices: `set_write_timeout(Some(Stall::slice(limit)))`, and `kera_async::Stall` to say when a try that got nothing is the end; a future that waits with `Interest::Write` needs the same, and `kera_async::TcpStream::write` does it (#233).
- **A full socket has room for a little more a fifth of a second later, though nobody reads.**
  Linux probes the window then and sends what still fits, 47,164 bytes on the loopback, so a write that finds room at the end of a limit doesn't show that the server took anything in it (#230).
- **A server that reads slowly isn't seen to until its window opens, a good part of its buffer at a time.**
  One with `SO_RCVBUF` at 65,536 that read 32 KiB each 2.4 s let nothing go for over 4 s, and one at 16,384 that read 4 KiB each third of a second let some go in time, so a test of a slow reader makes the buffer small beside its steps, and raises it again for the rest, which would take minutes (#233).
- **A test of a time limit on a full socket counts from when the socket was full.**
  `/proc/net/tcp`'s fifth field tells how much Linux holds; counted from the call, sealing 14 MiB for TLS in a dev build came on top, and at a load of 300 took longer than the limit under test (#233).
  Look at every line with the peer's address and port, since the first may be a connection of a minute ago that had the same port, in `TIME_WAIT` and holding nothing.
- **A test that needs a little room in a full socket is tried against the bug first, many times.**
  To have the server write 24 bytes into a socket that Linux doesn't call writable yet (#145), the client reads a part of what waits, and with buffers near the loopback's segments of 64 KiB that made room in 4 runs of 12, while 512 KiB to send, 128 KiB to receive and a read of 128 KiB made it in every run.
  One read of 1 KiB before the response had filled the sockets took the catch from 10 runs of 10 to none, and `keratine-core`'s `sweep` fills the room again within 250 ms, so the write under test has to follow the read at once.
- **A sleep in a test may make it miss its bug, never fail without one.**
  A test that slept 200 ms for the server to have begun its answer failed 40 runs of 96 with 24 harnesses at once and ten busy loops on one processor, where 60 runs with 8 and three had all passed (#217), so raise the load before calling a failure not reproducible.
  Wait for the thing itself: the response's first bytes, or for what the peer has read, `/proc/net/tcp`, whose fifth field has the bytes sent and not acknowledged and those received and not read.
  A failure that has gone is half of it: the same test, repaired, passed 20 runs of 20 with its bug planted, since what it tests for was seldom there to meet.
- **"At once" is told by the distance to a long timeout, and every other timeout of the server is longer too.**
  `keratine-core/stop:stop_test` held a stop to 1 second where `stop_timeout` was 5, and a loaded machine took longer; with 60 seconds to wait out and a limit of 20 it passed under any load tried (#224).
  A second GOAWAY that a planted bug left out then came all the same, from `idle_timeout`'s default of 10 seconds, within the limit, until the test's server set that to 60 too.
- **A test that expects an answer gets a long limit, and one of a timeout has only that limit short.**
  `keratine-client`'s tests shared a client of 300 ms for the head and the body alike, and one of them failed 16 runs of 40 with 48 harnesses at once and 150 busy loops on one processor, where 60 loops failed none (#236); a client that took one limit for the other would have passed.
  Where a whole exchange has to outlast a limit that no single wait does, run it again with a longer limit and longer pauses when it times out, as `at_a_limit_that_holds` does: a bug times out at every size.
- **A planted bug that a test passes may be no bug.**
  A deadline given to a wait whose caller sets it anew at each wake changed nothing (#236), so see what the planted code does before blaming the test.
- **A shell test holds a handler with files, not with a sleep.**
  A handler that makes one file once it has the request and answers once there is another lets the test put a signal, a refused connection or an HTTP/2 frame before the answer, however slow the machine is (#224).
- **SIGINT to a child that a shell script started with `&` does nothing if the program doesn't take it,** since a shell without job control starts such a child with SIGINT ignored, so a missing subscription shows as a server that goes on, not as status 130 (#224).
- **Several planted bugs take one proved build, chosen by an environment variable.**
  `std::env::var("PLANT")` in the code under test, in a build that is thrown away, ran two bugs and none over the same harness (#217), where a build for each takes minutes when the bug is in a crate far below the test.
- **A script that plants bugs leaves the last one in `bazel-bin`.**
  It puts the source back and not the harness, so tests run from `bazel-bin` after it met `TCP_NODELAY` still missing, in 6 runs of 8 of the test for it, which looked like a failure of the code under load (#221); build again before anything else is run from there.
- **A script that plants bugs gives each test a limit of its own.**
  A bug may leave a test waiting for ever, and `timeout 200` around the script that ran them all ended that script and not the test, which held its pipe open, so the caller waited on (#234); `timeout -k 2 30` before each run of the harness ends it, with 124 for a failure.
- **The unproved loop of `keratine_client_test` over a change to `keratine-core` takes `proved = False` in four packages,** `keratine-core`, `keratine-cors`, `keratine-test` and `keratine-client`, since its tests take `keratine_cors`, whose tests take `keratine_test`.
- **A `Box<dyn T>` that is only `Send` can sit in a type that is `Sync`.**
  In a `Mutex` that is never locked, `get_mut` reaches it through `&mut self`, and that proved with no answer (#221): `StreamingResponse` would otherwise have stopped being `Sync`, and an `async fn` that holds a `&StreamingResponse` over a wait being `Send`.
- **`FIONREAD` tells whether a socket holds unread bytes, without reading them.**
  `std::os::linux::ioctl_fionread(fd, 0x541b, &mut count)` with a `[u8; 4]` proved in `keratine-core` with no answer (#201); it gives 0 for the end of what the peer sends, which a peek can't tell from bytes when some wait before it either.
- **A test that several workers are held is run on one processor beside others too.**
  `taskset -c 7` around eight harnesses at once and three busy loops ran #201's tests, which hold every worker past a timeout, 40 times each in the minute that the quiet machine took, and showed that their margins of half a second hold.
- **A blocking socket can be read and written without waiting, call by call.**
  `std::os::linux::recvfrom(fd, buffer, 0x40, &mut address, &mut size)` and `sendto(fd, bytes, 0x40 | 0x4000, None, 0)`, with `MSG_DONTWAIT` and `MSG_NOSIGNAL`, proved in `keratine-client` (#210), so threads that wait and futures that must not share one socket with no `set_nonblocking`, which changes every copy of the descriptor.
  `recvfrom` wants two things proved that a loop around it, which repeats an interrupted call, hid.
  `size` has to be `[128, 0, 0, 0]` at each call, which writes it, so an array outside the loop left ``connection-impl-Tcp-receive-recvfrom-requires-clause-buffer_5_form`` open, and one made anew inside the loop ended that.
  The flags have to be ones that `may_pass` allows, so a function that took them as a `u32` left ``recvfrom-requires-clause-may_pass`` open, and one that takes a `bool` and chooses between two constants itself ended that.
- **A test for a lost wake says how long it may take, and wakes nothing itself.**
  Four of #210's planted bugs passed at first: a time limit polled the future again and it found what it had missed, an alarm that had rung before the test began was taken for the wake, or a server that went on talking woke it.
  So give the future a waker of its own once all is quiet, have the server say nothing more, and assert that the answer came well before the limit.
- **A future that never waits is tested with a reader slower than its peer.**
  A read on the loopback finds its socket empty now and then, however fast the other side writes, and a test of what happens when it never does (#215) then passes with its bug.
  `thread::sleep(1 ms)` after each 16 KiB, in the future itself, keeps bytes in the socket, and the bug held the one worker of a server until the test's client gave up.
- **No signal can be set to ignored, and no limit can be set.**
  `std::os::linux` has no `rt_sigaction`, its `rt_sigprocmask_block` is private to `Signals::new`, and `Signal` names `SIGHUP`, `SIGINT`, `SIGQUIT`, `SIGUSR1`, `SIGUSR2`, `SIGTERM` and `SIGWINCH` alone, so `SIGXFSZ` keeps its default action and ends a process that writes a file at `ulimit -f` (#77).
  `prlimit64` reads a limit, but its `may_pass` wants the new limit's pointer to be 0, so a test can't lower one; a shell test sets it with `ulimit` before it starts the program.
  Nor can a program raise its own soft `RLIMIT_NOFILE` to the hard one, as Go and the JVM do at startup (#79): Rattle's table, `logic/linux/signatures/src/Signatures.antt`, allows `prlimit64` only with `eqb (argument 2) 0`, the `raw` module that calls it without the `requires` is private, and std has no `setrlimit`, so `keratine-core` logs the `ulimit -n` that would raise it instead.
  Dialect code that calls it proves its two `requires` as for `clock_gettime`: `kera-log` got ``error: `rolling-file_size_limit` has goals that proofs/ doesn't answer`` for `prlimit64-requires-clause-buffer_4` and `prlimit64-requires-clause-may_pass`, which a `proofs/Lib.antt` with the default tactic answered.
- **Returning from `main` ends the threads still running,** as `exit_group` does.
  A server whose worker slept 10 seconds in a handler exited about 530 ms after SIGTERM, once `stop` had let that worker go and `main` had returned (#56).
- **A test that sends a signal runs the program as a child of a shell test.**
  The library can't start a process, and SIGTERM to the test's own process ends the runner, so `keratine-core/stop:stop_test` is `rules_shell`'s `sh_test` with the `rattle_binary` in `data` and its `$(rootpath)` in `args`, and talks to it over bash's `/dev/tcp`, with no client to install.
- **`thread::Builder::name` names a thread to Rattle alone.**
  To split a server's CPU time by thread (#58), `/proc/PID/task/*/comm` of an `example-todo` whose threads are named `keratine-worker-N` and `kera-log` read the program's name, `todo_async`, for every thread, so a profile by thread name needs the threads to count their own time.
- **Where `perf` isn't allowed, a lock's contention is counted with `try_lock`.**
  To find what 64 workers shared (#59), on a machine whose `perf_event_paranoid` is 4, a scratch build took the table's `Mutex` with `try_lock` first, counted its failures and then called `lock`, timed how long the guard lived in a wrapper whose `Drop` adds `Instant::elapsed` to an `AtomicU64`, and timed each `epoll_wait`; `/proc/PID/task/*/status` summed over the threads gave the voluntary context switches.
  `Mutex::try_lock` returns a `Result` in the dialect, as in Rust, and std's lock spins, then yields, then queues (`os/src/lock.rt` in the library), so one held across a system call was held 0.77 µs on average with 32 workers on 8 cores and 1.87 µs with 64.
- **`Condvar::notify_one` makes a system call even when no thread waits, and the futex under it is private.**
  The dialect's `Condvar` (`library/std/src/lang/rust/sync/condvar.rt`) adds to its counters and calls the `wake` intrinsic on every notice, and `std::sync::futex` is `pub(crate)`, so dialect code has no word of its own to sleep on (#90).
  In a dev-built test harness, a turn of a `Mutex<bool>` and a `Condvar` took 483 to 1,044 ns for a take and a give-back with no other thread, and one of an `AtomicBool`, which locked and notified only when a thread slept, 54 to 103 ns; with 16 threads queued both took the same, and in an O3 server the atomic one answered fewer requests, so the saving is only for a lock that is seldom waited for.
- **Rattle's tracer profiles without `perf`.**
  `bazel build @rattle//tools/tracer` from another module builds it, and `tracer instrument PROGRAM COPY /dev/shm/NAME-trace LIST` copies an executable with a zone on each function that the list names (`zone keratine::server::*`), whatever it was built with; the copy ran an O3 server at about nine tenths of its rate, and `tracer report` gave each function's calls, own and total time, and the system calls and contended locks (#57).
  The trace's path has to end in `trace` (`the trace's path has to end with "trace"`), what O3 inlined has no zone (`note: no function is left for keratine::server::take_job`), and a 6-second run of 1.3 million requests wrote 1.5 GB to `/dev/shm`.
- **The tracer's JSON says whose lock a wait was for.**
  `tracer report` gives `os::lock::contend` one row, all locks together, and a function's own time less its callees' is no measure of its waits, since O3 inlines callees that take other locks (#69).
  `tracer json TRACE 0` gives every zone with its thread, start and length, 2.2 GB for a 4-second run, and a short script that sorts each thread's zones by start and charges each `os::lock::contend` to the innermost zone around it split the waits of #57's server by the lock: the connection's in `h2::answer` and `H2Conn::armed`, the ring's in the functions that `take_turn`, `job_done` and `take_job` were inlined into.
  Zones come out in the order they end, not start, so a stack over them unsorted charges nothing right.
- **A phase named after a function that O3 inlines falls back to `thread`.**
  `phase keratine::server::work as worker` in the tracer's list named the workers' phase until #93 shortened the ring's functions, after which O3 inlined `work` into its thread's closure, `tracer instrument` printed `note: no function is left for keratine::server::work`, and the workers' waits came out under the phase `thread`.
  So read `tracer instrument`'s notes for each build that is compared, and count a phase that went missing under `thread`.
- **Where `perf` isn't allowed, a thread's processor time is in `/proc/PID/task/TID/schedstat`, and a lock it must not take is held by a test.**
  The first field of `schedstat` is the nanoseconds that the thread has run, where `utime` and `stime` in its `stat` count ticks of 10 ms; over 10 seconds of load the poller of `example-todo` ran 6 to 31 ms, a few ticks, which `schedstat` told apart run by run (#91).
  To show that the poller takes no table lock on a wake where no deadline has come, a test held every shard's table lock for a second and counted the poller's wakes meanwhile, behind `#[cfg(test)]`: 4 a time, and 0 or 1 with a lock put back in either place it had been, which the test refused.
- **`perf` resolves Rattle's functions, but only LBR gives their callers.**
  With `perf_event_paranoid` at 1, `perf record -g` gave garbage callers, since Rattle's code keeps no frame pointer, and `--call-graph dwarf` gave none past the sampled function, but `--call-graph lbr` on an Intel processor gave whole user-space chains, a system call's samples charged to its caller (#57).
- **Rattle's executables share one build id, so `perf` names a second one's functions from the first.**
  Two O3 builds of `example-todo` both carried `Build ID: faf2c063b09216d582b8f53cf56580670bff29af` (#70), and `perf report` on the second's samples printed the first's names from `~/.debug`, such as `core::panicking::impl-Location::text` where `os::lock::contend` was; `perf buildid-cache --remove BINARY` before each report and `perf record -N`, which caches nothing, gave each its own.
- **`to_string()` on a `&str` formats it.**
  The library's `ToString` is the blanket impl over `Display`, with no special case for `str`, so `perf` found `Formatter::pad`, `write_str` and a growing buffer under `kera-log`'s copy of a record (#70); `String::from(text)` allocates the length once and copies.
  Where `to_string()` dereferenced a `&&str` on its own, as over `segments.iter()`, `String::from(segment)` was refused with ``error: `String` doesn't implement `From<&&str>` `` (#83); `String::from(*segment)` builds.
- **The tracer's `count` probe measures on a busy machine.**
  `count std::fmt::formatter::impl-Formatter-W::pad* as pad` in a list counts every copy of the formatter's `pad`, and the count over the requests stayed within 2% across runs of one program, 47.02 to 47.09 before #83 and 21.50 to 21.90 after, at a load average of 69 to 150, where the processor time a request spread by a fifth between runs.
  A function's own time a call spread as far as the change, so count the calls that a change removes before timing it.
- **`perf report`'s names were wrong for `example-todo`; look the addresses up with `nm`.**
  Two O3 builds of `example-todo` with different code (#73), and one that another session had built, carried the same GNU build ID, `faf2c063…` in `readelf -n`, while `keratine-core/bench:load` and `kera_embed_tool`, which link no C, had 8-byte IDs of their own; `perf report` then named a sample at `keratine_gzip::filter`'s address `kera_gzip::deflate_into`, and gave `kera_gzip` 0.45% of a profile in which no sample fell in it.
  `perf record -B -N` and an empty `PERF_BUILDID_DIR` didn't change the names; the samples' addresses from `perf script --show-mmap-events -F ip,sym`, less the executable's base from its `PERF_RECORD_MMAP2` line, looked up in `nm -n -S`, gave the shares.
  It isn't fixed: the dev, O3 and `whole_program` builds of `example-todo` at `b04971c` all carried `a5fc0131…`, and O3 builds of two commits of 20 December both `faf2c063…` (#88).
- **A thread's share in `perf` comes by its id, in the order the threads started.**
  Every thread of `example-todo` has the program's name, so `perf script --hide-call-graph -F tid` counted each thread's samples, and the poller was the fourth entry of `ls /proc/PID/task | sort -n`, after the main thread and two that the program starts before the server, the one whose voluntary context switches in `/proc/PID/task/TID/status` rose by four a second while the server was idle, as its sleep of 250 ms does (#68).
  `perf`'s own list of threads leaves out those with no sample, so count from `/proc`, not from it.
- **On a busy machine, a tracer zone's total counts the time its thread was descheduled in it.**
  At a load average of 40 to 60, `log_with`'s zone took 2.7 to 12 µs a request on one build and 1.6 to 1.9 µs on the next, while the server's processor time a request, from `utime` and `stime` in `/proc/PID/stat`, was 20.2 µs on both (#82); `tracer json` showed the difference as a few hundred lock waits of 0.3 to 1.3 ms each, a holder that Linux had descheduled.
  So compare zones across builds that take turns, and read the processor time beside them.
- **Where `perf` isn't allowed, `ptrace` samples a program that the sampler starts.**
  With `perf_event_paranoid` at 4 and `ptrace_scope` at 1 (#88), a Python script that started `example-todo` as its child could `PTRACE_SEIZE` each thread and, 100 times a second, stop the runnable ones with `PTRACE_INTERRUPT`, read `PTRACE_GETREGS` and the stack through `/proc/PID/mem`, and `PTRACE_CONT`; the server answered as many requests sampled as not.
  Most stops caught a worker waiting for a processor, not running, so a sample counts only if `run_delay`, the second field of `/proc/PID/task/TID/schedstat`, didn't grow between a read just before the stop and one after it, and if `rax` isn't `-EINTR` or a restart code from a system call that the stop broke: 7,779 of 49,418 stops were left, and they still put 65% of `/health` in the kernel where `/proc/PID/stat` said 52%, so weigh the kernel's and user space's samples by `stime` and `utime`.
  Callers come from stack words just after a `call` to the function below, read in the executable's bytes: Rattle's code keeps no frame pointer, and `readelf -S` shows `.eh_frame` at 68 KiB, describing the C in `.text` and nothing of `.rattle.text`.
  Accepting any `call` instruction's return address as a caller put 21% of `/api/todos` under `PathPattern::matches`, which calls no handler, from stale words in frames; requiring the call's target to be the function below, or an indirect call within eight words, gave 2%.
- **The tracer gives C functions no zone.**
  `zone sqlite3_step` and `zone ksq_*` in a list for `example-todo` got `note: no function is left for sqlite3_step` and `note: no function is left for ksq_*` (#88), though `nm` lists `sqlite3_step` at `0xbdf60` in `.text`, so SQLite's time is seen only from the Rattle functions that call it, such as `keratine_sqlite`'s `query`.
- **A tracer list with many small functions changes what it measures.**
  `zone keratine::*`, `kera_h2::*`, `kera_hpack::*` and `kera_log::*` on the O3 server gave 191 events a request, 64.5 million in 6 s, traced HTTP/2 on `/health` at 51,832/s against about 170,000/s untraced, and charged 17 s of lock waits to the run (#88); a list of the server's and HTTP/2's functions and a dozen others ran at 165,000/s.
- **A byte string of over 65,536 bytes has no proof, but an array of shorter ones has.**
  With a file of 1 MiB in `example-todo/static/` (#159), the theorem of the crate that `embedded_files` wrote stopped with `error: no proof can be generated yet for so long a string, constant or static`, at the literal, and with 6 MB of it on standard error, which Bazel leaves out as `exceeds maximum size of --experimental_ui_max_stdouterr_bytes`; the text is under `bazel info execution_root`, in `bazel-out/_tmp/actions/stderr-N`.
  `embedded_files` now writes such a file as an array of shorter ones (#173).
  The limit is on each array, not on a static's bytes: `static F: [[u8; 65536]; 17]` with `F.as_flattened()` proved with no answer and gave over 1 MiB as one `&'static [u8]`, but its theorem took 5.2 GB of memory, and one of 4 MiB over 11 GB (`notes/decisions/static.md`, "Large files in pieces (#173)").
  The limit is Rattle's, for a string or a table of scalars (`compiler/proving/proof-terms/tests/unsupported/data/src/statics.rs`); a measuring program with `proved = False` read its files at the start and `leak`ed them to `&'static [u8]`.
- **A step's peak memory differs from run to run, by almost twice, so measure it several times.**
  The theorem of one crate with 1,048,000 bytes took 5.20, 2.98, 4.98, 2.99 and 5.12 GB in five runs, and one with 524,000 bytes 1.76 to 1.78 GB in six and 2.94 in one (#173); a single run had put the second at a third of the first.
  To run a step again without Bazel's cache, take its command from `bazel aquery --output=jsonproto 'mnemonic("RattleTheorem", //pkg:crate)'`, build once with `--remote_download_outputs=all` so that its inputs are on the disk, and run it in `bazel info execution_root` with `--output` elsewhere and an empty `OUTPUT.cache` directory beside it; `--disk_cache=` instead proved the standard library again.
- **`proof_megabytes` tells Bazel what a crate's proof takes.**
  Each step reserves memory, 3,520 MB for a theorem and 4,000 for a verdict if the rule says nothing (`bazel/proofs.bzl`), so a crate whose theorem takes more says so with `proof_megabytes = 5200`, and Bazel starts less beside it; `bazel aquery` shows it as `resources:memory` (#173).
- **`Cow<'static, [u8]>` works in the dialect, and proved with no answer.**
  `Response`'s body and `kera-h2`'s are one (#159), and `respond<B: Into<Cow<'static, [u8]>>>` took every call that passed a `Vec`, `Vec::new()` included, with no change.
- **`#[repr(align(64))]` and a `thread_local!` of a `Cell<usize>` proved in the dialect as written.**
  `kera-log`'s queue for each thread (#82), a struct aligned to a cache line around a `Mutex<Vec<…>>`, held in a `Vec`, and picked by a `thread_local!` index that a `static AtomicUsize` hands out, built and proved with no answer, with `const_eval = True` on the crate's rule for the thread-local.
- **A block that one thread allocates and another frees stays with the first one's heap.**
  Rattle's allocator has a heap for each thread, and each keeps an empty page of every size that it has used, 512 KiB or 2 MiB of it for blocks over 8 KiB, so buffers of 16 to 64 KiB that crossed 32 workers took a server that held 31 KB to 101 MB (#199); one pool of buffers of one size ended it.
  A `#[global_allocator]` in a `.rt` module that wraps `std::alloc::Heap` and counts tells a leak from this, in a scratch binary with `proved = False` and `const_eval = True`, and `std::alloc::release_kept()` gives back what the calling thread's heap holds unused.
- **`eprintln!` panics when standard error can't be written, as in Rust.**
  With `2>/dev/full`, `example-todo` stopped cleanly and then died with `SIGILL`, exit status 132, from an `eprintln!` after the server had stopped (#74); a message that may meet a full disk goes through `writeln!(std::io::stderr(), …)` with its error ignored.
  `example-todo:full_disk_test` runs it with standard error and `--log` on `/dev/full`, where every write fails with `ENOSPC`, and reads the port that it can't print from the inodes in `/proc/PID/fd` and the listening entries of `/proc/net/tcp`.
- **std's DNS steps can be called one at a time.**
  `std::net::dns::Resolver::of_system()` gives what `/etc/resolv.conf` says, and `std::net::dns::message::{Name, answer_to}` build a question and read an answer, so a probe of a few dozen lines in the dialect found the failing call above with no copy of std.
- **A trait object from another crate, with `&mut self` methods, proved with no answer.**
  `keratine-core`'s `Secure` and `SecureConnection` (#39), held as `Option<Box<dyn SecureConnection>>` in a struct that crosses threads and implemented in `keratine-tls` over `kera_tls::ServerConnection`, with a method that returns `Option<&[u8]>`, proved as they were written; a callback that fills two fields of the same struct was passed as a generic `F: FnMut(&[u8])` after `let Conn { link, inbox, .. } = &mut conn;`, not as a `&mut dyn FnMut`.

- **A function that takes two closures and returns `impl Fn(&Request) -> …` proved with no answer, and its closures' types are inferred.**
  `guarded` in `keratine-core` (#157) returns `impl Fn(&Request) -> HandlerResult + Send + Sync + 'static` over a guard's `Fn(&Request) -> Result<T, HttpError>` and a handler's `Fn(&Request, T) -> HandlerResult`, and went into a `Box<dyn Fn>` as any closure does, so no boxed struct was needed.
  A handler with one argument too many is refused where it is registered, with ``error: `{closure}` doesn't implement `Fn<(&Request,), Output = Result<Response, HttpError>>` ``.
- **A type can implement `Fn` for two argument lists, and it goes wherever either is asked for.**
  `keratine-core`'s `With<S, H>` (#168) has `impl<'a, S, R, H: Fn(&S, &Request) -> R> Fn<(&'a Request,)>` and one for `(&'a Request, T)`, each with `type Output = R` and `fn call(&self, (req,): (&'a Request,)) -> R`, and no `FnMut` or `FnOnce` beside them; it went into a `Box<dyn Fn>` and proved with no answer.
  The function that takes the closure has no `Fn` bound then, so nothing gives the closure's parameters their types: `with(&todos, |todos, req| …)` was refused with `error: this needs a type annotation`, and `|todos: &Todos, req: &Request|` ended it.
- **A method generic over `FromStr` that prints `T::Err` proved with no answer.**
  `keratine-core`'s `param_as<T>` with `where T: FromStr, T::Err: Display` (#172) was read at `bool`, `u32`, `f64` and an enum whose `Err` is a `String`; `ParseBoolError` prints ``provided string was not `true` or `false` `` and `ParseIntError` as Rust's does.
- **A `#[macro_export]` macro that writes impls works from another crate and through a re-export, and proved with no answer.**
  `kera-json`'s `json_fields!` (#178), passed on by `keratine` with `pub use kera_json::json_fields`, ran in `keratine-test`, which doesn't list `kera_json`, since every path in it starts with `$crate` or `::std`.
  A list is made complete by a pattern with no `..`, `let Self { $($field: _),* } = self;`, whose error is ``some fields are missing: `y` `` at the macro's call, and a rule that starts with a word, as `(ToJson for $name:ty { … })`, goes before the one that starts with `$name:ty`.
- **A `macro_rules!` can be a derive.**
  There are no procedural macros, but `#[macro_derive(attributes(json))]` on a macro with `derive() (…struct…) => {…}` rules makes `#[derive(NAME)]` run it, with `#[json("key")]` on the fields for it to read (Rattle's `docs/MACROS.md`, "A derive's helper attributes"); one that wrote a `ToJson` compiled unproved in a scratch crate (#178).
- **A `for<'a> Fn(&'a T) -> Pin<Box<dyn Future<Output = R> + Send + 'a>>` proves with no answer, and a trait that boxes the future for the caller doesn't.**
  Async handlers (#193, `notes/decisions/async.md`) are registered as `|req: &Request| Box::pin(quote(req))`, and `Waker::from(Arc<impl Wake>)`, `poll` through `Pin<Box<dyn Future>>` and an `async move` block that owns what its inner future borrows all proved.
  The bare `async fn` is refused where that `Fn` is asked for: ``error: `fn(&Request) -> future` doesn't implement `Fn<(&Request,), Output = PinBox<..>>` ``.
  A trait with `type Made: Future + Send + 'a`, implemented for every `F: Fn(&'a Request) -> Made`, compiled and ran unproved, and the proof said ``no proof can be generated yet for a `dyn` that hides a generic associated type with a lifetime`` at the `Box::pin`; with `&'a self` in place of `&self` it said `no proof can be generated yet for a call that needs a bound between lifetimes which the function's trait doesn't have; write the bound in the trait`.
  So try such a trait with the proof on before building on it.
  A closure whose result is written `-> Pending<'_>`, passed where a trait and not an `Fn` bound is asked for, gave `this has to work for every lifetime, and doesn't`.
- **A closure whose boxed future borrows its argument can borrow what is around it only through a lifetime in that argument.**
  With `F: for<'t, 'c> FnOnce(&'t mut Transaction<'c>) -> Waiting<'t, T, E>` (#207), a closure that captured a `&str` was refused with `a value is dropped while it is borrowed`, since its future had to live for any `'t`.
  `&'t mut AsyncTransaction<'c, 'env>`, with a `PhantomData<&'env ()>` in the struct and `'env` a parameter of the function, says that `'env` outlives `'t`, and took it.
- **A bound between a struct's own lifetimes reaches every closure that is boxed over it.**
  With `struct AsyncTransaction<'c, 'env: 'c>` in the same place, all compiled and ran unproved, and the proof refused each async block that called a method of it: ``no proof can be generated yet for a call that needs a bound between lifetimes which the function's trait doesn't have; write the bound in the trait``.
  Without `: 'c` it proved, and nothing had needed the bound.
- **A trait's method can lend what `self` borrows, by `Self: 'p`.**
  `fn into_bound<'p>(self, sql: &'p str) -> Result<(Cow<'p, str>, Cow<'p, [Value]>), DbError> where Self: 'p`, implemented for `&[Value]` with `Cow::Borrowed(self)`, proved with no answer (#207), which gives a future its parameters without a copy where a callback would have had to end before the first wait.
- **A closure that returns a future which borrows what the closure owns has to be a struct with an `Fn` impl.**
  `with_async` in `keratine-core` (#205), as a function that returned `impl for<'a> Fn(&'a Request) -> Pin<Box<dyn Future<Output = R> + Send + 'a>>` over an `Arc` of the state and the handler, was refused with `a lifetime may not live long enough`.
  `struct WithAsync<S, H> { kept: Arc<(S, H)> }` with `impl<'a, S, H> Fn<(&'a Request,)>`, whose `call` clones the `Arc` into an `async move` block, compiled and proved with no answer.
  Its constructor carries the bound `H: for<'a> Fn(&'a S, &'a Request) -> Answering<'a>`, without which a closure's parameters get no types.
- **A blanket impl of a crate's own trait over a public one proved with no answer, beside impls for structs with closures.**
  `impl<S: BodySink> Takes for S` stands beside `impl<S, P, E, O> Takes for Folded<S, P, E> where E: FnOnce(S) -> O, O: Into<End>` (#205), whose `O` only the closure's bound names, and both went into a `Box<dyn Takes>`.
- **A type parameter can't be a `dyn`, even with `?Sized`.**
  `async fn each_row<F: FnMut(&Row) -> … + ?Sized>(…, each: &mut F)`, called with a `&mut dyn FnMut`, was refused with ``a type parameter can't be `str`, a slice or a `dyn`, even with `?Sized`, so write that type in its place, or make the pointer the parameter`` (#212).
  `F: FnMut(&Row) -> …` by value, called with `|row: &Row| each(row)`, took both a `dyn FnMut + Send`, whose future is then `Send`, and a plain one.
- **One file of tests can run over two halves of a crate.**
  `mod tests;` in `lib.rs` and `#[path = "tests.rs"] mod both;` in another test module compile it twice, and its `use super::{SqliteConnection, SqliteOptions};` finds other types each time (#212).
- **One `async fn` serves a caller that blocks and one that awaits, and proved with no answer.**
  `keratine-postgres` (#208) has its protocol as `async fn`s over a connection that is an enum of a blocking socket and a `kera_async::TcpStream`; over the first, a future is ready at its first poll, and `pin!(future)` with `poll(&mut Context::from_waker(Waker::noop()))` takes its result with no allocation.
  An `async fn` that is generic over a trait (`async fn read<S: Rows>(&mut self, sink: &mut S)`) goes into a `Box<dyn Future + Send>` where its `S` is `Send`, and into the plain call where it isn't.
- **A lost wake is not a proof's concern.**
  A `Waker`'s methods promise nothing, so a program that never polls a future again is proved all the same; test a future that wakes its waker before it returns `Pending`, which is the wake that a server loses first.
- **A whole reactor proved with no answer but the default tactic's.**
  `kera-async` (#204) has `async fn`s that borrow a `&mut [u8]` over their waits, a hand-written `Future` that borrows its socket and holds an `Option` of another, `poll_fn` over a `Box::pin`ned generic future, wakers in a `BTreeMap` under a `Mutex`, and an `Arc<dyn Fn(String, u16) -> …>`; all passed on the first proved build.
  Without `proofs/Lib.antt` the `requires` of `epoll_ctl_add`, `epoll_wait` and the like stayed open, as `epoll_ctl_add-requires-clause-bytes_4`.
- **`io::Error` has no `get_ref`, so what it was made from can't be asked for.**
  `library/std/src/io/error.rt` has `kind` and `raw_os_error` alone; an error of one's own of the kind `TimedOut` is told from the kernel's by `raw_os_error()`, which only the kernel's has (#204).
- **A test finds what an `epoll` set holds in `/proc/self/fdinfo/FD`,** a line `tfd: 7 events: 40002001 data: 5` for each descriptor, which shows one that was left behind (#204).
  A test that needs a descriptor used again opens its listener first, since `TcpListener::bind` takes the lowest free number as well as `connect` does.
- **A future that has to outlive the call that polls it is a box of what it owns, and handing it to another thread halfway proved with no answer.**
  `keratine-libsql`'s `Sending` (#216) borrows its session and holds an `Option<Pin<Box<dyn Future + Send>>>`, whose `async move` block owns clones of the client and the reactor; its `Drop` moves the box to a thread that polls a `Vec` of them under one `block_on`, and that first poll there replaces the waker.
  A server made for such a test has to give a request up whose client is gone, as the real one does: one that ran it all the same let a planted bug pass.
- **How often a future waits differs from run to run,** so a test that drops it at each wait first runs it a few times to see how often it can.
  An answer that is there before it is asked for takes no wait: at a load average of 40 on 8 processors, `keratine-libsql`'s tests, which had stopped at the first run that got through, failed a few times in 25 runs on the number of waits that they expected (#211).
- **A connection that stays unfinished, with no network to lose packets in, takes a full listener:** `std::os::linux::listen(fd, 0)` on one that listens already makes its queue one connection long, and Linux then leaves the next `connect` in progress (#204).
- **An `Arc<dyn T>` of another crate's trait, with `Send + Sync` as supertraits, proved with no answer, and so did a `Drop` on a struct that holds one.**
  `kera-h2`'s `trait Room: Send + Sync` (#63), held as `Option<Arc<dyn Room>>` in `ServerConnection`, which sits in a `Mutex` shared by threads and now has a `Drop` that gives its room back, took `keratine-core`'s `Budget` as `let room: Arc<dyn kera_h2::Room> = shared.budget.clone();`, and the build proved both crates as written.

### Porting a crate from crates.io

These came from proving rustls-webpki, rustls-pki-types and untrusted as the dialect (#25); `third_party/rustls-webpki/README.md` lists what changed.

- **An unproved build that passes is half the port.**
  The same crates compiled with `--unproved` for #24, and the proved build still refused five things, all below.
- **An array of arrays has no `concat`.**
  `[says(0), says(1)].concat()`, where `says` returns `[Answer; 2]`, gave `` `[[Answer; 2]; 5]` has no method `concat` in scope `` (#184); `.into_iter().flatten().collect::<Vec<Answer>>()` does the same.
- **A constant that calls a `const fn`, or holds a range, needs `const_eval = True`.**
  Without it: ``the codegen interfaces don't describe `core::slice::RefSlice`, so one is out of date, or a constant needs it and the crate's rule lacks `const_eval = True` ``.
  An unproved build takes such a constant, so the refusal comes only once the proof is on (`keratine-test`, #180).
  `const LOOK_AGAIN: Duration = Duration::from_millis(50)` in `keratine-client`, a crate written from scratch, gave the same error for `core::time::Duration`; a constant of milliseconds as a `u64` needs no flag.
  `const LINGER: Duration = Duration::from_secs(1)` in `keratine-core` gave it again, in `rattle contracts`, the first step of a proved build, which an unproved build skips.
  A constant in a test module gives it as well, as `const LIMIT: Duration` in `keratine-db`'s tests did (#184), and there a function that returns the `Duration` does.
- **A supertrait that a blanket impl provides can loop the trait solver.**
  `trait PemObjectFilter: PemObject` beside `impl<T: PemObjectFilter> PemObject for T` gave ``the bounds here lead back to themselves, or are too large or deep for `--search-depth` `` at each impl; dropping the supertrait, which the blanket impl makes true anyway, ended it.
- **A `dyn` that borrows from a generic value can't be proved yet.**
  `from_buf_inner(&mut self.rd, ..)` with `rd: R` and a `&mut dyn BufRead` parameter gave `no proof can be generated yet for a coercion to a dyn that lends from self, of a type not known to be 'static`; making the callee generic over `R: BufRead` ended it, and `&mut dyn BufRead` is itself a sized `BufRead` to pass to it.
- **`unsafe` in a dialect crate is a goal, not a pass.**
  `mem::transmute` and `str::from_utf8_unchecked` gave `has goals that proofs/ doesn't answer`; the first became a loop, and the second, in a `const fn` where the library's `from_utf8` isn't `const`, got a proof in `proofs/Lib.antt` from `Rattle.core.specs.Lemmas.Text.Utf8`'s `took_last`.
- **Another crate's static of a `dyn`, or a static with another crate's private pointer, can't be read in a proof.**
  `pub static X: &dyn Trait` used from another crate gave `no proof can be generated yet for a pointer to a static that Invariants.antt describes, or whose value another crate doesn't show`, and a static that held pki-types' `AlgorithmIdentifier(&'static [u8])` gave `... a constant or a static with another crate's private field that holds a pointer ...`, even in its own crate once it was borrowed.
  Keep the static private, hold plain bytes in it, and hand out `&'static dyn Trait` from a function.
- **A public associated constant of such a type fails in its own crate, even if nothing uses it.**
  webpki 0.104's `pub const SERVER_AUTH: Self = Self::required_if_present(EKU_SERVER_AUTH);`, whose value holds untrusted's `Input`, was refused at its definition with `no proof can be generated yet for a constant or a static with another crate's private field that holds a pointer, a cell, or a private or generic type with an invariant` and `prove the function as `verify_cert-impl-ExtendedKeyUsage-SERVER_AUTH-by_hand` in proofs/`; making it a `const fn server_auth()` ended it (#34).
- **`Arc<dyn T>` works, but not through an alias whose parameter is `Sized`.**
  rustls 0.23's `pub(crate) type Arc<T> = alloc::sync::Arc<T>` made every `Arc<dyn TimeProvider>` and the like fail with `this has no size, so it has to be behind a reference, or in a type such as `Box``, which #24 had taken for a lack of `Arc<dyn T>`; `pub(crate) use alloc::sync::Arc` in its place ended it (#38).
- **A returned `impl Trait` captures every lifetime in scope, as in edition 2024, whatever `--edition` says.**
  rustls' `fragment_payload(&self, …, payload: OutboundChunks<'a>) -> impl ExactSizeIterator<Item = OutboundPlainMessage<'a>>`, returned by a caller that promised `+ 'a` alone, was refused with `a lifetime may not live long enough`; `+ use<'a>` on the callee's return type ended it.
- **A crate's tests can't take a crate that takes the crate.**
  `rattle_library` builds `NAME` with `NAME.tests`, so `test_deps` that lead back to it are `cycle in dependency graph`; put such tests in a crate of tests alone.
- **A dependency renamed in `Cargo.toml` is a target of that name.**
  webpki calls pki-types `pki_types`, as its `package = "rustls-pki-types"` line does, so the target is `pki_types`.
- **`cfg(feature = ...)` works with `crate_features`,** and a feature that nothing sets turns a test off with one marked line.

### Writing specs and proofs

- **A `from` line goes above everything in an `.antt` file.**
  One placed lower was refused with `a `from` line stands at the top of its file, above every declaration, fixity line and block`.
- **`data` is a reserved word in AnTT**, so a clause binder can't be called that: `` `data` is a reserved word and cannot name a binder ``.
- **Write the parentheses around `++` and `∷`.**
  `a ++ b ++ c` in a contract was read as `(a ++ b) ++ c`, and `line ++ 13 ∷ 10 ∷ rest` didn't group as intended; the refusals read `as printed, the two types differ only where one has ...`.
  Writing `line ++ ([ 13, 10 ] ++ rest)` in specs, and matching the grouping that the goal prints in proofs, ended it.
- **`rw` rewrites the goal, never a fact.**
  To turn a fact `p : f a ≡ x` into one about `b`, use `ap`, `subst (λ v. …) e p`, or `∙`; `rw e p` reports `no occurrence of the path's left endpoint in the goal`.
- **A struct's written invariant is a record named by its ghost fields.**
  With `ghost clear: { … }`, a method's fact `invariant_of-self` has the field `.clear`, and its goal `invariant_of-self` is answered by `record { clear = … }`; using the fact whole was refused as `wire-Inbox-invariant-Inbox-as-written` against `Clear`.
- **`Vec::extend_from_slice` and `to_vec` speak of clones.**
  Their contracts say `Appends T-Clone.is_clone …` and `AreClones …`; for bytes, `equal_appends` turns the first into `++` and `equal_clones` the second into `≡` (`equal_copies` is for `or_itself Equal` and was refused).
- **Slicing gives the library's own forms.**
  `&s[a..b]` is `drop a (take b s)`, `&s[..b]` is `take b s` and `&s[a..]` is `drop a s`; a spec that defines its slices the same way saves a lemma for each.
- **Byte-string constants show up as their own names.**
  `const NAME: &[u8] = b"…"` appears in facts as `head-NAME-value` and computes to its bytes, but a literal such as `b"/"` inside a function body appeared as `(&head-origin_form-string-2).now`; where a contract needed its value, pushing the bytes one at a time made the proof easy.
- **A spec that the code's library call already defines should use it.**
  `u8::to_ascii_lowercase` ensures `specs.char.to_ascii_lowercase`, so defining the spec's lowercasing as `Rattle.core.specs.Text.Char.to_ascii_lowercase` made the two agree by definition.
- **An `abbrev` that is a Σ is one component of a tuple.**
  A goal of `(bytes : List ℕ) × (… ≡ …) × spec.Packet …`, whose `Packet` is itself a Σ of seven parts, took `(bytes, eq, (full, last, …))`; a flat tuple of nine was refused with `this tuple has 9 components but its type has 3`.
- **Read integers a byte at a time to keep their proofs short.**
  `b0 + 256 * (b1 + 256 * …)` over `u8` reads matches `of_little_endian` step by step, so one lemma that adds a byte (`int-cons`) answers the 2-, 3-, 4- and 8-byte reads of `keratine-mysql`; omega proves the 8-byte sum fits in a `u64`.
- **Plant a bug before trusting a proof that came easily.**
  Most of `parse_head`'s contract proved with no answer at all, from its callees' contracts; removing its `Host` check, and then its framing check, made the build refuse exactly the clauses they guard.
  `keratine-mysql`'s `text_row` proved with no answer too, and removing its check for bytes left after the last value made the build refuse its `exact` clause.
- **A table that a spec reads should be a constant array of integers, looked up with `get_elem?`.**
  `kera-hpack`'s specs name `const CODES: [u32; 257]` in `huffman.rt` as `huffman-CODES`, from `Rattle.kera_hpack.types`, and a `CODES.get(s)` in the code gives a fact about `huffman-CODES-value`; the default tactic joined the two.
  With the spec's lookup written `get_or huffman-CODES s 0`, `next_symbol`'s clause stayed open; written `or_zero (get_elem? huffman-CODES s)`, with `or_zero` a two-line spec, it proved with no answer.
- **A struct with no `impl Model` is a record of its fields in clauses,** so `kera-hpack`'s `Table` contracts say `self.now.entries` and `self.now.capacity`.
- **A `VecDeque` can take a `Vec`'s place under the same contracts.**
  Its model is the list of its elements from the front, as a `Vec`'s is, so when `kera-hpack`'s table moved to one (#42), `push` became `push_back` and `remove(0)` became `pop_front`, and the contracts' text stayed the same.
  A proof that names a step changes with the method, as `known.push.ensures.value` to `known.push_back.ensures.value`; `pop_front`'s `None` arm, unreachable because the loop's invariant made the size the entries' sum, proved with no answer.
- **A parser of fixed layouts can prove with no answer at all.**
  `kera-h2`'s `frame.rt` reads each big-endian field a byte at a time, as `(b0 * 256 + b1) * 256 + b2`, against a spec that names each byte `or_zero (get_elem? bytes i)`, and splits SETTINGS' entries off the front with `split_at(6)` under an invariant over what is left (`settings payload ≡ entries ++ settings rest`); all ten functions proved from that invariant alone.
  Five bugs planted at once were each refused by their own clause, so an easy pass there was still a real one.
- **A table over enums, and windows in `i64`, proved with no answer.**
  `kera-h2`'s `streams.rt` (#46) has a `match` over a seven-state enum and a frame enum, with eight `ensures`, each one rule of RFC 9113's 5.1 written over `types.Idle`, `types.Accept (spec.after_peer_end state end)` and the like, and windows whose `i64` fields have `ℤ` invariants such as `size ≤ℤ pos spec.MAX_WINDOW`; the default tactic proved all of it, and `Result<(), u32>` reads `result ≡ Ok tt` in a clause.
  A bug planted in a function with several clauses is best planted alone: `bazel run //kera-h2:kera_h2.dev -- --only streams-receive` rechecks that one function, so each bug's refusal names only its own clause.
- **A new call above an old one renames the old one's facts, and the answers that name them.**
  Moving `take_chunk`'s body into `take_chunk_keeping` (#43), whose last-chunk branch gained a `trailers.extend_from_slice`, made the data branch's answer fail with ``record `needs.wire-impl-Inbox-take_chunk_keeping-known-63` has no field `extend_from_slice` (did you mean `extend_from_slice-2`?)``; the facts of a call in a match's arm are `way.NAME`, and a `&mut` argument that only that arm changes has no `end-NAME` fact at all.
  A new `if` gets its name from what it tests, as `if-end-max` for `end - from > max`, so read the list that the error prints.
- **A constant byte string read by index matches a spec's list, and so do literals passed to a function.**
  `kera-h2`'s `rules.rt` compares bytes with `CLIENT_PREFACE[i]`, and `rules-CLIENT_PREFACE-value` computed to the spec's `preface` list; the invariant `take now.i now.bytes.now ≡ take now.i preface`, with `take_next` and `take-length` in the rule set, proved it with no answer.
  `same_bytes(name, b"transfer-encoding")` in `request.rt` matched the spec's `transfer_encoding` with no answer either, unlike a literal inside a body (`(&head-origin_form-string-2).now` above).
- **A bug in the body of a loop is refused at the loop's invariant.**
  Planted in `no_space`, `decimal`, `fields_allowed` and `content_length` of `kera-h2`'s `request.rt`, each was refused at `loop-…-preserved`, not at `returns`, since the invariant carries the clause.
- **`tt` is built in, and importing it is an error:** ``module `RattleGenerated.Prelude` has no `tt` that can be named from here``.
- **`omega only ()` doesn't parse** (``expected an expression, found `)` ``); state the fact first, as `let positive : 0 < 128 = omega in`.
- **A struct's model can hide where its data starts, and its callers' contracts stay.**
  `Inbox`'s model went from `bytes` to `drop start bytes` (#117) with no public clause changed: a private `fn unread(&self) -> &[u8]` that ensures `result.now ≡ self.now` gives the loops a slice to index, so their invariants speak of `now.bytes.now`, and `drop-append_of_le`, `drop-drop` and `take-append-drop` of `native.List` closed what was left.
  A second written invariant makes the answers of `invariant_of-self` name every field: ``the field `fits` of `wire-Inbox-invariant-Inbox-as-written …` is missing``.
- **An answer is for one goal, and two `ensures` clauses are two goals.**
  `head-origin_form-returns-goal` wasn't there once `origin_form` had the clauses `starts` and `read` (#116): ``module `Rattle.keratine.crate.needs` has no `head-origin_form-returns-goal` that can be named from here``.
  Two clauses whose proofs share most of their steps are shorter as one clause that is a `×`.
- **`way.zzz` lists an arm's facts,** as `known.zzz` lists a goal's, in `elim known.after-if-x.branch [ inl way ↦ way.zzz | … ]`.
- **A lemma goes into the answer that has to be written anyway, so that its caller's clause proves with none.**
  `parse_head`'s clause on an authority (#136) first took `host-clean` in an answer of its own, and a bug planted in `parse_head` then stopped inside it, at ``list a hypothesis at its arguments, write the step by hand, or call `grind` — `grind_qf` finds no proof, but the goal may hold``.
  With the lemma moved into `origin_form`'s answer and its result into that function's `ensures`, `parse_head` proved with no answer, and the same bug was refused at `returns-clause-authority`.
- **A `for` over a `Vec` by value, which keeps some elements, proves from one invariant.**
  `with_host` in `head.rt` pushes the fields that pass a test; `now.replaced ++ without_host now.field-iterator ≡ with_host now.args.fields now.args.authority`, with `without_host` a recursive spec that uses `cond`, proved the exact clause and the loop with no answer, and `now.args` still names the `Vec` that the loop took.
  An answer about another property first states `result ≡ spec …` as a `let`, with `grind (append-nil, known.loop-field.invariant, known.next.ensures.value, known.in-None.is)`; writing `= auto` there is ``error: `auto` is a `ruleset` or `instances`, a name for a list, and no term``.
- **A loop that builds a list whose meaning is a recursive relation says what it keeps of any rest.**
  `sections_after` in `kera-multipart`'s `split.rt` (#182) pushes the parts it finds, and its spec `Parts delimiter rest parts` recurs from the front, where a loop has only the front so far; the invariant `(more : List split-Section) → Parts delimiter rest more → Parts delimiter start (sections ++ more)` ends with `more = []`, and each turn passes on `part ∷ more` through `append_assoc`.
- **A contract over calls that come one after another quantifies over their history.**
  A struct can't keep a ghost value of data, since a ghost field is a claim about its real fields, so `kera-multipart`'s `Pieces` (#192), whose claim is about every byte that was ever pushed, has none.
  Its methods say instead `(came : _) (told : _) → spec.Reached came told self.old → spec.Reached (came ++ piece.now) told self.new`, `new` gives `Reached [] ([], None) result`, and `finish` turns `Reached` into the claim that a reader has to understand.
  Such a clause can't discharge an index or an overflow, whose goals know no `Reached`, so what those need stays in ghost fields, such as `start ≤ length bytes`.
- **What holds of the bytes so far is stated for any bytes that follow.**
  "The delimiter isn't here" said of what has come is lost at the next piece, and `(more : List ℕ) → starts needle (drop at (bytes ++ more)) ≡ false` isn't: a `push` is one use of `append_assoc`.
  For the same reason a state says what the rest will make of it, `(rest : _) (more : _) → Parts delimiter rest more → Body delimiter (taken ++ rest) (parts ++ more)`, so that no step needs an induction.
- **The state machine's lemmas go first, on lists and with no goal in them.**
  With one lemma for each step in `proofs/Pieces.antt`, and one that carries what the step leaves alone (`reached-passed`), the 17 goals that the tactic had left took an answer of ten to thirty lines each, and most passed on the first run.
- **`open` is a reserved word in AnTT too:** ``no `=` before `open` (note: `open` is a reserved word; if it was meant as a name, rename it, or write it escaped wherever it is a name: `«open»`)``.
- **A Σ of two binders is written with a `×` between them:** `(taken : List ℕ) (part : split-Section) × …` gave ``` `×` cannot continue a Π telescope; write `(x : A) → (y : B) × C` ```, and `(taken : List ℕ) × (part : split-Section) × …` ended it.
- **A spec makes a value of a type that holds a reference with `record { now = … }`:** `record { head = record { now = head }; content = record { now = content } }` is a `Section<'a>` of two `&[u8]`s, so a spec can speak of one that no code has built.
- **Enum variants that two types share are named by their type:** in a spec, `pieces-Found.Head` after `from Rattle.CRATE.types use pieces-Found`.
  Variants with names of their own, as `AtHead` beside `Head`, are imported and matched alone.
- **`dev -- --only` still checks all of `proofs/`,** so an answer for another function that no longer fits stops it as well.
- **A loop that ends by its condition leaves its invariant and nothing else to prove from.**
  With `break` at the bottom of `read_head`'s loop, the three clauses after it had to go through the last turn's `if`s again; with `while let Some(rest) = next`, and `next` set at the bottom, they proved from the invariant alone, with the measure `elim now.next [ None ↦ 0 | Some rest ↦ length rest.now + 1 ]`.
  The branch of an `if` that is an expression has `value-is`, not `next-is`: ``its fields are `if-end-len`, `index-then-end-len`, `value-is` ``.
- **A planted bug under a handwritten answer breaks the answer first.**
  Removing `decode`'s padding check made the build stop at ``record `needs.huffman-decode-known-25` has no field `if-pending-power` ``, a name in the answer, not at the clause; with the answer deleted, the build refused the `returns` goal, the Huffman clause itself.

### Constant time in the dialect

- **An overflow check is a branch on its operands.**
  Every checked `+` or `*` compiles to a test and a jump to `core::panicking::failed_operator_at`, so on secrets use `wrapping_add` and `wrapping_mul`, which compile to no check and no call.
- **A checked `u128` multiplication is a call**, to `core::ops::mul::impl-Mul-for-u128::mul`; `wrapping_mul` on `u128` is inlined.
- **Constant arithmetic inside a function isn't folded.**
  `4 * (MASK_51 - 18)` in a loop body compiled to a run-time `mul` and an overflow branch; put such values in a `const`.
- Rattle doesn't prove timing, so check the inner loops' machine code (`objdump`) and say in the crate's docs that constant time is tested, not proved.
  `tools/constant-time.sh` lists the jumps, calls and indices of every function that touches a secret; `tools/README.md` says how to read it.
- **A change to a type that a function only passes on can change its machine code.**
  When `kera-tls`'s `TlsError::Certificate` came to hold webpki's error, ten functions of its key schedule and record protection grew by 5 to 15% (`seal` from 873 to 984 bytes) and `finished_data` stopped being inlined, with no change to their source, so `tools/constant-time.sh` differed from `tools/constant-time.txt` until it was read again (#41).
  Run it after any change to a crate that the listing covers, not only to its crypto.
- **A test that uses a generic function at a new type adds a copy to the listing.**
  A `kera-tls` test over a stream type of its own (#45) added 556 lines to `tools/constant-time.sh`'s output, a second copy of `handshake`, `post_handshake` and the drops, while every function already listed stayed the same byte for byte; compare the copy with its neighbour before reading it whole.
- **Only what a test calls is in a test harness.**
  `ClientSecrets::generate` and `connect` were in no harness, since the tests gave fixed secrets, and `branches.py` can't list what isn't linked; a test that calls them put them there.
- **A wipe needs `kera-wipe`.**
  A loop of zero stores before a value dies is a dead store that an optimizer may drop; `kera_wipe::wipe` stores in a function that is never inlined, and its call stays.

### An `asm fn`

These came from a wipe written as an `asm fn`, which proved and worked, and was then given up for the first reason below.

- **A proved program with foreign code can't have one.**
  `example-todo`, which links SQLite, failed its verdict with "a proved program with foreign code can't have `kera_wipe::wipe`, since it is an `asm fn`", so a library that a C-linking program may use can't use an `asm fn` anywhere.
- **`tests/programs/assembly` is the template.**
  The wipe copied its proof of a loop over a slice (`Progress`, a lemma that calls itself on a smaller count, `fills`, `tabulated`) and changed only what the loop stores.
- **The proof `NAME-asm-by_hand` takes one more argument than the parameters and their `AreValid`,** for the `requires`, even when there is none: `wipe-asm-by_hand _ bytes _ _ = …`.
- **A proof for every element size meets products that `omega` can't see into.**
  It takes `bytes size * i` for a number of its own, so hand it `mul_comm`, `mul-le-mul_left` and `mul-suc` of `native.Nat` as facts, or call `grind` with them, which tries each `Size`; `bytes size / bytes size ≡ 1` is a lemma by cases on `Size`.
- **A `×` of several facts projects flat:** in `a × b × c × d`, `c` is `.2`.
- **The reference is ordinary code,** and its loop needs an invariant and a measure in `proofs/Invariants.antt`; the code's proof doesn't help it.
- In the binary, the function calls `NAME::asm-code`, which is the machine code as written.

## Before you call it done

- `bazel test //...` passes.
- No `unwrap()`, `expect()` or unchecked index on a path that input can reach, unless a comment says why it can't fail.
- Every C call is listed in the crate's FFI module, and every binary above it has `cc_deps` and either `axioms` or `proved = False`.
- Which crates are proved, and which modules are left out, is written down.
