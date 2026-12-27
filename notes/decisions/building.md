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

## Editing without the proof: `--config=unproved` (#167)

A program written as the README says is proved again at every edit, which is most of the time between a change and seeing it served.
`proved = False` on its `rattle_binary` ends that, but it is an edit of the rule, easily committed, and it was written down only for those who work on Keratine.

So Keratine's root package has a second flag beside `//:release`, and a program selects on it:

```starlark
rattle_binary(
    name = "app",
    proved = select({
        "@keratine//:unproved_build": False,
        "//conditions:default": True,
    }),
    ...
)
```

with `build:unproved --@keratine//:unproved` in its `.bazelrc`.

- **The default is proved.**
  A program that forgets the flag, or never heard of it, gets its verdict, and pays in time only.
- **A release build is proved, whatever else is set.**
  `//:unproved_build` is true when `//:unproved` is set and `//:release` is not, so `--config=unproved --config=release`, in either order, gives the release build with its proof.
  In the scratch module below, `bazel aquery` listed the same actions for the two configs together as for `--config=release` alone, the contracts, the theorem and the verdict among them, and the verdict had `-O3`.
  That holds for a program that selects `o3` and `proved` on the two settings; one that writes `o3 = True` itself gets an unproved O3 program from `--config=unproved`, as it asked.
- **Tests stay proved, and say so.**
  `rattle_test` proves its harness, so `bazel build --config=unproved //:app_test` failed analysis with `a proved crate can't depend on @@//:app.tests, which isn't proved`.
  That is left as it is, since the build to test is the proved one.
- **Nothing in the executable says that it is unproved.**
  Both builds write `bazel-bin/app`, so the documents say to build again before copying it.
- **The crates below need no flag.**
  An unproved program may depend on proved crates, and building it runs none of their proofs, so the libraries of Keratine and std stay as they are.

### A program that links C takes a second target

`example-todo` links SQLite, and can't select `proved`.
With `cc_deps`, `rattle_binary` is a macro that declares other rules for a proved program (`_conditional_binary`, whose verdict takes the axioms) than for an unproved one (`_hosted_binary`), and it chooses while the package loads, from `attributes.get("proved", True) != bool(foreign)`, when a `select()` has no value yet and equals neither `True` nor `False`.
With the `select()` beside `axioms = ["keratine_sqlite"]`, and with `axioms` left out, the package stopped loading, with the config and without it alike:

```
Error in fail: todo calls foreign code, so it needs either foreign `axioms` or `proved = False`
```

and with a `select()` for `axioms` too:

```
Error: type 'select' is not iterable
```

So `example-todo` has `todo_unproved` beside `todo`: the same sources and `deps`, `proved = False`, no `axioms`, and the tag `manual`, which keeps it out of `bazel test //...`.
`bazel run //example-todo:todo_unproved` needs no config, and its name says what it is.
A second target was rejected for the release build, since it proves and tests the sources twice, and this one does neither.
The two share the list of `deps` as a constant, since a `BUILD` file takes no `**kwargs`.
Its cost is that a crate's name is its target's, so the unproved program is the crate `todo_unproved`.

### What it saves

Seconds from the start of `bazel run` to the new text on `/health`, after one string in that handler changed, a new string each time, on 24 December 2026.
The machine has 8 cores and other sessions were building on it, Bazel was held to 2 of them (`--local_resources=cpu=2`), and the load average of each run is in parentheses, so the times are long and the ratio is what they show.

| Program | Proved | Unproved |
|---|---|---|
| `//example-todo:todo` and `todo_unproved`, load 23 to 31 | 81.3 (25), 68.4 (23) | 4.4 (31), 4.1 (25), 6.9 (25) |
| The same, load 42 to 47 | 198.7 (44), 232.7 (46), 216.2 (42), 210.2 (43) | 8.9 (47), 8.1 (43), 7.7 (45), 4.5 (46), 3.9 (44) |
| A hello world in a module of its own, load 31 to 33 | 79.5 (33), 69.5 (32), 65.6 (31) | 5.8 (33), 7.4 (33), 4.4 (32) |

One run of `todo_unproved` at a load of 7 took 0.8 s; the proved program wasn't timed then.
#167 has the hello world without that load, on 8 cores: 15.6 s proved, about 0.5 s with `proved = False`, and 0.4 s through a `select()`, which are the figures in `README.md`.

After an edit of `example-todo`, the proved build ran 11 actions and the unproved one 7, and in the hello world 5 and 4.

The first build of a project gets shorter too.
The hello world's first build with `--config=unproved`, in a new output base with no disk cache, ran 47 actions, which compiled std and Keratine's crates and proved nothing, in 101 s at a load of 40 on 2 cores.
The proved build with nothing cached wasn't timed beside it: with 49 of its 101 actions from a disk cache, though not the proof of `core`, it took 653 s at about the same load, and `README.md`'s quarter of an hour is from 8 cores.

Rejected:

- **`proved = False` by hand**, which was the only way: it is an edit of a file under version control, and an unproved program to deploy is one forgotten line away.
- **Unproved by default, with a config to prove.**
  The proof is what the framework is for, and a program would lose it by leaving something out.
- **Refusing the two configs together.**
  A `config_setting` can't fail, so it would take a flag rule of Keratine's own that reads the other flag, and the refusal would tell a user to do what the setting now does.
- **The name `--config=dev`.**
  "Dev build" already names the build without O3, which is proved.
- **`bazel run //:app.dev`**, Rattle's own fast loop: it rechecks the proof of what changed and doesn't run the program, and a program that isn't being proved has no use for it.
- **An `alias` that selects between the two targets of `example-todo`.**
  It would let `--config=unproved` reach a program that links C, but the proved program would have to give its name to the alias, and with it `bazel-bin/example-todo/todo`, which the documents and `tools/rollout/run.sh` are given, and the crate's name in the test's `axioms`.

## Modules to copy: `starter/` (#185)

A new application was put together from the pieces in `README.md`, and nothing built those pieces, so a renamed label or flag could break them unseen.
`example-todo` isn't a thing to copy, since its labels start with `//` and it shows every crate at once.

`starter/web` and `starter/sqlite` are Bazel modules of their own that build once two values are filled in, and `tools/starter.sh` copies each out of the checkout and builds, proves, tests and serves it.

- **Two directories, not one with a part to delete.**
  SQLite reaches into four files: the toolchain in `MODULE.bazel`, a flag in `.bazelrc`, `cc_deps`, `axioms` and a second target in `BUILD.bazel`, and the code.
  A part to delete in each is the same chance to get it wrong that the starter is there to end, and what is left after deleting would need a test of its own, with a script that deletes.
  The cost is about 80 lines of `main.rs` and the head of `MODULE.bazel` twice.
- **Both values are at the top of `MODULE.bazel`, and an empty one stops the build by its name.**
  A `MODULE.bazel` has no `if`, but it takes a constant and an `or`, so `RATTLE or fail("RATTLE is empty: fill it in at the top of MODULE.bazel")` prints just that, before anything is fetched.
  A commit can stand only in `MODULE.bazel`, and Rattle's path can too, by `local_path_override`, which the root module may write as it may pass `--override_module`; the flag wins over it, so `user.bazelrc` still serves a machine that has Rattle elsewhere.
  A value that isn't empty but wrong is left to Bazel, whose `local_path_override` says `The repository's path is "…" … but it does not exist or is not a directory`.
- **It is copied with `cp -r` out of a checkout.**
  The checkout gives the commit to fill in as well, so the copy and the Keratine it names are of one time.
  A template repository on GitHub was rejected: it is a second place to keep up to date, which no test here would build.
- **The route takes and gives JSON, and the rest is what every program needs**: `json_fields!`, `with`, a logger written from a thread of its own, a stop on SIGTERM, and the exit statuses 1 and 2 of `example-todo`.
  There is no `/health`, HTTP/2, TLS or tracing, which `README.md` shows how to add; what is in a starter gets copied by people who don't need it.
- **`starter/sqlite` opens its database by URL, through `Drivers`,** so that another database is another driver and no other call.
  It has no `unproved` config, since the program couldn't select on it ("A program that links C takes a second target" above), and Bazel says so if one is asked for: `Config value 'unproved' is not defined in any .rc file`.

`.bazelignore` names `starter`, so `bazel test //...` doesn't descend into it, and the check is a script rather than a test:

- It runs Bazel, in an output base of its own, which a test under Bazel's sandbox can't do well, and it may fetch modules from Bazel's registry, which Keratine's own tests don't.
- It takes Keratine from the working tree by `--override_module`, so uncommitted changes are tested; `git_override` and the commit are written but not fetched, and were checked by hand.
- It compares `.bazelversion` and the toolchain block with Keratine's first, since a copy that lags behind might still build here.
- It shares the checkout's disk cache, but a crate of Keratine is `external/keratine+/…` there and has other actions than in Keratine's own build, so the first run after a change to a crate proves that crate a second time.

## A crate in a registry: a recipe, and no files here (#222)

[RattleRack](https://rattlerack.com) is a community's registry of Rattle crates, which it calls cans, with a tool, `rack`, that adds one to a project by name.
Its author offered to put `kera-multipart` there (#214), and a program that wants that crate alone would then need nothing else of Keratine.
Keratine takes part by a **recipe**: a `rack.toml` that lies in the registry's index, [rattlerack/cans](https://github.com/rattlerack/cans), as `recipes/kera_multipart/VERSION.toml`, beside the crate's entry, `cans/kera_multipart.toml`.
`rack` reads the crate's sources from a commit of this repository and makes the two Bazel files that a crate of its own has.
Version 0.1.0 was [published](https://rattlerack.com/cans/kera_multipart) on 27 December 2026, from commit `6862332`, by [rattlerack/cans#67](https://github.com/rattlerack/cans/pull/67).

Rejected:

- **Packaging files in `kera-multipart/`, which #214 adds.**
  `rack` makes a `MODULE.bazel`, a `BUILD.bazel`, a `rack.toml` and a `rack.lock`, and each of the first two costs something here.
  A `MODULE.bazel` makes the folder a module of its own, so Bazel run in it fails until `rack fetch` has made the link to its toolchain, and with that link `bazel query //...` from the root follows it into Rattle's source and fails to load, unless `.bazelignore` names it.
  The `BUILD.bazel` is generated, `rack` refuses it once it is edited by hand, and it has no place for `size = "small"` or a comment.
  The folder would have a copy of `LICENSE` too, which a recipe takes from the root of the repository.
- **A copy of the recipe here.**
  `rack` reads the one in the index, and a published version's never changes, so a copy could only differ from it.
  A `rack.toml` in the crate's folder would also have `rack` refuse the recipe, since it takes the crate for one that packages itself.

`kera-multipart/README.md` is there for the registry: a crate's page shows it first, and only a `README.md` in the crate's own folder goes into the archive.
It says nothing of the registry, and its links are whole URLs, since it is read far from this repository.

**A version is final.**
It can be withdrawn (`yanked` or `revoked`), but neither changed nor deleted, and its archive has the README and the documentation comments in it.
So these are read before each one.

What a new version takes:

1. The change is on `main`, since the entry names a commit that a branch or a tag of this repository has.
   A push that rewrites `main` before the registry has built the version would take the commit away.
2. A recipe for it, `recipes/kera_multipart/VERSION.toml`: the last one with the new `version`, and with the `toolchain` that the registry has then.
   Nothing else here has a version, so the number is the registry's alone.
   `rack` builds a program with the highest version that anything in it asks for, so a change that breaks a caller reaches those who didn't ask for it; a new variant of `Reason`, `FormPiece` or `FormStep` is one, for whoever matches on it.
3. In `kera-multipart/`, in a clone of this repository whose `origin` is on GitHub, at that commit, and with DIR outside the clone:

   ```sh
   rack can list --recipe FILE
   rack can prepare --recipe FILE --out DIR
   ```

   The first says which files go in, and the second builds them with every proof checked, runs the tests, and writes `DIR/version.toml`.
   They need `rack` 0.211 or later; 0.214.7317, [released](https://rattlerack.com/install) on 27 December 2026, is one.
   It installs nothing outside the user's home, where the toolchain takes 4.4 GiB, or under another `HOME`.
4. A pull request to rattlerack/cans with the recipe and, at the end of `cans/kera_multipart.toml`, the table from `version.toml`, which names the recipe by its SHA-256.

`rack` takes the files from the commit and not from the folder, so what isn't committed is not in the archive, and a comment changed in the recipe changes both digests.
The registry's toolchain is a build of Rattle that says which commit of Rattle it is: 0.3.58, the only one there was, is `3237c1496`.
The registry builds every version again with it, so a crate that starts to need a later Rattle waits until the registry has that.

**A program that takes Keratine can't take the crate from the registry as well.**
A crate is known by its target's name alone, and `keratine` uses this one.
A module that took the archive's crate and `@keratine//keratine-core:keratine` stopped at analysis with ``… are both crates named `kera_multipart`, so rename one``, where the archive's crate alone built, proved, and read the forms that it wrote.

**Checked** on 27 December 2026 with `rack` 0.214.7317, built from its source in a container: `rack can prepare --recipe` made version 0.1.0 of the crate from a commit of this work, 28 files with `LICENSE` from the repository's root, with every proof checked and its 28 tests passed, and `rack registry plan` took the entry and the recipe in a copy of the index.
The archive that the registry then published has the SHA-256 that the entry names, and its sources, specifications, proofs, `README.md` and `LICENSE` are those of the commit, byte for byte; `BUILD.bazel`, `MODULE.bazel` and `rack.toml` are `rack`'s.
With the released `rack` 0.214.7317 and the registry's toolchain 0.3.58, a new project outside this repository that ran `rack init`, `rack add kera_multipart` and `rack lock` built with every proof checked, and read the text and the file of a form that it had written; `rack test` took 1 min 42 s on 8 processors, since that toolchain proves everything again for each build.
