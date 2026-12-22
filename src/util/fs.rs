//! Filesystem helpers: existence/permission predicates, executable lookup,
//! home and XDG path handling, bounded file reads, and glob expansion.
//! `access`/`glob` go through libc, which std does not expose.
//!
//! Any call that touches a path can block forever on a filesystem that stopped
//! answering, so every one of them runs on a worker thread with a deadline.

use std::ffi::{CStr, CString};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::{mpsc, Condvar, Mutex};
use std::time::{Duration, Instant};

pub(crate) const FILE_TIMEOUT: Duration = Duration::from_secs(5);
const FILE_READERS: usize = 4;
static READERS: ReadSlots = ReadSlots::new(FILE_READERS);
// A separate pool, so reads stuck on a dead mount do not starve the probes.
static PROBES: ReadSlots = ReadSlots::new(16);
/// Limit for all the waiting of one scan: many dead paths, each within its own
/// deadline, still add up.
const SCAN_TIMEOUT: Duration = Duration::from_secs(60);
static SCAN_DEADLINE: Mutex<Option<Instant>> = Mutex::new(None);
/// Paths that did not answer. Asking again would wait the whole deadline again
/// and hold one more worker.
static UNANSWERED: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct ReadSlots {
    available: Mutex<usize>,
    ready: Condvar,
}

impl ReadSlots {
    const fn new(slots: usize) -> Self {
        Self {
            available: Mutex::new(slots),
            ready: Condvar::new(),
        }
    }

    fn take(&self, deadline: Instant) -> io::Result<ReadSlot<'_>> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (mut available, _) = self
            .ready
            .wait_timeout_while(self.available.lock().unwrap(), remaining, |n| *n == 0)
            .unwrap();
        if *available == 0 || Instant::now() >= deadline {
            return Err(read_timeout());
        }
        *available -= 1;
        Ok(ReadSlot(self))
    }
}

struct ReadSlot<'a>(&'a ReadSlots);

impl Drop for ReadSlot<'_> {
    fn drop(&mut self) {
        *self.0.available.lock().unwrap() += 1;
        self.0.ready.notify_one();
    }
}

fn read_timeout() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "file did not respond within the read deadline",
    )
}

/// Start the overall limit; without this call only the per-path limits apply.
pub(crate) fn start_scan() {
    *SCAN_DEADLINE.lock().unwrap() = Some(Instant::now() + SCAN_TIMEOUT);
}

/// `deadline`, or the end of the scan when that comes first.
pub(crate) fn within_scan(deadline: Instant) -> Instant {
    SCAN_DEADLINE
        .lock()
        .unwrap()
        .map_or(deadline, |end| end.min(deadline))
}

pub(crate) fn scan_expired() -> bool {
    let now = Instant::now();
    within_scan(now + Duration::from_secs(1)) <= now
}

/// Run `op`, which touches `path`, under the deadline. A `TimedOut` error
/// means nothing is known about `path`.
pub(crate) fn probe<T: Send + 'static>(
    path: &str,
    op: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    bounded(&PROBES, FILE_TIMEOUT, path, move |_| op())
}

fn bounded<T: Send + 'static>(
    slots: &'static ReadSlots,
    timeout: Duration,
    path: &str,
    op: impl FnOnce(Instant) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    if scan_expired() || UNANSWERED.lock().unwrap().iter().any(|p| p == path) {
        return Err(read_timeout());
    }
    let now = Instant::now();
    let timeout = within_scan(now + timeout).saturating_duration_since(now);
    let result = within_read_budget(slots, timeout, op);
    if matches!(&result, Err(e) if e.kind() == io::ErrorKind::TimedOut) {
        remember_unanswered(path);
    }
    result
}

pub(crate) fn remember_unanswered(path: &str) {
    UNANSWERED.lock().unwrap().push(path.to_string());
}

fn within_read_budget<T: Send + 'static>(
    slots: &'static ReadSlots,
    timeout: Duration,
    read: impl FnOnce(Instant) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let deadline = Instant::now() + timeout;
    let slot = slots.take(deadline)?;
    let (send, receive) = mpsc::sync_channel(1);
    // O_NONBLOCK does not bound ordinary filesystem I/O. A blocked worker
    // keeps its slot until the kernel returns, so timeouts cannot pile up workers.
    std::thread::Builder::new().spawn(move || {
        let result = read(deadline);
        drop(slot);
        let _ = send.send(result);
    })?;
    match receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(read_timeout()),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other("file reader stopped")),
    }
}

fn access(path: &str, mode: i32) -> bool {
    match CString::new(path) {
        Ok(c) => unsafe { libc::access(c.as_ptr(), mode) == 0 },
        Err(_) => false,
    }
}

fn probe_access(path: &str, mode: i32) -> io::Result<bool> {
    let owned = path.to_owned();
    probe(path, move || Ok(access(&owned, mode)))
}

pub fn file_exists(path: &str) -> io::Result<bool> {
    probe_access(path, libc::F_OK)
}

pub fn file_readable(path: &str) -> io::Result<bool> {
    probe_access(path, libc::R_OK)
}

pub fn path_writable(path: &str) -> io::Result<bool> {
    probe_access(path, libc::W_OK)
}

pub(crate) fn canonicalize(path: &str) -> io::Result<PathBuf> {
    let owned = path.to_owned();
    probe(path, move || std::fs::canonicalize(owned))
}

pub(crate) fn metadata(path: &str) -> io::Result<std::fs::Metadata> {
    let owned = path.to_owned();
    probe(path, move || std::fs::metadata(owned))
}

/// Join `a` and `b` with exactly one separator, dropping leading slashes on `b`.
pub fn join_path(a: &str, b: &str) -> String {
    let b = b.trim_start_matches('/');
    if a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// The answer of an executable lookup.
#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The path to run.
    Found(String),
    Missing,
    /// Not found, but a place it could be in did not answer in time.
    Unanswered,
}

/// Whether `path` is a regular file (following symlinks) we may execute, asked
/// under the deadline and remembered as `place`. Directories also pass
/// access(X_OK), so they are excluded explicitly.
fn probe_executable(place: &str, path: &str) -> io::Result<bool> {
    let path = path.to_owned();
    probe(place, move || {
        Ok(std::fs::metadata(&path).is_ok_and(|m| m.is_file()) && access(&path, libc::X_OK))
    })
}

/// Find `cmd` the way a shell running in `cwd` would: a name containing '/' is
/// a path (relative ones resolve against `cwd`); a bare name is searched along
/// PATH, where an empty entry also means `cwd`.
pub fn find_executable(cmd: &str, cwd: &str) -> Lookup {
    if cmd.is_empty() {
        return Lookup::Missing;
    }
    if cmd.contains('/') {
        let path = if cmd.starts_with('/') {
            cmd.to_string()
        } else {
            join_path(cwd, cmd)
        };
        return match probe_executable(&path, &path) {
            Ok(true) => Lookup::Found(path),
            Ok(false) => Lookup::Missing,
            Err(_) => Lookup::Unanswered,
        };
    }
    let path = match std::env::var("PATH") {
        Ok(p) if !p.is_empty() => p,
        _ => "/usr/local/bin:/usr/bin:/bin".to_string(),
    };
    let mut answer = Lookup::Missing;
    for dir in path.split(':') {
        let dir = if dir.is_empty() { cwd } else { dir };
        let candidate = join_path(dir, cmd);
        // The PATH entry is what gets remembered, so one dead entry costs one
        // deadline, not one for every command looked up.
        match probe_executable(dir, &candidate) {
            Ok(true) => return Lookup::Found(candidate),
            Ok(false) => {}
            Err(_) => answer = Lookup::Unanswered,
        }
    }
    answer
}

/// Whether `find_executable` finds `cmd` from `cwd`.
pub fn is_executable_from(cmd: &str, cwd: &str) -> bool {
    matches!(find_executable(cmd, cwd), Lookup::Found(_))
}

/// Whether a program we spawn ourselves (systemctl, pacman) may be installed.
/// An unanswered lookup counts: `run_capture` then reports the timeout, which
/// "not installed" would hide.
pub fn is_executable_in_path(cmd: &str) -> bool {
    find_executable(cmd, ".") != Lookup::Missing
}

/// The user's XDG config directory: `$XDG_CONFIG_HOME` when it is set to an
/// absolute path (the XDG spec ignores relative values), else `~/.config`.
/// Hyprland and Waybar both read their configs from here.
pub fn config_home() -> String {
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(dir) if dir.starts_with('/') => dir,
        _ => expand_home_path("~/.config"),
    }
}

/// `path` for display, with a leading `$HOME/` shortened to `~/`.
pub fn display_path(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let home = home.trim_end_matches('/');
    if !home.is_empty() {
        if let Some(rest) = path.strip_prefix(home) {
            if rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    path.to_string()
}

/// Expand a leading bare `~` or `~/` using `$HOME`. Other inputs (including
/// `~user`) are returned unchanged.
pub fn expand_home_path(path: &str) -> String {
    if path == "~" || path.starts_with("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        let rest = &path[1..]; // keeps the leading '/' or is empty
        format!("{home}{rest}")
    } else {
        path.to_string()
    }
}

/// Read a complete file of at most `max_bytes`. No partial content is returned.
pub fn read_file(path: &str, max_bytes: usize) -> Option<String> {
    read_file_bytes(path, max_bytes).ok().map(decode)
}

/// `read_file` that says why nothing was read.
pub(crate) fn read_text(path: &str, max_bytes: usize) -> io::Result<String> {
    read_file_bytes(path, max_bytes).map(decode)
}

pub(crate) fn read_file_bytes(path: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
    read_bounded(path, max_bytes, false)
}

/// Read the last `max_bytes` of a regular file. The first line can be partial.
pub fn read_tail(path: &str, max_bytes: u64) -> Option<String> {
    read_bounded(path, usize::try_from(max_bytes).ok()?, true)
        .ok()
        .map(decode)
}

fn decode(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn read_bounded(path: &str, limit: usize, tail: bool) -> io::Result<Vec<u8>> {
    let owned = path.to_owned();
    bounded(&READERS, FILE_TIMEOUT, path, move |deadline| {
        let path = owned;
        // O_PATH inspects the target without opening a device or waiting on a pipe.
        // Reopening through procfs reads the same inode even if the path changes.
        let entry = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(path)?;
        let meta = entry.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        let mut file = std::fs::File::open(format!("/proc/self/fd/{}", entry.as_raw_fd()))
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    io::Error::other("could not reopen the file through procfs")
                } else {
                    e
                }
            })?;
        let cap = if tail {
            file.seek(SeekFrom::Start(meta.len().saturating_sub(limit as u64)))?;
            limit
        } else {
            limit.saturating_add(1)
        };
        let mut bytes = Vec::new();
        let mut chunk = [0; 8192];
        while bytes.len() < cap {
            if Instant::now() >= deadline {
                return Err(read_timeout());
            }
            let len = (cap - bytes.len()).min(chunk.len());
            match file.read(&mut chunk[..len]) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&chunk[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        if bytes.len() > limit {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "file exceeds its byte limit",
            ));
        }
        if Instant::now() >= deadline {
            return Err(read_timeout());
        }
        Ok(bytes)
    })
}

/// Expand a POSIX glob pattern via libc::glob (the matcher Hyprland's own
/// `source =` globbing uses). Returns matched paths (empty on GLOB_NOMATCH or
/// error), or `TimedOut` when the walk did not finish in time.
pub fn glob_paths(pattern: &str) -> io::Result<Vec<String>> {
    let owned = pattern.to_owned();
    probe(pattern, move || Ok(glob_now(&owned)))
}

fn glob_now(pattern: &str) -> Vec<String> {
    let mut out = Vec::new();
    let c = match CString::new(pattern) {
        Ok(c) => c,
        Err(_) => return out,
    };
    unsafe {
        let mut g: libc::glob_t = std::mem::zeroed();
        if libc::glob(c.as_ptr(), 0, None, &mut g) == 0 {
            for i in 0..g.gl_pathc {
                let p = *g.gl_pathv.add(i);
                if !p.is_null() {
                    if let Ok(s) = CStr::from_ptr(p).to_str() {
                        out.push(s.to_string());
                    }
                }
            }
        }
        libc::globfree(&mut g);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unique_dir;
    use std::io::Write;

    #[test]
    fn join_cases() {
        assert_eq!(join_path("a", "b"), "a/b");
        assert_eq!(join_path("a/", "b"), "a/b");
        assert_eq!(join_path("/usr", "/bin"), "/usr/bin");
    }

    #[test]
    fn expand_home() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        std::env::set_var("HOME", "/home/tester");
        assert_eq!(expand_home_path("~/x"), "/home/tester/x");
        assert_eq!(expand_home_path("~"), "/home/tester");
        assert_eq!(expand_home_path("/absolute/path"), "/absolute/path");
        assert_eq!(expand_home_path("~root/x"), "~root/x"); // ~user not expanded
    }

    #[test]
    fn executable_lookup() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        assert!(is_executable_in_path("sh"));
        assert!(is_executable_in_path("/bin/sh"));
        assert!(!is_executable_in_path(
            "osdoctor_definitely_not_a_real_command_xyz"
        ));
        assert!(!is_executable_in_path("/no/such/path/binary"));
    }

    #[test]
    fn directories_are_not_executables() {
        let dir = unique_dir("exe_dir");
        std::fs::create_dir_all(dir.join("tool")).unwrap();
        let base = dir.to_str().unwrap();
        // A directory passes access(X_OK) but cannot be executed.
        assert!(!is_executable_from(&format!("{base}/tool"), "/"));
        assert!(!is_executable_from("tool/", base));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn relative_paths_resolve_against_cwd() {
        use std::os::unix::fs::PermissionsExt;
        let dir = unique_dir("exe_rel");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let script = dir.join("bin/launch.sh");
        std::fs::write(&script, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let base = dir.to_str().unwrap();
        assert!(is_executable_from("bin/launch.sh", base));
        assert!(is_executable_from("./bin/launch.sh", base));
        assert!(!is_executable_from("bin/launch.sh", "/"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn config_home_honours_absolute_xdg() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        std::env::set_var("HOME", "/home/tester");
        std::env::set_var("XDG_CONFIG_HOME", "/srv/cfg");
        assert_eq!(config_home(), "/srv/cfg");
        std::env::set_var("XDG_CONFIG_HOME", "relative/cfg"); // ignored per spec
        assert_eq!(config_home(), "/home/tester/.config");
        std::env::remove_var("XDG_CONFIG_HOME");
        assert_eq!(config_home(), "/home/tester/.config");
    }

    #[test]
    fn display_path_shortens_home() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        std::env::set_var("HOME", "/home/tester");
        assert_eq!(display_path("/home/tester/.config/x"), "~/.config/x");
        assert_eq!(display_path("/home/testerX/y"), "/home/testerX/y");
        assert_eq!(display_path("/etc/x"), "/etc/x");
    }

    #[test]
    fn file_predicates_and_read() {
        let dir = unique_dir("fs");
        let file = dir.join("data.txt");
        let fp = file.to_str().unwrap();
        assert!(!file_exists(fp).unwrap());
        let mut f = std::fs::File::create(&file).unwrap();
        f.write_all(b"hello from osdoctor\n").unwrap();
        drop(f);
        assert!(file_exists(fp).unwrap());
        assert!(file_readable(fp).unwrap());
        assert!(path_writable(dir.to_str().unwrap()).unwrap());
        let content = read_file(fp, 1024).unwrap();
        assert_eq!(content, "hello from osdoctor\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn whole_file_read_rejects_an_incomplete_record() {
        // The hardening request does not let a byte-limited prefix stand for a config.
        let dir = unique_dir("limited_config");
        let file = dir.join("config.toml");
        std::fs::write(&file, "[checks]\n").unwrap();
        let path = file.to_str().unwrap();
        assert_eq!(read_file(path, 9).as_deref(), Some("[checks]\n"));
        assert_eq!(
            read_file_bytes(path, 8).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn timed_out_read_keeps_its_slot_until_the_operation_finishes() {
        // A filesystem that has not answered must not delay the scan or multiply readers.
        static ONE_READER: ReadSlots = ReadSlots::new(1);
        let (unblock, blocked) = mpsc::channel::<()>();
        let first = within_read_budget(&ONE_READER, Duration::from_millis(100), move |_| {
            blocked.recv().unwrap();
            Ok(())
        });
        assert_eq!(first.unwrap_err().kind(), io::ErrorKind::TimedOut);
        let second = within_read_budget(&ONE_READER, Duration::from_millis(20), |_| Ok(()));
        assert_eq!(second.unwrap_err().kind(), io::ErrorKind::TimedOut);
        unblock.send(()).unwrap();
        assert!(within_read_budget(&ONE_READER, Duration::from_secs(2), |_| Ok(())).is_ok());
    }

    #[test]
    fn a_path_that_did_not_answer_is_not_asked_again() {
        // The hardening request: a dead filesystem costs one deadline, not one per question.
        static SLOTS: ReadSlots = ReadSlots::new(1);
        let dir = unique_dir("unanswered");
        let path = dir.to_str().unwrap();
        let (unblock, blocked) = mpsc::channel::<()>();
        let first: io::Result<()> = bounded(&SLOTS, Duration::from_millis(50), path, move |_| {
            blocked.recv().unwrap();
            Ok(())
        });
        assert_eq!(first.unwrap_err().kind(), io::ErrorKind::TimedOut);
        unblock.send(()).unwrap();
        // The directory itself is healthy: only the memory of the first answer
        // can make this time out.
        assert_eq!(
            file_exists(path).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_dead_path_entry_does_not_hide_the_entries_after_it() {
        // The hardening request: a PATH entry on a dead mount is reported, and the search goes on.
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dead = unique_dir("dead_path_entry");
        let dead = dead.to_str().unwrap();
        remember_unanswered(dead);
        let saved = std::env::var_os("PATH");
        std::env::set_var("PATH", format!("{dead}:/bin"));
        let later = find_executable("sh", "/");
        let nowhere = find_executable("osdoctor_definitely_not_a_real_command_xyz", "/");
        match saved {
            Some(v) => std::env::set_var("PATH", v),
            None => std::env::remove_var("PATH"),
        }
        assert_eq!(later, Lookup::Found("/bin/sh".to_string()));
        assert_eq!(nowhere, Lookup::Unanswered);
        std::fs::remove_dir_all(dead).unwrap();
    }

    #[test]
    fn read_tail_returns_the_end_of_a_file() {
        let dir = unique_dir("tail");
        let file = dir.join("log");
        std::fs::write(&file, "first line\nsecond line\n").unwrap();
        let fp = file.to_str().unwrap();
        assert_eq!(read_tail(fp, 12).unwrap(), "second line\n");
        assert_eq!(read_tail(fp, 1024).unwrap(), "first line\nsecond line\n");
        assert_eq!(read_tail(dir.join("missing").to_str().unwrap(), 12), None);
        // A directory cannot be read as a file.
        assert_eq!(read_tail(dir.to_str().unwrap(), 12), None);
        std::fs::remove_dir_all(&dir).ok();
    }
}
