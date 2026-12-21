# Decisions: building

One part of the decisions; `notes/decisions.md` lists the others.

## A release build: `--config=release` (#57)

A `rattle_binary` is a dev build unless it says `o3 = True`, which runs every pass of the backend, as `kera-aead/bench` and `kera-gzip/check` do for their `_o3` targets.
Until #57 nothing said how to build an application for production, and every figure for the server in `notes/load.md` came from a dev build.

A program now selects its level on a flag that Keratine defines in its root package:

```starlark
rattle_binary(
    name = "app",
    o3 = select({
        "@keratine//:release_build": True,
        "//conditions:default": False,
    }),
    ...
)
```

`//:release` is a `bool_flag` of `bazel_skylib`, and `//:release_build` the `config_setting` that is true when it is set.
Keratine's `.bazelrc` has `build:release --//:release`, so `bazel build --config=release //example-todo:todo` is the build to deploy, and `bazel run --config=release` serves it.
A program in another module writes `build:release --@keratine//:release` in its own `.bazelrc`, since a module's configs don't reach the modules that use it.
A scratch module with `local_path_override` on Keratine and a `genrule` that selects on `@keratine//:release_build` wrote `dev` without the config and `release` with it, both under `bazel-out/k8-fastbuild`.

What it costs, and what stays the same:

- **Only the verdict changes.**
  `o3` is an attribute of the binary's own rule, and Rattle's crates below it ship the same interfaces, objects and proofs, so after a dev build, `--config=release` on `//example-todo:todo` and `//keratine-core/bench:load` ran 4 actions in 17.5 s, among them the two verdicts that compile at O3, and took the other 514 from the action cache.
- **The output directory stays.**
  A Starlark flag set on the command line doesn't rename `bazel-out/k8-fastbuild` in Bazel 9, so the release build shares every crate's compiled and proved outputs with the dev build, and the disk cache serves both.
- **Tests stay on the dev build.**
  `rattle_test` builds its harness as a `rattle_binary` of its own, which takes no `o3`, so `bazel test //...` is the same with the config as without it.
  So is every other program, unless its `o3` selects on the flag; `example-todo` and `keratine-core/bench:load` do.

Rejected:

- **A second target, such as `todo_release`, as `bench_o3` is.**
  A program that calls C, as `example-todo` does through SQLite, is a `rattle_binary` macro that declares the crate as `NAME.crate` with its `NAME.tests`, so a second target is a second crate of the same sources, compiled and proved again with its tests, and `bazel test //...` would build both.
  The scratch `todo_o3` targets of #58, #59 and #60 were that, kept out of the repository.
- **`-c opt`.**
  Bazel's own name for a release renames the output directory to `k8-opt`, so every crate, std included, would be compiled and proved a second time in it, which took about a quarter of an hour on 8 cores for std alone; it would also change the C flags, and SQLite is already built with `-O2` (`third_party/sqlite/sqlite.BUILD.bazel`).
- **O3 always.**
  The dev build is what a change is tried with, and the release build's gain is in user time alone ("Release and dev builds of the server (#57)" in `notes/load.md`), so a developer's loop keeps the dev build.
- **`whole_program`, measured in #88 and not worth taking.**
  It needs `o3`, and optimizes every crate as one, so a program selects it on `@keratine//:release_build` as it does `o3`.
  On `example-todo` it made the code 12% smaller, and its verdict took 25 s after the O3 build's, but the server spent the same user time on each request as at O3 alone, to within a tenth of a microsecond, on `/health` and `/api/todos` over both protocols, and its rates were within the runs' noise ("`whole_program`" in "The O3 server again, by address (#88)" in `notes/load.md`).
  So `example-todo` and `keratine-core/bench:load` keep `o3` alone; a program whose own code is a larger part of its time than Keratine's server, which spends half of it in the kernel, may measure it again.

What the release build gains is a quarter to a third of the server's user time for each request, and from nothing to about a quarter of the rate, by request; the kernel's share, the request log's wakeups, SQLite and the HTTP/2 connection's lock are the same in both, and `notes/load.md` has the profile that shows them.
