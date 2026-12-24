//! Deadline-bound subprocess capture without a shell or detached pipe readers.

use crate::util::fs::{find_executable, scan_expired, within_scan, Lookup};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const LOOKUP_TIMED_OUT: &str = "was not run, a PATH entry did not respond";
pub(crate) const SCAN_TIMED_OUT: &str = "was not run, the scan reached its time limit";
/// Combined raw bytes, before decoding either stream.
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const EXIT_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exit {
    Code(i32),
    Signaled,
    SpawnFailed,
    TimedOut,
    OutputLimit,
    CaptureFailed,
    /// Not started: a PATH entry did not answer while looking for the program.
    LookupTimedOut,
    /// Not started: the overall limit of the scan was already reached.
    ScanTimedOut,
}

impl Exit {
    pub(crate) fn incomplete_output(self) -> Option<&'static str> {
        match self {
            Self::OutputLimit => Some("output exceeded 1 MiB"),
            Self::CaptureFailed => Some("output could not be read"),
            Self::LookupTimedOut => Some(LOOKUP_TIMED_OUT),
            Self::ScanTimedOut => Some(SCAN_TIMED_OUT),
            _ => None,
        }
    }
}

/// Output is empty unless the process finished and both streams reached EOF.
pub struct Captured {
    pub stdout: String,
    pub stderr: String,
    pub exit: Exit,
}

impl Captured {
    fn empty(exit: Exit) -> Captured {
        Captured {
            stdout: String::new(),
            stderr: String::new(),
            exit,
        }
    }
}

pub fn run_capture(program: &str, args: &[&str]) -> Captured {
    run_capture_timeout(program, args, DEFAULT_TIMEOUT)
}

pub fn run_capture_timeout(program: &str, args: &[&str], timeout: Duration) -> Captured {
    // Spawning a bare name would search PATH in this thread, with no deadline.
    let path = match find_executable(program, ".") {
        Lookup::Found(path) => path,
        _ if scan_expired() => return Captured::empty(Exit::ScanTimedOut),
        Lookup::Unanswered => return Captured::empty(Exit::LookupTimedOut),
        Lookup::Missing => return Captured::empty(Exit::SpawnFailed),
    };
    capture(Command::new(path).arg0(program).args(args), timeout)
}

pub(crate) fn capture(command: &mut Command, timeout: Duration) -> Captured {
    capture_with_stdin(command, timeout, Stdio::null())
}

#[cfg(feature = "libalpm")]
pub(crate) fn capture_with_inherited_stdin(command: &mut Command, timeout: Duration) -> Captured {
    capture_with_stdin(command, timeout, Stdio::inherit())
}

fn capture_with_stdin(command: &mut Command, timeout: Duration, stdin: Stdio) -> Captured {
    if scan_expired() {
        return Captured::empty(Exit::ScanTimedOut);
    }
    let deadline = within_scan(Instant::now() + timeout);
    // Checks read what tools print, and the C library translates some errors.
    let Ok(mut child) = command
        .env("LC_ALL", "C.UTF-8")
        .env_remove("LANGUAGE")
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
    else {
        return Captured::empty(Exit::SpawnFailed);
    };
    match collect(&mut child, deadline) {
        Ok(result) => result,
        Err(exit) => stop(child, exit),
    }
}

fn collect(child: &mut Child, deadline: Instant) -> Result<Captured, Exit> {
    let mut stdout = child.stdout.take().ok_or(Exit::CaptureFailed)?;
    let mut stderr = child.stderr.take().ok_or(Exit::CaptureFailed)?;
    let mut polls = [
        nonblocking(stdout.as_raw_fd())?,
        nonblocking(stderr.as_raw_fd())?,
    ];
    let pipes: [&mut dyn Read; 2] = [&mut stdout, &mut stderr];
    let mut captured = [Vec::new(), Vec::new()];
    let mut total = 0;
    let mut chunk = [0; 8192];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Exit::TimedOut);
        }
        let both_closed = polls.iter().all(|p| p.fd < 0);
        let wait = if both_closed {
            // Reap only after closing the pipes. Keeping the child unreaped
            // reserves its process-group ID for cleanup while draining.
            if let Some(status) = child.try_wait().map_err(|_| Exit::CaptureFailed)? {
                let [out, err] = captured;
                return Ok(Captured {
                    stdout: decode(out),
                    stderr: decode(err),
                    exit: status.code().map_or(Exit::Signaled, Exit::Code),
                });
            }
            remaining.min(EXIT_POLL_INTERVAL)
        } else {
            remaining
        };
        let millis = (wait.as_millis() + 1).min(i32::MAX as u128) as i32;
        // SAFETY: polls contains two initialized pollfds and stays borrowed for the call.
        if unsafe { libc::poll(polls.as_mut_ptr(), polls.len() as libc::nfds_t, millis) } < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(Exit::CaptureFailed);
        }
        for (i, p) in polls.iter_mut().enumerate() {
            if p.revents == 0 {
                continue;
            }
            match pipes[i].read(&mut chunk) {
                Ok(0) => p.fd = -1,
                Ok(n) => {
                    total += n;
                    if total > MAX_OUTPUT_BYTES {
                        return Err(Exit::OutputLimit);
                    }
                    captured[i].extend_from_slice(&chunk[..n]);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return Err(Exit::CaptureFailed),
            }
        }
    }
}

fn nonblocking(fd: libc::c_int) -> Result<libc::pollfd, Exit> {
    // SAFETY: fd is borrowed from an open pipe owned by this invocation.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    // SAFETY: the same fd remains open, and the argument is a set of status flags.
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(Exit::CaptureFailed);
    }
    Ok(libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    })
}

fn decode(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

fn stop(mut child: Child, exit: Exit) -> Captured {
    if let Ok(pgid @ 2..) = libc::pid_t::try_from(child.id()) {
        // SAFETY: this invocation created the group; its unreaped leader still owns the ID.
        unsafe { libc::kill(-pgid, libc::SIGKILL) };
    }
    // A task stuck in an uninterruptible kernel operation may not react to SIGKILL yet.
    let (done, wait) = std::sync::mpsc::channel();
    let _ = thread::Builder::new().spawn(move || {
        let _ = child.wait();
        let _ = done.send(());
    });
    let _ = wait.recv_timeout(Duration::from_millis(50));
    Captured::empty(exit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const SHORT: Duration = Duration::from_millis(200);

    #[test]
    fn a_tool_behind_a_dead_path_entry_is_not_spawned() {
        // The hardening request: spawning a bare name would search PATH with no deadline.
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dead = crate::unique_dir("dead_tool_entry");
        crate::util::fs::remember_unanswered(dead.to_str().unwrap());
        let saved = std::env::var_os("PATH");
        std::env::set_var("PATH", &dead);
        let ran = run_capture("sh", &["-c", "true"]);
        match saved {
            Some(v) => std::env::set_var("PATH", v),
            None => std::env::remove_var("PATH"),
        }
        std::fs::remove_dir_all(dead).unwrap();
        assert_eq!(ran.exit, Exit::LookupTimedOut);
    }

    /// Whether `pid` is still running. A zombie counts as dead: an orphaned
    /// grandchild is reaped by init, and where init never reaps (a container
    /// whose PID 1 is `tail -f /dev/null`, as in CI) it stays a zombie forever.
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        // /proc/PID/stat is "pid (comm) STATE ..."; comm may hold spaces or
        // parens, so the state is the first field after the last ')'.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let state = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.trim_start().chars().next());
        !matches!(state, None | Some('Z'))
    }

    #[test]
    fn spawn_failure_yields_spawn_failed() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let c = run_capture("osdoctor_not_a_real_program_xyz", &[]);
        assert_eq!(c.stdout, "");
        assert_eq!(c.exit, Exit::SpawnFailed);
    }

    #[test]
    fn captures_stdout_stderr_and_code() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let c = run_capture("sh", &["-c", "echo out; echo err >&2; exit 3"]);
        assert_eq!(c.stdout, "out\n");
        assert_eq!(c.stderr, "err\n");
        assert_eq!(c.exit, Exit::Code(3));
    }

    #[test]
    fn tools_run_untranslated() {
        // The bug: in a Spanish session systemctl's "No medium found" was not
        // recognised, because the C library translates it.
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let saved = ["LC_ALL", "LANGUAGE"].map(|k| (k, std::env::var_os(k)));
        std::env::set_var("LC_ALL", "es_ES.UTF-8");
        std::env::set_var("LANGUAGE", "es");
        let c = run_capture("sh", &["-c", "echo \"$LC_ALL,$LANGUAGE\""]);
        for (name, value) in saved {
            match value {
                Some(v) => std::env::set_var(name, v),
                None => std::env::remove_var(name),
            }
        }
        assert_eq!(c.stdout, "C.UTF-8,\n");
    }

    #[test]
    fn killed_by_signal_is_signaled() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let c = run_capture("sh", &["-c", "kill -9 $$"]);
        assert_eq!(c.exit, Exit::Signaled);
    }

    #[test]
    fn stdin_is_not_inherited() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        // `cat` would block forever on an inherited terminal; with a null
        // stdin it sees EOF at once.
        let c = run_capture_timeout("cat", &[], SHORT * 10);
        assert_eq!(c.exit, Exit::Code(0));
    }

    #[test]
    fn hung_child_times_out_and_is_reaped() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = crate::unique_dir("exec_timeout");
        let pidfile = dir.join("pid");
        let script = format!("echo $$ > {}; exec sleep 5", pidfile.display());
        let start = Instant::now();
        let c = run_capture_timeout("sh", &["-c", &script], SHORT);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(c.exit, Exit::TimedOut);
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(!alive(pid), "child {pid} still exists after timeout");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn grandchild_holding_the_pipe_is_killed_too() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = crate::unique_dir("exec_grandchild");
        let pidfile = dir.join("pid");
        // The background sleep inherits stdout/stderr and outlives sh unless
        // the whole process group is killed.
        let script = format!("sleep 5 & echo $! > {}; wait", pidfile.display());
        let start = Instant::now();
        let c = run_capture_timeout("sh", &["-c", &script], SHORT);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(c.exit, Exit::TimedOut);
        let pid: i32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The killed grandchild is reparented to init; see `alive` on zombies.
        let gone = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            !alive(pid)
        });
        assert!(gone, "grandchild {pid} survived the timeout");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn capture_limits_combined_output_without_returning_partial_records() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        // The hardening request caps both pipes together, not each one separately.
        let dir = crate::unique_dir("capture_cap");
        let log = dir.join("configerrors");
        let contents = "hyprland.conf: invalid monitor setting\n".repeat(30_000);
        std::fs::write(&log, contents).unwrap();
        let run = |stdout: &str, stderr: &str| {
            run_capture_timeout(
                "sh",
                &[
                    "-c",
                    "head -c \"$1\" \"$3\"; head -c \"$2\" \"$3\" >&2",
                    "sh",
                    stdout,
                    stderr,
                    log.to_str().unwrap(),
                ],
                SHORT * 25,
            )
        };
        let exact = run("900000", "148576");
        assert_eq!(exact.exit, Exit::Code(0));
        assert_eq!((exact.stdout.len(), exact.stderr.len()), (900000, 148576));
        for (out, err) in [("900000", "148577"), ("0", "1048577"), ("1048577", "0")] {
            let too_much = run(out, err);
            assert_eq!(too_much.exit, Exit::OutputLimit, "{out}, {err}");
            assert!(too_much.stdout.is_empty() && too_much.stderr.is_empty());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn output_larger_than_a_pipe_buffer_does_not_deadlock() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let c = run_capture_timeout("head", &["-c", "300000", "/dev/zero"], SHORT * 25);
        assert_eq!(c.exit, Exit::Code(0));
        assert_eq!(c.stdout.len(), 300000);
    }
}
