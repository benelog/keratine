use std::fs;
use std::num::NonZero;

use crate::{at_most, cfs_quota, cpu_max, limit_in_bytes, memory_max, Cgroup};

/// A directory of its own for one test, empty. Each test runs in its own process, so the name is enough.
fn scratch(name: &str) -> String {
    let base = std::env::var("TEST_TMPDIR").unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().to_string());
    let directory = format!("{}/kera-cgroup-{}-{}", base, name, std::process::id());
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    directory
}

/// Writes `text` at `path` under `root`, making the directories above it.
fn put(root: &str, path: &str, text: &str) {
    let full = format!("{}{}", root, path);
    let (directory, _) = full.rsplit_once('/').unwrap();
    fs::create_dir_all(directory).unwrap();
    fs::write(&full, text).unwrap();
}

/// A cgroup v2 group's directory, which `cgroup.controllers` marks.
fn group_v2(root: &str, directory: &str) {
    put(root, &format!("{}/cgroup.controllers", directory), "cpuset cpu io memory hugetlb pids rdma misc dmem\n");
}

fn cores(count: usize) -> NonZero<usize> {
    NonZero::new(count).unwrap()
}

// The lines of `mountinfo` that matter, as `docker run --cpus 1 --memory 512m ubuntu:24.04` showed them on Docker 29.10.1
// with cgroup v2 and the systemd driver, on 21 December 2026.
const DOCKER_V2_MOUNTINFO: &str = "\
6796 6691 0:61 / / rw,relatime - overlay overlay rw,nouserxattr
6798 6796 0:107 / /proc rw,nosuid,nodev,noexec,relatime - proc proc rw
6801 6796 0:110 / /sys ro,nosuid,nodev,noexec,relatime - sysfs sysfs ro
6802 6801 0:30 / /sys/fs/cgroup ro,nosuid,nodev,noexec,relatime - cgroup2 cgroup rw,nsdelegate,memory_recursiveprot,memory_hugetlb_accounting
6805 6796 259:2 /var/lib/docker/containers/558bb1204e55/hostname /etc/hostname rw,relatime - ext4 /dev/nvme0n1p2 rw
";

/// The container of `DOCKER_V2_MOUNTINFO`, whose group namespace makes its own group `/`, with `cpu_max` and `memory`.
fn docker_v2(name: &str, cpu_max: &str, memory: &str) -> String {
    let root = scratch(name);
    put(&root, "/proc/self/cgroup", "0::/\n");
    put(&root, "/proc/self/mountinfo", DOCKER_V2_MOUNTINFO);
    group_v2(&root, "/sys/fs/cgroup");
    put(&root, "/sys/fs/cgroup/cpu.max", cpu_max);
    put(&root, "/sys/fs/cgroup/memory.max", memory);
    root
}

// ---- The files' formats, from the kernel's Documentation/admin-guide/cgroup-v2.rst and cgroup-v1/, and
// Documentation/scheduler/sched-bwc.rst

#[test]
fn cpu_max_is_a_quota_over_a_period_rounded_up() {
    // "$MAX $PERIOD", "max 100000" by default.
    assert_eq!(cpu_max("max 100000\n"), None);
    assert_eq!(cpu_max("100000 100000\n"), Some(1));
    assert_eq!(cpu_max("50000 100000\n"), Some(1));
    assert_eq!(cpu_max("150000 100000\n"), Some(2));
    assert_eq!(cpu_max("400000 100000\n"), Some(4));
    assert_eq!(cpu_max("1000 1000\n"), Some(1));
    assert_eq!(cpu_max(""), None);
    assert_eq!(cpu_max("100000\n"), None);
    assert_eq!(cpu_max("100000 0\n"), None);
    assert_eq!(cpu_max("18446744073709551615 1\n"), Some(u64::MAX));
}

#[test]
fn cfs_quota_is_none_at_minus_one() {
    // "A value of -1 for cpu.cfs_quota_us indicates that the group does not have any bandwidth restriction in place".
    assert_eq!(cfs_quota("-1\n", "100000\n"), None);
    assert_eq!(cfs_quota("50000\n", "100000\n"), Some(1));
    assert_eq!(cfs_quota("250000\n", "100000\n"), Some(3));
    assert_eq!(cfs_quota("x\n", "100000\n"), None);
    assert_eq!(cfs_quota("100000\n", "0\n"), None);
}

#[test]
fn memory_limits_read_none_where_there_is_none() {
    assert_eq!(memory_max("max\n"), None);
    assert_eq!(memory_max("536870912\n"), Some(512 << 20));
    // v1's "no limit", PAGE_COUNTER_MAX pages of 4 KiB.
    assert_eq!(limit_in_bytes("9223372036854771712\n"), None);
    assert_eq!(limit_in_bytes("268435456\n"), Some(256 << 20));
}

#[test]
fn the_quota_caps_the_affinity_and_never_raises_it() {
    assert_eq!(at_most(cores(8), Some(1)).get(), 1);
    assert_eq!(at_most(cores(8), Some(8)).get(), 8);
    // A quota above the processors that the threads may run on, such as 64 on a machine of 2, leaves the 2.
    assert_eq!(at_most(cores(2), Some(64)).get(), 2);
    assert_eq!(at_most(cores(8), None).get(), 8);
    assert_eq!(at_most(cores(8), Some(0)).get(), 8);
}

// ---- cgroup v2

#[test]
fn a_container_of_one_processor_has_a_quota_of_one() {
    let cgroup = Cgroup::under(&docker_v2("one", "100000 100000\n", "536870912\n"));
    assert_eq!(cgroup.cpu_quota(), Some(1));
    assert_eq!(cgroup.memory_limit(), Some(512 << 20));
}

#[test]
fn half_a_processor_rounds_up_to_one() {
    let cgroup = Cgroup::under(&docker_v2("half", "50000 100000\n", "max\n"));
    assert_eq!(cgroup.cpu_quota(), Some(1));
    assert_eq!(cgroup.memory_limit(), None);
}

#[test]
fn max_is_no_quota() {
    let cgroup = Cgroup::under(&docker_v2("max", "max 100000\n", "max\n"));
    assert_eq!(cgroup.cpu_quota(), None);
    assert_eq!(cgroup.memory_limit(), None);
}

#[test]
fn a_group_above_the_process_limits_it_too() {
    // A service in a slice whose `CPUQuota=250%` and `MemoryMax=` systemd wrote, seen from the host's namespace.
    let root = scratch("above");
    put(&root, "/proc/self/cgroup", "0::/system.slice/app.service\n");
    put(&root, "/proc/self/mountinfo", "35 24 0:30 / /sys/fs/cgroup rw,nosuid,nodev,noexec,relatime shared:9 - cgroup2 cgroup2 rw,nsdelegate,memory_recursiveprot\n");
    group_v2(&root, "/sys/fs/cgroup");
    group_v2(&root, "/sys/fs/cgroup/system.slice");
    group_v2(&root, "/sys/fs/cgroup/system.slice/app.service");
    put(&root, "/sys/fs/cgroup/system.slice/cpu.max", "250000 100000\n");
    put(&root, "/sys/fs/cgroup/system.slice/app.service/cpu.max", "max 100000\n");
    put(&root, "/sys/fs/cgroup/system.slice/memory.max", "max\n");
    put(&root, "/sys/fs/cgroup/system.slice/app.service/memory.max", "1073741824\n");
    let cgroup = Cgroup::under(&root);
    assert_eq!(cgroup.cpu_quota(), Some(3));
    assert_eq!(cgroup.memory_limit(), Some(1 << 30));
    // The smaller wins wherever it is.
    put(&root, "/sys/fs/cgroup/system.slice/app.service/cpu.max", "100000 100000\n");
    put(&root, "/sys/fs/cgroup/system.slice/memory.max", "268435456\n");
    assert_eq!(cgroup.cpu_quota(), Some(1));
    assert_eq!(cgroup.memory_limit(), Some(256 << 20));
}

#[test]
fn without_mountinfo_v2_is_looked_for_at_sys_fs_cgroup() {
    let root = docker_v2("no-mountinfo", "200000 100000\n", "max\n");
    fs::remove_file(format!("{}/proc/self/mountinfo", root)).unwrap();
    assert_eq!(Cgroup::under(&root).cpu_quota(), Some(2));
}

#[test]
fn a_group_that_is_not_there_has_no_quota() {
    // `/proc/self/cgroup` names a group that the mount doesn't show, so the files at the mount are another group's.
    let root = docker_v2("elsewhere", "100000 100000\n", "536870912\n");
    put(&root, "/proc/self/cgroup", "0::/system.slice/docker-558bb1204e55.scope\n");
    let cgroup = Cgroup::under(&root);
    assert_eq!(cgroup.cpu_quota(), None);
    assert_eq!(cgroup.memory_limit(), None);
}

#[test]
fn nothing_to_read_is_no_limit() {
    let cgroup = Cgroup::under(&scratch("nothing"));
    assert_eq!(cgroup.cpu_quota(), None);
    assert_eq!(cgroup.memory_limit(), None);
    let root = scratch("unreadable");
    put(&root, "/proc/self/cgroup", "0::/\n");
    group_v2(&root, "/sys/fs/cgroup");
    put(&root, "/sys/fs/cgroup/cpu.max", "a quota\n");
    assert_eq!(Cgroup::under(&root).cpu_quota(), None);
    assert_eq!(Cgroup::under(&root).memory_limit(), None);
}

// ---- cgroup v1

// A container of Docker on a cgroup v1 host, with no group namespace: `/proc/self/cgroup` names the host's group,
// and each hierarchy is mounted from that group, so the group's files are at the mount point itself.
// The lines follow cgroups(7) and proc(5); the mount's root, the fourth field, is the group.
const DOCKER_V1_CGROUP: &str = "\
12:memory:/docker/0123abcd
5:cpu,cpuacct:/docker/0123abcd
1:name=systemd:/docker/0123abcd
0::/system.slice/containerd.service
";
const DOCKER_V1_MOUNTINFO: &str = "\
1333 1330 0:62 / /sys/fs/cgroup ro,nosuid,nodev,noexec,relatime - tmpfs tmpfs rw,mode=755
1342 1333 0:33 /docker/0123abcd /sys/fs/cgroup/cpu,cpuacct ro,nosuid,nodev,noexec,relatime master:16 - cgroup cgroup rw,cpu,cpuacct
1345 1333 0:36 /docker/0123abcd /sys/fs/cgroup/memory ro,nosuid,nodev,noexec,relatime master:19 - cgroup cgroup rw,memory
";

fn docker_v1(name: &str, quota: &str, memory: &str) -> String {
    let root = scratch(name);
    put(&root, "/proc/self/cgroup", DOCKER_V1_CGROUP);
    put(&root, "/proc/self/mountinfo", DOCKER_V1_MOUNTINFO);
    put(&root, "/sys/fs/cgroup/cpu,cpuacct/cpu.cfs_quota_us", quota);
    put(&root, "/sys/fs/cgroup/cpu,cpuacct/cpu.cfs_period_us", "100000\n");
    put(&root, "/sys/fs/cgroup/memory/memory.limit_in_bytes", memory);
    root
}

#[test]
fn v1_reads_the_cfs_quota_at_the_mount_of_its_group() {
    let cgroup = Cgroup::under(&docker_v1("v1", "150000\n", "268435456\n"));
    assert_eq!(cgroup.cpu_quota(), Some(2));
    assert_eq!(cgroup.memory_limit(), Some(256 << 20));
}

#[test]
fn v1_without_a_quota_has_none() {
    let cgroup = Cgroup::under(&docker_v1("v1-none", "-1\n", "9223372036854771712\n"));
    assert_eq!(cgroup.cpu_quota(), None);
    assert_eq!(cgroup.memory_limit(), None);
}

#[test]
fn v1_on_a_host_reads_the_group_under_the_mount() {
    // A service on a v1 host: the hierarchy's root is mounted, and the group is below it; its parent's quota counts.
    let root = scratch("v1-host");
    put(&root, "/proc/self/cgroup", "4:cpu,cpuacct:/system.slice/app.service\n");
    put(&root, "/proc/self/mountinfo", "28 25 0:24 / /sys/fs/cgroup/cpu,cpuacct rw,nosuid,nodev,noexec,relatime shared:9 - cgroup cgroup rw,cpu,cpuacct\n");
    put(&root, "/sys/fs/cgroup/cpu,cpuacct/system.slice/app.service/cpu.cfs_quota_us", "-1\n");
    put(&root, "/sys/fs/cgroup/cpu,cpuacct/system.slice/app.service/cpu.cfs_period_us", "100000\n");
    put(&root, "/sys/fs/cgroup/cpu,cpuacct/system.slice/cpu.cfs_quota_us", "300000\n");
    put(&root, "/sys/fs/cgroup/cpu,cpuacct/system.slice/cpu.cfs_period_us", "100000\n");
    put(&root, "/sys/fs/cgroup/cpu,cpuacct/cpu.cfs_quota_us", "-1\n");
    put(&root, "/sys/fs/cgroup/cpu,cpuacct/cpu.cfs_period_us", "100000\n");
    assert_eq!(Cgroup::under(&root).cpu_quota(), Some(3));
}

#[test]
fn v1_takes_the_controller_where_both_are_mounted() {
    // A hybrid system: v2 is mounted for systemd alone, and the cpu controller is in v1.
    let root = docker_v1("hybrid", "100000\n", "268435456\n");
    let mut mountinfo = DOCKER_V1_MOUNTINFO.to_string();
    mountinfo.push_str("1334 1333 0:30 / /sys/fs/cgroup/unified ro,nosuid,nodev,noexec,relatime - cgroup2 cgroup2 rw,nsdelegate\n");
    put(&root, "/proc/self/mountinfo", &mountinfo);
    group_v2(&root, "/sys/fs/cgroup/unified");
    put(&root, "/sys/fs/cgroup/unified/cpu.max", "800000 100000\n");
    assert_eq!(Cgroup::under(&root).cpu_quota(), Some(1));
}

#[test]
fn a_mount_point_with_a_space_is_read_from_its_escape() {
    // proc(5): "\040" in a mount point is a space.
    let root = scratch("escaped");
    put(&root, "/proc/self/cgroup", "0::/\n");
    put(&root, "/proc/self/mountinfo", "35 24 0:30 / /cg\\040two rw - cgroup2 cgroup2 rw\n");
    group_v2(&root, "/cg two");
    put(&root, "/cg two/cpu.max", "300000 100000\n");
    assert_eq!(Cgroup::under(&root).cpu_quota(), Some(3));
}

// ---- This process

#[test]
fn this_process_gets_no_more_than_its_affinity() {
    let affinity = std::thread::available_parallelism().unwrap().get();
    let processors = crate::available_parallelism().unwrap().get();
    assert!(processors >= 1 && processors <= affinity, "{} of {}", processors, affinity);
}
