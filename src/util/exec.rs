//! Subprocess capture. Uses Command directly instead of
//! popen+a shell, so no argument is ever shell-interpreted.
//!
//! Every run is bounded: a diagnostic tool must report a hung systemctl or
//! pacman, not hang with it. The child runs in its own process group, so on
//! timeout the whole group (any grandchildren included) is killed with
//! SIGKILL and the child is reaped before returning.

use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// How long `run_capture` lets a subprocess run before killing it.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the child is polled for exit while waiting.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// How a subprocess run ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Exit {
    /// The process exited with this status code.
    Code(i32),
    /// The process was killed by a signal it did not get from us.
    Signaled,
    /// The process could not be started (not found, not executable, ...).
    SpawnFailed,
    /// The process did not finish within the time limit and was killed.
    TimedOut,
}

/// What a finished subprocess printed and how it exited. Output is empty
/// unless the process exited on its own (`Code` or `Signaled`).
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

/// Run `program` with `args`, capturing stdout and stderr, for at most
/// [`DEFAULT_TIMEOUT`]. stdin is /dev/null.
pub fn run_capture(program: &str, args: &[&str]) -> Captured {
    run_capture_timeout(program, args, DEFAULT_TIMEOUT)
}

/// [`run_capture`] with an explicit time limit, which covers both the process
/// running and its output being read.
pub fn run_capture_timeout(program: &str, args: &[&str], timeout: Duration) -> Captured {
    let deadline = Instant::now() + timeout;
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return Captured::empty(Exit::SpawnFailed),
    };

    // One reader thread per pipe, so a child that fills one pipe's buffer
    // while we wait on it cannot deadlock. The threads are never joined: on a
    // timeout, a process that escaped the group may still hold a pipe open,
    // and a detached thread blocked on it must not block us.
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    spawn_reader(child.stdout.take(), out_tx);
    spawn_reader(child.stderr.take(), err_tx);

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(POLL_INTERVAL),
            // Past the deadline, or try_wait itself failed: never wait blind.
            _ => return kill_and_reap(&mut child),
        }
    };
    let exit = match status.code() {
        Some(c) => Exit::Code(c),
        None => {
            debug_assert!(status.signal().is_some());
            Exit::Signaled
        }
    };

    // The child has exited, but a grandchild may still hold the pipes open.
    let remaining = |now: Instant| deadline.saturating_duration_since(now);
    let Ok(stdout) = out_rx.recv_timeout(remaining(Instant::now())) else {
        return kill_group(&child, Exit::TimedOut);
    };
    let Ok(stderr) = err_rx.recv_timeout(remaining(Instant::now())) else {
        return kill_group(&child, Exit::TimedOut);
    };
    Captured {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        exit,
    }
}

fn spawn_reader<R: Read + Send + 'static>(pipe: Option<R>, tx: mpsc::Sender<Vec<u8>>) {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut buf);
        }
        let _ = tx.send(buf);
    });
}

/// SIGKILL the child's whole process group, then reap the child.
fn kill_and_reap(child: &mut Child) -> Captured {
    let result = kill_group(child, Exit::TimedOut);
    let _ = child.wait();
    result
}

/// SIGKILL the process group led by `child` (its pid is the group id, from
/// `process_group(0)`). Does not reap.
fn kill_group(child: &Child, exit: Exit) -> Captured {
    if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: plain kill(2) on a process group we created; the negative
        // pid targets the group, never pid 0 or -1 since pgid > 1.
        unsafe {
            libc::kill(-pgid, libc::SIGKILL);
        }
    }
    Captured::empty(exit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const SHORT: Duration = Duration::from_millis(200);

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
        let c = run_capture("osdoctor_not_a_real_program_xyz", &[]);
        assert_eq!(c.stdout, "");
        assert_eq!(c.exit, Exit::SpawnFailed);
    }

    #[test]
    fn captures_stdout_stderr_and_code() {
        let c = run_capture("sh", &["-c", "echo out; echo err >&2; exit 3"]);
        assert_eq!(c.stdout, "out\n");
        assert_eq!(c.stderr, "err\n");
        assert_eq!(c.exit, Exit::Code(3));
    }

    #[test]
    fn killed_by_signal_is_signaled() {
        let c = run_capture("sh", &["-c", "kill -9 $$"]);
        assert_eq!(c.exit, Exit::Signaled);
    }

    #[test]
    fn stdin_is_not_inherited() {
        // `cat` would block forever on an inherited terminal; with a null
        // stdin it sees EOF at once.
        let c = run_capture_timeout("cat", &[], SHORT * 10);
        assert_eq!(c.exit, Exit::Code(0));
    }

    #[test]
    fn hung_child_times_out_and_is_reaped() {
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
    fn output_larger_than_a_pipe_buffer_does_not_deadlock() {
        let c = run_capture_timeout("head", &["-c", "300000", "/dev/zero"], SHORT * 25);
        assert_eq!(c.exit, Exit::Code(0));
        assert_eq!(c.stdout.len(), 300000);
    }
}
