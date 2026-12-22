//! Desktop checks: Wayland session, Hyprland socket, Hyprland config errors,
//! the retired Hyprland binds check (hypr), Waybar scripts (waybar), and the
//! desktop portal (portal).

pub(crate) mod hypr;
pub(crate) mod portal;
pub(crate) mod waybar;

use crate::config::Config;
use crate::model::{CheckResult, CheckStatus};
use crate::util::exec::{run_capture, Exit, DEFAULT_TIMEOUT};
use crate::util::fs::is_executable_in_path;
use crate::util::strings::floor_char_boundary;
use std::os::unix::fs::FileTypeExt;

const GROUP: &str = "Desktop";

/// Upper bound, in bytes, on the detail of the config-errors check.
const DETAIL_CAP: usize = 1024;

/// How many Hyprland config errors the detail lists before summarizing.
const MAX_LISTED_ERRORS: usize = 10;

/// True when any variable a graphical session or compositor exports is set.
fn graphical_env_present() -> bool {
    ["WAYLAND_DISPLAY", "DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

fn check_wayland(results: &mut Vec<CheckResult>) {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    // A scan from cron, SSH or a timer has no desktop to check; WARN there
    // would make `--strict` report degraded on every such run.
    if (session.is_empty() || session == "tty") && !graphical_env_present() {
        results.push(CheckResult::new(
            "wayland-session",
            GROUP,
            CheckStatus::Skip,
            "Not in a graphical session",
            "",
        ));
        return;
    }
    match std::env::var("XDG_SESSION_TYPE") {
        Ok(t) if t == "wayland" => {
            results.push(CheckResult::new(
                "wayland-session",
                GROUP,
                CheckStatus::Ok,
                "Wayland session detected",
                "",
            ));
        }
        Ok(t) if !t.is_empty() => {
            results.push(CheckResult::problem(
                "wayland-session",
                GROUP,
                CheckStatus::Warn,
                format!("Session type is '{t}' (not Wayland)"),
                "",
                "XDG_SESSION_TYPE says this is not a Wayland session, so Hyprland and \
Wayland-only tools do not run in it. This is expected on a text console, over SSH or in an X11 \
session; otherwise check how your display manager or login script starts the session.",
            ));
        }
        _ => {
            results.push(CheckResult::problem(
                "wayland-session",
                GROUP,
                CheckStatus::Warn,
                "XDG_SESSION_TYPE not set",
                "",
                "The session type is unknown because XDG_SESSION_TYPE is not set. It is \
normally set at login by systemd-logind or the display manager, and is often missing in cron \
jobs, containers, or when the compositor is started without a login session.",
            ));
        }
    }
}

fn check_hyprland_socket(results: &mut Vec<CheckResult>) {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    if sig.is_empty() {
        results.push(CheckResult::new(
            "hyprland-socket",
            GROUP,
            CheckStatus::Skip,
            "Hyprland not running (no instance signature)",
            "",
        ));
        return;
    }
    let xdg = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    if xdg.is_empty() {
        results.push(CheckResult::problem(
            "hyprland-socket",
            GROUP,
            CheckStatus::Warn,
            "XDG_RUNTIME_DIR not set",
            "",
            "Hyprland seems to be running, but XDG_RUNTIME_DIR is not set, so its socket \
cannot be located and tools such as hyprctl cannot reach it. The variable is normally set at \
login by systemd-logind and is often lost under sudo or in a stripped environment.",
        ));
        return;
    }
    let path = format!("{xdg}/hypr/{sig}/.socket.sock");
    match crate::util::fs::metadata(&path) {
        Ok(metadata) if metadata.file_type().is_socket() => results.push(CheckResult::new(
            "hyprland-socket", GROUP, CheckStatus::Ok, "Hyprland socket detected", "",
        )),
        Ok(_) => results.push(CheckResult::problem(
            "hyprland-socket", GROUP, CheckStatus::Warn, "Hyprland endpoint is not a socket", path,
            "The expected Hyprland IPC path exists but is not a Unix socket, so tools cannot use it to communicate with Hyprland. Check the instance signature and runtime directory.",
        )),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => results.push(CheckResult::problem(
            "hyprland-socket", GROUP, CheckStatus::Warn, "Hyprland socket not found", path,
            "HYPRLAND_INSTANCE_SIGNATURE is set, but its socket does not exist under \
XDG_RUNTIME_DIR, so hyprctl and other tools cannot talk to Hyprland. Hyprland may have exited \
and left the variable behind, or this shell belongs to another user or Hyprland instance.",
        )),
        Err(err) => results.push(CheckResult::problem(
            "hyprland-socket", GROUP, CheckStatus::Warn, "Could not inspect Hyprland socket", format!("{path}: {err}"),
            "The Hyprland IPC path could not be inspected, so its type is unknown. Check access to the runtime directory and the instance signature.",
        )),
    }
}

const CONFIG_ERRORS: &str = "hyprland-config-errors";

fn check_hyprland_config_errors(results: &mut Vec<CheckResult>) {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").unwrap_or_default();
    if sig.is_empty() {
        results.push(CheckResult::new(
            CONFIG_ERRORS,
            GROUP,
            CheckStatus::Skip,
            "Hyprland config errors not checked (Hyprland not running)",
            "",
        ));
        return;
    }
    if !is_executable_in_path("hyprctl") {
        results.push(CheckResult::new(
            CONFIG_ERRORS,
            GROUP,
            CheckStatus::Skip,
            "Hyprland config errors not checked (hyprctl not found)",
            "",
        ));
        return;
    }
    let c = run_capture("hyprctl", &["configerrors"]);
    if let Some(result) = super::unexpected_query_failure(
        CONFIG_ERRORS,
        GROUP,
        "Could not check Hyprland config",
        "hyprctl",
        c.exit,
        &c.stdout,
        &c.stderr,
    ) {
        results.push(result);
    } else {
        results.push(classify_config_errors(c.exit, &c.stdout));
    }
}

/// Turn the outcome of `hyprctl configerrors` into a result. Hyprland prints
/// one error per line, and only blank lines when the config is clean.
fn classify_config_errors(exit: Exit, stdout: &str) -> CheckResult {
    if let Some(reason) = exit.incomplete_output() {
        return super::incomplete_tool_result(
            CONFIG_ERRORS,
            GROUP,
            "Could not check Hyprland config",
            "hyprctl",
            reason,
        );
    }
    match exit {
        Exit::Code(0) => {}
        Exit::TimedOut => {
            return CheckResult::problem(
                CONFIG_ERRORS,
                GROUP,
                CheckStatus::Warn,
                format!(
                    "Could not check Hyprland config: hyprctl did not respond within {}s",
                    DEFAULT_TIMEOUT.as_secs()
                ),
                "",
                "hyprctl was started but Hyprland did not answer it in time, so its config \
errors could not be read. The compositor may be frozen or busy, or something is holding its IPC \
socket. The hyprctl configerrors command is the tool that lists the errors once Hyprland answers again.",
            );
        }
        // The stale or foreign socket case is already reported by
        // hyprland-socket, so it is not reported a second time here.
        _ => {
            return CheckResult::new(
                CONFIG_ERRORS,
                GROUP,
                CheckStatus::Skip,
                "Hyprland config errors not checked (hyprctl could not reach Hyprland)",
                "",
            );
        }
    }

    let errors: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if errors.is_empty() {
        return CheckResult::new(
            CONFIG_ERRORS,
            GROUP,
            CheckStatus::Ok,
            "No Hyprland config errors",
            "",
        );
    }

    let n = errors.len();
    let noun = if n == 1 { "error" } else { "errors" };
    CheckResult::problem(
        CONFIG_ERRORS,
        GROUP,
        CheckStatus::Fail,
        format!("Hyprland config has {n} {noun}"),
        error_detail(&errors),
        "Hyprland found errors while parsing its config. Each failing line is ignored, so the \
settings, binds or rules it defines are not in effect, and Hyprland shows a red error banner \
until they are fixed. Correct each file at the reported line: Hyprland reloads its config when a \
config file is saved, unless misc:disable_autoreload is set, in which case it reloads only on request.",
    )
}

/// One error per line, at most [`MAX_LISTED_ERRORS`] of them, the whole text
/// bounded by [`DETAIL_CAP`] bytes.
fn error_detail(errors: &[&str]) -> String {
    let mut lines: Vec<String> = errors
        .iter()
        .take(MAX_LISTED_ERRORS)
        .map(|e| e.to_string())
        .collect();
    if errors.len() > MAX_LISTED_ERRORS {
        lines.push(format!("... and {} more", errors.len() - MAX_LISTED_ERRORS));
    }
    let detail = lines.join("\n");
    detail[..floor_char_boundary(&detail, DETAIL_CAP)].to_string()
}

pub fn run(results: &mut Vec<CheckResult>, cfg: &Config) {
    if cfg.enabled("wayland-session") {
        check_wayland(results);
    }
    if cfg.enabled("hyprland-socket") {
        check_hyprland_socket(results);
    }
    if cfg.enabled("hyprland-config-errors") {
        check_hyprland_config_errors(results);
    }
    if cfg.enabled("hyprland-binds") {
        hypr::check_binds(results);
    }
    if cfg.enabled("waybar-scripts") {
        waybar::check_scripts(results);
    }
    if cfg.enabled("xdg-portal") {
        portal::check_portal(results);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run `f` with the given environment variables set (None = unset),
    /// restoring the previous values afterwards.
    fn with_env(
        vars: &[(&str, Option<&str>)],
        f: impl FnOnce() -> Vec<CheckResult>,
    ) -> Vec<CheckResult> {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let saved: Vec<_> = vars
            .iter()
            .map(|(k, _)| (*k, std::env::var_os(k)))
            .collect();
        for (k, v) in vars {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        let out = f();
        for (k, v) in saved {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
        out
    }

    fn wayland(value: Option<&str>) -> CheckResult {
        with_env(&[("XDG_SESSION_TYPE", value)], || {
            let mut r = Vec::new();
            check_wayland(&mut r);
            r
        })
        .remove(0)
    }

    fn socket(runtime_dir: Option<&str>) -> CheckResult {
        with_env(
            &[
                ("HYPRLAND_INSTANCE_SIGNATURE", Some("osd_test_sig")),
                ("XDG_RUNTIME_DIR", runtime_dir),
            ],
            || {
                let mut r = Vec::new();
                check_hyprland_socket(&mut r);
                r
            },
        )
        .remove(0)
    }

    fn wayland_with(session: Option<&str>, graphical: &[&str]) -> CheckResult {
        let mut vars = vec![
            ("XDG_SESSION_TYPE", session),
            ("WAYLAND_DISPLAY", None),
            ("DISPLAY", None),
            ("HYPRLAND_INSTANCE_SIGNATURE", None),
        ];
        for (k, v) in vars.iter_mut() {
            if graphical.contains(k) {
                *v = Some(":1");
            }
        }
        with_env(&vars, || {
            let mut r = Vec::new();
            check_wayland(&mut r);
            r
        })
        .remove(0)
    }

    #[test]
    fn no_session_variables_skips_wayland_check() {
        // Cron, SSH and timer scans: nothing graphical is set.
        for session in [None, Some(""), Some("tty")] {
            let r = wayland_with(session, &[]);
            assert_eq!(r.status, CheckStatus::Skip, "{session:?}");
            assert_eq!(r.message, "Not in a graphical session");
        }
    }

    #[test]
    fn unset_session_with_a_graphical_variable_still_warns() {
        for var in ["WAYLAND_DISPLAY", "DISPLAY", "HYPRLAND_INSTANCE_SIGNATURE"] {
            let r = wayland_with(None, &[var]);
            assert_eq!(r.status, CheckStatus::Warn, "{var}");
            assert_eq!(r.message, "XDG_SESSION_TYPE not set");
        }
        assert_eq!(
            wayland_with(Some("tty"), &["DISPLAY"]).status,
            CheckStatus::Warn
        );
    }

    #[test]
    fn x11_session_without_other_variables_warns() {
        assert_eq!(wayland_with(Some("x11"), &[]).status, CheckStatus::Warn);
    }

    #[test]
    fn wayland_situations_are_explained() {
        assert_eq!(wayland(Some("wayland")).explain, "");
        let x11 = wayland(Some("x11"));
        let unset = wayland_with(None, &["WAYLAND_DISPLAY"]);
        assert_eq!(
            (x11.status, unset.status),
            (CheckStatus::Warn, CheckStatus::Warn)
        );
        assert!(!x11.explain.is_empty() && !unset.explain.is_empty());
        assert_ne!(x11.explain, unset.explain);
    }

    #[test]
    fn socket_situations_are_explained() {
        let no_runtime = socket(None);
        let missing = socket(Some("/nonexistent/osd_runtime"));
        assert_eq!(no_runtime.message, "XDG_RUNTIME_DIR not set");
        assert_eq!(missing.message, "Hyprland socket not found");
        assert_eq!(
            (no_runtime.status, missing.status),
            (CheckStatus::Warn, CheckStatus::Warn)
        );
        assert_ne!(no_runtime.explain, missing.explain);
        assert!(!missing.explain.is_empty());
    }

    fn errors_with(exit: Exit, stdout: &str) -> CheckResult {
        classify_config_errors(exit, stdout)
    }

    #[test]
    fn blank_configerrors_output_is_ok() {
        // What Hyprland prints when the config is clean: empty lines.
        let r = errors_with(Exit::Code(0), "\n\n");
        assert_eq!(r.id, "hyprland-config-errors");
        assert_eq!(r.status, CheckStatus::Ok);
        assert_eq!(r.message, "No Hyprland config errors");
        assert_eq!(r.detail, "");
    }

    #[test]
    fn each_error_line_is_listed() {
        let out = "Config error in file /h/a.conf at line 3: bad\n  \nConfig error in file /h/b.conf at line 9: worse  \n";
        let r = errors_with(Exit::Code(0), out);
        assert_eq!(r.status, CheckStatus::Fail);
        assert_eq!(r.message, "Hyprland config has 2 errors");
        assert_eq!(
            r.detail,
            "Config error in file /h/a.conf at line 3: bad\nConfig error in file /h/b.conf at line 9: worse"
        );
        assert!(!r.explain.is_empty());
        assert!(!r.explain.contains('\''), "{}", r.explain);

        let one = errors_with(Exit::Code(0), "oops\n");
        assert_eq!(one.message, "Hyprland config has 1 error");
    }

    #[test]
    fn long_error_lists_are_capped() {
        let out: String = (1..=13).map(|i| format!("error {i}\n")).collect();
        let r = errors_with(Exit::Code(0), &out);
        assert_eq!(r.message, "Hyprland config has 13 errors");
        let lines: Vec<&str> = r.detail.lines().collect();
        assert_eq!(lines.len(), 11);
        assert_eq!(lines[9], "error 10");
        assert_eq!(lines[10], "... and 3 more");
    }

    #[test]
    fn huge_error_lines_keep_detail_bounded() {
        let out = format!("{}\n{}\n", "x".repeat(5000), "y".repeat(5000));
        let r = errors_with(Exit::Code(0), &out);
        assert_eq!(r.status, CheckStatus::Fail);
        assert!(r.detail.len() <= DETAIL_CAP, "{}", r.detail.len());
    }

    #[test]
    fn hung_hyprctl_is_a_warning() {
        let r = errors_with(Exit::TimedOut, "");
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(
            r.message,
            "Could not check Hyprland config: hyprctl did not respond within 5s"
        );
        assert!(!r.explain.is_empty());
        assert!(!r.explain.contains('\''), "{}", r.explain);
    }

    #[test]
    fn unreachable_hyprland_is_skipped() {
        for exit in [Exit::Code(4), Exit::Signaled, Exit::SpawnFailed] {
            let r = errors_with(
                exit,
                "Couldn't connect to /run/user/1000/hypr/x/.socket.sock. (4)",
            );
            assert_eq!(r.status, CheckStatus::Skip, "{exit:?}");
            assert_eq!(
                r.message,
                "Hyprland config errors not checked (hyprctl could not reach Hyprland)"
            );
        }
    }

    #[test]
    fn config_errors_skip_without_hyprland() {
        let r = with_env(&[("HYPRLAND_INSTANCE_SIGNATURE", None)], || {
            let mut r = Vec::new();
            check_hyprland_config_errors(&mut r);
            r
        })
        .remove(0);
        assert_eq!(r.status, CheckStatus::Skip);
        assert_eq!(
            r.message,
            "Hyprland config errors not checked (Hyprland not running)"
        );
    }
}
