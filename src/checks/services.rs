//! Services checks: failed system/user units.
//!
//! The failed-unit lookup sits behind a small backend seam. `query_systemctl`
//! runs `systemctl --failed` (fixed argument list, stderr discarded). When
//! built with the `libsystemd` feature, `services_sdbus::query` asks the
//! systemd manager directly over D-Bus and is tried first, falling back to
//! systemctl only on a hard bus error. `emit` turns either backend's result
//! into the check output, so both share wording.

use crate::config::Config;
use crate::model::{CheckResult, CheckStatus};
use crate::util::exec::{run_capture, Exit, DEFAULT_TIMEOUT};
use crate::util::fs::is_executable_in_path;
use crate::util::strings::Detail;

const GROUP: &str = "Services";
pub(crate) const DETAIL_CAP: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    System,
    User,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QueryStatus {
    Ok,
    NoSession,
    Unavailable,
    /// systemctl did not answer within the subprocess time limit.
    TimedOut,
}

pub struct Query {
    pub status: QueryStatus,
    pub count: i32,
    pub detail: String,
}

/// Translate a backend query result into a check result. Both backends share
/// this wording, so the output does not depend on how the build was configured.
pub fn emit(results: &mut Vec<CheckResult>, scope: Scope, q: &Query) {
    let id = match scope {
        Scope::System => "failed-system-services",
        Scope::User => "failed-user-services",
    };
    let noun = match scope {
        Scope::System => "system",
        Scope::User => "user",
    };
    match q.status {
        QueryStatus::Ok if q.count <= 0 => {
            results.push(CheckResult::new(
                id,
                GROUP,
                CheckStatus::Ok,
                format!("No failed {noun} services"),
                "",
            ));
        }
        QueryStatus::Ok => {
            let plural = if q.count == 1 { "" } else { "s" };
            let explain = match scope {
                Scope::System => {
                    "One or more system services stopped with an error or failed to start. \
systemctl --failed lists them; the status and journal of each unit show why it failed."
                }
                Scope::User => {
                    "One or more services of your user session stopped with an error or failed \
to start. systemctl --user --failed lists them; the status and user journal of each unit show \
why it failed."
                }
            };
            results.push(CheckResult::problem(
                id,
                GROUP,
                CheckStatus::Warn,
                format!("{} failed {noun} service{plural}", q.count),
                q.detail.clone(),
                explain,
            ));
        }
        QueryStatus::NoSession => {
            let msg = match scope {
                Scope::User => "No systemd user session available",
                Scope::System => "No system bus available",
            };
            results.push(CheckResult::new(id, GROUP, CheckStatus::Skip, msg, ""));
        }
        QueryStatus::Unavailable => {
            results.push(CheckResult::new(
                id,
                GROUP,
                CheckStatus::Skip,
                "systemctl not available",
                "",
            ));
        }
        QueryStatus::TimedOut => {
            results.push(CheckResult::problem(
                id,
                GROUP,
                CheckStatus::Warn,
                format!(
                    "Could not check {noun} services: systemctl did not respond within {}s",
                    DEFAULT_TIMEOUT.as_secs()
                ),
                "",
                "systemctl hung while asking systemd for failed units and was stopped. systemd or \
the D-Bus message bus is not responding, often because the system is overloaded or a bus \
daemon is stuck. systemctl status dbus and the journal show more.",
            ));
        }
    }
}

fn count_units(out: &str) -> (i32, String) {
    let mut detail = Detail::new(DETAIL_CAP);
    let mut count = 0;
    for line in out.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        count += 1;
        if let Some(unit) = line.split_whitespace().next() {
            detail.append(unit);
        }
    }
    (count, detail.into_string())
}

/// Turn a systemctl (stdout, exit) into a Query. A timeout is its own status. A
/// non-zero (or absent) exit means the manager could not be queried: for the user scope there is no
/// user session, for the system scope no reachable system bus. Both map to
/// NoSession (a Skip) rather than a false "no failed services" OK. `systemctl
/// --failed` exits 0 even when units have failed, so a clean exit is parsed for
/// the unit list.
fn classify(exit: Exit, out: &str) -> Query {
    if exit == Exit::TimedOut {
        return Query {
            status: QueryStatus::TimedOut,
            count: 0,
            detail: String::new(),
        };
    }
    if exit != Exit::Code(0) {
        return Query {
            status: QueryStatus::NoSession,
            count: 0,
            detail: String::new(),
        };
    }
    let (count, detail) = count_units(out);
    Query {
        status: QueryStatus::Ok,
        count,
        detail,
    }
}

fn query_systemctl(scope: Scope) -> Query {
    if !is_executable_in_path("systemctl") {
        return Query {
            status: QueryStatus::Unavailable,
            count: 0,
            detail: String::new(),
        };
    }
    let args: &[&str] = match scope {
        Scope::System => &["--failed", "--no-legend", "--plain"],
        Scope::User => &["--user", "--failed", "--no-legend", "--plain"],
    };
    let c = run_capture("systemctl", args);
    classify(c.exit, &c.stdout)
}

/// Query one scope, preferring sd-bus when compiled in. Ok and NoSession are
/// authoritative and returned as-is; only a hard sd-bus error (Unavailable)
/// falls back to the systemctl backend.
fn query(scope: Scope) -> Query {
    #[cfg(feature = "libsystemd")]
    {
        let q = super::services_sdbus::query(scope);
        if q.status != QueryStatus::Unavailable {
            return q;
        }
    }
    query_systemctl(scope)
}

pub fn run(results: &mut Vec<CheckResult>, cfg: &Config) {
    if cfg.enabled("failed-system-services") {
        emit(results, Scope::System, &query(Scope::System));
    }
    if cfg.enabled("failed-user-services") {
        emit(results, Scope::User, &query(Scope::User));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last(r: &[CheckResult]) -> &CheckResult {
        r.last().unwrap()
    }

    #[test]
    fn emit_ok_zero() {
        let mut r = Vec::new();
        emit(
            &mut r,
            Scope::System,
            &Query {
                status: QueryStatus::Ok,
                count: 0,
                detail: String::new(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Ok);
        assert_eq!(last(&r).id, "failed-system-services");
        assert_eq!(last(&r).group, "Services");
        assert_eq!(last(&r).message, "No failed system services");

        emit(
            &mut r,
            Scope::User,
            &Query {
                status: QueryStatus::Ok,
                count: 0,
                detail: String::new(),
            },
        );
        assert_eq!(last(&r).message, "No failed user services");
    }

    #[test]
    fn emit_ok_counts_and_plural() {
        let mut r = Vec::new();
        emit(
            &mut r,
            Scope::System,
            &Query {
                status: QueryStatus::Ok,
                count: 3,
                detail: "a, b, c".into(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Warn);
        assert_eq!(last(&r).message, "3 failed system services");
        assert_eq!(last(&r).detail, "a, b, c");

        emit(
            &mut r,
            Scope::System,
            &Query {
                status: QueryStatus::Ok,
                count: 1,
                detail: "only".into(),
            },
        );
        assert_eq!(last(&r).message, "1 failed system service");

        emit(
            &mut r,
            Scope::User,
            &Query {
                status: QueryStatus::Ok,
                count: 1,
                detail: "only".into(),
            },
        );
        assert_eq!(last(&r).message, "1 failed user service");
    }

    #[test]
    fn failed_units_are_explained_per_scope() {
        let q = Query {
            status: QueryStatus::Ok,
            count: 1,
            detail: "x.service".into(),
        };
        let mut r = Vec::new();
        emit(&mut r, Scope::System, &q);
        emit(&mut r, Scope::User, &q);
        assert!(
            r[0].explain.contains("systemctl --failed"),
            "{}",
            r[0].explain
        );
        assert!(
            r[1].explain.contains("systemctl --user --failed"),
            "{}",
            r[1].explain
        );
    }

    #[test]
    fn emit_no_session_user() {
        let mut r = Vec::new();
        emit(
            &mut r,
            Scope::User,
            &Query {
                status: QueryStatus::NoSession,
                count: 0,
                detail: String::new(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Skip);
        assert_eq!(last(&r).message, "No systemd user session available");
    }

    #[test]
    fn emit_unavailable() {
        let mut r = Vec::new();
        emit(
            &mut r,
            Scope::System,
            &Query {
                status: QueryStatus::Unavailable,
                count: 0,
                detail: String::new(),
            },
        );
        emit(
            &mut r,
            Scope::User,
            &Query {
                status: QueryStatus::Unavailable,
                count: 0,
                detail: String::new(),
            },
        );
        assert!(r
            .iter()
            .all(|c| c.status == CheckStatus::Skip && c.message == "systemctl not available"));
    }

    #[test]
    fn count_units_collects_first_token() {
        let (n, detail) = count_units("a.service loaded failed\n\nb.service x y\n");
        assert_eq!(n, 2);
        assert_eq!(detail, "a.service, b.service");
    }

    #[test]
    fn emit_no_session_system() {
        let mut r = Vec::new();
        emit(
            &mut r,
            Scope::System,
            &Query {
                status: QueryStatus::NoSession,
                count: 0,
                detail: String::new(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Skip);
        assert_eq!(last(&r).message, "No system bus available");
    }

    #[test]
    fn classify_nonzero_exit_is_no_session() {
        // A non-zero systemctl exit means the manager/bus could not be queried
        // (no user session, or no reachable system bus). Either is a Skip, not
        // a false "no failed services" OK - including the system scope, which
        // previously ignored the exit code.
        let q = classify(Exit::Code(1), "");
        assert_eq!(q.status, QueryStatus::NoSession);
        assert_eq!(q.count, 0);

        let q = classify(Exit::Signaled, "");
        assert_eq!(q.status, QueryStatus::NoSession);
        let q = classify(Exit::SpawnFailed, "");
        assert_eq!(q.status, QueryStatus::NoSession);
    }

    #[test]
    fn classify_timeout_is_its_own_status() {
        let q = classify(Exit::TimedOut, "");
        assert_eq!(q.status, QueryStatus::TimedOut);
        assert_eq!(q.count, 0);
    }

    #[test]
    fn emit_timeout_is_an_explained_warning() {
        for (scope, noun) in [(Scope::System, "system"), (Scope::User, "user")] {
            let mut r = Vec::new();
            emit(
                &mut r,
                scope,
                &Query {
                    status: QueryStatus::TimedOut,
                    count: 0,
                    detail: String::new(),
                },
            );
            assert_eq!(last(&r).status, CheckStatus::Warn);
            assert_eq!(
                last(&r).message,
                format!("Could not check {noun} services: systemctl did not respond within 5s")
            );
            assert!(last(&r).explain.contains("D-Bus"), "{}", last(&r).explain);
        }
    }

    #[test]
    fn classify_zero_exit_counts_units() {
        let q = classify(Exit::Code(0), "a.service loaded failed\nb.service x y\n");
        assert_eq!(q.status, QueryStatus::Ok);
        assert_eq!(q.count, 2);
        assert_eq!(q.detail, "a.service, b.service");
    }
}
