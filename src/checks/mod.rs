//! Check group runners and the full-scan orchestration.

pub mod coredumps;
pub mod desktop;
pub mod packages;
#[cfg(feature = "libalpm")]
mod packages_alpm;
pub mod services;
#[cfg(feature = "libsystemd")]
mod services_sdbus;
pub mod system;
pub mod timesync;

use crate::config::Config;
use crate::model::{CheckResult, CheckStatus};

/// What `osdoctor checks` lists about a check.
pub struct CheckInfo {
    pub id: &'static str,
    pub group: &'static str,
    /// One short line: what the check looks at.
    pub description: &'static str,
}

const fn info(id: &'static str, group: &'static str, description: &'static str) -> CheckInfo {
    CheckInfo {
        id,
        group,
        description,
    }
}

/// Every check, in report order. Kept one argument per line by hand, so
/// rustfmt does not collapse the short entries.
#[rustfmt::skip]
pub const CHECKS: [CheckInfo; 22] = [
    info(
        "kernel-version",
        "System",
        "Running kernel release",
    ),
    info(
        "kernel-modules-match",
        "System",
        "Modules exist for the running kernel",
    ),
    info(
        "root-disk-space",
        "System",
        "Free space on /",
    ),
    info(
        "boot-disk-space",
        "System",
        "Free space on /boot",
    ),
    info(
        "tmp-writable",
        "System",
        "/tmp is writable",
    ),
    info(
        "memory-info",
        "System",
        "Available memory",
    ),
    info(
        "recent-coredumps",
        "System",
        "Programs that crashed in the last 24 hours",
    ),
    info(
        "time-sync",
        "System",
        "System clock is synchronized by NTP",
    ),
    info(
        "failed-system-services",
        "Services",
        "Failed system units",
    ),
    info(
        "failed-user-services",
        "Services",
        "Failed user units",
    ),
    info(
        "audio-stack",
        "Services",
        "PipeWire and WirePlumber user services are running",
    ),
    info(
        "pacman-lock",
        "Packages",
        "pacman database is not locked",
    ),
    info(
        "pacman-log",
        "Packages",
        "pacman log exists and is readable",
    ),
    info(
        "orphan-packages",
        "Packages",
        "Packages installed as unneeded dependencies",
    ),
    info(
        "pacnew-files",
        "Packages",
        ".pacnew/.pacsave files awaiting review in /etc",
    ),
    info(
        "last-system-upgrade",
        "Packages",
        "Days since the last full system upgrade",
    ),
    info(
        "wayland-session",
        "Desktop",
        "Session is running on Wayland",
    ),
    info(
        "hyprland-socket",
        "Desktop",
        "Hyprland IPC path is a Unix socket",
    ),
    info(
        "hyprland-config-errors",
        "Desktop",
        "Hyprland reports no config errors",
    ),
    info(
        "hyprland-binds",
        "Desktop",
        "Retired: Hyprland bind commands are not checked",
    ),
    info(
        "waybar-scripts",
        "Desktop",
        "Scripts run by Waybar modules exist",
    ),
    info(
        "xdg-portal",
        "Desktop",
        "xdg-desktop-portal (and Hyprland backend) can serve apps",
    ),
];

/// Whether `id` names a check.
pub fn is_known(id: &str) -> bool {
    CHECKS.iter().any(|c| c.id == id)
}

/// The registry entry for `id`.
pub fn find(id: &str) -> Option<&'static CheckInfo> {
    CHECKS.iter().find(|c| c.id == id)
}

/// Appended to "unknown check" errors: where to find the valid ids.
pub const LIST_HINT: &str = "run 'osdoctor checks' to list the known checks";

pub fn run_system(results: &mut Vec<CheckResult>, cfg: &Config) {
    system::run(results, cfg);
    coredumps::run(results, cfg);
    timesync::run(results, cfg);
}

pub fn run_services(results: &mut Vec<CheckResult>, cfg: &Config) {
    services::run(results, cfg);
}

fn incomplete_tool_result(
    id: &'static str,
    group: &'static str,
    prefix: &str,
    tool: &str,
    reason: &str,
) -> CheckResult {
    CheckResult::problem(
        id,
        group,
        CheckStatus::Warn,
        format!("{prefix}: {tool} {reason}"),
        "",
        match reason {
            crate::util::exec::LOOKUP_TIMED_OUT => "A directory on PATH did not answer in time, usually because it is on a network or FUSE mount that stopped responding, so the tool could not be found or run. Check the PATH entries and the mounts behind them.",
            crate::util::exec::SCAN_TIMED_OUT => "Earlier parts of the scan waited so long on filesystems or tools that did not respond that the overall time limit was reached. Fix what the earlier warnings report, then scan again.",
            _ => "The tool's response was incomplete and was discarded. This check could not determine the result.",
        },
    )
}

/// The row for a check whose path did not answer: nothing is known, which is
/// neither OK nor "not there".
fn unanswered_result(id: &'static str, group: &'static str, what: &str) -> CheckResult {
    CheckResult::problem(
        id,
        group,
        CheckStatus::Warn,
        format!("Could not check {what}: no response in time"),
        "",
        "A file or directory this check looks at did not answer in time, usually because it is on a network or FUSE mount that stopped responding, or the scan had already reached its overall time limit. Check the mounts behind it and the system journal.",
    )
}

pub fn run_packages(results: &mut Vec<CheckResult>, cfg: &Config) {
    packages::run(results, cfg);
}

pub fn run_desktop(results: &mut Vec<CheckResult>, cfg: &Config) {
    desktop::run(results, cfg);
}

pub fn run_all(results: &mut Vec<CheckResult>, cfg: &Config) {
    run_system(results, cfg);
    services::run(results, cfg);
    packages::run(results, cfg);
    desktop::run(results, cfg);
}

/// Whether `line` is systemctl saying that there is no bus to connect to, as
/// outside a user session. A bus that exists but refuses is another matter.
/// Up to version 256 systemctl says "Failed to connect to bus: ...", since 257
/// "Failed to connect to user scope bus via local transport: ...".
fn is_missing_bus(line: &str) -> bool {
    let Some((bus, reason)) = line
        .trim()
        .strip_prefix("Failed to connect to ")
        .and_then(|rest| rest.split_once(": "))
    else {
        return false;
    };
    matches!(
        bus,
        "bus" | "user scope bus via local transport" | "system scope bus via local transport"
    ) && (matches!(reason, "No medium found" | "No such file or directory")
        || reason.starts_with("$DBUS_SESSION_BUS_ADDRESS and $XDG_RUNTIME_DIR not defined"))
}

fn unexpected_query_failure(
    id: &'static str,
    group: &'static str,
    context: &str,
    tool: &str,
    exit: crate::util::exec::Exit,
    stdout: &str,
    stderr: &str,
) -> Option<CheckResult> {
    use crate::util::exec::Exit;
    if matches!(exit, Exit::Code(0) | Exit::TimedOut) || exit.incomplete_output().is_some() {
        return None;
    }
    let unrelated = if tool == "systemctl" {
        stderr.contains("System has not been booted with systemd as init system")
            || stderr.lines().any(is_missing_bus)
    } else {
        stdout.starts_with("Couldn't connect to ") || stderr.starts_with("Couldn't connect to ")
    };
    if matches!(exit, Exit::Code(_)) && unrelated {
        return None;
    }
    let reason = match exit {
        Exit::Code(code) => format!("exited with status {code}"),
        Exit::Signaled => "was terminated".to_string(),
        Exit::SpawnFailed => "could not be started".to_string(),
        _ => unreachable!(),
    };
    let mut detail = crate::util::strings::Detail::new(1024);
    let diagnostic = if stderr.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    detail.append(&crate::util::strings::printable(diagnostic.trim()));
    Some(CheckResult::problem(
        id, group, CheckStatus::Warn, format!("{context}: {tool} {reason}"),
        detail.into_string(),
        "The query failed unexpectedly, so this check could not determine the current state. Check the diagnostic and the service or session logs for the cause.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Mode;

    #[test]
    fn a_missing_bus_is_told_from_a_broken_one() {
        for line in [
            "Failed to connect to bus: No medium found",
            "Failed to connect to bus: No such file or directory",
            "Failed to connect to user scope bus via local transport: No medium found",
            "Failed to connect to user scope bus via local transport: No such file or directory",
            "Failed to connect to system scope bus via local transport: No such file or directory",
            "Failed to connect to user scope bus via local transport: $DBUS_SESSION_BUS_ADDRESS and $XDG_RUNTIME_DIR not defined (consider using --machine=<user>@.host --user to connect to bus of other user)",
        ] {
            assert!(is_missing_bus(line), "{line}");
        }
        for line in [
            "Failed to connect to bus: Connection refused",
            "Failed to connect to user scope bus via local transport: Connection refused",
            "Failed to connect to user scope bus via machine transport: No such file or directory",
            "No medium found",
            "",
        ] {
            assert!(!is_missing_bus(line), "{line}");
        }
    }

    #[test]
    fn check_ids_are_unique() {
        let set: std::collections::BTreeSet<&str> = CHECKS.iter().map(|c| c.id).collect();
        assert_eq!(set.len(), CHECKS.len());
    }

    #[test]
    fn descriptions_are_short_single_lines() {
        for c in &CHECKS {
            assert!(!c.description.is_empty(), "{}", c.id);
            assert!(c.description.len() <= 60, "{}", c.id);
            assert!(c.description.is_ascii() && !c.description.contains('\n'));
        }
    }

    #[test]
    fn groups_are_contiguous_and_in_report_order() {
        let mut order: Vec<&str> = Vec::new();
        for c in &CHECKS {
            if order.last() != Some(&c.group) {
                order.push(c.group);
            }
        }
        assert_eq!(order, ["System", "Services", "Packages", "Desktop"]);
    }

    // Orchestration contract: all four groups run, contiguously, in
    // System -> Services -> Packages -> Desktop order. The fixed-shape groups
    // always emit a known number of rows (System=8, Services=3, Packages=5);
    // the Desktop group emits four one-row checks (Wayland, socket, config
    // errors, portal) plus host-dependent bind/script rows (>=1 each), so its
    // total is host-dependent and only bounded below.
    #[test]
    fn run_all_emits_four_groups_in_order() {
        // run_all's desktop checks read HOME / XDG_* via the environment; hold
        // the env mutex so this can't race the tests that set HOME (concurrent
        // set_var/getenv is undefined behaviour).
        let _env = crate::ENV_MUTEX.lock().unwrap();
        let mut results = Vec::new();
        run_all(&mut results, &Config::default());

        let groups: Vec<&str> = results.iter().map(|r| r.group).collect();
        let mut order = Vec::new();
        for g in &groups {
            if order.last() != Some(g) {
                order.push(*g);
            }
        }
        assert_eq!(order, ["System", "Services", "Packages", "Desktop"]);

        let count = |name: &str| groups.iter().filter(|&&g| g == name).count();
        assert_eq!(count("System"), 8);
        assert_eq!(count("Services"), 3);
        assert_eq!(count("Packages"), 5);
        assert!(
            count("Desktop") >= 6,
            "Desktop group had {} rows",
            count("Desktop")
        );
    }

    #[test]
    fn every_emitted_id_is_known() {
        let _env = crate::ENV_MUTEX.lock().unwrap();
        let mut results = Vec::new();
        run_all(&mut results, &Config::default());
        assert!(!results.is_empty());
        for r in &results {
            let info = find(r.id).unwrap_or_else(|| panic!("unknown check id {}", r.id));
            assert_eq!(info.group, r.group, "{}", r.id);
        }
    }

    /// A config with every check in `ids` turned off.
    fn cfg_off<'a>(ids: impl IntoIterator<Item = &'a str>) -> Config {
        let mut cfg = Config::default();
        for id in ids {
            cfg.checks.insert(id.to_string(), Mode::Off);
        }
        cfg
    }

    #[test]
    fn off_checks_do_not_run_or_report() {
        let _env = crate::ENV_MUTEX.lock().unwrap();
        let cfg = cfg_off(
            CHECKS
                .iter()
                .map(|c| c.id)
                .filter(|&id| id != "tmp-writable"),
        );
        let mut results = Vec::new();
        run_all(&mut results, &cfg);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "tmp-writable");
    }

    #[test]
    fn all_checks_off_in_group_removes_group() {
        let _env = crate::ENV_MUTEX.lock().unwrap();
        let cfg = cfg_off([
            "kernel-version",
            "kernel-modules-match",
            "root-disk-space",
            "boot-disk-space",
            "tmp-writable",
            "memory-info",
            "recent-coredumps",
            "time-sync",
        ]);
        let mut results = Vec::new();
        run_all(&mut results, &cfg);
        assert!(results.iter().all(|r| r.group != "System"));
        let count = |name: &str| results.iter().filter(|r| r.group == name).count();
        assert_eq!(count("Services"), 3);
        assert_eq!(count("Packages"), 5);
    }
}
