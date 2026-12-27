# Tools

## Constant time in the machine code

Rattle proves memory safety, not timing, so the claim that the crypto crates run in constant time is checked by reading the machine code that the compiler made.
These two scripts make that reading repeatable.

- `tools/branches.py BINARY PATTERN... [--full]` lists, for each function of BINARY whose symbol matches a PATTERN (a Python regular expression), every conditional jump with the instruction that set its flags, every call, every memory access with an index register, and every division.
  With `--full` it prints the whole function, with those lines marked.
  Offsets are from the function's start and targets are by name, so a listing doesn't change when unrelated code moves.
- `tools/constant-time.sh` builds the test harnesses of `kera-sha`, `kera-aead`, `kera-ecc`, `kera-tls` and the sha2 port in `third_party/rustcrypto-sha2`, and runs `branches.py` on every function in them that touches a secret.
  It needs `python3`, `nm` and `objdump`.

`tools/constant-time.txt` is the listing that was last read in full.
After a change to the compiler or to one of these crates, run

```sh
tools/constant-time.sh > /tmp/listing.txt
diff tools/constant-time.txt /tmp/listing.txt
```

and read again each function that the diff touches, with `--full` where a line alone doesn't say what is compared.
When it is read and found sound, replace `tools/constant-time.txt` with the new listing in the same commit.

### What a reader checks

A function passes if each jump, index and call is on a public value:

- `jl <_overflow>` after `cmp %r15,%rsp` at the top of a function is the stack check.
- A jump after `cmp $N,%reg` is usually a loop counter or a bounds check of a constant index; see with `--full` that the register holds a counter and not data.
- A jump after an overflow check of index arithmetic, such as `mul` by a constant then `test %rcx,%rcx`, goes to `core::panicking::failed_operator_at` and depends only on the index.
- A jump on a length, a `Result` or an enum's tag is public when the value is: a key's or a message's length, the verdict on a tag, a scalar out of range, or a shared secret of zeros.
  Such verdicts are allowed to branch, since what they decide is revealed anyway.
- An index by a loop counter, such as SHA-2's `w[i]` and its round constants, or by an allocation's size class inside the allocator, is public.
- A call to `kera_wipe::wipe` and its kind is the wipe of a secret; the listing shows the callee, a loop of stores of zero over the length and a call to `black_box`, which has to stay a separate function for the wipe to be kept.

A jump or an index on anything computed from a key, a plaintext, a hash state, a scalar or a field element fails, and so does a division by such a value.
A generic function appears once for each type it is used at, under one name.
A function is in a harness only if a test reaches it, so a function that touches a secret and that no test calls, as `ClientSecrets::generate` was until #41, needs a test before a pattern can list it; `branches.py` says `no function matches` when nothing does.
A small function or a `Drop` may be inlined everywhere and have no symbol at all, as `kera_ecc::p256_sign`'s `mul_n` and `reduce_n` and the drops of its key and nonces are, so its code is read in its callers' listings, and a wipe shows there as a call to `kera_wipe::wipe`.
A function in another module that a secret passes through, such as `kera_ecc::montgomery::to_be_bytes`, needs a pattern of its own, since the pattern of the module that calls it doesn't match it.

`notes/decisions/crypto.md` ("Constant time and wiping") says what was found and when.

## A rollout on Kubernetes

`tools/rollout/run.sh TODO_BINARY [DRAIN...]` rolls `example-todo` out on a kind cluster under load, once for each `--drain` given, and prints how many requests failed in each, as `notes/decisions/stopping.md` ("Draining before stopping, for Kubernetes (#62)") records.
It needs `docker`, `kind` and `kubectl` on the path, makes the cluster `keratine-rollout` from `kind.yaml` if it isn't there and leaves it up, puts the binary into an image of `ubuntu:24.04`, and applies `todo.yaml`, three replicas behind a NodePort.
`tools/rollout/load.py HOST:PORT PATH SECONDS [THREADS]` is the load: kept-alive connections that follow `Connection: close` and retry nothing, so that every failure counts once, by kind and by whether its connection was new.

```sh
bazel build --config=release //example-todo:todo
cp -L bazel-bin/example-todo/todo /tmp/todo
tools/rollout/run.sh /tmp/todo 0 15
kind delete cluster --name keratine-rollout
```

## A client that vanishes

`tools/vanish/run.sh STREAM_BINARY [PATH]` prints how long `example-stream` holds the connection of a client that vanished without a word, as `notes/decisions/limits.md` ("A client that vanishes (#187)") records.
It needs `docker` alone: the server and the client are two containers of `ubuntu:24.04` on a network that it makes, the client reads for 5 seconds and is then disconnected from the network, so nothing of the host's changes, and all three are removed at the end.
What it times ends as the server closes its socket, which it reads from `/proc` in the server's container several times a second.

```sh
bazel build //example-stream:stream
tools/vanish/run.sh bazel-bin/example-stream/stream
tools/vanish/run.sh bazel-bin/example-stream/stream /quiet
```

`/events`, the default, sends something each second, and `/quiet` a line and then nothing, so that the server's probes alone find the client out ("A client that vanishes while its body is quiet (#195)" in the same file).

Each takes about a minute, and waits 20 at most, or `$LIMIT` seconds.

## An upload from far away

`tools/far/run.sh STREAM_BINARY [ROUND_TRIP_MS] [MIB] [RUNS]` prints how fast curl's upload to `example-stream`'s `/sha256` goes over HTTP/1.1 and over HTTP/2 at a round trip of 100 ms, or another, as `notes/load.md` ("An upload from far away (#196)") records, and the server's peak memory so far.
It needs `docker`, and the network once, for `curl` and `iproute2` in an image on `ubuntu:24.04`.
The server and the client are two containers on a network that it makes, and `tc netem` delays what each sends inside its own network namespace, so nothing of the host's interfaces changes; containers, network and image are removed at the end.
`TARGET=/whole-sha256` sends to a route that takes its body whole, of 10 MiB at most ("A body taken whole from far away (#198)" in the same file).
`AT_ONCE=4` sends four at once, on one connection over HTTP/2, and `RATE=100mbit` bounds the line.
**A few runs take up to several times as long as the rest, against nginx too:** Linux is late to grow the server's receive buffer in those, more often on a loaded machine, so take many runs on a quiet one and compare their medians.
`WATCH=1` prints for how much of each upload the client waited for the server's TCP window, and `RMEM='4096 16777216 33554432'` has the server's buffers start at 16 MiB, with which no run was slow ("What holds some uploads from far away back (#200)" in the same file).

`tools/far/memory.sh STREAM_BINARY [WORKERS] [UPLOADS] [MIB] [ROUND_TRIP_MS]` makes the same containers and sends one upload after another, a hundred by default, and prints the server's resident memory and its peak on the way, to see whether it levels off ("Memory over many uploads (#199)" in the same file).
A hundred of 64 MiB at a round trip of 100 ms take five minutes, and at 0 one.
`TARGET=/whole-sha256` with 10 MiB, `PROTOCOL=http1.1` and `AT_ONCE=4` do what they say, and `TARGET='/export?rows=1000&delay=0'` fetches in place of sending.

```sh
bazel build --config=release //example-stream:stream
tools/far/run.sh bazel-bin/example-stream/stream 100 32 3
tools/far/memory.sh bazel-bin/example-stream/stream default 100 64 100
```

## Workers, and what they cost

`tools/workers/measure.py` starts a server anew for each of several settings, such as its number of workers, loads it with `//keratine-core/bench:load`, and prints the rate beside the server's processor time and memory; its first lines say how it is called.
`tools/workers/shards.py` counts the answers that each shard of a held `//keratine-core/bench:waiting` gives.
Both need `python3` and `taskset`, and `notes/load.md` ("Workers for handlers that wait (#203)") has the commands and what they printed.
Measure on mains power: on battery the same laptop answered half as much, and more workers seemed to cost more than they do.

## The starters

`tools/starter.sh [web] [sqlite]` does with `starter/web` and `starter/sqlite` what `README.md` ("Using Keratine in your project") tells a user to do, against the working tree, and prints `all starters passed` or what failed.
For each it copies the directory to a new one under `$TMPDIR`, sees a build name each value that is missing, fills both in, runs `bazel test //...`, and serves the unproved, the proved and the release build on a free port, each until it has answered a request and exited with 0 on SIGTERM.
It takes Rattle's path and the disk cache from `user.bazelrc`, needs `curl` and `pgrep`, and may fetch modules from Bazel's registry.
What it started is gone when it ends, the copy's Bazel server and output base included.

On 25 December 2026, with 3 of 8 cores and other sessions building beside it, `starter/web` took 8 and a half minutes the first time, nearly all of it in proving Keratine's crates under their labels in another module, and about half a minute again from the disk cache; `starter/sqlite` took 5 minutes after it.
Without a `--disk_cache` in `user.bazelrc` every run proves everything again, the standard library too.

`notes/decisions/building.md` ("Modules to copy: `starter/` (#185)") says why it is a script and not a test.
