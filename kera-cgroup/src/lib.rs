//! The processors and the memory that Linux lets a process use, from its control group as well as from the
//! processors that its threads may run on.
//!
//! ```ignore
//! let processors = kera_cgroup::available_parallelism()?.get();  // 1 under `docker run --cpus 1` on 64 cores
//! let memory = kera_cgroup::memory_limit();                       // Some(536870912) under `--memory 512m`
//! ```
//!
//! Rattle's `std::thread::available_parallelism` counts the processors in the thread's affinity mask and stops
//! there, so a container that Docker, Kubernetes or Cloud Run limits to one processor's time on a large machine sees
//! the machine's.
//! `available_parallelism` here also reads the CPU quota of the process's control group, as Rust's std and the JVM
//! do: `cpu.max` in cgroup v2, `cpu.cfs_quota_us` over `cpu.cfs_period_us` in v1, in the process's own group and
//! each above it that it can see, and gives the smallest quota over its period, rounded up, and never more than the
//! affinity mask allows.
//! `memory_limit` reads `memory.max` in v2 and `memory.limit_in_bytes` in v1 the same way.
//!
//! The process's group is the one that `/proc/self/cgroup` names, and the place where its files are is the
//! hierarchy's mount that `/proc/self/mountinfo` lists, or `/sys/fs/cgroup` if that can't be read.
//! A file that is absent or can't be read means no limit, as it does in Rust's std, so nothing here fails or panics
//! on what the system shows.
//! `notes/decisions/workers.md` ("Processors and memory from the control group (#67)") in Keratine's repository says
//! why it is read this way.

#![targets("x86_64-linux")]

#[cfg(test)]
mod tests;

use std::io;
use std::num::NonZero;

/// How many processors the process may use: those that its threads may run on, as `std::thread::available_parallelism`
/// counts them, but no more than its control group's CPU quota allows, rounded up.
/// The error is the one that `std::thread::available_parallelism` gives, when Linux doesn't say.
pub fn available_parallelism() -> io::Result<NonZero<usize>> {
    let affinity = std::thread::available_parallelism()?;
    Ok(at_most(affinity, Cgroup::of_process().cpu_quota()))
}

/// The processors that the process's control group's CPU quota allows, rounded up, at least 1; `None` if no group
/// above the process sets a quota, or none can be read.
pub fn cpu_quota() -> Option<usize> {
    Cgroup::of_process().cpu_quota()
}

/// The bytes of memory that the process's control group allows; `None` if no group above it sets a limit, or none
/// can be read.
pub fn memory_limit() -> Option<u64> {
    Cgroup::of_process().memory_limit()
}

/// `affinity`, or `quota` where it is smaller.
pub(crate) fn at_most(affinity: NonZero<usize>, quota: Option<usize>) -> NonZero<usize> {
    match quota.and_then(NonZero::new) {
        Some(quota) if quota.get() < affinity.get() => quota,
        _ => affinity,
    }
}

/// The control groups of a process, read from files under a root: `/` for this process, or a directory that holds
/// copies of `proc/self/cgroup`, `proc/self/mountinfo` and `sys/fs/cgroup`, as tests write them.
#[derive(Clone, Debug)]
pub struct Cgroup {
    /// Prefixed to every absolute path read, with no `/` at its end; empty for this process.
    root: String,
}

/// Which hierarchy a controller is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Version {
    /// cgroup v1, one hierarchy for each controller or a few together, such as `cpu,cpuacct`.
    V1,
    /// cgroup v2, one hierarchy for every controller.
    V2,
}

/// Where a controller's files are for the process: a directory for its own group, then one for each group above it,
/// up to the hierarchy's mount, all as absolute paths.
struct Place {
    version: Version,
    directories: Vec<String>,
}

/// In cgroup v1, `memory.limit_in_bytes` shows no limit as the most pages a counter can hold, 9223372036854771712
/// bytes with 4 KiB pages; any value at least this large is that.
const V1_NO_MEMORY_LIMIT: u64 = 1 << 62;

impl Cgroup {
    /// The control groups of the process that calls it.
    pub fn of_process() -> Cgroup {
        Cgroup { root: String::new() }
    }

    /// The control groups that the files under `root` describe, for tests: `ROOT/proc/self/cgroup`,
    /// `ROOT/proc/self/mountinfo` and the directories that they name, under `ROOT`.
    pub fn under(root: &str) -> Cgroup {
        Cgroup { root: root.trim_end_matches('/').to_string() }
    }

    /// The processors that the CPU quota allows, rounded up, at least 1: the smallest quota over its period in the
    /// process's group and those above it; `None` if none sets one, or none can be read.
    pub fn cpu_quota(&self) -> Option<usize> {
        let place = self.place("cpu")?;
        let mut least: Option<u64> = None;
        for directory in place.directories.iter() {
            let processors = match place.version {
                Version::V2 => self.read(&format!("{}/cpu.max", directory)).and_then(|text| cpu_max(&text)),
                Version::V1 => {
                    let quota = self.read(&format!("{}/cpu.cfs_quota_us", directory));
                    let period = self.read(&format!("{}/cpu.cfs_period_us", directory));
                    match (quota, period) {
                        (Some(quota), Some(period)) => cfs_quota(&quota, &period),
                        _ => None,
                    }
                }
            };
            least = smaller(least, processors);
        }
        least.map(|processors| usize::try_from(processors).unwrap_or(usize::MAX))
    }

    /// The bytes that the memory limit allows: the smallest in the process's group and those above it; `None` if
    /// none sets one, or none can be read.
    pub fn memory_limit(&self) -> Option<u64> {
        let place = self.place("memory")?;
        let mut least: Option<u64> = None;
        for directory in place.directories.iter() {
            let bytes = match place.version {
                Version::V2 => self.read(&format!("{}/memory.max", directory)).and_then(|text| memory_max(&text)),
                Version::V1 => {
                    self.read(&format!("{}/memory.limit_in_bytes", directory)).and_then(|text| limit_in_bytes(&text))
                }
            };
            least = smaller(least, bytes);
        }
        least
    }

    /// Where `controller`'s files are for the process, or `None` if it is in no hierarchy that can be found.
    fn place(&self, controller: &str) -> Option<Place> {
        let groups = self.read("/proc/self/cgroup")?;
        let (version, group) = group_of(&groups, controller)?;
        let group = components(&group);
        let mounts = self.read("/proc/self/mountinfo").map(|text| mounts_of(&text, version, controller)).unwrap_or_else(Vec::new);
        let mut tried = mounts;
        // Where systemd and Docker mount the hierarchies, for when `mountinfo` can't be read.
        match version {
            Version::V2 => tried.push(Mount { root: Vec::new(), point: "/sys/fs/cgroup".to_string() }),
            Version::V1 => {
                tried.push(Mount { root: Vec::new(), point: format!("/sys/fs/cgroup/{}", controller) });
                if controller == "cpu" {
                    tried.push(Mount { root: Vec::new(), point: "/sys/fs/cgroup/cpu,cpuacct".to_string() });
                }
            }
        }
        for mount in tried.iter() {
            // A mount of a group below the hierarchy's root, as Docker makes in cgroup v1, shows the groups under
            // that one, so the process's group is found below it by what follows.
            let Some(below) = group.strip_prefix(mount.root.as_slice()) else { continue };
            let mut directories = Vec::with_capacity(below.len() + 1);
            for depth in (0..=below.len()).rev() {
                let mut directory = mount.point.trim_end_matches('/').to_string();
                for component in below[..depth].iter() {
                    directory.push('/');
                    directory.push_str(component);
                }
                directories.push(directory);
            }
            // The process's own group has to be there, or the mount is not the one it is in.
            let own = match version {
                Version::V2 => format!("{}/cgroup.controllers", directories[0]),
                Version::V1 => directories[0].clone(),
            };
            if self.exists(&own) {
                return Some(Place { version, directories });
            }
        }
        None
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(format!("{}{}", self.root, path)).ok()
    }

    fn exists(&self, path: &str) -> bool {
        std::fs::metadata(format!("{}{}", self.root, path)).is_ok()
    }
}

/// A hierarchy's mount: the group that it shows at its point, as components, and where it is.
struct Mount {
    root: Vec<String>,
    point: String,
}

/// The smaller of two limits, where `None` is no limit.
fn smaller(least: Option<u64>, next: Option<u64>) -> Option<u64> {
    match (least, next) {
        (Some(least), Some(next)) => Some(least.min(next)),
        (Some(limit), None) | (None, Some(limit)) => Some(limit),
        (None, None) => None,
    }
}

/// The hierarchy and the group that `/proc/self/cgroup` gives for `controller`: a v1 line that lists it, such as
/// `4:cpu,cpuacct:/docker/1f2e`, before v2's line `0::/system.slice/app.service`, since a system that has both
/// keeps the controller in v1.
pub(crate) fn group_of(text: &str, controller: &str) -> Option<(Version, String)> {
    let mut found: Option<(Version, String)> = None;
    for line in text.lines() {
        let mut fields = line.splitn(3, ':');
        let (Some(id), Some(controllers), Some(path)) = (fields.next(), fields.next(), fields.next()) else { continue };
        if controllers.split(',').any(|name| name == controller) {
            return Some((Version::V1, path.to_string()));
        }
        if id == "0" && controllers.is_empty() && found.is_none() {
            found = Some((Version::V2, path.to_string()));
        }
    }
    found
}

/// A path's components, with no empty ones: `/a/b/` is `a` and `b`, and `/` none.
fn components(path: &str) -> Vec<String> {
    path.split('/').filter(|component| !component.is_empty()).map(|component| component.to_string()).collect()
}

/// The mounts of a hierarchy that `/proc/self/mountinfo` lists: `cgroup2` for v2, and for v1 a `cgroup` mount whose
/// options name `controller`.
/// A line reads `ID PARENT MAJOR:MINOR ROOT POINT OPTIONS [OPTIONAL...] - TYPE SOURCE SUPER_OPTIONS`, as proc(5) has it.
fn mounts_of(text: &str, version: Version, controller: &str) -> Vec<Mount> {
    let mut mounts = Vec::new();
    for line in text.lines() {
        let Some((before, after)) = line.split_once(" - ") else { continue };
        let mut fields = before.split(' ');
        let (Some(root), Some(point)) = (fields.nth(3), fields.next()) else { continue };
        let mut fields = after.split(' ');
        let (Some(kind), Some(_source), Some(options)) = (fields.next(), fields.next(), fields.next()) else { continue };
        let wanted = match version {
            Version::V2 => kind == "cgroup2",
            Version::V1 => kind == "cgroup" && options.split(',').any(|option| option == controller),
        };
        if wanted {
            mounts.push(Mount { root: components(&unescape(root)), point: unescape(point) });
        }
    }
    mounts
}

/// A path from `mountinfo`, where a space, a tab, a newline and a backslash are written in octal, as `\040`.
fn unescape(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == b'\\' && at + 3 < bytes.len() {
            let digits = &bytes[at + 1..at + 4];
            if digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                let value = u32::from(digits[0] - b'0') * 64 + u32::from(digits[1] - b'0') * 8 + u32::from(digits[2] - b'0');
                if let Ok(value) = u8::try_from(value) {
                    out.push(value);
                    at += 4;
                    continue;
                }
            }
        }
        out.push(byte);
        at += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// The processors that a v2 `cpu.max` allows, `QUOTA PERIOD` in microseconds, rounded up; `None` for `max`, which is
/// no quota, or what isn't two numbers.
pub(crate) fn cpu_max(text: &str) -> Option<u64> {
    let mut fields = text.split_whitespace();
    let quota = fields.next()?.parse::<u64>().ok()?;
    let period = fields.next()?.parse::<u64>().ok()?;
    processors(quota, period)
}

/// The processors that v1's `cpu.cfs_quota_us` and `cpu.cfs_period_us` allow, rounded up; `None` for a quota of -1,
/// which is none.
pub(crate) fn cfs_quota(quota: &str, period: &str) -> Option<u64> {
    let quota = quota.trim().parse::<i64>().ok()?;
    let period = period.trim().parse::<u64>().ok()?;
    processors(u64::try_from(quota).ok()?, period)
}

/// A quota over its period, rounded up; `None` for a quota or a period of zero, which the kernel doesn't allow.
fn processors(quota: u64, period: u64) -> Option<u64> {
    if quota == 0 || period == 0 {
        return None;
    }
    Some(quota.div_ceil(period))
}

/// The bytes that a v2 `memory.max` allows; `None` for `max`, which is no limit.
pub(crate) fn memory_max(text: &str) -> Option<u64> {
    text.trim().parse::<u64>().ok()
}

/// The bytes that a v1 `memory.limit_in_bytes` allows; `None` for the value that means no limit.
pub(crate) fn limit_in_bytes(text: &str) -> Option<u64> {
    text.trim().parse::<u64>().ok().filter(|&bytes| bytes < V1_NO_MEMORY_LIMIT)
}
