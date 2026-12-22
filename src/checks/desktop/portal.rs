//! xdg-portal: the desktop portal service, and its Hyprland backend under
//! Hyprland, can serve apps. Only the systemd user manager is asked: talking
//! to a portal over D-Bus would start it, and osdoctor changes nothing.

use crate::checks::services::{find_unit, parse_show, UnitState};
use crate::model::{CheckResult, CheckStatus};
use crate::util::exec::{run_capture, Exit, DEFAULT_TIMEOUT};
use crate::util::fs::{is_executable_in_path, read_file};

const ID: &str = "xdg-portal";
const GROUP: &str = "Desktop";
const PORTAL: &str = "xdg-desktop-portal.service";
const HYPRLAND_PORTAL: &str = "xdg-desktop-portal-hyprland.service";

/// Where portal backends install their `*.portal` files.
const PORTALS_DIR: &str = "/usr/share/xdg-desktop-portal/portals";
const FILE_CHOOSER: &str = "org.freedesktop.impl.portal.FileChooser";
/// Bounds for reading the directory: a real one holds a handful of small files.
const MAX_PORTAL_FILES: usize = 64;
const MAX_PORTAL_FILE_BYTES: usize = 16 * 1024;

const EXPLAIN_UNAVAILABLE: &str = "Desktop portals let apps share the screen, take screenshots \
and open file pickers through the compositor. Without xdg-desktop-portal, browsers and \
sandboxed apps such as Flatpaks cannot use any portal, and without xdg-desktop-portal-hyprland \
under Hyprland, screen sharing and screenshots fail. The package is not installed, or its \
service is masked.";

const EXPLAIN_NO_FILE_CHOOSER: &str = "Open and save dialogs in browsers and sandboxed apps such \
as Flatpaks come from a portal backend that offers FileChooser. The Hyprland backend does not: \
it covers screen sharing and screenshots only. Under Hyprland the file chooser usually comes \
from xdg-desktop-portal-gtk, and no installed backend declares it, so file dialogs fail.";

const EXPLAIN_FAILED: &str = "A desktop portal service started and then stopped with an \
error, so screen sharing and file pickers fail until it runs again. Its status and the user \
journal show why; portals often fail when they start before the compositor has exported \
WAYLAND_DISPLAY to the systemd user environment.";

const EXPLAIN_CONDITION: &str = "systemd was asked to start a portal service but skipped it \
because a start condition was not met. For xdg-desktop-portal-hyprland the condition is that \
WAYLAND_DISPLAY is set in the systemd user environment, which the session normally exports when \
Hyprland starts; until it is, screen sharing does not work.";

const EXPLAIN_TIMEOUT: &str = "systemctl hung while asking the systemd user manager about the \
portal services and was stopped. The user manager or the D-Bus session bus is not responding, \
often because the system is overloaded or a session daemon is stuck.";

/// Whether an installed `*.portal` file in `dir` lists FileChooser in its
/// `Interfaces=`, or None when the directory cannot be read (then nothing is
/// known and nothing is blamed). Files are only read: no portal is called,
/// since a D-Bus call would start it.
fn file_chooser_installed(dir: &str) -> Option<bool> {
    let listed = dir.to_owned();
    let mut files = crate::util::fs::probe(dir, move || {
        Ok(std::fs::read_dir(listed)?
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".portal"))
            .take(MAX_PORTAL_FILES)
            .collect::<Vec<_>>())
    })
    .ok()?;
    files.sort_by_key(|e| e.file_name());
    Some(files.iter().any(|e| {
        let text = read_file(&e.path().to_string_lossy(), MAX_PORTAL_FILE_BYTES);
        text.is_some_and(|t| {
            t.lines()
                .filter_map(|l| l.trim().strip_prefix("Interfaces="))
                .any(|v| v.split(';').any(|i| i.trim() == FILE_CHOOSER))
        })
    }))
}

/// What is wrong with one portal unit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Problem {
    /// Not installed, masked, or otherwise not loadable.
    Unavailable,
    Failed,
    /// systemd skipped its start because a condition was not met.
    ConditionUnmet,
}

/// What is wrong with `unit`, or None when it runs or can be started on
/// demand (D-Bus starts a portal the first time an app asks for it).
fn problem(unit: Option<&UnitState>) -> Option<Problem> {
    let Some(u) = unit else {
        return Some(Problem::Unavailable);
    };
    if u.load != "loaded" {
        return Some(Problem::Unavailable);
    }
    if u.active == "failed" {
        return Some(Problem::Failed);
    }
    if u.active == "inactive" && u.condition_failed() {
        return Some(Problem::ConditionUnmet);
    }
    None
}

/// The state shown in the detail for a unit with `p`.
fn state(unit: Option<&UnitState>, p: Problem) -> String {
    match p {
        Problem::Unavailable => match unit {
            Some(u) if u.load != "not-found" => u.load.clone(),
            _ => "not installed".to_string(),
        },
        Problem::Failed => "failed".to_string(),
        Problem::ConditionUnmet => "condition not met".to_string(),
    }
}

/// The xdg-portal row. `graphical` is true in a Wayland or X11 session,
/// `hyprland` under Hyprland; `systemctl` is None when systemctl is not
/// installed, else the exit and stdout of `systemctl --user show` on both
/// portal units. `file_chooser` is `file_chooser_installed`'s answer, read
/// only under Hyprland.
fn portal_result(
    graphical: bool,
    hyprland: bool,
    systemctl: Option<(Exit, &str)>,
    file_chooser: Option<bool>,
) -> CheckResult {
    let skip = |message: &str| CheckResult::new(ID, GROUP, CheckStatus::Skip, message, "");
    if !graphical && !hyprland {
        return skip("Portals not checked (no graphical session)");
    }
    let Some((exit, stdout)) = systemctl else {
        return skip("systemctl not available");
    };
    if let Some(reason) = exit.incomplete_output() {
        return super::super::incomplete_tool_result(
            ID,
            GROUP,
            "Could not check portals",
            "systemctl",
            reason,
        );
    }
    match exit {
        Exit::Code(0) => {}
        Exit::TimedOut => {
            return CheckResult::problem(
                ID,
                GROUP,
                CheckStatus::Warn,
                format!(
                    "Could not check portals: systemctl did not respond within {}s",
                    DEFAULT_TIMEOUT.as_secs()
                ),
                "",
                EXPLAIN_TIMEOUT,
            );
        }
        _ => return skip("No systemd user session available"),
    }
    let units = parse_show(stdout);
    let mut wanted = vec![(PORTAL, "xdg-desktop-portal")];
    if hyprland {
        wanted.push((HYPRLAND_PORTAL, "xdg-desktop-portal-hyprland"));
    }
    let found: Vec<(&str, &str, Problem)> = wanted
        .into_iter()
        .filter_map(|(unit, name)| problem(find_unit(&units, unit)).map(|p| (unit, name, p)))
        .collect();
    let Some(&(_, name, first)) = found.first() else {
        if hyprland && file_chooser == Some(false) {
            return CheckResult::problem(
                ID,
                GROUP,
                CheckStatus::Warn,
                "No desktop portal provides a file chooser",
                PORTALS_DIR,
                EXPLAIN_NO_FILE_CHOOSER,
            );
        }
        let message = if hyprland {
            "xdg-desktop-portal and its Hyprland backend are ready"
        } else {
            "xdg-desktop-portal is ready"
        };
        return CheckResult::new(ID, GROUP, CheckStatus::Ok, message, "");
    };
    // Outside Hyprland the portal is an optional component.
    if !hyprland && first == Problem::Unavailable {
        return skip("xdg-desktop-portal not available");
    }
    let (message, explain) = match first {
        Problem::Unavailable => (format!("{name} is not available"), EXPLAIN_UNAVAILABLE),
        Problem::Failed => (format!("{name} has failed"), EXPLAIN_FAILED),
        Problem::ConditionUnmet => (
            format!("{name} was not started: a start condition was not met"),
            EXPLAIN_CONDITION,
        ),
    };
    let detail: Vec<String> = found
        .iter()
        .map(|&(unit, _, p)| format!("{unit} ({})", state(find_unit(&units, unit), p)))
        .collect();
    CheckResult::problem(
        ID,
        GROUP,
        CheckStatus::Warn,
        message,
        detail.join(", "),
        explain,
    )
}

pub(crate) fn check_portal(results: &mut Vec<CheckResult>) {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let graphical = session == "wayland" || session == "x11";
    let hyprland = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").is_ok_and(|s| !s.is_empty());
    let c = ((graphical || hyprland) && is_executable_in_path("systemctl")).then(|| {
        run_capture(
            "systemctl",
            &[
                "--user",
                "show",
                "--property=Id,LoadState,ActiveState,ConditionResult,ConditionTimestampMonotonic",
                PORTAL,
                HYPRLAND_PORTAL,
            ],
        )
    });
    if let Some(c) = c.as_ref() {
        if let Some(result) = super::super::unexpected_query_failure(
            ID,
            GROUP,
            "Could not check portals",
            "systemctl",
            c.exit,
            &c.stdout,
            &c.stderr,
        ) {
            results.push(result);
            return;
        }
    }
    results.push(portal_result(
        graphical,
        hyprland,
        c.as_ref().map(|c| (c.exit, c.stdout.as_str())),
        (hyprland && c.is_some())
            .then(|| file_chooser_installed(PORTALS_DIR))
            .flatten(),
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `systemctl --user show` on both portal units, as read in a Hyprland
    /// session where screen sharing works.
    const BOTH_RUNNING: &str = "Id=xdg-desktop-portal.service\nLoadState=loaded\nActiveState=active\nConditionResult=yes\nConditionTimestampMonotonic=22380776\n\n\
Id=xdg-desktop-portal-hyprland.service\nLoadState=loaded\nActiveState=active\nConditionResult=yes\nConditionTimestampMonotonic=22612493\n";

    /// `stdout` with the block of `unit` replaced by `Id=unit` and `block`.
    fn with_unit(stdout: &str, unit: &str, block: &str) -> String {
        stdout
            .split("\n\n")
            .map(|b| {
                if b.starts_with(&format!("Id={unit}\n")) {
                    format!("Id={unit}\n{block}")
                } else {
                    b.trim_end().to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    const NOT_FOUND: &str =
        "LoadState=not-found\nActiveState=inactive\nConditionResult=no\nConditionTimestampMonotonic=0";
    const FAILED: &str =
        "LoadState=loaded\nActiveState=failed\nConditionResult=yes\nConditionTimestampMonotonic=22380776";
    const NEVER_STARTED: &str =
        "LoadState=loaded\nActiveState=inactive\nConditionResult=no\nConditionTimestampMonotonic=0";
    const CONDITION_UNMET: &str =
        "LoadState=loaded\nActiveState=inactive\nConditionResult=no\nConditionTimestampMonotonic=22612493";

    fn under_hyprland(stdout: &str) -> CheckResult {
        portal_result(true, true, Some((Exit::Code(0), stdout)), Some(true))
    }

    #[test]
    fn ready_when_both_portals_run() {
        let r = under_hyprland(BOTH_RUNNING);
        assert_eq!(r.id, "xdg-portal");
        assert_eq!(r.group, "Desktop");
        assert_eq!((r.status, r.explain), (CheckStatus::Ok, ""));
        assert_eq!(
            r.message,
            "xdg-desktop-portal and its Hyprland backend are ready"
        );
        assert_eq!(r.detail, "");
    }

    #[test]
    fn ready_when_not_started_yet() {
        // D-Bus starts each portal the first time an app asks for it.
        let idle = with_unit(BOTH_RUNNING, PORTAL, NEVER_STARTED);
        let idle = with_unit(&idle, HYPRLAND_PORTAL, NEVER_STARTED);
        assert_eq!(under_hyprland(&idle).status, CheckStatus::Ok);
    }

    #[test]
    fn outside_hyprland_only_the_portal_counts() {
        let no_backend = with_unit(BOTH_RUNNING, HYPRLAND_PORTAL, NOT_FOUND);
        let r = portal_result(true, false, Some((Exit::Code(0), &no_backend)), None);
        assert_eq!(
            (r.status, r.message.as_str()),
            (CheckStatus::Ok, "xdg-desktop-portal is ready")
        );

        let no_portal = with_unit(BOTH_RUNNING, PORTAL, NOT_FOUND);
        let r = portal_result(true, false, Some((Exit::Code(0), &no_portal)), None);
        assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
        assert_eq!(r.message, "xdg-desktop-portal not available");

        let failed = with_unit(BOTH_RUNNING, PORTAL, FAILED);
        let r = portal_result(true, false, Some((Exit::Code(0), &failed)), None);
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "xdg-desktop-portal has failed");
    }

    #[test]
    fn each_portal_problem_is_explained() {
        let missing = under_hyprland(&with_unit(BOTH_RUNNING, HYPRLAND_PORTAL, NOT_FOUND));
        assert_eq!(missing.status, CheckStatus::Warn);
        assert_eq!(
            missing.message,
            "xdg-desktop-portal-hyprland is not available"
        );
        assert_eq!(
            missing.detail,
            "xdg-desktop-portal-hyprland.service (not installed)"
        );

        let masked = under_hyprland(&with_unit(BOTH_RUNNING, HYPRLAND_PORTAL,
            "LoadState=masked\nActiveState=inactive\nConditionResult=no\nConditionTimestampMonotonic=0",
        ));
        assert_eq!(
            masked.detail,
            "xdg-desktop-portal-hyprland.service (masked)"
        );

        let failed = under_hyprland(&with_unit(BOTH_RUNNING, PORTAL, FAILED));
        assert_eq!(failed.message, "xdg-desktop-portal has failed");
        assert_eq!(failed.detail, "xdg-desktop-portal.service (failed)");

        let skipped = under_hyprland(&with_unit(BOTH_RUNNING, HYPRLAND_PORTAL, CONDITION_UNMET));
        assert_eq!(
            skipped.message,
            "xdg-desktop-portal-hyprland was not started: a start condition was not met"
        );
        assert_eq!(
            skipped.detail,
            "xdg-desktop-portal-hyprland.service (condition not met)"
        );
        assert!(
            skipped.explain.contains("WAYLAND_DISPLAY"),
            "{}",
            skipped.explain
        );

        assert_ne!(missing.explain, failed.explain);
        assert_ne!(missing.explain, skipped.explain);
        assert_ne!(failed.explain, skipped.explain);
    }

    #[test]
    fn the_first_problem_names_the_row_and_all_are_listed() {
        let both = with_unit(
            &with_unit(BOTH_RUNNING, PORTAL, FAILED),
            HYPRLAND_PORTAL,
            NOT_FOUND,
        );
        let r = under_hyprland(&both);
        assert_eq!(r.message, "xdg-desktop-portal has failed");
        assert_eq!(
            r.detail,
            "xdg-desktop-portal.service (failed), xdg-desktop-portal-hyprland.service (not installed)"
        );
    }

    #[test]
    fn skips_when_it_does_not_apply() {
        let ok = Some((Exit::Code(0), BOTH_RUNNING));
        for (r, message) in [
            (
                portal_result(false, false, ok, None),
                "Portals not checked (no graphical session)",
            ),
            (
                portal_result(true, true, None, None),
                "systemctl not available",
            ),
            (
                portal_result(true, true, Some((Exit::Code(1), "")), None),
                "No systemd user session available",
            ),
        ] {
            assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
            assert_eq!(r.message, message);
        }
    }

    #[test]
    fn timeout_is_an_explained_warning() {
        let r = portal_result(true, true, Some((Exit::TimedOut, "")), None);
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(
            r.message,
            "Could not check portals: systemctl did not respond within 5s"
        );
        assert!(r.explain.contains("user manager"), "{}", r.explain);
    }

    /// A portals directory with the given (file name, content) pairs.
    fn portals_dir(name: &str, files: &[(&str, &str)]) -> String {
        let dir =
            std::env::temp_dir().join(format!("osdoctor-portals-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (f, c) in files {
            std::fs::write(dir.join(f), c).unwrap();
        }
        dir.to_string_lossy().into_owned()
    }

    // The files as installed by xdg-desktop-portal-hyprland and -gtk.
    const HYPRLAND_PORTAL_FILE: &str = "[portal]\nDBusName=org.freedesktop.impl.portal.desktop.hyprland\nInterfaces=org.freedesktop.impl.portal.Screenshot;org.freedesktop.impl.portal.ScreenCast;org.freedesktop.impl.portal.GlobalShortcuts;org.freedesktop.impl.portal.InputCapture;\nUseIn=Hyprland\n";
    const GTK_PORTAL_FILE: &str = "[portal]\nDBusName=org.freedesktop.impl.portal.desktop.gtk\nInterfaces=org.freedesktop.impl.portal.Access;org.freedesktop.impl.portal.FileChooser;org.freedesktop.impl.portal.Settings;\nUseIn=gnome;Hyprland\n";

    #[test]
    fn file_chooser_is_found_only_when_a_portal_file_lists_it() {
        let without = portals_dir("without", &[("hyprland.portal", HYPRLAND_PORTAL_FILE)]);
        assert_eq!(file_chooser_installed(&without), Some(false));
        let with = portals_dir(
            "with",
            &[
                ("hyprland.portal", HYPRLAND_PORTAL_FILE),
                ("gtk.portal", GTK_PORTAL_FILE),
            ],
        );
        assert_eq!(file_chooser_installed(&with), Some(true));
        let stray = portals_dir("stray", &[("notes.txt", GTK_PORTAL_FILE)]);
        assert_eq!(file_chooser_installed(&stray), Some(false));
        assert_eq!(
            file_chooser_installed("/nonexistent/osdoctor-portals"),
            None
        );
    }

    #[test]
    fn no_file_chooser_under_hyprland_is_an_explained_warning() {
        let r = portal_result(true, true, Some((Exit::Code(0), BOTH_RUNNING)), Some(false));
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "No desktop portal provides a file chooser");
        assert!(
            r.explain.contains("xdg-desktop-portal-gtk"),
            "{}",
            r.explain
        );

        // Unknown (unreadable directory) and present both keep the OK row.
        for known in [None, Some(true)] {
            let r = portal_result(true, true, Some((Exit::Code(0), BOTH_RUNNING)), known);
            assert_eq!(r.status, CheckStatus::Ok);
            assert_eq!(
                r.message,
                "xdg-desktop-portal and its Hyprland backend are ready"
            );
        }
        // A unit problem still comes first.
        let failed = with_unit(BOTH_RUNNING, PORTAL, FAILED);
        let r = portal_result(true, true, Some((Exit::Code(0), &failed)), Some(false));
        assert_eq!(r.message, "xdg-desktop-portal has failed");
    }

    #[test]
    fn outside_hyprland_the_file_chooser_is_not_checked() {
        let r = portal_result(
            true,
            false,
            Some((Exit::Code(0), BOTH_RUNNING)),
            Some(false),
        );
        assert_eq!(r.status, CheckStatus::Ok);
    }
}
