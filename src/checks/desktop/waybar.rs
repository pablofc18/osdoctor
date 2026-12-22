//! Waybar local-script validation. Reads the Waybar config
//! (`$XDG_CONFIG_HOME/waybar/config.jsonc`, else `.../waybar/config`), and for
//! every command field (`exec`, `exec-*`, `on-*`) takes the program `sh -c`
//! would run. Programs that look like local scripts must exist; missing ones
//! FAIL, since the module is then broken.

mod json;

use crate::model::{CheckResult, CheckStatus};
use crate::util::fs::{config_home, expand_home_path, file_exists, join_path, read_file};
use crate::util::shell::command_word;
use crate::util::strings::{expand_env_vars, push_unique_capped, Detail};
use json::Value;

const GROUP: &str = "Desktop";
const CONFIG_MAX_BYTES: usize = 1 << 20;
const SET_CAP: usize = 64;
const DETAIL_CAP: usize = 1024;
/// Longest text an environment variable may expand a path to.
const EXPANSION_MAX_BYTES: usize = 64 << 10;

/// Whether a (variable-expanded) program path points at a user's own script
/// rather than an installed program found on PATH.
fn looks_like_local_script(prog: &str) -> bool {
    !prog.is_empty()
        && !prog.contains("://") // a URL (https://, file://), not a script on disk
        && (prog.starts_with("~/")
            || prog.starts_with("./")
            || prog.starts_with("/home/")
            || prog.starts_with("scripts/")
            || prog.contains("/scripts/")
            || prog.contains("/.config/"))
}

/// Waybar keys whose string value is a shell command: `exec`, `exec-if`,
/// `on-click*`, `on-scroll-*`, `on-update`, ...
fn is_command_key(key: &str) -> bool {
    key == "exec" || key.starts_with("exec-") || key.starts_with("on-")
}

/// Resolve a script path for an existence test; relative paths resolve
/// against the config directory.
fn resolve_script(prog: &str, config_dir: &str) -> String {
    if prog.starts_with('~') {
        return expand_home_path(prog);
    }
    if prog.starts_with('/') {
        return prog.to_string();
    }
    join_path(config_dir, prog.strip_prefix("./").unwrap_or(prog))
}

#[cfg(test)]
#[derive(Debug, PartialEq)]
enum Token {
    Str(String),
    Colon,
    /// Any other JSON punctuation or literal; only its position matters.
    Other,
}

/// Tokenize JSONC: strings (with escapes decoded), colons, and everything
/// else. `//` line and `/* */` block comments are dropped (only outside
/// strings; an unterminated block comment runs to the end of the input).
#[cfg(test)]
fn tokenize(content: &str) -> Vec<Token> {
    let input: Vec<char> = content.chars().collect();
    let mut tokens = Vec::new();
    let mut pos = 0;
    while pos < input.len() {
        match input[pos] {
            '/' if input.get(pos + 1) == Some(&'/') => {
                pos += 2;
                while pos < input.len() && input[pos] != '\n' {
                    pos += 1;
                }
            }
            '/' if input.get(pos + 1) == Some(&'*') => {
                pos += 2;
                while pos + 1 < input.len() && (input[pos], input[pos + 1]) != ('*', '/') {
                    pos += 1;
                }
                pos = (pos + 2).min(input.len());
            }
            '"' => {
                if let Some(value) = json::token_string(&input, &mut pos) {
                    tokens.push(Token::Str(value));
                } else {
                    break;
                }
            }
            ':' => {
                tokens.push(Token::Colon);
                pos += 1;
            }
            c if c.is_whitespace() => pos += 1,
            _ => {
                tokens.push(Token::Other);
                pos += 1;
            }
        }
    }
    tokens
}

/// The command strings of `"<command key>": "<command>"` pairs in `content`.
fn collect_commands(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(entries) => {
            for (key, value) in entries {
                if is_command_key(key) {
                    if let Value::String(command) = value {
                        out.push(command.clone());
                    }
                } else if key != "include" {
                    collect_commands(value, out);
                }
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_commands(value, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
fn command_values(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(value) = json::parse(content) {
        collect_commands(&value, &mut out);
    }
    out
}

/// False when a script could not be checked.
fn scan_commands(
    commands: &[String],
    config_dir: &str,
    missing: &mut Vec<String>,
    checked: &mut i32,
) -> bool {
    let mut complete = true;
    for cmd in commands {
        // sh -c expands environment variables before running the program.
        let Some(prog) = command_word(cmd) else {
            continue;
        };
        let Some(expanded) = expand_env_vars(prog, EXPANSION_MAX_BYTES) else {
            complete = false;
            continue;
        };
        if expanded.contains(['$', '`']) || !looks_like_local_script(&expanded) {
            continue; // command substitution, or not a local script
        }
        *checked += 1;
        match file_exists(&resolve_script(&expanded, config_dir)) {
            Ok(true) => {}
            Ok(false) => push_unique_capped(missing, prog, SET_CAP),
            Err(_) => complete = false,
        }
    }
    complete
}

const INCLUDE_MAX_FILES: usize = 64;
const INCLUDE_MAX_DEPTH: usize = 32;
const INCLUDE_MAX_BYTES: usize = 4 << 20;

struct Traversal {
    active: Vec<std::path::PathBuf>,
    files: usize,
    references: usize,
    bytes: usize,
    incomplete: bool,
}

impl Traversal {
    fn load(&mut self, path: &str, config_dir: &str, depth: usize) -> Option<Value> {
        if depth > INCLUDE_MAX_DEPTH || self.files >= INCLUDE_MAX_FILES {
            self.incomplete = true;
            return None;
        }
        let mut identity = std::path::PathBuf::new();
        for component in std::path::Path::new(path).components() {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    identity.pop();
                }
                other => identity.push(other.as_os_str()),
            }
        }
        if self.active.contains(&identity) {
            self.incomplete = true;
            return None;
        }
        self.files += 1;
        let Some(content) = read_file(path, CONFIG_MAX_BYTES) else {
            self.incomplete = true;
            return None;
        };
        self.bytes = self.bytes.saturating_add(content.len());
        if self.bytes > INCLUDE_MAX_BYTES {
            self.incomplete = true;
            return None;
        }
        let Some(mut value) = json::parse(&content) else {
            self.incomplete = true;
            return None;
        };
        self.active.push(identity);
        self.resolve_bars(&mut value, config_dir, depth);
        self.active.pop();
        Some(value)
    }

    fn resolve_bars(&mut self, value: &mut Value, config_dir: &str, depth: usize) {
        match value {
            Value::Array(bars) => {
                for bar in bars {
                    self.resolve_bar(bar, config_dir, depth);
                }
            }
            _ => self.resolve_bar(value, config_dir, depth),
        }
    }

    fn resolve_bar(&mut self, value: &mut Value, config_dir: &str, depth: usize) {
        let Value::Object(entries) = value else {
            self.incomplete = true;
            return;
        };
        let includes = entries
            .iter()
            .find(|(key, _)| key == "include")
            .map(|(_, v)| v.clone());
        let paths = match includes {
            None => Vec::new(),
            Some(Value::String(path)) => vec![path],
            Some(Value::Array(paths)) => {
                let mut out = Vec::new();
                for path in paths {
                    if let Value::String(path) = path {
                        out.push(path);
                    } else {
                        self.incomplete = true;
                    }
                }
                out
            }
            _ => {
                self.incomplete = true;
                Vec::new()
            }
        };
        for path in paths {
            if self.references >= INCLUDE_MAX_FILES {
                self.incomplete = true;
                break;
            }
            self.references += 1;
            let Some(expanded) = expand_env_vars(&expand_home_path(&path), EXPANSION_MAX_BYTES)
            else {
                self.incomplete = true;
                continue;
            };
            if expanded.contains(['$', '`', '*', '?', '[']) {
                self.incomplete = true;
                continue;
            }
            let mut candidates = vec![expanded.clone()];
            if !expanded.starts_with('/') {
                if let Ok(dir) = std::env::var("WAYBAR_CONFIG_DIR") {
                    candidates.push(join_path(&dir, &expanded));
                }
                candidates.push(join_path(config_dir, &expanded));
                if let Ok(home) = std::env::var("HOME") {
                    candidates.push(join_path(&join_path(&home, ".config/waybar"), &expanded));
                    candidates.push(join_path(&join_path(&home, "waybar"), &expanded));
                }
                candidates.push(join_path("/etc/xdg/waybar", &expanded));
            }
            let resolved = candidates.into_iter().find(|candidate| {
                file_exists(candidate).unwrap_or_else(|_| {
                    self.incomplete = true;
                    false
                })
            });
            let Some(resolved) = resolved else {
                self.incomplete = true;
                continue;
            };
            if let Some(included) = self.load(&resolved, config_dir, depth + 1) {
                if matches!(included, Value::Object(_)) {
                    merge(value, included);
                } else {
                    self.incomplete = true;
                }
            }
        }
    }
}

fn merge(destination: &mut Value, source: Value) {
    if let (Value::Object(dst), Value::Object(src)) = (destination, source) {
        let mut positions: std::collections::HashMap<String, usize> = dst
            .iter()
            .enumerate()
            .map(|(i, (key, _))| (key.clone(), i))
            .collect();
        for (key, value) in src {
            if let Some(&index) = positions.get(&key) {
                merge(&mut dst[index].1, value);
            } else {
                positions.insert(key.clone(), dst.len());
                dst.push((key, value));
            }
        }
    }
}

fn incomplete_row() -> CheckResult {
    CheckResult::problem(
        "waybar-scripts", GROUP, CheckStatus::Warn,
        "Could not fully inspect Waybar config", "",
        "The Waybar configuration or an included file could not be fully inspected. Check its syntax, include paths, recursion limits and that the file systems they point to respond before relying on this result.",
    )
}

pub fn check_scripts(results: &mut Vec<CheckResult>) {
    let dir = join_path(&config_home(), "waybar");
    let jsonc = join_path(&dir, "config.jsonc");
    let plain = join_path(&dir, "config");
    let (Ok(has_jsonc), Ok(has_plain)) = (file_exists(&jsonc), file_exists(&plain)) else {
        results.push(super::super::unanswered_result(
            "waybar-scripts",
            GROUP,
            "Waybar config",
        ));
        return;
    };
    let cfg = if has_jsonc {
        jsonc
    } else if has_plain {
        plain
    } else {
        results.push(CheckResult::new(
            "waybar-scripts",
            GROUP,
            CheckStatus::Skip,
            "Waybar config not found",
            "",
        ));
        return;
    };

    let mut traversal = Traversal {
        active: Vec::new(),
        files: 0,
        references: 0,
        bytes: 0,
        incomplete: false,
    };
    let Some(value) = traversal.load(&cfg, &dir, 0) else {
        results.push(incomplete_row());
        return;
    };
    let mut commands = Vec::new();
    collect_commands(&value, &mut commands);
    let mut missing: Vec<String> = Vec::new();
    let mut checked = 0;
    traversal.incomplete |= !scan_commands(&commands, &dir, &mut missing, &mut checked);

    if missing.is_empty() && traversal.incomplete {
        results.push(incomplete_row());
        return;
    }

    if missing.is_empty() {
        let msg = if checked == 0 {
            "Waybar config present (no local scripts referenced)".to_string()
        } else {
            format!("Waybar scripts resolved ({checked} checked)")
        };
        results.push(CheckResult::new(
            "waybar-scripts",
            GROUP,
            CheckStatus::Ok,
            msg,
            "",
        ));
        return;
    }
    let mut row = missing_scripts_row(&missing);
    if traversal.incomplete {
        row.message.push_str(" (scan incomplete)");
        row.explain = "Your Waybar config references missing local scripts, and some configuration could not be inspected. Check the scripts, include paths, syntax and recursion limits.";
    }
    results.push(row);
}

/// The single FAIL row for every script that was not found; the names go in
/// the detail, in the order the scan met them.
fn missing_scripts_row(missing: &[String]) -> CheckResult {
    let mut detail = Detail::new(DETAIL_CAP);
    for m in missing {
        detail.append(m);
    }
    let (message, explain) = if missing.len() == 1 {
        (
            "1 Waybar script not found".to_string(),
            "Your Waybar config runs a local script that does not exist, so the module using \
it shows nothing or stops responding. Relative paths are resolved from the Waybar config \
directory; check whether the script was moved, renamed or never copied there.",
        )
    } else {
        (
            format!("{} Waybar scripts not found", missing.len()),
            "Your Waybar config runs local scripts that do not exist, so the modules using \
them show nothing or stop responding. Relative paths are resolved from the Waybar config \
directory; check whether the scripts were moved, renamed or never copied there.",
        )
    };
    CheckResult::problem(
        "waybar-scripts",
        GROUP,
        CheckStatus::Fail,
        message,
        detail.into_string(),
        explain,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unique_dir;

    fn scan(content: &str, config_dir: &str) -> (Vec<String>, i32) {
        let mut missing = Vec::new();
        let mut checked = 0;
        scan_commands(
            &command_values(content),
            config_dir,
            &mut missing,
            &mut checked,
        );
        (missing, checked)
    }

    #[test]
    fn a_script_that_does_not_answer_is_not_ok() {
        // The hardening request: a scan never hangs, and what it could not check is a WARN.
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("waybar_unanswered");
        std::fs::create_dir_all(dir.join("waybar")).unwrap();
        let script = dir.join("scripts/slow.sh");
        let script = script.to_str().unwrap();
        std::fs::write(
            dir.join("waybar/config"),
            format!(r#"{{"custom/a": {{"exec": "{script}"}}}}"#),
        )
        .unwrap();
        crate::util::fs::remember_unanswered(script);
        let saved = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let mut r = Vec::new();
        check_scripts(&mut r);
        match saved {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].status, CheckStatus::Warn);
        assert_eq!(r[0].message, "Could not fully inspect Waybar config");
    }

    #[test]
    fn local_script_heuristic() {
        assert!(looks_like_local_script("scripts/a"));
        assert!(looks_like_local_script("~/.config/waybar/scripts/b"));
        assert!(looks_like_local_script("/home/u/bin/c"));
        assert!(!looks_like_local_script("waybar"));
        assert!(!looks_like_local_script("/usr/bin/pavucontrol"));
        // URLs are opened, not executed from disk.
        assert!(!looks_like_local_script("https://example.com/scripts/x"));
        assert!(!looks_like_local_script(
            "file:///home/u/.config/waybar/scripts/x"
        ));
    }

    #[test]
    fn command_keys() {
        for k in [
            "exec",
            "exec-if",
            "on-click",
            "on-click-right",
            "on-scroll-up",
        ] {
            assert!(is_command_key(k), "{k}");
        }
        for k in [
            "format",
            "tooltip-format",
            "interval",
            "executable",
            "return-type",
        ] {
            assert!(!is_command_key(k), "{k}");
        }
    }

    #[test]
    fn scan_relative_scripts() {
        let dir = unique_dir("waybar");
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("scripts/present"), "#!/bin/sh\n").unwrap();

        // Two referenced scripts: one present, one missing.
        let content = r#"{ "custom/a": { "exec": "scripts/present" }, "custom/b": { "exec": "./scripts/missing --flag" } }"#;
        let (missing, checked) = scan(content, dir.to_str().unwrap());
        assert_eq!(checked, 2);
        assert_eq!(missing, vec!["./scripts/missing".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn only_the_program_of_command_fields_is_checked() {
        // Arguments, data files, and non-command fields are not scripts.
        let content = r#"{
          "exec": "cat /home/u/.cache/weather.txt",
          "exec-if": "test -f ~/.config/waybar/scripts/optional",
          "tooltip-format": "see ~/.config/waybar/scripts/readme",
          "format": "scripts/not-a-command",
          "on-click": "GDK_BACKEND=x11 ~/.config/waybar/scripts/missing-click; notify-send done",
          "on-scroll-up": "pamixer -i 5"
        }"#;
        let (missing, checked) = scan(content, "/nonexistent");
        assert_eq!(checked, 1);
        assert_eq!(
            missing,
            vec!["~/.config/waybar/scripts/missing-click".to_string()]
        );
    }

    #[test]
    fn env_vars_expand_like_sh() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("waybar_env");
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("scripts/bat"), "#!/bin/sh\n").unwrap();
        std::env::set_var("OSD_TEST_WAYBAR", dir.to_str().unwrap());

        let content = r#"{
          "a": { "exec": "$OSD_TEST_WAYBAR/scripts/bat" },
          "b": { "exec": "${OSD_TEST_WAYBAR}/scripts/bat" },
          "c": { "exec": "${OSD_TEST_WAYBAR}/scripts/gone" },
          "d": { "exec": "$(~/.config/waybar/scripts/bat)" },
          "e": { "exec": "`~/.config/waybar/scripts/bat`" }
        }"#;
        let (missing, checked) = scan(content, "/nonexistent");
        // $(...) and backticks are command substitutions: not resolvable.
        assert_eq!(checked, 3);
        assert_eq!(missing, vec!["${OSD_TEST_WAYBAR}/scripts/gone".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_script_row_is_explained() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("waybar_explain");
        std::fs::create_dir_all(dir.join("waybar")).unwrap();
        std::fs::write(
            dir.join("waybar/config.jsonc"),
            r#"{ "custom/x": { "exec": "scripts/osd_gone" } }"#,
        )
        .unwrap();
        let saved = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let mut r = Vec::new();
        check_scripts(&mut r);
        match saved {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].status, CheckStatus::Fail);
        assert!(r[0].explain.contains("Waybar config"), "{}", r[0].explain);
    }

    #[test]
    fn one_missing_script_gets_one_singular_row() {
        let r = missing_scripts_row(&["scripts/a".to_string()]);
        assert_eq!(r.status, CheckStatus::Fail);
        assert_eq!(r.message, "1 Waybar script not found");
        assert_eq!(r.detail, "scripts/a");
    }

    #[test]
    fn three_missing_scripts_get_one_plural_row_in_order() {
        let found: Vec<String> = ["scripts/c", "scripts/a", "scripts/b"]
            .map(String::from)
            .to_vec();
        let r = missing_scripts_row(&found);
        assert_eq!(r.message, "3 Waybar scripts not found");
        assert_eq!(r.detail, "scripts/c, scripts/a, scripts/b");
    }

    #[test]
    fn three_bad_scripts_in_a_config_add_exactly_one_row() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("waybar_one_row");
        std::fs::create_dir_all(dir.join("waybar")).unwrap();
        std::fs::write(
            dir.join("waybar/config.jsonc"),
            r#"{ "a": { "exec": "scripts/g1" }, "b": { "exec": "scripts/g2" }, "c": { "exec": "scripts/g3" } }"#,
        )
        .unwrap();
        let saved = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let mut r = Vec::new();
        check_scripts(&mut r);
        match saved {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].message, "3 Waybar scripts not found");
        assert_eq!(r[0].detail, "scripts/g1, scripts/g2, scripts/g3");
    }

    #[test]
    fn jsonc_comments_ignored() {
        // Waybar configs are JSONC: commands inside // and /* */ comments are
        // not referenced. Comment markers inside strings are kept.
        let content = r#"// "exec": "scripts/line-comment"
{
  /* "exec": "scripts/block-comment",
     "on-click": "scripts/block-comment-2" */
  "exec": "scripts/real", // "exec": "scripts/trailing"
  "on-click": "scripts/kept // not-a-comment", /**/ "exec-if": "scripts/after-empty-block"
}
/* unterminated "exec": "scripts/unterminated""#;
        let (missing, checked) = scan(content, "/nonexistent");
        assert_eq!(
            missing,
            vec![
                "scripts/real".to_string(),
                "scripts/kept".to_string(),
                "scripts/after-empty-block".to_string(),
            ]
        );
        assert_eq!(checked, 3);
    }

    #[test]
    fn escapes_decode() {
        let tokens = tokenize(r#"{"a\"b": "c\\d", "e": "trailing\"#);
        assert_eq!(
            tokens,
            vec![
                Token::Other,
                Token::Str("a\"b".into()),
                Token::Colon,
                Token::Str("c\\d".into()),
                Token::Other,
                Token::Str("e".into()),
                Token::Colon,
                Token::Str("trailing\\".into()), // lone trailing backslash kept
            ]
        );
    }
}
