//! Services checks: failed system/user units, and the PipeWire audio stack.
//!
//! The failed-unit lookup sits behind a small backend seam. `query_systemctl`
//! runs `systemctl --failed` with a fixed argument list. When
//! built with the `libsystemd` feature, `services_sdbus::query` asks the
//! systemd manager directly over D-Bus and is tried first, falling back to
//! systemctl only on a hard bus error. `emit` turns either backend's result
//! into the check output, so both share wording.
//!
//! audio-stack asks the user manager for the state of the PipeWire units
//! with `systemctl --user show`, in both builds.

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
    QueryFailed,
    IncompleteOutput(&'static str),
    Unavailable,
    /// The query did not answer within the subprocess time limit: systemctl was
    /// killed, or the sd-bus worker was abandoned.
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
        QueryStatus::IncompleteOutput(reason) => results.push(super::incomplete_tool_result(
            id,
            GROUP,
            &format!("Could not check {noun} services"),
            "systemctl",
            reason,
        )),
        QueryStatus::QueryFailed => {
            results.push(CheckResult::problem(id, GROUP, CheckStatus::Warn, format!("Could not check {noun} services"), &q.detail,
                "The query failed unexpectedly, so this check could not determine the current state. Check the diagnostic and the service or session logs for the cause."));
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

/// Classify output after unexpected failures have been handled by the caller.
/// `systemctl --failed` exits 0 even when units have failed.
fn classify(exit: Exit, out: &str) -> Query {
    if exit == Exit::TimedOut {
        return Query {
            status: QueryStatus::TimedOut,
            count: 0,
            detail: String::new(),
        };
    }
    if let Some(reason) = exit.incomplete_output() {
        return Query {
            status: QueryStatus::IncompleteOutput(reason),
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
    let id = match scope {
        Scope::System => "failed-system-services",
        Scope::User => "failed-user-services",
    };
    let noun = match scope {
        Scope::System => "system",
        Scope::User => "user",
    };
    if let Some(result) = super::unexpected_query_failure(
        id,
        GROUP,
        &format!("Could not check {noun} services"),
        "systemctl",
        c.exit,
        &c.stdout,
        &c.stderr,
    ) {
        return Query {
            status: QueryStatus::QueryFailed,
            count: 0,
            detail: format!("{}; {}", result.message, result.detail),
        };
    }
    classify(c.exit, &c.stdout)
}

/// Query one scope, preferring sd-bus when compiled in. Ok and NoSession are
/// authoritative and returned as-is, and so is TimedOut (a fallback would
/// double the wait past the per-scope limit); only a hard sd-bus error
/// (Unavailable) falls back to the systemctl backend.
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

const AUDIO_ID: &str = "audio-stack";

/// The units audio-stack asks the user manager about.
const AUDIO_UNITS: [&str; 5] = [
    "pipewire.socket",
    "pipewire.service",
    "wireplumber.service",
    "pipewire-pulse.socket",
    "pipewire-pulse.service",
];

/// ActiveState values of a unit that is up.
const RUNNING: [&str; 3] = ["active", "reloading", "refreshing"];

const EXPLAIN_AUDIO_DOWN: &str = "PipeWire plays and records sound, WirePlumber connects it to \
your audio devices, and pipewire-pulse serves apps that use the PulseAudio interface. When one \
of them is not running, apps have no sound or see no devices. The status and user journal of \
each listed unit show why it stopped; a unit that is not installed or not enabled for your user \
never starts.";

const EXPLAIN_AUDIO_TIMEOUT: &str = "systemctl hung while asking the systemd user manager about \
the audio services and was stopped. The user manager or the D-Bus session bus is not \
responding, often because the system is overloaded or a session daemon is stuck.";

/// One unit's block in `systemctl show --property=...` output. A property
/// that was not asked for stays empty.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct UnitState {
    id: String,
    /// LoadState: `loaded`, `not-found`, `masked`, ...
    pub(crate) load: String,
    /// ActiveState: `active`, `inactive`, `failed`, `activating`, ...
    pub(crate) active: String,
    /// ConditionResult: `yes` or `no` for the last start attempt.
    condition_result: String,
    /// ConditionTimestampMonotonic: `0` until a start was attempted.
    condition_timestamp: String,
}

impl UnitState {
    fn running(&self) -> bool {
        RUNNING.contains(&self.active.as_str())
    }

    /// Whether systemd tried to start the unit and skipped it because a
    /// start condition (such as `ConditionEnvironment=`) was not met.
    pub(crate) fn condition_failed(&self) -> bool {
        self.condition_result == "no" && !matches!(self.condition_timestamp.as_str(), "" | "0")
    }
}

/// Parse `systemctl show` output: one block of KEY=VALUE lines per unit,
/// blocks separated by blank lines. Keys it does not know are ignored.
pub(crate) fn parse_show(out: &str) -> Vec<UnitState> {
    let mut units = Vec::new();
    let mut cur = UnitState::default();
    let mut in_block = false;
    for line in out.lines() {
        let line = line.trim_end();
        if line.is_empty() {
            if in_block {
                units.push(std::mem::take(&mut cur));
                in_block = false;
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        in_block = true;
        match key {
            "Id" => cur.id = value.to_string(),
            "LoadState" => cur.load = value.to_string(),
            "ActiveState" => cur.active = value.to_string(),
            "ConditionResult" => cur.condition_result = value.to_string(),
            "ConditionTimestampMonotonic" => cur.condition_timestamp = value.to_string(),
            _ => {}
        }
    }
    if in_block {
        units.push(cur);
    }
    units
}

/// The block of the unit named `id`, if systemctl reported one.
pub(crate) fn find_unit<'a>(units: &'a [UnitState], id: &str) -> Option<&'a UnitState> {
    units.iter().find(|u| u.id == id)
}

/// Why one unit is a problem, or None when it is running or idle by design.
/// `on_demand` means the unit may be inactive because something starts it
/// when needed: its socket is listening, or the service it is bound to is
/// idle.
fn unit_problem(unit: Option<&UnitState>, on_demand: bool) -> Option<String> {
    let Some(u) = unit else {
        return Some("not reported".to_string());
    };
    if u.load == "not-found" {
        return Some("not installed".to_string());
    }
    if u.load != "loaded" {
        return Some(u.load.clone());
    }
    if u.running() || (on_demand && u.active == "inactive") {
        return None;
    }
    Some(u.active.clone())
}

/// The audio-stack row for the outcome of `systemctl --user show` on
/// [`AUDIO_UNITS`]: None when systemctl is not installed, else its exit and
/// stdout.
fn audio_result(systemctl: Option<(Exit, &str)>) -> CheckResult {
    let skip = |message: &str| CheckResult::new(AUDIO_ID, GROUP, CheckStatus::Skip, message, "");
    let Some((exit, stdout)) = systemctl else {
        return skip("systemctl not available");
    };
    if let Some(reason) = exit.incomplete_output() {
        return super::incomplete_tool_result(
            AUDIO_ID,
            GROUP,
            "Could not check audio services",
            "systemctl",
            reason,
        );
    }
    match exit {
        Exit::Code(0) => {}
        Exit::TimedOut => {
            return CheckResult::problem(
                AUDIO_ID,
                GROUP,
                CheckStatus::Warn,
                format!(
                    "Could not check audio services: systemctl did not respond within {}s",
                    DEFAULT_TIMEOUT.as_secs()
                ),
                "",
                EXPLAIN_AUDIO_TIMEOUT,
            );
        }
        _ => return skip("No systemd user session available"),
    }
    let units = parse_show(stdout);
    let unit = |id: &str| find_unit(&units, id);
    let running = |u: Option<&UnitState>| u.is_some_and(UnitState::running);
    if unit("pipewire.service").is_none_or(|u| u.load == "not-found") {
        return skip("PipeWire not installed");
    }
    let pipewire_up = running(unit("pipewire.service"));
    let mut problems: Vec<String> = Vec::new();
    let mut check = |id: &str, on_demand: bool| {
        if let Some(why) = unit_problem(unit(id), on_demand) {
            problems.push(format!("{id} ({why})"));
        }
    };
    check("pipewire.service", running(unit("pipewire.socket")));
    // WirePlumber is bound to PipeWire: it is idle whenever PipeWire is.
    check("wireplumber.service", !pipewire_up);
    // pipewire-pulse is optional: only checked when it is installed.
    if unit("pipewire-pulse.service").is_some_and(|u| u.load != "not-found") {
        check(
            "pipewire-pulse.service",
            running(unit("pipewire-pulse.socket")),
        );
    }
    if problems.is_empty() {
        let message = if pipewire_up {
            "PipeWire and WirePlumber are running"
        } else {
            "PipeWire is idle and starts on first use"
        };
        return CheckResult::new(AUDIO_ID, GROUP, CheckStatus::Ok, message, "");
    }
    let n = problems.len();
    let plural = if n == 1 { "" } else { "s" };
    CheckResult::problem(
        AUDIO_ID,
        GROUP,
        CheckStatus::Warn,
        format!("{n} audio service{plural} not running"),
        problems.join(", "),
        EXPLAIN_AUDIO_DOWN,
    )
}

fn check_audio(results: &mut Vec<CheckResult>) {
    if !is_executable_in_path("systemctl") {
        results.push(audio_result(None));
        return;
    }
    let mut args = vec!["--user", "show", "--property=Id,LoadState,ActiveState"];
    args.extend(AUDIO_UNITS);
    let c = run_capture("systemctl", &args);
    if let Some(result) = super::unexpected_query_failure(
        AUDIO_ID,
        GROUP,
        "Could not check audio services",
        "systemctl",
        c.exit,
        &c.stdout,
        &c.stderr,
    ) {
        results.push(result);
    } else {
        results.push(audio_result(Some((c.exit, &c.stdout))));
    }
}

pub fn run(results: &mut Vec<CheckResult>, cfg: &Config) {
    if cfg.enabled("failed-system-services") {
        emit(results, Scope::System, &query(Scope::System));
    }
    if cfg.enabled("failed-user-services") {
        emit(results, Scope::User, &query(Scope::User));
    }
    if cfg.enabled("audio-stack") {
        check_audio(results);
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
        // Unexpected failures are handled before this classifier is called.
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

    /// `systemctl --user show --property=Id,LoadState,ActiveState` on
    /// AUDIO_UNITS, as read on an Arch/Hyprland desktop with sound working.
    const AUDIO_ALL_RUNNING: &str = "Id=pipewire.socket\nLoadState=loaded\nActiveState=active\n\n\
Id=pipewire.service\nLoadState=loaded\nActiveState=active\n\n\
Id=wireplumber.service\nLoadState=loaded\nActiveState=active\n\n\
Id=pipewire-pulse.socket\nLoadState=loaded\nActiveState=active\n\n\
Id=pipewire-pulse.service\nLoadState=loaded\nActiveState=active\n";

    /// AUDIO_ALL_RUNNING with the (LoadState, ActiveState) of `unit` replaced.
    fn audio_with(changes: &[(&str, &str, &str)]) -> String {
        let mut out = AUDIO_ALL_RUNNING.to_string();
        for (unit, load, active) in changes {
            out = out.replace(
                &format!("Id={unit}\nLoadState=loaded\nActiveState=active"),
                &format!("Id={unit}\nLoadState={load}\nActiveState={active}"),
            );
        }
        out
    }

    fn audio(stdout: &str) -> CheckResult {
        audio_result(Some((Exit::Code(0), stdout)))
    }

    #[test]
    fn parse_show_reads_each_block() {
        let units = parse_show("Id=a.service\nLoadState=loaded\nActiveState=failed\nSubState=x\n\nId=b.socket\nLoadState=not-found\nActiveState=inactive");
        assert_eq!(units.len(), 2);
        assert_eq!(
            (
                units[0].id.as_str(),
                units[0].load.as_str(),
                units[0].active.as_str()
            ),
            ("a.service", "loaded", "failed")
        );
        assert_eq!(
            (
                units[1].id.as_str(),
                units[1].load.as_str(),
                units[1].active.as_str()
            ),
            ("b.socket", "not-found", "inactive")
        );
    }

    #[test]
    fn parse_show_reads_start_conditions() {
        // As systemctl shows a unit skipped by ConditionEnvironment=, one
        // never started, and one that started.
        let units = parse_show(
            "Id=a.service\nLoadState=loaded\nActiveState=inactive\nConditionResult=no\nConditionTimestampMonotonic=9123456\n\n\
Id=b.service\nLoadState=loaded\nActiveState=inactive\nConditionResult=no\nConditionTimestampMonotonic=0\n\n\
Id=c.service\nLoadState=loaded\nActiveState=active\nConditionResult=yes\nConditionTimestampMonotonic=22380776\n",
        );
        let failed: Vec<bool> = units.iter().map(UnitState::condition_failed).collect();
        assert_eq!(failed, [true, false, false]);
    }

    #[test]
    fn audio_ok_when_the_stack_runs() {
        let r = audio(AUDIO_ALL_RUNNING);
        assert_eq!(r.id, "audio-stack");
        assert_eq!(r.group, "Services");
        assert_eq!((r.status, r.explain), (CheckStatus::Ok, ""));
        assert_eq!(r.message, "PipeWire and WirePlumber are running");
        assert_eq!(r.detail, "");
    }

    #[test]
    fn audio_ok_when_pipewire_waits_on_its_socket() {
        // Socket activation: nothing has asked for sound yet, so the services
        // are inactive while their sockets listen.
        let r = audio(&audio_with(&[
            ("pipewire.service", "loaded", "inactive"),
            ("wireplumber.service", "loaded", "inactive"),
            ("pipewire-pulse.service", "loaded", "inactive"),
        ]));
        assert_eq!((r.status, r.explain), (CheckStatus::Ok, ""));
        assert_eq!(r.message, "PipeWire is idle and starts on first use");
    }

    #[test]
    fn audio_warns_with_each_unit_not_running() {
        let one = audio(&audio_with(&[("wireplumber.service", "loaded", "failed")]));
        assert_eq!(one.status, CheckStatus::Warn);
        assert_eq!(one.message, "1 audio service not running");
        assert_eq!(one.detail, "wireplumber.service (failed)");
        assert!(one.explain.contains("WirePlumber"), "{}", one.explain);

        // No socket listening and no session manager installed.
        let two = audio(&audio_with(&[
            ("pipewire.socket", "loaded", "inactive"),
            ("pipewire.service", "loaded", "inactive"),
            ("wireplumber.service", "not-found", "inactive"),
        ]));
        assert_eq!(two.status, CheckStatus::Warn);
        assert_eq!(two.message, "2 audio services not running");
        assert_eq!(
            two.detail,
            "pipewire.service (inactive), wireplumber.service (not installed)"
        );
        assert_eq!(one.explain, two.explain);

        // A crash-looping service sits in "activating" between restarts.
        let looping = audio(&audio_with(&[("pipewire.service", "loaded", "activating")]));
        assert_eq!(looping.detail, "pipewire.service (activating)");

        // Masked: systemd will not start it, even though PipeWire waits on
        // its socket and would otherwise excuse it.
        let masked = audio(&audio_with(&[
            ("pipewire.service", "loaded", "inactive"),
            ("wireplumber.service", "masked", "inactive"),
        ]));
        assert_eq!(masked.status, CheckStatus::Warn);
        assert_eq!(masked.message, "1 audio service not running");
        assert_eq!(masked.detail, "wireplumber.service (masked)");
    }

    #[test]
    fn audio_checks_pipewire_pulse_only_when_installed() {
        let absent = audio(&audio_with(&[
            ("pipewire-pulse.socket", "not-found", "inactive"),
            ("pipewire-pulse.service", "not-found", "inactive"),
        ]));
        assert_eq!(absent.status, CheckStatus::Ok);
        let failed = audio(&audio_with(&[(
            "pipewire-pulse.service",
            "loaded",
            "failed",
        )]));
        assert_eq!(failed.status, CheckStatus::Warn);
        assert_eq!(failed.detail, "pipewire-pulse.service (failed)");
    }

    #[test]
    fn audio_skips_when_it_does_not_apply() {
        let no_pipewire = audio(&audio_with(&[
            ("pipewire.socket", "not-found", "inactive"),
            ("pipewire.service", "not-found", "inactive"),
        ]));
        let no_session = audio_result(Some((Exit::Code(1), "")));
        let no_systemctl = audio_result(None);
        for (r, message) in [
            (no_pipewire, "PipeWire not installed"),
            (no_session, "No systemd user session available"),
            (no_systemctl, "systemctl not available"),
        ] {
            assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
            assert_eq!(r.message, message);
        }
    }

    #[test]
    fn audio_timeout_is_an_explained_warning() {
        let r = audio_result(Some((Exit::TimedOut, "")));
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(
            r.message,
            "Could not check audio services: systemctl did not respond within 5s"
        );
        assert!(r.explain.contains("user manager"), "{}", r.explain);
        assert_ne!(
            r.explain,
            audio(&audio_with(&[("wireplumber.service", "loaded", "failed")])).explain
        );
    }
}
