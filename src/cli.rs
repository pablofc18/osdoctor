//! Argument parsing and command dispatch. Returns the process
//! exit code (0/1/2 from results, 3 for usage errors).

use std::collections::BTreeSet;
use std::ffi::OsString;

use crate::checks;
use crate::config::Config;
use crate::model::{exit_code, summarize, CheckResult, VERSION};
use crate::output::{self, write_stderr, write_stdout};

enum Command {
    Scan,
    System,
    Services,
    Packages,
    Desktop,
    Checks,
    Version,
    Help,
}

fn parse_command(arg: &str) -> Option<Command> {
    match arg {
        "scan" => Some(Command::Scan),
        "system" => Some(Command::System),
        "services" => Some(Command::Services),
        "packages" => Some(Command::Packages),
        "desktop" => Some(Command::Desktop),
        "checks" => Some(Command::Checks),
        "version" => Some(Command::Version),
        "help" => Some(Command::Help),
        _ => None,
    }
}

fn usage() -> String {
    format!(
        r#"osdoctor {VERSION} - Linux desktop health checks for Arch/Hyprland systems

Usage:
  osdoctor <command> [options]

Commands:
  scan        Run all health checks
  system      Run system checks only
  services    Run service checks only
  packages    Run package checks only
  desktop     Run desktop/session checks only
  checks      List every check with its group and description
  version     Print version and exit
  help        Show this help and exit

Options:
  --json          Output results as JSON
  --explain       Explain each warning and failure
  --strict        Treat warnings as failures for the exit code
  --only ID[,ID]  Run only these checks (repeatable; see 'osdoctor checks')
  --config PATH   Read configuration from PATH
  -h, --help      Show this help
  -V, --version   Print version

Configuration:
  $XDG_CONFIG_HOME/osdoctor/config.toml (default ~/.config/osdoctor/config.toml)

Exit codes:
  0  all checks passed
  1  warnings found, no failures
  2  one or more failures found
  3  invalid usage or internal error
"#
    )
}

/// Exit code for invalid usage or an internal error.
const EXIT_USAGE: i32 = 3;

/// Report a usage error, followed by the usage text when `with_usage`.
fn usage_error(msg: &str, with_usage: bool) -> i32 {
    let usage = if with_usage {
        format!("\n{}", usage())
    } else {
        String::new()
    };
    write_stderr(&format!("osdoctor: {msg}\n{usage}"));
    EXIT_USAGE
}

/// Map a failed stdout write to the internal-error exit code. A closed pipe
/// is already treated as success by write_stdout.
fn output_failed(e: std::io::Error) -> i32 {
    write_stderr(&format!("osdoctor: cannot write output: {e}\n"));
    EXIT_USAGE
}

/// Add the comma-separated check ids of one `--only` value to `only`.
fn parse_only(value: &str, only: &mut BTreeSet<String>) -> Result<(), String> {
    for id in value.split(',') {
        if id.is_empty() {
            return Err(format!("empty check id in --only '{value}'"));
        }
        if !checks::is_known(id) {
            return Err(format!(
                "unknown check \"{id}\" in --only ({})",
                checks::LIST_HINT
            ));
        }
        only.insert(id.to_string());
    }
    Ok(())
}

/// The group a single-group command runs, or None for `scan`.
fn command_group(cmd: &Command) -> Option<&'static str> {
    match cmd {
        Command::System => Some("System"),
        Command::Services => Some("Services"),
        Command::Packages => Some("Packages"),
        Command::Desktop => Some("Desktop"),
        _ => None,
    }
}

/// Every `--only` id must be one the command runs.
fn check_only_in_group(cmd: &Command, only: &BTreeSet<String>) -> Result<(), String> {
    let Some(group) = command_group(cmd) else {
        return Ok(());
    };
    for id in only {
        let info = checks::find(id).expect("validated by parse_only");
        if info.group != group {
            return Err(format!(
                "check \"{id}\" is in the {} group, not {group}",
                info.group
            ));
        }
    }
    Ok(())
}

/// Run with the raw process arguments. An argument that is not valid UTF-8
/// cannot name a command, option or check, so it is a usage error rather
/// than something to guess a meaning for. Argument 0 is the program path,
/// which is never read, so it is converted lossily.
pub fn run_os<I: IntoIterator<Item = OsString>>(args: I) -> i32 {
    let mut strings = Vec::new();
    for (i, arg) in args.into_iter().enumerate() {
        if i == 0 {
            strings.push(arg.to_string_lossy().into_owned());
            continue;
        }
        match arg.into_string() {
            Ok(s) => strings.push(s),
            Err(raw) => {
                return usage_error(
                    &format!(
                        "argument {i} is not valid UTF-8: '{}'",
                        raw.to_string_lossy()
                    ),
                    false,
                )
            }
        }
    }
    run(&strings)
}

pub fn run(args: &[String]) -> i32 {
    let mut json = false;
    let mut explain = false;
    let mut strict = false;
    let mut want_help = false;
    let mut want_version = false;
    let mut config_path: Option<String> = None;
    let mut only: Option<BTreeSet<String>> = None;
    let mut cmd: Option<Command> = None;

    let mut it = args.iter().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--config" => {
                if config_path.is_some() {
                    return usage_error("--config given more than once", false);
                }
                match it.next() {
                    Some(p) => config_path = Some(p.clone()),
                    None => return usage_error("--config requires a path", true),
                }
            }
            "--only" => {
                let Some(value) = it.next() else {
                    return usage_error("--only requires a check id", true);
                };
                if let Err(msg) = parse_only(value, only.get_or_insert_with(BTreeSet::new)) {
                    return usage_error(&msg, false);
                }
            }
            "--json" => json = true,
            "--explain" => explain = true,
            "--strict" => strict = true,
            "-h" | "--help" => want_help = true,
            "-V" | "--version" => want_version = true,
            a if a.starts_with('-') => {
                return usage_error(&format!("unknown option '{a}'"), true);
            }
            a => {
                if cmd.is_some() {
                    return usage_error(&format!("unexpected argument '{a}'"), false);
                }
                match parse_command(a) {
                    Some(c) => cmd = Some(c),
                    None => return usage_error(&format!("unknown command '{a}'"), true),
                }
            }
        }
    }

    if want_help || matches!(cmd, Some(Command::Help)) {
        return write_stdout(&usage()).map_or_else(output_failed, |()| 0);
    }
    if want_version || matches!(cmd, Some(Command::Version)) {
        let line = format!("osdoctor {VERSION}\n");
        return write_stdout(&line).map_or_else(output_failed, |()| 0);
    }
    let Some(cmd) = cmd else {
        return usage_error("no command given", true);
    };
    // Like help and version, the listing does not read the config: it is
    // what a user runs to fix a config with a bad check id.
    if matches!(cmd, Command::Checks) {
        let printed = if json {
            output::json::print_checks_json(&checks::CHECKS)
        } else {
            output::text::print_checks_text(&checks::CHECKS)
        };
        return printed.map_or_else(output_failed, |()| 0);
    }
    if let Some(only) = &only {
        if let Err(msg) = check_only_in_group(&cmd, only) {
            return usage_error(&msg, false);
        }
    }

    let mut config = match Config::load(config_path.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            write_stderr(&format!("osdoctor: {e}\n"));
            return EXIT_USAGE;
        }
    };
    if let Some(only) = only {
        // A check the config turns off stays off (docs/configuration.md), so
        // naming it can only be a mistake: say so, and when nothing named is
        // left to run, stop instead of printing an empty OK report.
        let off = config.turned_off(&only);
        let source = Config::source_path(config_path.as_deref());
        for id in &off {
            write_stderr(&format!(
                "osdoctor: check \"{id}\" is turned off in {source} and is not run\n"
            ));
        }
        if off.len() == only.len() {
            return EXIT_USAGE;
        }
        config.restrict_to(only);
    }
    crate::util::fs::start_scan();
    let mut results: Vec<CheckResult> = Vec::new();
    match cmd {
        Command::System => checks::run_system(&mut results, &config),
        Command::Services => checks::run_services(&mut results, &config),
        Command::Packages => checks::run_packages(&mut results, &config),
        Command::Desktop => checks::run_desktop(&mut results, &config),
        Command::Scan => checks::run_all(&mut results, &config),
        Command::Checks | Command::Version | Command::Help => unreachable!(),
    }

    if results.is_empty() {
        write_stderr("osdoctor: no checks ran\n");
        return EXIT_USAGE;
    }
    config.apply_overrides(&mut results);

    let printed = if json {
        output::json::print_json(&results, explain)
    } else {
        output::text::print_text(&results, explain)
    };
    match printed {
        Ok(()) => exit_code(summarize(&results), strict),
        Err(e) => output_failed(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_text_has_version_and_sections() {
        let u = usage();
        assert!(u.starts_with(&format!("osdoctor {VERSION} - Linux desktop health checks")));
        assert!(u.contains("\n  osdoctor <command> [options]\n"));
        assert!(u.contains("\nExit codes:\n"));
        assert!(u.contains("  --config PATH   Read configuration from PATH\n"));
        assert!(u.contains("\nConfiguration:\n  $XDG_CONFIG_HOME/osdoctor/config.toml"));
    }
}
