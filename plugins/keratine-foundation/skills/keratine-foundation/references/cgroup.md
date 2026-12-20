# Processors and memory from the control group: `kera-cgroup`

Rattle's `std::thread::available_parallelism` counts the processors that the thread's affinity mask allows and nothing else, so a container that Docker's `--cpus 1`, Kubernetes' `resources.limits.cpu` or Cloud Run limits to one processor's time on a machine of 64 sees 64.
`kera-cgroup` also reads the process's control group, as Rust's std and the JVM do, so a pool or a set of threads sized by it fits the container.

```rust
// BUILD.bazel: deps = ["@keratine//kera-cgroup:kera_cgroup", "@rattle//library/std"]

let processors = kera_cgroup::available_parallelism().map(|n| n.get()).unwrap_or(1); // 1 under `docker run --cpus 1`
let quota: Option<usize> = kera_cgroup::cpu_quota();     // None where no group sets one
let memory: Option<u64> = kera_cgroup::memory_limit();   // Some(536870912) under `--memory 512m`
```

| Function | Gives |
|---|---|
| `available_parallelism() -> io::Result<NonZero<usize>>` | The affinity mask's processors, no more than `cpu_quota()`; the same signature as std's, so it takes its place. The error is std's, when Linux doesn't say |
| `cpu_quota() -> Option<usize>` | The quota over its period, rounded up, at least 1: `cpu.max` in cgroup v2, `cpu.cfs_quota_us` over `cpu.cfs_period_us` in v1; the smallest in the process's group and each above it |
| `memory_limit() -> Option<u64>` | Bytes: `memory.max` in v2, `memory.limit_in_bytes` in v1; the smallest in the process's group and each above it |
| `Cgroup::under(root)`, then `.cpu_quota()`, `.memory_limit()` | The same, read from `ROOT/proc/self/cgroup`, `ROOT/proc/self/mountinfo` and the directories they name under `ROOT`, for tests |

- The group is the one that `/proc/self/cgroup` names, found under the hierarchy's mount that `/proc/self/mountinfo` lists, or under `/sys/fs/cgroup` if that can't be read; a v1 line for the controller wins over v2's on a hybrid system.
- A file that is absent, unreadable or malformed, `max` in v2, -1 in v1's quota, and v1's 9223372036854771712 bytes all mean no limit, so nothing here fails or panics on what the system shows.
- 1.5 processors count as 2, as the JVM counts them; Rust's std would say 1.
- CPU shares and weights (`cpu.weight`, `cpu.shares`, Kubernetes' `requests.cpu`) aren't read: they limit nothing on an idle machine, and neither Rust, Go nor the JVM since JDK 19 counts them.
- The files are read at each call, a few small ones, so a program that sizes something at startup calls it once there.
