//! time-sync (System group): whether the system clock is synchronized by a
//! time sync (NTP) service, and when it is not, whether such a service runs.
//!
//! The clock state is the kernel's own reading from adjtimex(2) with no
//! modes set, which needs no privileges and changes nothing. It is the same
//! reading systemd-timedated reports as `NTPSynchronized`, so osdoctor and
//! `timedatectl` agree; timedated itself is never asked, because a D-Bus
//! call would start it and a scan must not start services.
//!
//! Only when the clock is not synchronized, the system manager is asked
//! with `systemctl show` which known time sync service is running, in both
//! builds. It lives apart from system.rs, whose checks never run a
//! subprocess.

use crate::checks::services::{find_unit, parse_show, UnitState};
use crate::config::Config;
use crate::model::{CheckResult, CheckStatus};
use crate::util::exec::{run_capture, Exit, DEFAULT_TIMEOUT};
use crate::util::fs::is_executable_in_path;

const GROUP: &str = "System";
const ID: &str = "time-sync";

/// The kernel's NTP phase limit (`NTP_PHASE_LIMIT`), in microseconds. The
/// kernel adds 500 microseconds a second to the clock's maximum error until
/// a time sync service sets it again; at this limit the clock counts as not
/// synchronized. systemd-timedated uses the same limit.
const MAX_ERROR_LIMIT_US: libc::c_long = 16_000_000;

/// The time sync services looked for, by their Arch Linux unit names.
const TIME_SERVICES: [&str; 4] = [
    "systemd-timesyncd.service",
    "chronyd.service",
    "ntpd.service",
    "openntpd.service",
];

const EXPLAIN_UNREADABLE: &str = "The kernel did not say whether the system clock is \
synchronized, so its state is unknown. The adjtimex system call that reports it needs no \
privileges; it fails only in a sandbox or container that blocks it.";

const EXPLAIN_WAITING: &str = "A time sync service is running but has not set the system clock \
from a time server yet. Right after boot or after the network comes up this can take a minute; \
when it lasts, the network is down, the time servers cannot be reached, or a firewall blocks NTP \
on UDP port 123. The status and journal of the listed service show which servers it tried.";

const EXPLAIN_NO_SERVICE: &str = "No time sync (NTP) service is running, so nothing corrects the \
system clock and it drifts. A clock that is far off makes TLS certificate checks fail in browsers \
and package signature checks fail in pacman. systemd-timesyncd comes with systemd and runs only \
when enabled; chrony, ntpd and openntpd are alternatives, and a listed service that failed shows \
why in its status and journal.";

const EXPLAIN_UNSYNCED: &str = "The kernel reports that no time sync (NTP) service has set the \
system clock recently, so it may be drifting. A clock that is far off makes TLS certificate \
checks fail in browsers and package signature checks fail in pacman. timedatectl shows whether \
network time synchronization is active.";

/// The kernel's maximum error of the system clock, in microseconds, or the
/// error of the adjtimex call.
fn kernel_max_error_us() -> Result<libc::c_long, String> {
    // SAFETY: a zeroed `timex` has `modes == 0`, which makes adjtimex a pure
    // read; the pointer refers to a live local for the whole call.
    unsafe {
        let mut tx: libc::timex = std::mem::zeroed();
        if libc::adjtimex(&mut tx) < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(tx.maxerror)
    }
}

/// The time-sync row for the kernel's reading when it settles the result:
/// a synchronized clock, or a reading that failed. None when the clock is
/// not synchronized and the services must be asked.
fn clock_result(max_error_us: Result<libc::c_long, String>) -> Option<CheckResult> {
    match max_error_us {
        Ok(e) if e < MAX_ERROR_LIMIT_US => Some(CheckResult::new(
            ID,
            GROUP,
            CheckStatus::Ok,
            "System clock is synchronized",
            "",
        )),
        Ok(_) => None,
        Err(why) => Some(CheckResult::problem(
            ID,
            GROUP,
            CheckStatus::Warn,
            "Could not read the clock synchronization state",
            why,
            EXPLAIN_UNREADABLE,
        )),
    }
}

/// Whether a time sync service unit is up or on its way up: a loaded unit
/// counts unless it is inactive or failed, so one still activating counts,
/// as in systemd-timedated. A unit that is not loaded (masked) never counts.
fn service_running(u: &UnitState) -> bool {
    u.load == "loaded" && !matches!(u.active.as_str(), "" | "inactive" | "failed")
}

/// The time-sync row for a clock that is not synchronized, given the
/// outcome of `systemctl show` on [`TIME_SERVICES`]: None when systemctl is
/// not installed, else its exit and stdout.
fn unsynced_result(systemctl: Option<(Exit, &str)>) -> CheckResult {
    let unknown = |why: String| {
        CheckResult::problem(
            ID,
            GROUP,
            CheckStatus::Warn,
            "System clock is not synchronized",
            format!("time sync services unknown: {why}"),
            EXPLAIN_UNSYNCED,
        )
    };
    let Some((exit, stdout)) = systemctl else {
        return unknown("systemctl not available".to_string());
    };
    match exit {
        Exit::Code(0) => {}
        Exit::Code(c) => return unknown(format!("systemctl exited with status {c}")),
        Exit::TimedOut => {
            return unknown(format!(
                "systemctl did not respond within {}s",
                DEFAULT_TIMEOUT.as_secs()
            ))
        }
        Exit::SpawnFailed => return unknown("systemctl could not be started".to_string()),
        Exit::Signaled => return unknown("systemctl was terminated".to_string()),
        Exit::OutputLimit | Exit::CaptureFailed | Exit::LookupTimedOut | Exit::ScanTimedOut => {
            return unknown(format!("systemctl {}", exit.incomplete_output().unwrap()));
        }
    }
    let units = parse_show(stdout);
    let installed: Vec<(&str, &UnitState)> = TIME_SERVICES
        .iter()
        .filter_map(|&id| find_unit(&units, id).map(|u| (id, u)))
        .filter(|(_, u)| u.load != "not-found")
        .collect();
    let running: Vec<String> = installed
        .iter()
        .filter(|(_, u)| service_running(u))
        .map(|(id, u)| format!("{id} ({})", u.active))
        .collect();
    if !running.is_empty() {
        return CheckResult::problem(
            ID,
            GROUP,
            CheckStatus::Warn,
            "System clock is not synchronized yet",
            running.join(", "),
            EXPLAIN_WAITING,
        );
    }
    let detail = if installed.is_empty() {
        "none of systemd-timesyncd, chronyd, ntpd or openntpd is installed".to_string()
    } else {
        installed
            .iter()
            .map(|(id, u)| {
                let state = if u.load == "loaded" {
                    &u.active
                } else {
                    &u.load
                };
                format!("{id} ({state})")
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    CheckResult::problem(
        ID,
        GROUP,
        CheckStatus::Warn,
        "System clock is not synchronized: no time sync service is running",
        detail,
        EXPLAIN_NO_SERVICE,
    )
}

fn check_time_sync(results: &mut Vec<CheckResult>) {
    if let Some(r) = clock_result(kernel_max_error_us()) {
        results.push(r);
        return;
    }
    let c = is_executable_in_path("systemctl").then(|| {
        let mut args = vec!["show", "--property=Id,LoadState,ActiveState"];
        args.extend(TIME_SERVICES);
        run_capture("systemctl", &args)
    });
    results.push(unsynced_result(
        c.as_ref().map(|c| (c.exit, c.stdout.as_str())),
    ));
}

pub fn run(results: &mut Vec<CheckResult>, cfg: &Config) {
    if cfg.enabled(ID) {
        check_time_sync(results);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `systemctl show --property=Id,LoadState,ActiveState` on the four
    /// services, as read on an Arch desktop that runs systemd-timesyncd.
    const TIMESYNCD_ACTIVE: &str =
        "Id=systemd-timesyncd.service\nLoadState=loaded\nActiveState=active\n\n\
Id=chronyd.service\nLoadState=not-found\nActiveState=inactive\n\n\
Id=ntpd.service\nLoadState=not-found\nActiveState=inactive\n\n\
Id=openntpd.service\nLoadState=not-found\nActiveState=inactive\n";

    /// [`TIMESYNCD_ACTIVE`] with systemd-timesyncd's ActiveState set to
    /// `state`.
    fn timesyncd(state: &str) -> String {
        TIMESYNCD_ACTIVE.replacen("ActiveState=active", &format!("ActiveState={state}"), 1)
    }

    /// The four services, none installed.
    const NONE_INSTALLED: &str =
        "Id=systemd-timesyncd.service\nLoadState=not-found\nActiveState=inactive\n\n\
Id=chronyd.service\nLoadState=not-found\nActiveState=inactive\n\n\
Id=ntpd.service\nLoadState=not-found\nActiveState=inactive\n\n\
Id=openntpd.service\nLoadState=not-found\nActiveState=inactive\n";

    fn shown(stdout: &str) -> CheckResult {
        unsynced_result(Some((Exit::Code(0), stdout)))
    }

    #[test]
    fn synchronized_clock_is_ok() {
        // 120500 us: the maximum error read on an Arch desktop whose clock
        // systemd-timesyncd keeps synchronized.
        let r = clock_result(Ok(120_500)).unwrap();
        assert_eq!(r.id, "time-sync");
        assert_eq!(r.group, "System");
        assert_eq!((r.status, r.explain), (CheckStatus::Ok, ""));
        assert_eq!(r.message, "System clock is synchronized");
        assert_eq!(r.detail, "");
        // Just under the kernel's 16 s limit is still synchronized.
        assert!(clock_result(Ok(15_999_999)).is_some());
    }

    #[test]
    fn clock_at_the_kernel_limit_is_not_synchronized() {
        // 16 s is where the kernel and systemd-timedated stop calling the
        // clock synchronized; the services must then be asked.
        assert!(clock_result(Ok(16_000_000)).is_none());
        assert!(clock_result(Ok(16_000_000 + 500)).is_none());
    }

    #[test]
    fn unreadable_clock_is_an_explained_warning() {
        let r = clock_result(Err("Operation not permitted (os error 1)".to_string())).unwrap();
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "Could not read the clock synchronization state");
        assert_eq!(r.detail, "Operation not permitted (os error 1)");
        assert!(r.explain.contains("adjtimex"), "{}", r.explain);
    }

    #[test]
    fn running_service_means_not_synchronized_yet() {
        let r = shown(TIMESYNCD_ACTIVE);
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "System clock is not synchronized yet");
        assert_eq!(r.detail, "systemd-timesyncd.service (active)");
        assert!(r.explain.contains("UDP port 123"), "{}", r.explain);
        // A service still starting counts as running, as in timedated.
        let r = shown(&timesyncd("activating"));
        assert_eq!(r.message, "System clock is not synchronized yet");
        assert_eq!(r.detail, "systemd-timesyncd.service (activating)");
    }

    #[test]
    fn stopped_or_failed_service_means_none_is_running() {
        let r = shown(&timesyncd("inactive"));
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(
            r.message,
            "System clock is not synchronized: no time sync service is running"
        );
        assert_eq!(r.detail, "systemd-timesyncd.service (inactive)");
        assert!(r.explain.contains("drifts"), "{}", r.explain);
        // A failed service is not running, unlike one still starting.
        let r = shown(&timesyncd("failed"));
        assert_eq!(
            r.message,
            "System clock is not synchronized: no time sync service is running"
        );
        assert_eq!(r.detail, "systemd-timesyncd.service (failed)");
        let masked = TIMESYNCD_ACTIVE.replacen("LoadState=loaded", "LoadState=masked", 1);
        let r = shown(&masked);
        assert_eq!(
            r.message,
            "System clock is not synchronized: no time sync service is running"
        );
        assert_eq!(r.detail, "systemd-timesyncd.service (masked)");
    }

    #[test]
    fn no_service_installed_is_named() {
        let r = shown(NONE_INSTALLED);
        assert_eq!(
            r.message,
            "System clock is not synchronized: no time sync service is running"
        );
        assert_eq!(
            r.detail,
            "none of systemd-timesyncd, chronyd, ntpd or openntpd is installed"
        );
    }

    #[test]
    fn unknown_services_still_warn_about_the_clock() {
        let r = unsynced_result(None);
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "System clock is not synchronized");
        assert_eq!(
            r.detail,
            "time sync services unknown: systemctl not available"
        );
        let hung = unsynced_result(Some((Exit::TimedOut, "")));
        assert_eq!(
            hung.detail,
            "time sync services unknown: systemctl did not respond within 5s"
        );
        // What systemctl does in a container that was not booted with systemd.
        let no_manager = unsynced_result(Some((Exit::Code(1), "")));
        assert_eq!(
            no_manager.detail,
            "time sync services unknown: systemctl exited with status 1"
        );
        assert_eq!(no_manager.message, "System clock is not synchronized");
    }

    #[test]
    fn each_warning_has_its_own_explanation() {
        let texts = [
            clock_result(Err("x".to_string())).unwrap().explain,
            shown(TIMESYNCD_ACTIVE).explain,
            shown(NONE_INSTALLED).explain,
            unsynced_result(None).explain,
        ];
        for (i, a) in texts.iter().enumerate() {
            assert!(!a.is_empty() && a.is_ascii());
            for b in &texts[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }
}
