//! Packages checks: pacman db lock, log, orphan packages, pending
//! .pacnew/.pacsave files under /etc, and days since the last full system
//! upgrade.
//!
//! The read-only worker runs `pacman -Qdtq`. With the `libalpm` feature it
//! tries the native query first and invokes pacman only on a hard error.
//! `emit` keeps their wording aligned.

use crate::config::{Config, Thresholds};
use crate::model::{CheckResult, CheckStatus};
use crate::util::exec::{capture, Captured, Exit, DEFAULT_TIMEOUT};
use crate::util::fs::{file_exists, file_readable, is_executable_in_path, probe, read_tail};
use crate::util::strings::{printable, Detail};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

const GROUP: &str = "Packages";
pub(crate) const DETAIL_CAP: usize = 1024;
const PACNEW_ROOT: &str = "/etc";
/// How many directory levels below the root are searched.
const PACNEW_MAX_DEPTH: usize = 16;
/// How many paths the pacnew-files detail lists before "and N more".
const PACNEW_DETAIL_PATHS: usize = 10;
const PACMAN_LOG: &str = "/var/log/pacman.log";
/// How much of the end of pacman.log last-system-upgrade reads: years of
/// normal use, while a huge log cannot slow the scan down.
const UPGRADE_LOG_TAIL: u64 = 4 * 1024 * 1024;
/// What pacman logs after the timestamp when a full system upgrade starts.
const UPGRADE_MARKER: &str = "] [PACMAN] starting full system upgrade";
const DAY: i64 = 24 * 60 * 60;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QueryStatus {
    /// Authoritative answer: `count` and `detail` are filled.
    Ok,
    /// The backend cannot run (pacman not installed, libalpm init failed).
    Unavailable,
    /// pacman ran but failed; `detail` holds its first error line.
    Failed,
    /// The process could not start with the required filesystem protection.
    Unprotected,
    /// pacman did not answer within `DEFAULT_TIMEOUT`.
    TimedOut,
}

pub struct Query {
    pub status: QueryStatus,
    pub count: i32,
    pub detail: String,
}

const EXPLAIN_QUERY_FAILED: &str = "The list of orphan packages comes from the local pacman \
database. pacman, or the library that reads the database, reported an error, so the check cannot \
say whether orphans exist. The detail line shows the reason; a damaged or locked database under \
/var/lib/pacman is a common cause.";
const EXPLAIN_QUERY_TIMEOUT: &str = "The orphan check reads the local pacman database, but the \
query did not answer in time. A package manager \
that is stuck, a database on a slow or unresponsive disk, or another package operation holding \
the system can all cause this.";

pub fn emit(results: &mut Vec<CheckResult>, q: &Query) {
    if q.status == QueryStatus::TimedOut {
        results.push(CheckResult::problem(
            "orphan-packages",
            GROUP,
            CheckStatus::Warn,
            format!(
                "Could not query orphan packages: pacman did not respond within {}s",
                DEFAULT_TIMEOUT.as_secs()
            ),
            "",
            EXPLAIN_QUERY_TIMEOUT,
        ));
        return;
    }
    if q.status == QueryStatus::Unprotected {
        results.push(CheckResult::problem(
            "orphan-packages",
            GROUP,
            CheckStatus::Warn,
            "Could not query orphan packages: read-only sandbox unavailable",
            "",
            "Orphan checks need Bubblewrap and Linux namespace support to protect the package database. \
The query did not start without that protection.",
        ));
        return;
    }
    if q.status == QueryStatus::Failed {
        results.push(CheckResult::problem(
            "orphan-packages",
            GROUP,
            CheckStatus::Warn,
            "Could not query orphan packages",
            q.detail.clone(),
            EXPLAIN_QUERY_FAILED,
        ));
        return;
    }
    if q.status == QueryStatus::Unavailable {
        results.push(CheckResult::new(
            "orphan-packages",
            GROUP,
            CheckStatus::Skip,
            "pacman not available",
            "",
        ));
        return;
    }
    if q.count <= 0 {
        results.push(CheckResult::new(
            "orphan-packages",
            GROUP,
            CheckStatus::Ok,
            "No orphan packages",
            "",
        ));
        return;
    }
    let plural = if q.count == 1 { "" } else { "s" };
    results.push(CheckResult::problem(
        "orphan-packages",
        GROUP,
        CheckStatus::Warn,
        format!("{} orphan package{plural} detected", q.count),
        q.detail.clone(),
        "These packages were installed as dependencies and no installed package needs them \
anymore. Review the list before removing any: some may be tools you use directly.",
    ));
}

/// Turn a `pacman -Qdtq` result into a Query. pacman exits 0 and lists the
/// orphans, or exits 1 silently when there are none. Any other outcome (a
/// non-zero exit with an error on stderr, another exit code, or no exit code)
/// is a failure, not "no orphans"; a timeout is its own status.
fn classify(exit: Exit, stdout: &str, stderr: &str) -> Query {
    if exit == Exit::TimedOut {
        return Query {
            status: QueryStatus::TimedOut,
            count: 0,
            detail: String::new(),
        };
    }
    if let Some(reason) = exit.incomplete_output() {
        return issue(QueryStatus::Failed, reason);
    }
    let clean_none = exit == Exit::Code(1) && stdout.trim().is_empty() && stderr.trim().is_empty();
    if exit != Exit::Code(0) && !clean_none {
        // Prefer pacman's "error: ..." line over any preceding warnings.
        let mut lines = stderr.lines().map(str::trim).filter(|l| !l.is_empty());
        let reason = lines
            .clone()
            .find(|l| l.starts_with("error:"))
            .or_else(|| lines.next())
            .map(str::to_string)
            .unwrap_or_else(|| match exit {
                Exit::Code(c) => format!("pacman -Qdtq exited with status {c}"),
                _ => "pacman -Qdtq was terminated".to_string(),
            });
        return Query {
            status: QueryStatus::Failed,
            count: 0,
            detail: reason,
        };
    }
    let mut detail = Detail::new(DETAIL_CAP);
    let mut n = 0;
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        n += 1;
        detail.append(line);
    }
    Query {
        status: QueryStatus::Ok,
        count: n,
        detail: detail.into_string(),
    }
}

const SANDBOX: &str = "/usr/bin/bwrap";
const WORKER: &str = "--internal-orphan-query";
const PACMAN_READY: &str = "osdoctor: querying packages\n";
#[cfg(feature = "libalpm")]
const NATIVE_READY: &str = "osdoctor: native package result\n";

fn issue(status: QueryStatus, detail: &str) -> Query {
    Query {
        status,
        count: 0,
        detail: detail.to_owned(),
    }
}

/// The private runner is reachable only from the binary, not the public CLI parser.
/// Its mount check also prevents invoking it directly on a writable system.
#[doc(hidden)]
pub fn orphan_query_worker(args: &[std::ffi::OsString]) -> Option<i32> {
    if args.len() != 1 || args[0] != WORKER {
        return None;
    }
    if !protected_view() || !only_standard_descriptors_inherited() {
        return Some(1);
    }
    #[cfg(feature = "libalpm")]
    {
        let result = super::packages_alpm::query();
        if result.status == QueryStatus::Ok {
            crate::output::write_stderr(NATIVE_READY);
            let output = format!("{}\n{}", result.count, result.detail);
            return Some(i32::from(crate::output::write_stdout(&output).is_err()));
        }
    }
    crate::output::write_stderr(PACMAN_READY);
    let error = Command::new("pacman").arg("-Qdtq").exec();
    crate::output::write_stderr(&format!("Could not start pacman: {error}\n"));
    Some(1)
}

fn protected_view() -> bool {
    let mut fs = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: this is a C string and statfs initializes fs on success.
    if unsafe { libc::statfs(c"/proc/self/mountinfo".as_ptr(), fs.as_mut_ptr()) } != 0 {
        return false;
    }
    // SAFETY: the successful statfs call initialized the structure.
    if unsafe { fs.assume_init() }.f_type != libc::PROC_SUPER_MAGIC {
        return false;
    }
    crate::util::fs::read_file("/proc/self/mountinfo", 1024 * 1024)
        .as_deref()
        .is_some_and(|mounts| no_writable_mounts(mounts, access_denied))
}

/// Whether the kernel denies this process the way to `path`. Any other answer,
/// a missing path included, does not count: nothing is known then.
fn access_denied(path: &str) -> bool {
    let Ok(path) = std::ffi::CString::new(path) else {
        return false;
    };
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: path is a C string and stat is only written to; it is never read.
    let result = unsafe {
        libc::fstatat(
            libc::AT_FDCWD,
            path.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW | libc::AT_NO_AUTOMOUNT,
        )
    };
    result != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EACCES)
}

fn only_standard_descriptors_inherited() -> bool {
    let Ok(mut entries) = std::fs::read_dir("/proc/self/fd") else {
        return false;
    };
    entries.all(|entry| {
        let Ok(entry) = entry else { return false };
        let Ok(fd) = entry.file_name().to_string_lossy().parse::<libc::c_int>() else {
            return false;
        };
        if fd <= 2 {
            return true;
        }
        // SAFETY: F_GETFD only inspects the open descriptor, including the procfs directory.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        flags >= 0 && flags & libc::FD_CLOEXEC != 0
    })
}

/// Whether every mount in `mountinfo` is read-only or out of reach, and `/` is
/// among the read-only ones. Bubblewrap cannot remount what the user cannot
/// reach, such as a container's root under /var/lib/docker, and leaves it
/// writable. `denied` tells whether this process, which holds no capabilities,
/// is refused the way to a path; it can then not write there either.
fn no_writable_mounts(mountinfo: &str, denied: impl Fn(&str) -> bool) -> bool {
    let mut root = false;
    for line in mountinfo.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(mountpoint) = fields.nth(4) else {
            return false;
        };
        let Some(flags) = fields.next() else {
            return false;
        };
        if flags.split(',').any(|flag| flag == "ro") {
            root |= mountpoint == "/";
        } else if !denied(&unescape_mountpoint(mountpoint)) {
            return false;
        }
    }
    root
}

/// The path in a mountinfo field, where the kernel writes blanks, newlines and
/// backslashes as octal escapes.
fn unescape_mountpoint(field: &str) -> String {
    // The backslash comes last, so it cannot start another escape.
    field
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn classify_worker(c: Captured) -> Query {
    if c.exit == Exit::TimedOut || c.exit.incomplete_output().is_some() {
        return classify(c.exit, &c.stdout, &c.stderr);
    }
    #[cfg(feature = "libalpm")]
    if c.exit == Exit::Code(0) && c.stderr == NATIVE_READY {
        if let Some((count, detail)) = c.stdout.split_once('\n') {
            if let Ok(count) = count.parse::<i32>() {
                return Query {
                    status: QueryStatus::Ok,
                    count,
                    detail: detail.to_owned(),
                };
            }
        }
        return issue(
            QueryStatus::Failed,
            "Could not read the native package result",
        );
    }
    if let Some(stderr) = c.stderr.strip_prefix(PACMAN_READY) {
        return classify(c.exit, &c.stdout, stderr);
    }
    issue(QueryStatus::Unprotected, "")
}

fn query_orphans() -> Query {
    if !cfg!(feature = "libalpm") && !is_executable_in_path("pacman") {
        return issue(QueryStatus::Unavailable, "");
    }
    let Ok(exe) = std::env::current_exe() else {
        return issue(QueryStatus::Unprotected, "");
    };
    // Recursive read-only bind mounts cover both the standard DB location and
    // any location pacman chooses from its own configuration.
    let mut command = Command::new(SANDBOX);
    command
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--die-with-parent",
            "--cap-drop",
            "ALL",
            "--ro-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            "--remount-ro",
            "/proc",
            "--",
        ])
        .arg(exe)
        .arg(WORKER);
    // SAFETY: the pre-exec hook makes one raw syscall and returns its errno.
    // CLOEXEC preserves Command's setup/error descriptors until exec, but
    // Bubblewrap cannot inherit a handle into the original writable mount.
    unsafe {
        command.pre_exec(|| {
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) == 0
            {
                Ok(())
            } else {
                Err(std::io::Error::last_os_error())
            }
        });
    }
    classify_worker(capture(&mut command, DEFAULT_TIMEOUT))
}

pub fn run(results: &mut Vec<CheckResult>, cfg: &Config) {
    if cfg.enabled("pacman-lock") {
        check_lock(results);
    }
    if cfg.enabled("pacman-log") {
        check_log(results);
    }
    if cfg.enabled("orphan-packages") {
        emit(results, &query_orphans());
    }
    if cfg.enabled("pacnew-files") {
        check_pacnew(results);
    }
    if cfg.enabled("last-system-upgrade") {
        check_last_upgrade(results, &cfg.thresholds);
    }
}

fn check_lock(results: &mut Vec<CheckResult>) {
    if !is_executable_in_path("pacman") {
        results.push(pacman_missing("pacman-lock"));
        return;
    }
    results.push(match file_exists("/var/lib/pacman/db.lck") {
        Ok(locked) => lock_result(locked),
        Err(_) => super::unanswered_result("pacman-lock", GROUP, "pacman lock"),
    });
}

/// The row of a pacman check on a host without pacman: the check does not
/// apply there, so it is neither OK nor a problem.
fn pacman_missing(id: &'static str) -> CheckResult {
    CheckResult::new(id, GROUP, CheckStatus::Skip, "pacman not available", "")
}

/// The pacman-lock row for whether /var/lib/pacman/db.lck exists.
fn lock_result(locked: bool) -> CheckResult {
    if locked {
        CheckResult::problem(
            "pacman-lock",
            GROUP,
            CheckStatus::Fail,
            "pacman database is locked (db.lck present)",
            "",
            "A package manager is running right now, or pacman crashed or was interrupted and \
left its lock file /var/lib/pacman/db.lck behind. If no pacman, yay or other package manager \
is running, the lock is stale and can be removed as root. Never remove it while one is running.",
        )
    } else {
        CheckResult::new(
            "pacman-lock",
            GROUP,
            CheckStatus::Ok,
            "pacman database is unlocked",
            "",
        )
    }
}

fn check_log(results: &mut Vec<CheckResult>) {
    if !is_executable_in_path("pacman") {
        results.push(pacman_missing("pacman-log"));
        return;
    }
    results.push(match file_readable(PACMAN_LOG) {
        Ok(readable) => log_result(readable),
        Err(_) => super::unanswered_result("pacman-log", GROUP, "pacman log"),
    });
}

/// The pacman-log row for whether /var/log/pacman.log is readable.
fn log_result(readable: bool) -> CheckResult {
    if readable {
        CheckResult::new(
            "pacman-log",
            GROUP,
            CheckStatus::Ok,
            "pacman log exists",
            "",
        )
    } else {
        CheckResult::problem(
            "pacman-log",
            GROUP,
            CheckStatus::Warn,
            "pacman log missing or unreadable",
            "",
            "pacman records every install, upgrade and removal in /var/log/pacman.log, which \
is useful when tracking down what changed. Check whether the file was deleted, lost its read \
permission, or whether LogFile in /etc/pacman.conf points somewhere else.",
        )
    }
}

fn check_pacnew(results: &mut Vec<CheckResult>) {
    let pacman = is_executable_in_path("pacman");
    let walk = probe(PACNEW_ROOT, move || {
        Ok(pacnew_result(pacman, Path::new(PACNEW_ROOT)))
    });
    results.push(walk.unwrap_or_else(|_| {
        super::unanswered_result("pacnew-files", GROUP, "for .pacnew/.pacsave files")
    }));
}

/// Every `*.pacnew` / `*.pacsave` file under `root`, sorted, or None when
/// `root` itself cannot be read.
///
/// Symlinks are never followed (a link named `*.pacnew` is still reported, a
/// linked directory is not entered), at most `PACNEW_MAX_DEPTH` levels are
/// searched, and subdirectories that cannot be read are skipped silently:
/// many directories under /etc are readable by root only.
fn find_pacnew(root: &Path) -> Option<Vec<std::path::PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), std::fs::read_dir(root).ok()?, 0)];
    while let Some((dir, entries, depth)) = pending.pop() {
        for entry in entries.filter_map(Result::ok) {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            if kind.is_dir() {
                if depth + 1 < PACNEW_MAX_DEPTH {
                    let sub = dir.join(&name);
                    if let Ok(sub_entries) = std::fs::read_dir(&sub) {
                        pending.push((sub, sub_entries, depth + 1));
                    }
                }
            } else if name.as_encoded_bytes().ends_with(b".pacnew")
                || name.as_encoded_bytes().ends_with(b".pacsave")
            {
                found.push(dir.join(&name));
            }
        }
    }
    found.sort();
    Some(found)
}

/// The pacnew-files row, given whether pacman is installed and the directory
/// to search (/etc outside tests).
fn pacnew_result(pacman: bool, root: &Path) -> CheckResult {
    const ID: &str = "pacnew-files";
    let skip = |message: String| CheckResult::new(ID, GROUP, CheckStatus::Skip, message, "");
    if !pacman {
        return skip("Skipped .pacnew/.pacsave scan: pacman not available".to_string());
    }
    let Some(found) = find_pacnew(root) else {
        return skip(format!(
            "Skipped .pacnew/.pacsave scan: {} not readable",
            root.display()
        ));
    };
    if found.is_empty() {
        return CheckResult::new(
            ID,
            GROUP,
            CheckStatus::Ok,
            "No pending .pacnew/.pacsave files",
            "",
        );
    }
    let mut detail: Vec<String> = found
        .iter()
        .take(PACNEW_DETAIL_PATHS)
        .map(|p| printable(&p.to_string_lossy()))
        .collect();
    if found.len() > PACNEW_DETAIL_PATHS {
        detail.push(format!("and {} more", found.len() - PACNEW_DETAIL_PATHS));
    }
    let plural = if found.len() == 1 { "" } else { "s" };
    CheckResult::problem(
        ID,
        GROUP,
        CheckStatus::Warn,
        format!("{} pending .pacnew/.pacsave file{plural}", found.len()),
        detail.join(", "),
        EXPLAIN_PACNEW,
    )
}

const EXPLAIN_PACNEW: &str = "When an upgrade ships a new version of a config file you have \
modified, pacman keeps your file and writes the packaged one next to it as .pacnew. When a \
package with a modified config file is removed or replaced, your file is kept as .pacsave. \
Until they are reviewed, the active config may be missing new options or defaults that the \
updated package expects, or changes you made may no longer be in effect. Compare each file \
with the one it belongs to and merge the differences; pacdiff from pacman-contrib walks \
through them one by one.";

const EXPLAIN_UPGRADE_OLD: &str = "The last full system upgrade recorded in \
/var/log/pacman.log is older than the configured threshold. Arch is a rolling release that only \
supports fully upgraded systems: the longer a full upgrade waits, the more security fixes are \
missing and the larger and riskier the next upgrade becomes. Read the Arch Linux news before a \
large upgrade.";

const EXPLAIN_NO_UPGRADE: &str = "pacman records the start of every full system upgrade in \
/var/log/pacman.log, but its last 4 MiB hold none. This is expected on a freshly installed \
system until its first full upgrade; otherwise the log may have been cleared or rotated, or \
LogFile in /etc/pacman.conf points to another file.";

/// Days from 1970-01-01 to the proleptic Gregorian date `y`-`m`-`d`
/// (Howard Hinnant's days_from_civil).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Seconds since the epoch of the `[YYYY-MM-DDTHH:MM:SS+HHMM]` timestamp
/// that starts a pacman.log line, or None when the line does not start
/// with one (the pre-2018 `[YYYY-MM-DD HH:MM]` format included).
fn log_time(line: &str) -> Option<i64> {
    let b = line.as_bytes();
    if b.len() < 26 || b[0] != b'[' || b[25] != b']' {
        return None;
    }
    let seps = [(5, b'-'), (8, b'-'), (11, b'T'), (14, b':'), (17, b':')];
    if seps.iter().any(|&(i, c)| b[i] != c) {
        return None;
    }
    let num = |from: usize, to: usize| {
        b[from..to].iter().try_fold(0i64, |n, &c| {
            c.is_ascii_digit().then(|| n * 10 + i64::from(c - b'0'))
        })
    };
    let sign = match b[20] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (y, mo, d) = (num(1, 5)?, num(6, 8)?, num(9, 11)?);
    let (h, mi, s) = (num(12, 14)?, num(15, 17)?, num(18, 20)?);
    let (oh, om) = (num(21, 23)?, num(23, 25)?);
    if !(1..=12).contains(&mo)
        || !(1..=31).contains(&d)
        || h > 23
        || mi > 59
        || s > 60
        || oh > 23
        || om > 59
    {
        return None;
    }
    let local = days_from_civil(y, mo, d) * DAY + h * 3600 + mi * 60 + s;
    Some(local - sign * (oh * 3600 + om * 60))
}

/// When the last full system upgrade in `log` started, in seconds since the
/// epoch.
fn last_upgrade(log: &str) -> Option<i64> {
    log.lines()
        .rev()
        .filter(|l| l.trim_end().ends_with(UPGRADE_MARKER))
        .find_map(log_time)
}

/// The last-system-upgrade row, given whether pacman is installed, the end
/// of pacman.log (None = unreadable), the time now in seconds since the
/// epoch, and the thresholds.
fn last_upgrade_result(pacman: bool, log: Option<&str>, now: i64, t: &Thresholds) -> CheckResult {
    const ID: &str = "last-system-upgrade";
    let skip = |message: &str| CheckResult::new(ID, GROUP, CheckStatus::Skip, message, "");
    if !pacman {
        return skip("pacman not available");
    }
    // pacman-log already warns about a missing or unreadable log.
    let Some(log) = log else {
        return skip("pacman log not readable");
    };
    let Some(at) = last_upgrade(log) else {
        return CheckResult::problem(
            ID,
            GROUP,
            CheckStatus::Warn,
            "No full system upgrade found in pacman log",
            "",
            EXPLAIN_NO_UPGRADE,
        );
    };
    // A clock set back after the upgrade counts as "less than a day".
    let days = ((now - at) / DAY).max(0).unsigned_abs();
    let message = match days {
        0 => "Last full system upgrade less than a day ago".to_string(),
        1 => "Last full system upgrade 1 day ago".to_string(),
        n => format!("Last full system upgrade {n} days ago"),
    };
    if t.upgrade_warn_days > 0 && days > t.upgrade_warn_days {
        CheckResult::problem(
            ID,
            GROUP,
            CheckStatus::Warn,
            message,
            "",
            EXPLAIN_UPGRADE_OLD,
        )
    } else {
        CheckResult::new(ID, GROUP, CheckStatus::Ok, message, "")
    }
}

fn check_last_upgrade(results: &mut Vec<CheckResult>, t: &Thresholds) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let log = read_tail(PACMAN_LOG, UPGRADE_LOG_TAIL);
    // A read that timed out leaves the path remembered, so this asks nothing.
    if log.is_none() && file_readable(PACMAN_LOG).is_err() {
        results.push(super::unanswered_result(
            "last-system-upgrade",
            GROUP,
            "the last system upgrade",
        ));
        return;
    }
    results.push(last_upgrade_result(
        is_executable_in_path("pacman"),
        log.as_deref(),
        now,
        t,
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp tree holding an empty file at each relative path in `files`.
    fn etc_tree(files: &[&str]) -> std::path::PathBuf {
        let root = crate::unique_dir("pacnew");
        for f in files {
            let path = root.join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        root
    }

    #[test]
    fn package_worker_requires_a_read_only_root_and_database_view() {
        // These are Linux mountinfo records from a disposable package-query namespace.
        let protected = "188 177 0:44 / / ro,nosuid,nodev - tmpfs tmpfs rw\n\
                         190 188 0:36 /db /var/lib/pacman ro,nosuid,nodev - btrfs /dev/root rw\n";
        assert!(no_writable_mounts(protected, |_| false));
        let writable_database = protected.replace("/var/lib/pacman ro,", "/var/lib/pacman rw,");
        assert!(!no_writable_mounts(&writable_database, |_| false));
        assert!(!no_writable_mounts(
            protected.lines().nth(1).unwrap(),
            |_| false
        ));
    }

    #[test]
    fn a_writable_mount_counts_only_when_it_can_be_reached() {
        // The bug: a running container left a writable mount in a root-only
        // directory, and the query was refused.
        let mounts = "188 177 0:44 / / ro,nosuid - ext4 /dev/root rw\n\
                      190 188 0:36 / /var/lib/docker/my\\040fs/merged rw - overlay overlay rw\n";
        let docker = |path: &str| path == "/var/lib/docker/my fs/merged";
        assert!(no_writable_mounts(mounts, docker));
        assert!(!no_writable_mounts(mounts, |_| false));
        // A second writable mount that can be reached still refuses the query.
        let database = "191 188 0:37 / /var/lib/pacman rw - btrfs /dev/root rw\n";
        assert!(!no_writable_mounts(&format!("{mounts}{database}"), docker));
        // `/` itself must be read-only.
        assert!(!no_writable_mounts(
            &mounts.replace("/ / ro,", "/ / rw,"),
            |_| true
        ));
    }

    #[test]
    fn only_a_denied_path_is_out_of_reach() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::unique_dir("denied");
        let closed = dir.join("closed");
        std::fs::create_dir_all(closed.join("mount")).unwrap();
        let inside = closed.join("mount");
        let inside = inside.to_str().unwrap();
        assert!(!access_denied(inside));
        assert!(!access_denied(dir.join("missing").to_str().unwrap()));
        let mode = |bits| std::fs::Permissions::from_mode(bits);
        std::fs::set_permissions(&closed, mode(0o000)).unwrap();
        let denied = access_denied(inside);
        std::fs::set_permissions(&closed, mode(0o700)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        // SAFETY: geteuid has no preconditions. Root is not refused anything.
        assert_eq!(denied, unsafe { libc::geteuid() } != 0);
    }

    #[test]
    fn pacnew_ok_when_none_found() {
        let root = etc_tree(&["pacman.conf", "a/b/c.conf", "x.pacnew.bak", "pacnew"]);
        let r = pacnew_result(true, &root);
        assert_eq!(r.id, "pacnew-files");
        assert_eq!(r.group, "Packages");
        assert_eq!((r.status, r.explain), (CheckStatus::Ok, ""));
        assert_eq!(r.message, "No pending .pacnew/.pacsave files");
        assert_eq!(r.detail, "");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_warn_lists_sorted_paths() {
        let root = etc_tree(&[
            "pacman.conf.pacnew",
            "ssh/sshd_config.pacsave",
            "a/deep/er/x.conf.pacnew",
            "ssh/sshd_config",
        ]);
        // A directory with a matching name is not a pending file.
        std::fs::create_dir(root.join("dir.pacnew")).unwrap();
        let r = pacnew_result(true, &root);
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "3 pending .pacnew/.pacsave files");
        let d = root.display();
        assert_eq!(
            r.detail,
            format!(
                "{d}/a/deep/er/x.conf.pacnew, {d}/pacman.conf.pacnew, {d}/ssh/sshd_config.pacsave"
            )
        );
        assert!(r.explain.contains("pacdiff"), "{}", r.explain);

        let one = etc_tree(&["only.pacsave"]);
        let r = pacnew_result(true, &one);
        assert_eq!(r.message, "1 pending .pacnew/.pacsave file");
        assert_eq!(r.detail, format!("{}/only.pacsave", one.display()));
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(one).unwrap();
    }

    #[test]
    fn pacnew_detail_is_capped() {
        let names: Vec<String> = (0..13).map(|i| format!("f{i:02}.pacnew")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let root = etc_tree(&refs);
        let r = pacnew_result(true, &root);
        assert_eq!(r.message, "13 pending .pacnew/.pacsave files");
        let d = root.display();
        let shown: Vec<String> = (0..10).map(|i| format!("{d}/f{i:02}.pacnew")).collect();
        assert_eq!(r.detail, format!("{}, and 3 more", shown.join(", ")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_does_not_follow_symlinks() {
        let outside = etc_tree(&["leak.conf.pacnew"]);
        let root = etc_tree(&[]);
        std::os::unix::fs::symlink(&outside, root.join("linked-dir")).unwrap();
        // A loop must not hang or recurse.
        std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();
        let r = pacnew_result(true, &root);
        assert_eq!(r.status, CheckStatus::Ok, "{}", r.detail);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn pacnew_depth_is_bounded() {
        let deep = format!("{}x.pacnew", "d/".repeat(PACNEW_MAX_DEPTH + 1));
        let shallow = format!("{}y.pacnew", "d/".repeat(PACNEW_MAX_DEPTH - 1));
        let root = etc_tree(&[&deep, &shallow]);
        let r = pacnew_result(true, &root);
        assert_eq!(r.message, "1 pending .pacnew/.pacsave file");
        assert!(r.detail.ends_with("/y.pacnew"), "{}", r.detail);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_skips_unreadable_subdirs() {
        use std::os::unix::fs::PermissionsExt;
        let root = etc_tree(&["ok.pacnew", "secret/hidden.pacnew"]);
        let secret = root.join("secret");
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = pacnew_result(true, &root);
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(r.status, CheckStatus::Warn);
        // root can read anything, so only assert the skip as a normal user.
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(r.message, "1 pending .pacnew/.pacsave file");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_skip_without_pacman_or_root() {
        let root = etc_tree(&["a.pacnew"]);
        let r = pacnew_result(false, &root);
        assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
        assert_eq!(
            r.message,
            "Skipped .pacnew/.pacsave scan: pacman not available"
        );

        let missing = root.join("nope");
        let r = pacnew_result(true, &missing);
        assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
        assert_eq!(
            r.message,
            format!(
                "Skipped .pacnew/.pacsave scan: {} not readable",
                missing.display()
            )
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_paths_are_printable() {
        let root = etc_tree(&["bad\x1b[31m\nname.pacnew"]);
        let r = pacnew_result(true, &root);
        assert_eq!(r.status, CheckStatus::Warn);
        assert!(!r.detail.chars().any(char::is_control), "{:?}", r.detail);
        assert!(r.detail.ends_with("/bad?[31m?name.pacnew"), "{}", r.detail);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn last(r: &[CheckResult]) -> &CheckResult {
        r.last().unwrap()
    }

    #[test]
    fn emit_ok_zero() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Ok,
                count: 0,
                detail: String::new(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Ok);
        assert_eq!(last(&r).id, "orphan-packages");
        assert_eq!(last(&r).group, "Packages");
        assert_eq!(last(&r).message, "No orphan packages");
    }

    #[test]
    fn emit_counts_and_plural() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Ok,
                count: 3,
                detail: "a, b, c".into(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Warn);
        assert_eq!(last(&r).message, "3 orphan packages detected");
        assert_eq!(last(&r).detail, "a, b, c");

        emit(
            &mut r,
            &Query {
                status: QueryStatus::Ok,
                count: 1,
                detail: "only".into(),
            },
        );
        assert_eq!(last(&r).message, "1 orphan package detected");
    }

    #[test]
    fn emit_unavailable() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Unavailable,
                count: 0,
                detail: String::new(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Skip);
        assert_eq!(last(&r).message, "pacman not available");
    }

    #[test]
    fn emit_failed_is_warn_with_reason_and_explanation() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Failed,
                count: 0,
                detail: "error: database broken".into(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Warn);
        assert_eq!(last(&r).message, "Could not query orphan packages");
        assert_eq!(last(&r).detail, "error: database broken");
        assert_eq!(last(&r).explain, EXPLAIN_QUERY_FAILED);
    }

    #[test]
    fn emit_timed_out_is_warn_with_its_own_explanation() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::TimedOut,
                count: 0,
                detail: String::new(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Warn);
        assert_eq!(
            last(&r).message,
            "Could not query orphan packages: pacman did not respond within 5s"
        );
        assert_eq!(last(&r).explain, EXPLAIN_QUERY_TIMEOUT);
        assert_ne!(EXPLAIN_QUERY_TIMEOUT, EXPLAIN_QUERY_FAILED);
    }

    #[test]
    fn lock_and_log_skip_without_pacman() {
        for (id, r) in [
            ("pacman-lock", pacman_missing("pacman-lock")),
            ("pacman-log", pacman_missing("pacman-log")),
        ] {
            assert_eq!(r.id, id);
            assert_eq!(r.status, CheckStatus::Skip);
            assert_eq!(r.message, "pacman not available");
        }
    }

    #[test]
    fn pacman_lock_advice_is_an_explanation() {
        let r = lock_result(true);
        assert_eq!(r.status, CheckStatus::Fail);
        assert_eq!(r.detail, "");
        assert!(r.explain.contains("Never remove it while"), "{}", r.explain);
        assert_eq!(lock_result(false).status, CheckStatus::Ok);
    }

    #[test]
    fn warnings_carry_explanations() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Ok,
                count: 2,
                detail: "a, b".into(),
            },
        );
        assert!(last(&r).explain.contains("Review the list"));
        let r = log_result(false);
        assert_eq!(r.status, CheckStatus::Warn);
        assert!(r.explain.contains("/var/log/pacman.log"), "{}", r.explain);
    }

    #[test]
    fn classify_pacman_outcomes() {
        // Orphans listed (exit 0).
        let q = classify(Exit::Code(0), "a\n\nb\n", "");
        assert_eq!(
            (q.status, q.count, q.detail.as_str()),
            (QueryStatus::Ok, 2, "a, b")
        );

        // No orphans: pacman exits 1 without output.
        let q = classify(Exit::Code(1), "", "");
        assert_eq!((q.status, q.count), (QueryStatus::Ok, 0));

        // Failures are not "no orphans".
        let q = classify(Exit::Code(1), "", "warning: x\nerror: database broken\n");
        assert_eq!(q.status, QueryStatus::Failed);
        assert_eq!(q.detail, "error: database broken");
        let q = classify(Exit::Code(2), "", "");
        assert_eq!(q.status, QueryStatus::Failed);
        assert_eq!(q.detail, "pacman -Qdtq exited with status 2");
        let q = classify(Exit::Signaled, "", "");
        assert_eq!(q.status, QueryStatus::Failed);
        assert_eq!(q.detail, "pacman -Qdtq was terminated");

        // A hung pacman is reported, not mistaken for "no orphans".
        let q = classify(Exit::TimedOut, "", "");
        assert_eq!(q.status, QueryStatus::TimedOut);
    }

    /// Lines of a real /var/log/pacman.log: two full upgrades, then a later
    /// install that is not one.
    const PACMAN_LOG_TAIL: &str = "\
[2026-12-08T13:57:56+0100] [PACMAN] starting full system upgrade
[2026-12-08T14:12:33+0100] [ALPM] running '00-omarchy-update-guard.hook'...
[2026-12-10T11:05:19+0100] [PACMAN] Running '/usr/bin/pacman -Syu --noconfirm --overwrite /usr/share/omarchy/*'
[2026-12-10T11:05:19+0100] [PACMAN] synchronizing package lists
[2026-12-10T11:05:19+0100] [PACMAN] starting full system upgrade
[2026-12-10T11:07:32+0100] [ALPM] running '10-linux-modules-pre.hook'...
[2026-12-13T21:19:16+0100] [ALPM] transaction completed
";
    /// `date -d 2026-12-10T11:05:19+0100 +%s`: when the last upgrade above started.
    const LAST_UPGRADE: i64 = 1_796_897_119;

    fn upgrade(log: &str, now: i64) -> CheckResult {
        last_upgrade_result(true, Some(log), now, &Thresholds::default())
    }

    #[test]
    fn log_time_reads_pacman_timestamps() {
        assert_eq!(
            log_time("[2026-12-10T11:05:19+0100] [PACMAN] starting full system upgrade"),
            Some(LAST_UPGRADE)
        );
        // `date -d 2024-02-29T23:59:59-0500 +%s`
        assert_eq!(
            log_time("[2024-02-29T23:59:59-0500] x"),
            Some(1_709_269_199)
        );
        assert_eq!(log_time("[1970-01-01T00:00:00+0000] x"), Some(0));
        for line in [
            "[2018-01-01 10:22] [PACMAN] starting full system upgrade",
            "[2026-13-10T11:05:19+0100] month 13",
            "[2026-12-10T11:05:19Z0100] no offset sign",
            "[2026-12-10T11:05:1\u{e9}+0100] not a digit",
            "full system upgrade",
            "",
        ] {
            assert_eq!(log_time(line), None, "{line}");
        }
    }

    #[test]
    fn upgrade_reports_days_since_the_last_full_upgrade() {
        // `date -d 2026-12-15T11:05:19+0100 +%s`: five days later.
        let r = upgrade(PACMAN_LOG_TAIL, 1_797_329_119);
        assert_eq!(r.id, "last-system-upgrade");
        assert_eq!(r.group, "Packages");
        assert_eq!((r.status, r.explain), (CheckStatus::Ok, ""));
        assert_eq!(r.message, "Last full system upgrade 5 days ago");
        assert_eq!(r.detail, "");

        let soon = upgrade(PACMAN_LOG_TAIL, LAST_UPGRADE + 3600);
        assert_eq!(soon.message, "Last full system upgrade less than a day ago");
        let one = upgrade(PACMAN_LOG_TAIL, LAST_UPGRADE + DAY);
        assert_eq!(one.message, "Last full system upgrade 1 day ago");
        let clock_set_back = upgrade(PACMAN_LOG_TAIL, LAST_UPGRADE - 5 * DAY);
        assert_eq!(
            clock_set_back.message,
            "Last full system upgrade less than a day ago"
        );
    }

    /// A 30-day upgrade limit, so the boundary does not depend on the default.
    fn thirty_days() -> Thresholds {
        Thresholds {
            upgrade_warn_days: 30,
            ..Thresholds::default()
        }
    }

    #[test]
    fn upgrade_warns_past_the_threshold() {
        // `date -d 2027-01-10T11:05:19+0100 +%s`: 31 days after the upgrade.
        let late = last_upgrade_result(true, Some(PACMAN_LOG_TAIL), 1_799_575_519, &thirty_days());
        assert_eq!(late.status, CheckStatus::Warn);
        assert_eq!(late.message, "Last full system upgrade 31 days ago");
        assert!(late.explain.contains("rolling release"), "{}", late.explain);
        // One second earlier it is 30 full days: not past a 30-day limit.
        let edge = last_upgrade_result(true, Some(PACMAN_LOG_TAIL), 1_799_575_518, &thirty_days());
        assert_eq!(edge.status, CheckStatus::Ok);
        assert_eq!(edge.message, "Last full system upgrade 30 days ago");
        // 0 disables the warning.
        let off = Thresholds {
            upgrade_warn_days: 0,
            ..Thresholds::default()
        };
        let r = last_upgrade_result(true, Some(PACMAN_LOG_TAIL), 1_799_575_519, &off);
        assert_eq!(r.status, CheckStatus::Ok);
    }

    #[test]
    fn upgrade_not_found_is_an_explained_warning() {
        // A log whose tail starts mid-line and holds only installs, and one
        // with an upgrade in the old timestamp format, which is not read.
        for log in [
            "full system upgrade\n[2026-12-13T21:19:16+0100] [ALPM] transaction completed\n",
            "[2018-01-01 10:22] [PACMAN] starting full system upgrade\n",
            "",
        ] {
            let r = upgrade(log, LAST_UPGRADE);
            assert_eq!(r.status, CheckStatus::Warn, "{log}");
            assert_eq!(r.message, "No full system upgrade found in pacman log");
            assert!(r.explain.contains("freshly installed"), "{}", r.explain);
        }
        let late = last_upgrade_result(true, Some(PACMAN_LOG_TAIL), 1_799_575_519, &thirty_days());
        assert_ne!(upgrade("", 0).explain, late.explain);
    }

    #[test]
    fn upgrade_skips_without_pacman_or_log() {
        let t = Thresholds::default();
        let r = last_upgrade_result(false, Some(PACMAN_LOG_TAIL), LAST_UPGRADE, &t);
        assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
        assert_eq!(r.message, "pacman not available");
        let r = last_upgrade_result(true, None, LAST_UPGRADE, &t);
        assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
        assert_eq!(r.message, "pacman log not readable");
    }
}
