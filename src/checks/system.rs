//! System checks: kernel, kernel modules, root and /boot disk space, /tmp
//! writability, memory. Uses libc uname/stat/statfs/statvfs, /usr/lib/modules
//! and /proc/meminfo; never shells out.

use crate::config::{Config, Thresholds};
use crate::model::{CheckResult, CheckStatus};
use crate::util::fs::{path_writable, probe};
use std::ffi::CStr;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const GROUP: &str = "System";
const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
const MODULES_ROOT: &str = "/usr/lib/modules";

fn uname() -> Option<(String, String, String)> {
    unsafe {
        let mut uts: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut uts) != 0 {
            return None;
        }
        let cstr = |p: *const libc::c_char| CStr::from_ptr(p).to_string_lossy().into_owned();
        Some((
            cstr(uts.sysname.as_ptr()),
            cstr(uts.release.as_ptr()),
            cstr(uts.version.as_ptr()),
        ))
    }
}

/// Ok(None) when statvfs failed; an error means it did not answer in time.
fn statvfs_free_bytes(path: &'static str) -> io::Result<Option<u64>> {
    probe(path, move || Ok(statvfs_now(path)))
}

fn statvfs_now(path: &str) -> Option<u64> {
    let c = std::ffi::CString::new(path).ok()?;
    unsafe {
        let mut vfs: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr(), &mut vfs) != 0 {
            return None;
        }
        Some(free_bytes_in(&vfs))
    }
}

fn free_bytes_in(vfs: &libc::statvfs) -> u64 {
    // The casts are needed on 32-bit targets, where `f_frsize` (and
    // `f_bavail` without 64-bit file offsets) is 32 bits. On 64-bit
    // targets both are already u64, which some clippy releases report
    // as an unnecessary cast.
    #[allow(clippy::unnecessary_cast)]
    let free = vfs.f_bavail as u64 * vfs.f_frsize as u64;
    free
}

/// The ID of the device holding `path` (`st_dev`), or None when it cannot
/// be statted. Two paths on the same filesystem share a device ID.
fn device_of(path: &str) -> Option<u64> {
    let c = std::ffi::CString::new(path).ok()?;
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::stat(c.as_ptr(), &mut st) != 0 {
            return None;
        }
        Some(st.st_dev)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Space {
    Free(u64),
    /// An automount with nothing mounted on it.
    IdleAutomount,
    Unknown,
}

struct Filesystem {
    dev: u64,
    space: Space,
}

/// The filesystem at `path`, or None when `path` cannot be opened.
///
/// statvfs(2) on the path itself would mount an idle automount. An `O_PATH`
/// descriptor refers to the automount directory instead (open(2)), and every
/// value read from it is about one filesystem, even if `path` is mounted or
/// unmounted meanwhile.
fn filesystem_at(path: &str) -> Option<Filesystem> {
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)
        .ok()?;
    let dev = dir.metadata().ok()?.dev();
    let fd = dir.as_raw_fd();
    // SAFETY: `dir` keeps fd open, both structures are plain integers, for
    // which zero is valid, and each is read only after its call succeeded.
    let space = unsafe {
        let mut fs: libc::statfs = std::mem::zeroed();
        let mut vfs: libc::statvfs = std::mem::zeroed();
        if libc::fstatfs(fd, &mut fs) != 0 {
            Space::Unknown
        } else if fs.f_type == libc::AUTOFS_SUPER_MAGIC {
            Space::IdleAutomount
        } else if libc::fstatvfs(fd, &mut vfs) != 0 {
            Space::Unknown
        } else {
            Space::Free(free_bytes_in(&vfs))
        }
    };
    Some(Filesystem { dev, space })
}

fn parse_meminfo_line(line: &str, key: &str) -> Option<u64> {
    let rest = line.strip_prefix(key)?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

/// Disk status for `free_bytes` free on /. A threshold of 0 never triggers.
fn disk_status(free_bytes: u64, t: &Thresholds) -> CheckStatus {
    if free_bytes < t.disk_fail_gb.saturating_mul(GIB) {
        CheckStatus::Fail
    } else if free_bytes < t.disk_warn_gb.saturating_mul(GIB) {
        CheckStatus::Warn
    } else {
        CheckStatus::Ok
    }
}

/// Status for `free_bytes` free on a separate /boot. A threshold of 0 never
/// triggers.
fn boot_status(free_bytes: u64, t: &Thresholds) -> CheckStatus {
    if free_bytes < t.boot_fail_mb.saturating_mul(MIB) {
        CheckStatus::Fail
    } else if free_bytes < t.boot_warn_mb.saturating_mul(MIB) {
        CheckStatus::Warn
    } else {
        CheckStatus::Ok
    }
}

/// True when available memory is below the configured percentage of total.
fn memory_low(avail_kb: u64, total_kb: u64, t: &Thresholds) -> bool {
    avail_kb.saturating_mul(100) < total_kb.saturating_mul(t.memory_warn_percent)
}

const EXPLAIN_MEM_UNREADABLE: &str =
    "/proc/meminfo could not be read, so available memory is unknown. \
It is always present on a normal Linux system; its absence suggests /proc is not mounted \
or access to it is restricted, for example in a sandbox.";
const EXPLAIN_MEM_UNPARSEABLE: &str = "/proc/meminfo was read but has no MemTotal line in the \
expected format, so available memory is unknown. This can happen with an unusual kernel or \
a sandbox that replaces the file.";
const EXPLAIN_MEM_AVAILABLE_UNKNOWN: &str = "The MemAvailable reading in /proc/meminfo is missing \
or invalid, so available memory is unknown. This can happen with an unusual kernel or a sandbox \
that replaces the file.";
const EXPLAIN_MEM_LOW: &str = "Available memory is below the configured percentage of total \
memory, so the system may slow down, swap heavily, or have programs killed when it runs out. \
Look for programs using a lot of memory in a process monitor such as top or htop.";

/// The memory-info row for the contents of /proc/meminfo (None = unreadable).
fn memory_result(content: Option<&str>, t: &Thresholds) -> CheckResult {
    let Some(content) = content else {
        return CheckResult::problem(
            "memory-info",
            GROUP,
            CheckStatus::Warn,
            "Memory info unavailable (/proc/meminfo)",
            "",
            EXPLAIN_MEM_UNREADABLE,
        );
    };
    let mut total_kb: Option<u64> = None;
    let mut avail_kb: Option<u64> = None;
    for line in content.lines() {
        if let Some(v) = parse_meminfo_line(line, "MemTotal:") {
            total_kb = Some(v);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            let mut fields = rest.split_whitespace();
            avail_kb = match (fields.next(), fields.next(), fields.next()) {
                (Some(value), Some("kB"), None) => value.parse::<u64>().ok(),
                _ => None,
            };
        }
        if total_kb.is_some() && avail_kb.is_some() {
            break;
        }
    }
    let Some(total_kb) = total_kb else {
        return CheckResult::problem(
            "memory-info",
            GROUP,
            CheckStatus::Warn,
            "Could not parse /proc/meminfo",
            "",
            EXPLAIN_MEM_UNPARSEABLE,
        );
    };
    let Some(avail) = avail_kb else {
        return CheckResult::problem(
            "memory-info",
            GROUP,
            CheckStatus::Warn,
            "Available memory unknown (missing or invalid MemAvailable)",
            "",
            EXPLAIN_MEM_AVAILABLE_UNKNOWN,
        );
    };
    let total_mb = total_kb / 1024;
    let avail_mb = avail / 1024;
    if total_kb > 0 && memory_low(avail, total_kb, t) {
        CheckResult::problem(
            "memory-info",
            GROUP,
            CheckStatus::Warn,
            format!("Low available memory: {avail_mb} MB of {total_mb} MB"),
            "",
            EXPLAIN_MEM_LOW,
        )
    } else {
        CheckResult::new(
            "memory-info",
            GROUP,
            CheckStatus::Ok,
            format!("Memory: {avail_mb} MB available of {total_mb} MB"),
            "",
        )
    }
}

fn run_memory(results: &mut Vec<CheckResult>, t: &Thresholds) {
    let content = crate::util::fs::read_file("/proc/meminfo", 64 * 1024);
    results.push(memory_result(content.as_deref(), t));
}

pub fn run(results: &mut Vec<CheckResult>, cfg: &Config) {
    if cfg.enabled("kernel-version") {
        run_kernel(results);
    }
    if cfg.enabled("kernel-modules-match") {
        run_kernel_modules(results);
    }
    if cfg.enabled("root-disk-space") {
        run_disk(results, &cfg.thresholds);
    }
    if cfg.enabled("boot-disk-space") {
        run_boot(results, &cfg.thresholds);
    }
    if cfg.enabled("tmp-writable") {
        run_tmp(results);
    }
    if cfg.enabled("memory-info") {
        run_memory(results, &cfg.thresholds);
    }
}

fn run_kernel(results: &mut Vec<CheckResult>) {
    match uname() {
        Some((sysname, release, version)) => results.push(CheckResult::new(
            "kernel-version",
            GROUP,
            CheckStatus::Ok,
            format!("Kernel detected: {release}"),
            format!("{sysname} {release} {version}"),
        )),
        None => results.push(CheckResult::problem(
            "kernel-version",
            GROUP,
            CheckStatus::Warn,
            "Could not read kernel version",
            "",
            "osdoctor could not read the running kernel version from the system. This is \
very unusual on Linux and suggests osdoctor is running inside a restricted sandbox.",
        )),
    }
}

const EXPLAIN_DISK_LOW: &str = "The root filesystem has less free space than the configured \
threshold. When it fills up, updates, logs and applications start failing. Look for large \
files in your home directory, the pacman package cache in /var/cache/pacman/pkg and the \
systemd journal.";

/// The root-disk-space row for `free_bytes` free on / (None = statvfs failed).
fn disk_result(free_bytes: Option<u64>, t: &Thresholds) -> CheckResult {
    let Some(free_bytes) = free_bytes else {
        return CheckResult::problem(
            "root-disk-space",
            GROUP,
            CheckStatus::Warn,
            "Could not stat root filesystem",
            "",
            "osdoctor could not read the free space of the root filesystem. This is unusual \
and suggests / is not mounted normally, for example inside a restricted container or sandbox.",
        );
    };
    let message = format!("Root filesystem has {} GB free", free_bytes / GIB);
    match disk_status(free_bytes, t) {
        CheckStatus::Ok => CheckResult::new("root-disk-space", GROUP, CheckStatus::Ok, message, ""),
        status => CheckResult::problem(
            "root-disk-space",
            GROUP,
            status,
            message,
            "",
            EXPLAIN_DISK_LOW,
        ),
    }
}

fn run_disk(results: &mut Vec<CheckResult>, t: &Thresholds) {
    results.push(match statvfs_free_bytes("/") {
        Ok(free) => disk_result(free, t),
        Err(_) => super::unanswered_result("root-disk-space", GROUP, "root filesystem"),
    });
}

const EXPLAIN_BOOT_LOW: &str = "The /boot partition has less free space than the configured \
threshold. A kernel upgrade writes a new kernel and new initramfs images there; when they do \
not fit, mkinitcpio fails halfway and can leave the system unable to boot. Look in /boot for \
kernels and initramfs images of kernels that are no longer installed, and for fallback \
initramfs images, which are often the largest files there.";

/// The boot-disk-space row, given the device ID of / and the filesystem at
/// /boot (None = could not be read).
///
/// SKIP, not WARN, when /boot is missing, unreadable or on the root
/// filesystem: many systems have no separate /boot, and root-disk-space
/// already covers one that lives on /. An idle automount is SKIP too: it is a
/// normal state, and reading its free space would mount it.
fn boot_result(root_dev: Option<u64>, boot: Option<Filesystem>, t: &Thresholds) -> CheckResult {
    const ID: &str = "boot-disk-space";
    let skip = |message: &str| CheckResult::new(ID, GROUP, CheckStatus::Skip, message, "");
    let Some(boot) = boot else {
        return skip("/boot not found");
    };
    if boot.space == Space::IdleAutomount {
        return skip("/boot not checked: its automount is not mounted");
    }
    let Some(root_dev) = root_dev else {
        return skip("Could not stat root filesystem");
    };
    if boot.dev == root_dev {
        return skip("/boot is on the root filesystem");
    }
    let Space::Free(free_bytes) = boot.space else {
        return skip("Could not stat /boot filesystem");
    };
    let message = format!("Boot partition has {} MB free", free_bytes / MIB);
    match boot_status(free_bytes, t) {
        CheckStatus::Ok => CheckResult::new(ID, GROUP, CheckStatus::Ok, message, ""),
        status => CheckResult::problem(ID, GROUP, status, message, "", EXPLAIN_BOOT_LOW),
    }
}

fn run_boot(results: &mut Vec<CheckResult>, t: &Thresholds) {
    results.push(
        boot_probe(t)
            .unwrap_or_else(|_| super::unanswered_result("boot-disk-space", GROUP, "/boot")),
    );
}

fn boot_probe(t: &Thresholds) -> io::Result<CheckResult> {
    let boot = probe("/boot", || Ok(filesystem_at("/boot")))?;
    let root_dev = probe("/", || Ok(device_of("/")))?;
    Ok(boot_result(root_dev, boot, t))
}

fn run_tmp(results: &mut Vec<CheckResult>) {
    let Ok(writable) = path_writable("/tmp") else {
        results.push(super::unanswered_result("tmp-writable", GROUP, "/tmp"));
        return;
    };
    if writable {
        results.push(CheckResult::new(
            "tmp-writable",
            GROUP,
            CheckStatus::Ok,
            "/tmp is writable",
            "",
        ));
    } else {
        results.push(CheckResult::problem(
            "tmp-writable",
            GROUP,
            CheckStatus::Fail,
            "/tmp is not writable",
            "",
            "Many programs create temporary files in /tmp and fail when they cannot. Check \
that /tmp exists, is not mounted read-only, and keeps its usual permissions: writable by \
everyone, with the sticky bit set.",
        ));
    }
}

/// The kernel-modules-match row for the running `release` (None = uname
/// failed), given the directory that holds one subdirectory per installed
/// kernel.
///
/// The release is only compared against directory names, never joined into a
/// path. A missing, unreadable or empty root is SKIP, not WARN: containers and
/// unusual layouts have no modules to check, which is not a problem.
fn modules_result(release: Option<&str>, root: &Path) -> CheckResult {
    const ID: &str = "kernel-modules-match";
    let skip = |message: String| CheckResult::new(ID, GROUP, CheckStatus::Skip, message, "");
    let Some(release) = release else {
        return skip("Kernel release unknown".to_string());
    };
    let listed = root.to_path_buf();
    let listing = probe(&root.to_string_lossy(), move || {
        Ok(std::fs::read_dir(listed)?
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect::<Vec<String>>())
    });
    let mut installed = match listing {
        Ok(installed) => installed,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            return super::unanswered_result(ID, GROUP, "kernel modules");
        }
        Err(_) => return skip(format!("{} not readable", root.display())),
    };
    if installed.is_empty() {
        return skip(format!("No kernel modules installed in {}", root.display()));
    }
    if installed.iter().any(|name| name == release) {
        return CheckResult::new(
            ID,
            GROUP,
            CheckStatus::Ok,
            "Kernel modules match running kernel",
            "",
        );
    }
    installed.sort();
    CheckResult::problem(
        ID,
        GROUP,
        CheckStatus::Warn,
        format!("No kernel modules for running kernel {release}"),
        format!("Installed: {}", installed.join(", ")),
        EXPLAIN_MODULES_MISSING,
    )
}

const EXPLAIN_MODULES_MISSING: &str = "The running kernel has no module directory in \
/usr/lib/modules. This almost always means the kernel package was upgraded or removed and \
the system has not been rebooted since. Modules that are not loaded yet, such as drivers for \
newly plugged USB devices, filesystems or sound, will fail to load until you reboot into the \
installed kernel.";

fn run_kernel_modules(results: &mut Vec<CheckResult>) {
    let release = uname().map(|(_, release, _)| release);
    results.push(modules_result(release.as_deref(), Path::new(MODULES_ROOT)));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp modules root holding one empty directory per name in `dirs`.
    fn modules_root(dirs: &[&str]) -> std::path::PathBuf {
        let root = crate::unique_dir("modules");
        for d in dirs {
            std::fs::create_dir(root.join(d)).unwrap();
        }
        root
    }

    #[test]
    fn modules_ok_when_running_release_is_installed() {
        let root = modules_root(&["6.1.0-old", "6.2.0-arch1-1"]);
        let r = modules_result(Some("6.2.0-arch1-1"), &root);
        assert_eq!(r.id, "kernel-modules-match");
        assert_eq!(r.group, "System");
        assert_eq!((r.status, r.explain), (CheckStatus::Ok, ""));
        assert_eq!(r.message, "Kernel modules match running kernel");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn modules_warn_when_running_release_is_missing() {
        let root = modules_root(&["6.3.0-arch1-1", "6.2.9-arch1-1"]);
        // A plain file named like the release must not count as installed.
        std::fs::write(root.join("6.2.0-arch1-1"), "").unwrap();
        let r = modules_result(Some("6.2.0-arch1-1"), &root);
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(
            r.message,
            "No kernel modules for running kernel 6.2.0-arch1-1"
        );
        assert_eq!(r.detail, "Installed: 6.2.9-arch1-1, 6.3.0-arch1-1");
        assert!(r.explain.contains("reboot"), "{}", r.explain);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn modules_skip_when_it_cannot_tell() {
        let empty = modules_root(&[]);
        let missing = empty.join("nope");
        for (r, message) in [
            (
                modules_result(None, &empty),
                "Kernel release unknown".to_string(),
            ),
            (
                modules_result(Some("6.2.0"), &missing),
                format!("{} not readable", missing.display()),
            ),
            (
                modules_result(Some("6.2.0"), &empty),
                format!("No kernel modules installed in {}", empty.display()),
            ),
        ] {
            assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
            assert_eq!(r.message, message);
        }
        std::fs::remove_dir_all(empty).unwrap();
    }

    #[test]
    fn meminfo_parse() {
        assert_eq!(
            parse_meminfo_line("MemTotal:       32684 kB", "MemTotal:"),
            Some(32684)
        );
        assert_eq!(
            parse_meminfo_line("MemAvailable:   100 kB", "MemAvailable:"),
            Some(100)
        );
        assert_eq!(
            parse_meminfo_line("MemFree:        5 kB", "MemTotal:"),
            None
        );
    }

    #[test]
    fn disk_status_uses_thresholds() {
        let t = Thresholds::default();
        assert_eq!(disk_status(GIB, &t), CheckStatus::Fail);
        assert_eq!(disk_status(2 * GIB, &t), CheckStatus::Warn);
        assert_eq!(disk_status(10 * GIB, &t), CheckStatus::Ok);
        let t = Thresholds {
            disk_warn_gb: 0,
            disk_fail_gb: 0,
            ..t
        };
        assert_eq!(disk_status(0, &t), CheckStatus::Ok); // 0 disables both
    }

    #[test]
    fn huge_disk_threshold_does_not_overflow() {
        let t = Thresholds {
            disk_warn_gb: u64::MAX,
            disk_fail_gb: u64::MAX,
            ..Thresholds::default()
        };
        assert_eq!(disk_status(500 * GIB, &t), CheckStatus::Fail);
    }

    #[test]
    fn memory_low_uses_percent() {
        let t = Thresholds::default(); // 10%
        assert!(memory_low(9, 100, &t));
        assert!(!memory_low(10, 100, &t));
        let t = Thresholds {
            memory_warn_percent: 0,
            ..t
        };
        assert!(!memory_low(0, 100, &t));
    }

    #[test]
    fn disk_results_explain_problems() {
        let t = Thresholds::default();
        let ok = disk_result(Some(100 * GIB), &t);
        assert_eq!((ok.status, ok.explain), (CheckStatus::Ok, ""));
        let warn = disk_result(Some(2 * GIB), &t);
        let fail = disk_result(Some(0), &t);
        assert_eq!(warn.status, CheckStatus::Warn);
        assert_eq!(fail.status, CheckStatus::Fail);
        // One text per situation, whatever the severity.
        assert_eq!(warn.explain, fail.explain);
        assert!(warn.explain.contains("threshold"), "{}", warn.explain);
        let unknown = disk_result(None, &t);
        assert_eq!(unknown.status, CheckStatus::Warn);
        assert_ne!(unknown.explain, warn.explain);
    }

    #[test]
    fn issue_56_unknown_and_zero_available_memory() {
        let t = Thresholds::default();
        for content in [
            "MemTotal: 1048576 kB\n",
            "MemTotal: 1048576 kB\nMemAvailable: invalid kB\n",
            "MemTotal: 1048576 kB\nMemAvailable: 123junk kB\n",
        ] {
            let result = memory_result(Some(content), &t);
            assert_eq!(result.status, CheckStatus::Warn);
            assert_eq!(
                result.message,
                "Available memory unknown (missing or invalid MemAvailable)"
            );
            assert!(!result.explain.is_empty());
        }
        let zero = memory_result(Some("MemTotal: 1048576 kB\nMemAvailable: 0 kB\n"), &t);
        assert_eq!(zero.status, CheckStatus::Warn);
        assert_eq!(zero.message, "Low available memory: 0 MB of 1024 MB");
        assert!(!zero.explain.is_empty());
    }

    #[test]
    fn memory_results_explain_each_situation() {
        let t = Thresholds::default();
        let ok = memory_result(Some("MemTotal: 1000 kB\nMemAvailable: 900 kB\n"), &t);
        assert_eq!((ok.status, ok.explain), (CheckStatus::Ok, ""));
        let low = memory_result(Some("MemTotal: 1000 kB\nMemAvailable: 10 kB\n"), &t);
        let unreadable = memory_result(None, &t);
        let garbled = memory_result(Some("nonsense\n"), &t);
        for r in [&low, &unreadable, &garbled] {
            assert_eq!(r.status, CheckStatus::Warn);
        }
        assert_eq!(low.message, "Low available memory: 0 MB of 0 MB");
        assert_eq!(
            unreadable.message,
            "Memory info unavailable (/proc/meminfo)"
        );
        assert_eq!(garbled.message, "Could not parse /proc/meminfo");
        assert_ne!(low.explain, unreadable.explain);
        assert_ne!(unreadable.explain, garbled.explain);
        assert_ne!(low.explain, garbled.explain);
    }

    #[test]
    fn boot_status_uses_thresholds() {
        let t = Thresholds::default(); // warn 300 MB, fail 100 MB
        assert_eq!(boot_status(99 * MIB, &t), CheckStatus::Fail);
        assert_eq!(boot_status(100 * MIB, &t), CheckStatus::Warn);
        assert_eq!(boot_status(299 * MIB, &t), CheckStatus::Warn);
        assert_eq!(boot_status(300 * MIB, &t), CheckStatus::Ok);
        let t = Thresholds {
            boot_warn_mb: 0,
            boot_fail_mb: 0,
            ..t
        };
        assert_eq!(boot_status(0, &t), CheckStatus::Ok); // 0 disables both
    }

    #[test]
    fn huge_boot_threshold_does_not_overflow() {
        let t = Thresholds {
            boot_warn_mb: u64::MAX,
            boot_fail_mb: u64::MAX,
            ..Thresholds::default()
        };
        assert_eq!(boot_status(500 * GIB, &t), CheckStatus::Fail);
    }

    fn boot_fs(dev: u64, space: Space) -> Option<Filesystem> {
        Some(Filesystem { dev, space })
    }

    #[test]
    fn boot_results_for_a_separate_partition() {
        let t = Thresholds::default();
        let ok = boot_result(Some(1), boot_fs(2, Space::Free(812 * MIB + 5)), &t);
        assert_eq!(ok.id, "boot-disk-space");
        assert_eq!(ok.group, "System");
        assert_eq!((ok.status, ok.explain), (CheckStatus::Ok, ""));
        assert_eq!(ok.message, "Boot partition has 812 MB free");
        let warn = boot_result(Some(1), boot_fs(2, Space::Free(150 * MIB)), &t);
        let fail = boot_result(Some(1), boot_fs(2, Space::Free(20 * MIB)), &t);
        assert_eq!(warn.status, CheckStatus::Warn);
        assert_eq!(warn.message, "Boot partition has 150 MB free");
        assert_eq!(fail.status, CheckStatus::Fail);
        assert_eq!(fail.message, "Boot partition has 20 MB free");
        // One text per situation, whatever the severity.
        assert_eq!(warn.explain, fail.explain);
        assert!(warn.explain.contains("mkinitcpio"), "{}", warn.explain);
        assert!(warn.explain.is_ascii());
    }

    #[test]
    fn boot_skips_when_not_separate_or_unknown() {
        let t = Thresholds::default();
        let same = boot_result(Some(7), boot_fs(7, Space::Free(0)), &t);
        assert_eq!(same.status, CheckStatus::Skip);
        assert_eq!(same.message, "/boot is on the root filesystem");
        let missing = boot_result(Some(7), None, &t);
        assert_eq!(missing.status, CheckStatus::Skip);
        assert_eq!(missing.message, "/boot not found");
        let no_root = boot_result(None, boot_fs(7, Space::Free(0)), &t);
        assert_eq!(no_root.status, CheckStatus::Skip);
        let no_vfs = boot_result(Some(1), boot_fs(2, Space::Unknown), &t);
        assert_eq!(no_vfs.status, CheckStatus::Skip);
        assert_eq!(no_vfs.message, "Could not stat /boot filesystem");
        for r in [&same, &missing, &no_root, &no_vfs] {
            assert_eq!(r.explain, "");
        }
    }

    #[test]
    fn boot_on_an_idle_automount_is_skipped() {
        // Decision: a scan never mounts /boot to read its free space (docs/decisions.md).
        // Device IDs as stat reported them for / and an idle systemd automount.
        let row = boot_result(
            Some(166),
            boot_fs(183, Space::IdleAutomount),
            &Thresholds::default(),
        );
        assert_eq!(row.status, CheckStatus::Skip);
        assert_eq!(
            row.message,
            "/boot not checked: its automount is not mounted"
        );
    }

    #[test]
    fn a_mounted_directory_reports_its_device_and_free_space() {
        // The idle automount decision leaves a mounted /boot reported as before.
        let dir = crate::unique_dir("mounted_boot");
        let path = dir.to_str().unwrap();
        let fs = filesystem_at(path).unwrap();
        assert_eq!(Some(fs.dev), device_of(path));
        // A directory the test could create is on a filesystem with free space.
        assert!(
            matches!(fs.space, Space::Free(n) if n > 0),
            "{:?}",
            fs.space
        );
        std::fs::remove_dir(&dir).unwrap();
        assert!(filesystem_at(path).is_none());
    }

    #[test]
    fn device_of_tells_filesystems_apart() {
        assert!(device_of("/").is_some());
        assert_eq!(device_of("/nonexistent/osdoctor-boot"), None);
        assert_eq!(device_of("/proc/self"), device_of("/proc"));
        assert_ne!(device_of("/proc"), device_of("/"));
    }

    #[test]
    fn run_emits_six_system_checks() {
        let mut results = Vec::new();
        run(&mut results, &Config::default());
        let ids: Vec<&str> = results.iter().map(|r| r.id).collect();
        assert_eq!(
            ids,
            [
                "kernel-version",
                "kernel-modules-match",
                "root-disk-space",
                "boot-disk-space",
                "tmp-writable",
                "memory-info"
            ]
        );
        assert!(results.iter().all(|r| r.group == "System"));
    }
}
