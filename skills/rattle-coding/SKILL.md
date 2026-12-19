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
- **A binary that calls C** needs either `axioms = ["my_crate"]` (its verdict then assumes those contracts) or `proved = False`. A `rattle_test` passes its other arguments to the binary that runs the tests, so over such a crate it needs the same `cc_deps`, and `axioms` or `proved = False`.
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

## Before you call it done

- `bazel test //...` passes.
- No `unwrap()`, `expect()` or unchecked index on a path that input can reach, unless a comment says why it can't fail.
- Every C call is listed in the crate's FFI module, and every binary above it has `cc_deps` and either `axioms` or `proved = False`.
- Which crates are proved, and which modules are left out, is written down.
