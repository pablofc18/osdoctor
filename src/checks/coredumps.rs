//! recent-coredumps (System group): programs that crashed in the last 24
//! hours, as recorded by systemd-coredump and listed by `coredumpctl`.
//!
//! It lives apart from system.rs, whose checks never run a subprocess.

use crate::config::Config;
use crate::model::{CheckResult, CheckStatus};
use crate::util::exec::{run_capture, Exit, DEFAULT_TIMEOUT};
use crate::util::fs::is_executable_in_path;
use crate::util::strings::Detail;

const GROUP: &str = "System";
const ID: &str = "recent-coredumps";
const DETAIL_CAP: usize = 1024;
/// How many programs the detail lists before "and N more".
const MAX_LISTED: usize = 10;
/// What coredumpctl prints on stderr, with exit status 1, when nothing matches.
const NONE_FOUND: &str = "No coredumps found";

const EXPLAIN_CRASHED: &str = "These programs crashed in the last 24 hours and \
systemd-coredump recorded each crash. A single crash can be a fluke; repeated crashes of the \
same program point to a bug, a broken update or failing hardware such as memory. coredumpctl \
lists the crashes and shows the details of each, with a backtrace when the core dump was kept.";

const EXPLAIN_TIMEOUT: &str = "coredumpctl hung while reading the crash records from the \
systemd journal and was stopped. The journal may be very large or on a slow or failing disk, \
or the system is overloaded.";

const EXPLAIN_FAILED: &str = "coredumpctl could not read the crash records from the systemd \
journal, so recent crashes are unknown. The journal files may be damaged or unreadable; the \
detail shows what coredumpctl reported.";

/// `s` with control characters replaced by '?', so a crafted program name
/// cannot inject terminal escapes or extra lines into the report.
fn printable(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// The program of one `coredumpctl list --no-legend` line:
/// `TIME(4 words) PID UID GID SIG COREFILE EXE SIZE`. A path with spaces
/// spans several words.
fn crashed_program(line: &str) -> String {
    let words: Vec<&str> = line.split_whitespace().collect();
    if words.len() < 11 {
        return "unknown program".to_string();
    }
    printable(&words[9..words.len() - 1].join(" "))
}

/// The recent-coredumps row for the outcome of `coredumpctl list` over the
/// last 24 hours: None when coredumpctl is not installed, else its exit,
/// stdout and stderr.
fn coredumps_result(coredumpctl: Option<(Exit, &str, &str)>) -> CheckResult {
    let Some((exit, stdout, stderr)) = coredumpctl else {
        return CheckResult::new(
            ID,
            GROUP,
            CheckStatus::Skip,
            "coredumpctl not available",
            "",
        );
    };
    let none = || {
        CheckResult::new(
            ID,
            GROUP,
            CheckStatus::Ok,
            "No crashes in the last 24 hours",
            "",
        )
    };
    match exit {
        Exit::Code(0) => {}
        Exit::Code(1) if stdout.trim().is_empty() && stderr.contains(NONE_FOUND) => {
            return none();
        }
        Exit::TimedOut => {
            return CheckResult::problem(
                ID,
                GROUP,
                CheckStatus::Warn,
                format!(
                    "Could not check recent crashes: coredumpctl did not respond within {}s",
                    DEFAULT_TIMEOUT.as_secs()
                ),
                "",
                EXPLAIN_TIMEOUT,
            );
        }
        _ => {
            let reason = stderr
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(printable)
                .unwrap_or_else(|| match exit {
                    Exit::Code(c) => format!("coredumpctl exited with status {c}"),
                    Exit::SpawnFailed => "coredumpctl could not be started".to_string(),
                    _ => "coredumpctl was terminated".to_string(),
                });
            let mut detail = Detail::new(DETAIL_CAP);
            detail.append(&reason);
            return CheckResult::problem(
                ID,
                GROUP,
                CheckStatus::Warn,
                "Could not check recent crashes",
                detail.into_string(),
                EXPLAIN_FAILED,
            );
        }
    }
    let lines: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return none();
    }
    let mut programs: Vec<String> = Vec::new();
    for line in &lines {
        let program = crashed_program(line);
        if !programs.contains(&program) {
            programs.push(program);
        }
    }
    let mut detail = Detail::new(DETAIL_CAP);
    for program in programs.iter().take(MAX_LISTED) {
        detail.append(program);
    }
    if programs.len() > MAX_LISTED {
        detail.append(&format!("and {} more", programs.len() - MAX_LISTED));
    }
    let n = lines.len();
    let noun = if n == 1 { "crash" } else { "crashes" };
    CheckResult::problem(
        ID,
        GROUP,
        CheckStatus::Warn,
        format!("{n} {noun} in the last 24 hours"),
        detail.into_string(),
        EXPLAIN_CRASHED,
    )
}

fn check_coredumps(results: &mut Vec<CheckResult>) {
    if !is_executable_in_path("coredumpctl") {
        results.push(coredumps_result(None));
        return;
    }
    let c = run_capture(
        "coredumpctl",
        &["--no-pager", "--no-legend", "--since=-24h", "list"],
    );
    results.push(coredumps_result(Some((c.exit, &c.stdout, &c.stderr))));
}

pub fn run(results: &mut Vec<CheckResult>, cfg: &Config) {
    if cfg.enabled(ID) {
        check_coredumps(results);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `coredumpctl --no-pager --no-legend --since=-24h list` as read on an
    /// Arch desktop after one crash.
    const ONE_CRASH: &str =
        "Mon 2026-12-14 18:27:27 CET 27089 1000 1000 SIGTRAP present /opt/infinitary/infinitary 38M\n";

    fn ran(exit: Exit, stdout: &str, stderr: &str) -> CheckResult {
        coredumps_result(Some((exit, stdout, stderr)))
    }

    #[test]
    fn no_crashes_is_ok() {
        // What coredumpctl prints when nothing crashed in the window.
        let r = ran(Exit::Code(1), "", "No coredumps found.\n");
        assert_eq!(r.id, "recent-coredumps");
        assert_eq!(r.group, "System");
        assert_eq!((r.status, r.explain), (CheckStatus::Ok, ""));
        assert_eq!(r.message, "No crashes in the last 24 hours");
        assert_eq!(r.detail, "");
    }

    #[test]
    fn crashes_are_counted_and_listed_once_per_program() {
        let r = ran(Exit::Code(0), ONE_CRASH, "");
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "1 crash in the last 24 hours");
        assert_eq!(r.detail, "/opt/infinitary/infinitary");
        assert!(r.explain.contains("backtrace"), "{}", r.explain);

        let three = format!(
            "{ONE_CRASH}\
Mon 2026-12-14 19:02:10 CET  4120 1000 1000 SIGSEGV present  /usr/bin/waybar 2.1M\n\
Mon 2026-12-14 19:40:55 CET 27102 1000 1000 SIGTRAP present /opt/infinitary/infinitary   36M\n"
        );
        let r = ran(Exit::Code(0), &three, "");
        assert_eq!(r.message, "3 crashes in the last 24 hours");
        assert_eq!(r.detail, "/opt/infinitary/infinitary, /usr/bin/waybar");
    }

    #[test]
    fn program_paths_with_spaces_and_control_characters() {
        let line = "Mon 2026-12-14 18:27:27 CET 27089 1000 1000 SIGABRT present /opt/My App/bin\x1b[2Jx 1.2M";
        assert_eq!(crashed_program(line), "/opt/My App/bin?[2Jx");
        assert_eq!(crashed_program("garbled line"), "unknown program");
    }

    #[test]
    fn detail_lists_at_most_ten_programs() {
        let out: String = (0..12)
            .map(|i| {
                format!("Mon 2026-12-14 18:27:{i:02} CET 2708{i} 1000 1000 SIGSEGV present /usr/bin/p{i:02} 1M\n")
            })
            .collect();
        let r = ran(Exit::Code(0), &out, "");
        assert_eq!(r.message, "12 crashes in the last 24 hours");
        assert!(
            r.detail.starts_with("/usr/bin/p00, /usr/bin/p01"),
            "{}",
            r.detail
        );
        assert!(
            r.detail.ends_with("/usr/bin/p09, and 2 more"),
            "{}",
            r.detail
        );
    }

    #[test]
    fn coredumpctl_failures_are_explained_warnings() {
        let broken = ran(Exit::Code(1), "", "Failed to open journal: Bad message\n");
        assert_eq!(broken.status, CheckStatus::Warn);
        assert_eq!(broken.message, "Could not check recent crashes");
        assert_eq!(broken.detail, "Failed to open journal: Bad message");
        let silent = ran(Exit::Code(2), "", "");
        assert_eq!(silent.detail, "coredumpctl exited with status 2");
        let killed = ran(Exit::Signaled, "", "");
        assert_eq!(killed.detail, "coredumpctl was terminated");

        let hung = ran(Exit::TimedOut, "", "");
        assert_eq!(hung.status, CheckStatus::Warn);
        assert_eq!(
            hung.message,
            "Could not check recent crashes: coredumpctl did not respond within 5s"
        );
        let crashed = ran(Exit::Code(0), ONE_CRASH, "");
        assert_ne!(broken.explain, hung.explain);
        assert_ne!(broken.explain, crashed.explain);
        assert_ne!(hung.explain, crashed.explain);
    }

    #[test]
    fn skips_without_coredumpctl() {
        let r = coredumps_result(None);
        assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
        assert_eq!(r.message, "coredumpctl not available");
    }
}
