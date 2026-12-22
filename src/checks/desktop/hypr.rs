//! Hyprland exec-bind validation. Walks `$XDG_CONFIG_HOME/hypr/hyprland.conf`
//! (default `~/.config/hypr/hyprland.conf`) and every file it transitively
//! `source =`s, resolving Hyprland `$variables`, environment variables, `~`,
//! relative and glob includes, with cycle and depth guards. Each exec bind's
//! program (as `sh -c` would run it) must resolve to an executable.

use crate::model::{CheckResult, CheckStatus};
use crate::util::fs::{
    canonicalize, config_home, display_path, expand_home_path, file_exists, find_executable,
    glob_paths, join_path, read_text, scan_expired, Lookup,
};
use crate::util::shell::command_word;
use crate::util::strings::{expand_env_vars, push_unique_capped, Detail};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::Path;

const GROUP: &str = "Desktop";
pub const MAX_INCLUDE_DEPTH: i32 = 32;
const VISITED_CAP: usize = 256;
const SET_CAP: usize = 64;
const DETAIL_CAP: usize = 1024;
const CONFIG_MAX_BYTES: usize = 1 << 20;
/// Longest text a variable substitution may build: variables that reference
/// each other can double on every line.
const EXPANSION_MAX_BYTES: usize = 64 << 10;
/// Bytes one scan may spend on variables: every definition stored plus what
/// substitutions add to lines.
const EXPANSION_BUDGET: usize = 4 << 20;

#[derive(Default)]
pub struct BindScan {
    pub missing: Vec<String>,
    pub checked: i32,
    /// Whether the root config itself could be read. False means the scan saw
    /// nothing, which must not be reported as "all binds resolved".
    pub root_read: bool,
    /// Something was not inspected, so "nothing missing" proves nothing.
    pub incomplete: bool,
    /// A limit was reached: the rest of the config is not read, because later
    /// lines may depend on a variable that was not built.
    stopped: bool,
    expanded_bytes: usize,
    /// Memoized PATH-resolution results, so a command bound many times only
    /// walks PATH once.
    resolved: HashMap<String, bool>,
    /// Hyprland `$name = value` variables defined so far, in config order.
    vars: HashMap<String, String>,
    /// Directory relative commands resolve against: Hyprland runs exec binds
    /// from its own working directory, which is the user's home.
    home: String,
}

impl BindScan {
    fn add_missing(&mut self, value: &str) {
        push_unique_capped(&mut self.missing, value, SET_CAP);
    }

    fn stop(&mut self) {
        self.stopped = true;
        self.incomplete = true;
    }

    /// Count `bytes` against the scan's expansion budget.
    fn spend(&mut self, bytes: usize) -> bool {
        self.expanded_bytes = self.expanded_bytes.saturating_add(bytes);
        if self.expanded_bytes > EXPANSION_BUDGET {
            self.stop();
        }
        !self.stopped
    }

    /// Whether `tok` resolves to an executable, caching the answer per token.
    /// An unanswered lookup is not reported as missing.
    fn resolves(&mut self, tok: &str) -> bool {
        if let Some(&known) = self.resolved.get(tok) {
            return known;
        }
        let ok = match find_executable(&expand_home_path(tok), &self.home) {
            Lookup::Found(_) => true,
            Lookup::Missing => false,
            Lookup::Unanswered => {
                self.incomplete = true;
                true
            }
        };
        self.resolved.insert(tok.to_string(), ok);
        ok
    }

    /// Replace each `$name` that is a defined Hyprland variable with its value
    /// (the longest identifier after '$' is the name). Anything else, such as
    /// environment variables, is left for the shell-style expansion. None when
    /// a value would take the result past the size limit.
    fn expand_vars(&self, input: &str) -> Option<String> {
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(i) = rest.find('$') {
            out.push_str(&rest[..i]);
            let after = &rest[i + 1..];
            let len = after
                .find(|c: char| !(c == '_' || c.is_ascii_alphanumeric()))
                .unwrap_or(after.len());
            match self.vars.get(&after[..len]) {
                Some(value) if len > 0 => {
                    if out.len() + value.len() > EXPANSION_MAX_BYTES {
                        return None;
                    }
                    out.push_str(value);
                }
                _ => out.push_str(&rest[i..i + 1 + len]),
            }
            rest = &after[len..];
        }
        out.push_str(rest);
        Some(out)
    }

    /// Hyprland variables, then environment variables, within the limits.
    /// None stops the scan.
    fn expand(&mut self, input: &str) -> Option<String> {
        let out = self
            .expand_vars(input)
            .and_then(|s| expand_env_vars(&s, EXPANSION_MAX_BYTES));
        let Some(out) = out else {
            self.stop();
            return None;
        };
        self.spend(out.len().saturating_sub(input.len()))
            .then_some(out)
    }

    /// Record a `$name = value` definition. Returns false if `line` is not one.
    fn define_var(&mut self, line: &str) -> bool {
        let Some(def) = line.strip_prefix('$') else {
            return false;
        };
        let Some((name, value)) = def.split_once('=') else {
            return false;
        };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()) {
            return false;
        }
        match self.expand_vars(value.trim()) {
            Some(value) => {
                if self.spend(name.len() + value.len()) {
                    self.vars.insert(name.to_string(), value);
                }
            }
            None => self.stop(),
        }
        true
    }
}

fn strip_quotes(s: &str) -> String {
    let b = s.as_bytes();
    let n = b.len();
    if n >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[n - 1] == b[0] {
        s[1..n - 1].to_string()
    } else {
        s.to_string()
    }
}

fn token_is_checkable(tok: &str) -> bool {
    !tok.is_empty() && !tok.starts_with('$') && !tok.contains('$') && !tok.contains('`')
}

/// If `kw` (trimmed text before '=') is a bind keyword, return Some(has_desc),
/// where has_desc is true when the flags after "bind" include 'd'.
fn bind_has_desc(kw: &str) -> Option<bool> {
    if !kw.starts_with("bind") || !kw.bytes().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    Some(kw[4..].contains('d'))
}

/// Start of comma-field `n` (0-based) within `s`, or None if too few fields.
fn nth_field(s: &str, n: usize) -> Option<&str> {
    let mut p = s;
    for _ in 0..n {
        let idx = p.find(',')?;
        p = &p[idx + 1..];
    }
    Some(p)
}

/// If `line` is `source = <path>`, return the trimmed, unquoted value.
fn parse_source_value(line: &str) -> Option<String> {
    if !line.starts_with("source") {
        return None;
    }
    let eq = line.find('=')?;
    if line[..eq].trim() != "source" {
        return None;
    }
    Some(strip_quotes(line[eq + 1..].trim()))
}

fn process_bind_line(line: &str, scan: &mut BindScan) {
    if !line.starts_with("bind") {
        return;
    }
    let eq = match line.find('=') {
        Some(i) => i,
        None => return,
    };
    let has_desc = match bind_has_desc(line[..eq].trim()) {
        Some(d) => d,
        None => return,
    };
    let rhs = &line[eq + 1..];
    let disp = match nth_field(rhs, if has_desc { 3 } else { 2 }) {
        Some(d) => d,
        None => return,
    };
    let disp_end = match disp.find(',') {
        Some(i) => i,
        None => return,
    };
    let dispatcher = disp[..disp_end].trim();
    if dispatcher != "exec" && dispatcher != "execr" {
        return;
    }
    // `exec, [rules] cmd` launches cmd with window rules: the command starts
    // after the closing bracket. An unterminated rule block has no command.
    let mut args = disp[disp_end + 1..].trim_start_matches([' ', '\t']);
    if let Some(rest) = args.strip_prefix('[') {
        match rest.find(']') {
            Some(i) => args = &rest[i + 1..],
            None => return,
        }
    }
    // Hyprland substitutes its $variables, then runs the result via sh -c,
    // which expands environment variables and finds the program word.
    let Some(cmd) = scan.expand(args) else {
        return;
    };
    let tok = match command_word(&cmd) {
        Some(t) => t.to_string(),
        None => return,
    };
    if !token_is_checkable(&tok) {
        return;
    }
    scan.checked += 1;
    if !scan.resolves(&tok) {
        scan.add_missing(&tok);
    }
}

fn scan_source(
    value: &str,
    base_dir: &str,
    scan: &mut BindScan,
    visited: &mut Vec<String>,
    depth: i32,
) {
    let Some(expanded) = scan.expand(value) else {
        return;
    };
    let pattern = if expanded.starts_with('~') {
        expand_home_path(&expanded)
    } else if expanded.starts_with('/') {
        expanded
    } else {
        join_path(base_dir, &expanded)
    };
    let Ok(paths) = glob_paths(&pattern) else {
        scan.incomplete = true;
        return;
    };
    for path in paths {
        if scan.stopped || visited.len() >= VISITED_CAP {
            break;
        }
        scan_config_file(&path, scan, visited, depth + 1);
    }
}

fn scan_config_file(path: &str, scan: &mut BindScan, visited: &mut Vec<String>, depth: i32) {
    if depth > MAX_INCLUDE_DEPTH {
        return;
    }
    let canon = match canonicalize(path) {
        Ok(c) => c,
        Err(e) => {
            // A missing or unreadable include is skipped silently.
            scan.incomplete |= e.kind() == ErrorKind::TimedOut;
            return;
        }
    };
    let canon_str = canon.to_string_lossy().into_owned();
    if visited.iter().any(|v| v == &canon_str) || visited.len() >= VISITED_CAP {
        return;
    }
    visited.push(canon_str.clone());

    let content = match read_text(&canon_str, CONFIG_MAX_BYTES) {
        Ok(c) => c,
        Err(e) => {
            scan.incomplete |= e.kind() == ErrorKind::TimedOut;
            return;
        }
    };
    if depth == 0 {
        scan.root_read = true;
    }
    // Relative includes resolve against the directory of the path as opened,
    // like Hyprland does, not of its symlink target: a hyprland.conf symlinked
    // into a dotfiles repo still sources siblings from ~/.config/hypr.
    let base_dir = Path::new(path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| ".".to_string());

    for raw in content.lines() {
        // Lines cost time even when every path answers.
        if scan_expired() {
            scan.stop();
        }
        if scan.stopped {
            return;
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(value) = parse_source_value(line) {
            scan_source(&value, &base_dir, scan, visited, depth);
            continue;
        }
        if scan.define_var(line) {
            continue;
        }
        process_bind_line(line, scan);
    }
}

pub fn scan_binds(root_path: &str) -> BindScan {
    let mut scan = BindScan {
        home: std::env::var("HOME").unwrap_or_else(|_| "/".to_string()),
        ..BindScan::default()
    };
    let mut visited: Vec<String> = Vec::new();
    scan_config_file(root_path, &mut scan, &mut visited, 0);
    scan
}

pub fn check_binds(results: &mut Vec<CheckResult>) {
    // Hyprland 0.55+ loads hyprland.lua when it exists and hyprland.conf only
    // otherwise, so a .conf next to a .lua is a file Hyprland ignores.
    let lua = join_path(&config_home(), "hypr/hyprland.lua");
    let cfg = join_path(&config_home(), "hypr/hyprland.conf");
    let (Ok(has_lua), Ok(has_conf)) = (file_exists(&lua), file_exists(&cfg)) else {
        results.push(super::super::unanswered_result(
            "hyprland-binds",
            GROUP,
            "Hyprland config",
        ));
        return;
    };
    if has_lua {
        results.push(CheckResult::new(
            "hyprland-binds",
            GROUP,
            CheckStatus::Skip,
            "Hyprland Lua config: bind commands not checked",
            display_path(&lua),
        ));
        return;
    }
    if !has_conf {
        results.push(CheckResult::new(
            "hyprland-binds",
            GROUP,
            CheckStatus::Skip,
            "Hyprland config not found",
            display_path(&cfg),
        ));
        return;
    }
    let scan = scan_binds(&cfg);
    if !scan.root_read && !scan.incomplete {
        results.push(CheckResult::new(
            "hyprland-binds",
            GROUP,
            CheckStatus::Skip,
            "Could not read Hyprland config",
            display_path(&cfg),
        ));
        return;
    }
    if scan.missing.is_empty() && scan.incomplete {
        results.push(CheckResult::problem(
            "hyprland-binds",
            GROUP,
            CheckStatus::Warn,
            "Could not fully inspect Hyprland config",
            "",
            EXPLAIN_INCOMPLETE,
        ));
        return;
    }
    if scan.missing.is_empty() {
        results.push(CheckResult::new(
            "hyprland-binds",
            GROUP,
            CheckStatus::Ok,
            format!("Hyprland bind commands resolved ({} checked)", scan.checked),
            "",
        ));
        return;
    }
    let mut row = missing_binds_row(&scan.missing);
    if scan.incomplete {
        row.message.push_str(" (scan incomplete)");
        row.explain = EXPLAIN_MISSING_INCOMPLETE;
    }
    results.push(row);
}

const EXPLAIN_INCOMPLETE: &str = "Part of the Hyprland config was not inspected, so missing \
programs may go unnoticed. A file or PATH entry did not respond in time, or variables expand \
past the size osdoctor accepts, for example because they reference each other repeatedly. \
Check the sourced files, the variable definitions and the mounts behind them.";
const EXPLAIN_MISSING_INCOMPLETE: &str = "Key bindings in your Hyprland config run programs that \
were not found, and part of the config could not be inspected. Check that each program is \
installed and spelled correctly, then the sourced files, the variable definitions and the \
mounts behind them.";

/// The single WARN row for every bind command that was not found; the names
/// go in the detail, in the order the scan met them.
fn missing_binds_row(missing: &[String]) -> CheckResult {
    let mut detail = Detail::new(DETAIL_CAP);
    for m in missing {
        detail.append(m);
    }
    let (message, explain) = if missing.len() == 1 {
        (
            "1 Hyprland bind command not found".to_string(),
            "A key binding in your Hyprland config (hyprland.conf or a file it sources; a hyprland.lua config is not read) runs \
a program that was not found on PATH or at the path given, so the key likely does nothing. \
Check that the program is installed and spelled correctly, including any $variable that \
expands to it.",
        )
    } else {
        (
            format!("{} Hyprland bind commands not found", missing.len()),
            "Key bindings in your Hyprland config (hyprland.conf or a file it sources; a hyprland.lua config is not read) run \
programs that were not found on PATH or at the path given, so those keys likely do nothing. \
Check that each program is installed and spelled correctly, including any $variable that \
expands to it.",
        )
    };
    CheckResult::problem(
        "hyprland-binds",
        GROUP,
        CheckStatus::Warn,
        message,
        detail.into_string(),
        explain,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unique_dir;
    use std::io::Write;

    fn binds_with(files: &[(&str, &str)]) -> Vec<CheckResult> {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("binds_cfg");
        std::fs::create_dir_all(dir.join("hypr")).unwrap();
        for (name, body) in files {
            std::fs::write(dir.join("hypr").join(name), body).unwrap();
        }
        let saved = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let mut r = Vec::new();
        check_binds(&mut r);
        match saved {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::fs::remove_dir_all(&dir).ok();
        r
    }

    const BAD_CONF: &str = "bind = SUPER, X, exec, osd_bogus_lua_test\n";

    #[test]
    fn lua_config_skips_even_with_a_conf_beside_it() {
        let r = binds_with(&[("hyprland.conf", BAD_CONF), ("hyprland.lua", "-- lua\n")]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].status, CheckStatus::Skip);
        assert_eq!(
            r[0].message,
            "Hyprland Lua config: bind commands not checked"
        );
        assert!(r[0].detail.ends_with("hypr/hyprland.lua"));
    }

    #[test]
    fn lua_only_config_skips() {
        let r = binds_with(&[("hyprland.lua", "-- lua\n")]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].status, CheckStatus::Skip);
    }

    #[test]
    fn conf_only_config_is_still_scanned() {
        let r = binds_with(&[("hyprland.conf", BAD_CONF)]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].status, CheckStatus::Warn);
        assert!(r[0].detail.contains("osd_bogus_lua_test"));
    }

    fn write(path: &std::path::Path, content: &str) {
        let mut f = std::fs::File::create(path).unwrap();
        f.write_all(content.as_bytes()).unwrap();
    }

    fn has_missing(scan: &BindScan, cmd: &str) -> bool {
        scan.missing.iter().any(|m| m == cmd)
    }

    #[test]
    fn root_binds() {
        let dir = unique_dir("root");
        let root = dir.join("hyprland.conf");
        write(
            &root,
            "# comment\nbind = SUPER, Return, exec, sh\nbind = SUPER, X, exec, osd_bogus_root\n",
        );
        let scan = scan_binds(root.to_str().unwrap());
        assert_eq!(scan.checked, 2);
        assert!(has_missing(&scan, "osd_bogus_root"));
        assert!(!has_missing(&scan, "sh"));
        assert_eq!(scan.missing.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn exec_rules_prefix_skipped() {
        // `exec, [rules] cmd` launches cmd with window rules; the command is
        // the first token after the closing bracket, not "[workspace".
        let dir = unique_dir("rules");
        let root = dir.join("hyprland.conf");
        write(
            &root,
            "bind = SUPER, A, exec, [workspace 2 silent] osd_bogus_rules\n\
             bind = SUPER, B, exec, [float; size 50% 50%]sh -c true\n\
             bind = SUPER, C, exec, [workspace 3 silent\n",
        );
        let scan = scan_binds(root.to_str().unwrap());
        assert_eq!(scan.checked, 2);
        assert_eq!(scan.missing, vec!["osd_bogus_rules".to_string()]);
        assert!(scan.root_read);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn shell_syntax_in_exec_binds() {
        // exec binds run via sh -c: env assignments are skipped, and builtins
        // or operators are not programs on PATH.
        let dir = unique_dir("shell");
        let root = dir.join("hyprland.conf");
        write(
            &root,
            "bind = SUPER, A, exec, GDK_BACKEND=x11 osd_bogus_env_prefixed\n\
             bind = SUPER, B, exec, cd ~ && osd_bogus_after_cd\n\
             bind = SUPER, C, exec, [ -f x ] && osd_bogus_after_test\n\
             bind = SUPER, D, exec, sh -c 'true'; osd_bogus_second\n\
             bind = SUPER, E, exec, osd_bogus_semicolon; true\n",
        );
        let scan = scan_binds(root.to_str().unwrap());
        assert_eq!(scan.checked, 3);
        assert_eq!(
            scan.missing,
            vec![
                "osd_bogus_env_prefixed".to_string(),
                "osd_bogus_semicolon".to_string(),
            ]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn hyprland_variables_expand() {
        // $name = value definitions apply to later exec binds and source paths;
        // the longest identifier is the name ($term vs $terminal).
        let dir = unique_dir("vars");
        std::fs::create_dir_all(dir.join("conf")).unwrap();
        write(
            &dir.join("hyprland.conf"),
            &format!(
                "$term = osd_bogus_term\n\
                 $terminal = sh\n\
                 $cfg = {}/conf\n\
                 source = $cfg/binds.conf\n\
                 bind = SUPER, A, exec, $terminal -c true\n\
                 bind = SUPER, B, exec, $term --hold\n\
                 bind = SUPER, C, exec, $undefined_var\n",
                dir.display()
            ),
        );
        write(
            &dir.join("conf/binds.conf"),
            "bind = SUPER, D, exec, osd_bogus_via_var_include\n",
        );
        let scan = scan_binds(dir.join("hyprland.conf").to_str().unwrap());
        assert_eq!(scan.checked, 3);
        assert_eq!(
            scan.missing,
            vec![
                "osd_bogus_via_var_include".to_string(),
                "osd_bogus_term".to_string(),
            ]
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn relative_include_from_symlinked_root() {
        // A hyprland.conf symlinked into a dotfiles repo sources siblings of
        // the symlink (as Hyprland does), not of its target.
        let dir = unique_dir("symlink");
        std::fs::create_dir_all(dir.join("dots")).unwrap();
        std::fs::create_dir_all(dir.join("hypr")).unwrap();
        write(&dir.join("dots/hyprland.conf"), "source = binds.conf\n");
        std::os::unix::fs::symlink(
            dir.join("dots/hyprland.conf"),
            dir.join("hypr/hyprland.conf"),
        )
        .unwrap();
        write(
            &dir.join("hypr/binds.conf"),
            "bind = SUPER, A, exec, osd_bogus_beside_symlink\n",
        );
        let scan = scan_binds(dir.join("hypr/hyprland.conf").to_str().unwrap());
        assert_eq!(scan.checked, 1);
        assert!(has_missing(&scan, "osd_bogus_beside_symlink"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn commands_resolve_from_home() {
        // Relative commands resolve against Hyprland's working directory (the
        // home directory), and directories are not executables.
        use std::os::unix::fs::PermissionsExt;
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("home_cmds");
        std::env::set_var("HOME", &dir);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let script = dir.join("bin/launch.sh");
        write(&script, "#!/bin/sh\n");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        write(
            &dir.join("hyprland.conf"),
            "bind = SUPER, A, exec, bin/launch.sh\n\
             bind = SUPER, B, exec, ~/bin/launch.sh\n\
             bind = SUPER, C, exec, ~/bin\n",
        );
        let scan = scan_binds(dir.join("hyprland.conf").to_str().unwrap());
        assert_eq!(scan.checked, 3);
        assert_eq!(scan.missing, vec!["~/bin".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_command_row_is_explained() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("binds_explain");
        std::fs::create_dir_all(dir.join("hypr")).unwrap();
        write(
            &dir.join("hypr/hyprland.conf"),
            "bind = SUPER, A, exec, osd_bogus_explain_cmd\n",
        );
        let saved = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let mut r = Vec::new();
        check_binds(&mut r);
        match saved {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].status, CheckStatus::Warn);
        assert!(r[0].explain.contains("PATH"), "{}", r[0].explain);
    }

    #[test]
    fn one_missing_command_gets_one_singular_row() {
        let r = missing_binds_row(&["osd_bogus_a".to_string()]);
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "1 Hyprland bind command not found");
        assert_eq!(r.detail, "osd_bogus_a");
        assert!(r.explain.contains("PATH"));
    }

    #[test]
    fn three_missing_commands_get_one_plural_row_in_order() {
        let found: Vec<String> = ["osd_c", "osd_a", "osd_b"].map(String::from).to_vec();
        let r = missing_binds_row(&found);
        assert_eq!(r.message, "3 Hyprland bind commands not found");
        assert_eq!(r.detail, "osd_c, osd_a, osd_b");
    }

    #[test]
    fn three_bad_binds_in_a_config_add_exactly_one_row() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("binds_one_row");
        std::fs::create_dir_all(dir.join("hypr")).unwrap();
        write(
            &dir.join("hypr/hyprland.conf"),
            "bind = SUPER, A, exec, osd_bogus_x\nbind = SUPER, B, exec, osd_bogus_y\nbind = SUPER, C, exec, osd_bogus_z\n",
        );
        let saved = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let mut r = Vec::new();
        check_binds(&mut r);
        match saved {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].message, "3 Hyprland bind commands not found");
        assert_eq!(r[0].detail, "osd_bogus_x, osd_bogus_y, osd_bogus_z");
    }

    #[test]
    fn unreadable_root_is_flagged() {
        // A root config that exists but cannot be read (here: a directory,
        // which stays unreadable even as root) must not look like a clean
        // scan of zero binds.
        let dir = unique_dir("unreadable");
        let root = dir.join("hyprland.conf");
        std::fs::create_dir_all(&root).unwrap();
        let scan = scan_binds(root.to_str().unwrap());
        assert!(!scan.root_read);
        assert_eq!(scan.checked, 0);

        // An empty but readable root is a clean scan.
        let ok = dir.join("empty.conf");
        write(&ok, "");
        assert!(scan_binds(ok.to_str().unwrap()).root_read);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn relative_include() {
        let dir = unique_dir("rel");
        write(&dir.join("hyprland.conf"), "source = binds.conf\n");
        write(
            &dir.join("binds.conf"),
            "bind = SUPER, Return, exec, sh\nbind = SUPER, X, exec, osd_bogus_inc\n",
        );
        let scan = scan_binds(dir.join("hyprland.conf").to_str().unwrap());
        assert_eq!(scan.checked, 2);
        assert!(has_missing(&scan, "osd_bogus_inc"));
        assert_eq!(scan.missing.len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tilde_include() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("tilde");
        std::env::set_var("HOME", &dir);
        std::fs::create_dir_all(dir.join("inc")).unwrap();
        write(&dir.join("hyprland.conf"), "source = ~/inc/sub.conf\n");
        write(
            &dir.join("inc/sub.conf"),
            "bind = SUPER, A, exec, osd_bogus_tilde\n",
        );
        let scan = scan_binds(dir.join("hyprland.conf").to_str().unwrap());
        assert_eq!(scan.checked, 1);
        assert!(has_missing(&scan, "osd_bogus_tilde"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn envvar_include() {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("env");
        std::env::set_var("OSD_TEST_ENVDIR", &dir);
        write(
            &dir.join("hyprland.conf"),
            "source = $OSD_TEST_ENVDIR/env.conf\nsource = ${OSD_TEST_ENVDIR}/env2.conf\n",
        );
        write(
            &dir.join("env.conf"),
            "bind = SUPER, B, exec, osd_bogus_env1\n",
        );
        write(
            &dir.join("env2.conf"),
            "bind = SUPER, C, exec, osd_bogus_env2\n",
        );
        let scan = scan_binds(dir.join("hyprland.conf").to_str().unwrap());
        assert_eq!(scan.checked, 2);
        assert!(has_missing(&scan, "osd_bogus_env1"));
        assert!(has_missing(&scan, "osd_bogus_env2"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn glob_include() {
        let dir = unique_dir("glob");
        std::fs::create_dir_all(dir.join("parts")).unwrap();
        write(&dir.join("hyprland.conf"), "source = parts/*.conf\n");
        write(
            &dir.join("parts/a.conf"),
            "bind = SUPER, A, exec, osd_bogus_glob_a\n",
        );
        write(
            &dir.join("parts/b.conf"),
            "bind = SUPER, B, exec, osd_bogus_glob_b\n",
        );
        let scan = scan_binds(dir.join("hyprland.conf").to_str().unwrap());
        assert_eq!(scan.checked, 2);
        assert!(has_missing(&scan, "osd_bogus_glob_a"));
        assert!(has_missing(&scan, "osd_bogus_glob_b"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cycle_terminates() {
        let dir = unique_dir("cycle");
        write(
            &dir.join("a.conf"),
            "source = b.conf\nbind = SUPER, A, exec, osd_bogus_cyc_a\n",
        );
        write(
            &dir.join("b.conf"),
            "source = a.conf\nbind = SUPER, B, exec, osd_bogus_cyc_b\n",
        );
        let scan = scan_binds(dir.join("a.conf").to_str().unwrap());
        assert_eq!(scan.checked, 2);
        assert!(has_missing(&scan, "osd_bogus_cyc_a"));
        assert!(has_missing(&scan, "osd_bogus_cyc_b"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn depth_guard() {
        let dir = unique_dir("depth");
        let chain = MAX_INCLUDE_DEPTH + 5;
        for i in 0..chain {
            let content = if i + 1 < chain {
                format!(
                    "source = f{}.conf\nbind = SUPER, A, exec, osd_bogus_d{}\n",
                    i + 1,
                    i
                )
            } else {
                format!("bind = SUPER, A, exec, osd_bogus_d{i}\n")
            };
            write(&dir.join(format!("f{i}.conf")), &content);
        }
        let scan = scan_binds(dir.join("f0.conf").to_str().unwrap());
        assert_eq!(scan.checked, MAX_INCLUDE_DEPTH + 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bindd_description_field() {
        let dir = unique_dir("bindd");
        write(
            &dir.join("hyprland.conf"),
            "bindd = SUPER, Return, Terminal, exec, sh\nbindd = SUPER, X, Some App, exec, osd_bogus_bindd\nbindde = SUPER, Y, Repeating, exec, osd_bogus_bindde\n",
        );
        let scan = scan_binds(dir.join("hyprland.conf").to_str().unwrap());
        assert_eq!(scan.checked, 3);
        assert!(has_missing(&scan, "osd_bogus_bindd"));
        assert!(has_missing(&scan, "osd_bogus_bindde"));
        assert!(!has_missing(&scan, "sh"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Run the check on a root config holding `body`, after `prepare` saw its
    /// directory.
    fn check_in(body: &str, prepare: impl FnOnce(&std::path::Path)) -> CheckResult {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("binds_check");
        std::fs::create_dir_all(dir.join("hypr")).unwrap();
        write(&dir.join("hypr/hyprland.conf"), body);
        prepare(&dir.join("hypr"));
        let saved = std::env::var_os("XDG_CONFIG_HOME");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let mut r = Vec::new();
        check_binds(&mut r);
        match saved {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(r.len(), 1);
        r.remove(0)
    }

    #[test]
    fn an_include_that_does_not_answer_is_not_ok() {
        // The hardening request: a scan never hangs, and what it could not read is a WARN.
        // An include is listed, resolved and then read; each step can be the
        // one that gets no answer.
        let listing = check_in("source = slow.conf\n", |hypr| dead(&hypr.join("slow.conf")));
        let resolving = check_in("source = sl*.conf\n", |hypr| dead(&hypr.join("slow.conf")));
        let reading = check_in("source = link.conf\n", |hypr| {
            dead(&hypr.join("slow.conf"));
            std::os::unix::fs::symlink("slow.conf", hypr.join("link.conf")).unwrap();
        });
        for r in [listing, resolving, reading] {
            assert_eq!(r.status, CheckStatus::Warn);
            assert_eq!(r.message, "Could not fully inspect Hyprland config");
        }
    }

    /// A healthy file that the scan believes did not answer.
    fn dead(path: &std::path::Path) {
        write(path, "bind = SUPER, A, exec, sh\n");
        // The name the scan asks about once symlinks above it are resolved.
        let dir = path.parent().unwrap().canonicalize().unwrap();
        for p in [path.to_path_buf(), dir.join(path.file_name().unwrap())] {
            crate::util::fs::remember_unanswered(p.to_str().unwrap());
        }
    }

    #[test]
    fn doubling_variables_stop_at_the_expansion_limit() {
        // The hardening request: variable expansion has a size limit. 40 doublings of ten
        // bytes would be 10 TiB without one.
        let mut body = String::from("bind = SUPER, A, exec, osd_bogus_before\n$a0 = xxxxxxxxxx\n");
        for i in 1..=40 {
            body.push_str(&format!("$a{i} = $a{}$a{}\n", i - 1, i - 1));
        }
        let r = check_in(&body, |_| {});
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(
            r.message,
            "1 Hyprland bind command not found (scan incomplete)"
        );
        assert_eq!(r.detail, "osd_bogus_before");
    }

    #[test]
    fn one_line_cannot_build_an_oversized_value() {
        // The hardening request: the limit applies while the text is built, so one line of
        // many references never allocates their total.
        let mut scan = BindScan::default();
        assert!(scan.define_var(&format!("$big = {}", "x".repeat(40_000))));
        assert_eq!(scan.expand_vars("$big").map(|s| s.len()), Some(40_000));
        assert_eq!(scan.expand_vars("$big $big"), None);
    }

    #[test]
    fn many_expansions_share_one_budget() {
        // The hardening request: each line is under the per-value limit, all of them are not.
        let mut body = format!("$big = {}\n", "x".repeat(60_000));
        body.push_str(&"bind = SUPER, A, exec, sh $big\n".repeat(100));
        let r = check_in(&body, |_| {});
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "Could not fully inspect Hyprland config");
    }

    #[test]
    fn missing_source_skipped() {
        let dir = unique_dir("missing");
        write(
            &dir.join("hyprland.conf"),
            "source = does_not_exist.conf\nbind = SUPER, Z, exec, osd_bogus_after\n",
        );
        let scan = scan_binds(dir.join("hyprland.conf").to_str().unwrap());
        assert_eq!(scan.checked, 1);
        assert!(has_missing(&scan, "osd_bogus_after"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
