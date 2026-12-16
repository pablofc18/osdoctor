//! Optional TOML config file: check thresholds and per-check modes.
//! Parsed with `toml` + serde into a raw form, then validated into `Config`.
//! A missing default file means defaults; every other problem is an error.

use crate::checks;
use crate::model::{CheckResult, CheckStatus};
use crate::util::fs::{config_home, display_path, join_path};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use toml::Spanned;

/// The largest config file read; a real one is a few hundred bytes.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// What to do with a check: skip it, or report its WARN/FAIL rows as WARN or FAIL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Warn,
    Fail,
}

/// Limits used by the checks that compare a reading with a threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thresholds {
    /// WARN when / has less free space than this many GB.
    pub disk_warn_gb: u64,
    /// FAIL when / has less free space than this many GB.
    pub disk_fail_gb: u64,
    /// WARN when a separate /boot has less free space than this many MB.
    pub boot_warn_mb: u64,
    /// FAIL when a separate /boot has less free space than this many MB.
    pub boot_fail_mb: u64,
    /// WARN when less than this percentage of memory is available.
    pub memory_warn_percent: u64,
    /// WARN when the last full system upgrade is older than this many days.
    pub upgrade_warn_days: u64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Thresholds {
            disk_warn_gb: 10,
            disk_fail_gb: 2,
            // A kernel upgrade rewrites the kernel and its initramfs images
            // (about 100-200 MB with a fallback image on Arch): below 100 MB
            // the next one will likely not fit, below 300 MB there is little
            // room for a second kernel or a larger initramfs.
            boot_warn_mb: 300,
            boot_fail_mb: 100,
            memory_warn_percent: 10,
            upgrade_warn_days: 30,
        }
    }
}

/// A validated config. `Config::default()` is the behavior with no file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub thresholds: Thresholds,
    /// Check ID to mode; IDs not listed run normally.
    pub checks: BTreeMap<String, Mode>,
    /// When set (by `--only`), only these checks run. Not read from the file.
    pub only: Option<BTreeSet<String>>,
}

/// A config problem, already prefixed with the file path (the CLI adds `osdoctor: `).
#[derive(Debug, PartialEq)]
pub struct ConfigError(pub String);

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    thresholds: Option<RawThresholds>,
    #[serde(default)]
    checks: BTreeMap<Spanned<String>, Spanned<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawThresholds {
    disk_warn_gb: Option<Spanned<u64>>,
    disk_fail_gb: Option<Spanned<u64>>,
    boot_warn_mb: Option<Spanned<u64>>,
    boot_fail_mb: Option<Spanned<u64>>,
    memory_warn_percent: Option<Spanned<u64>>,
    upgrade_warn_days: Option<Spanned<u64>>,
}

/// 1-based line number of byte offset `pos` in `text`.
fn line_of(text: &str, pos: usize) -> usize {
    text.as_bytes()[..pos.min(text.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

impl Config {
    /// Parse and validate config `text`; `path` is only used in error messages.
    pub fn parse(text: &str, path: &str) -> Result<Config, ConfigError> {
        let shown = display_path(path);
        let err = |msg: String| ConfigError(format!("{shown}: {msg}"));
        let raw: RawConfig =
            toml::from_str(text).map_err(|e| err(e.to_string().trim_end().to_string()))?;

        let mut config = Config::default();
        let line = |s: &std::ops::Range<usize>| line_of(text, s.start);

        if let Some(t) = raw.thresholds {
            let th = &mut config.thresholds;
            if let Some(v) = &t.disk_warn_gb {
                th.disk_warn_gb = *v.get_ref();
            }
            if let Some(v) = &t.disk_fail_gb {
                th.disk_fail_gb = *v.get_ref();
            }
            if let Some(v) = &t.boot_warn_mb {
                th.boot_warn_mb = *v.get_ref();
            }
            if let Some(v) = &t.boot_fail_mb {
                th.boot_fail_mb = *v.get_ref();
            }
            if let Some(v) = &t.upgrade_warn_days {
                th.upgrade_warn_days = *v.get_ref();
            }
            for (fail_key, fail, fail_raw, warn_key, warn, warn_raw) in [
                (
                    "disk_fail_gb",
                    th.disk_fail_gb,
                    &t.disk_fail_gb,
                    "disk_warn_gb",
                    th.disk_warn_gb,
                    &t.disk_warn_gb,
                ),
                (
                    "boot_fail_mb",
                    th.boot_fail_mb,
                    &t.boot_fail_mb,
                    "boot_warn_mb",
                    th.boot_warn_mb,
                    &t.boot_warn_mb,
                ),
            ] {
                if fail > warn {
                    // Point at the fail key if set, else at the warn key (one is
                    // set, since the defaults are consistent).
                    let at = fail_raw.as_ref().or(warn_raw.as_ref());
                    let n = at.map_or(1, |v| line(&v.span()));
                    return Err(err(format!(
                        "{fail_key} ({fail}) must not exceed {warn_key} ({warn}) at line {n}"
                    )));
                }
            }
            if let Some(v) = &t.memory_warn_percent {
                let pct = *v.get_ref();
                if pct > 100 {
                    return Err(err(format!(
                        "memory_warn_percent must be between 0 and 100, got {pct} at line {}",
                        line(&v.span())
                    )));
                }
                th.memory_warn_percent = pct;
            }
        }

        for (key, value) in &raw.checks {
            let id = key.get_ref();
            if !checks::is_known(id) {
                return Err(err(format!(
                    "unknown check \"{id}\" at line {} ({})",
                    line(&key.span()),
                    checks::LIST_HINT
                )));
            }
            let mode = match value.get_ref().as_str() {
                "off" => Mode::Off,
                "warn" => Mode::Warn,
                "fail" => Mode::Fail,
                other => {
                    return Err(err(format!(
                        "invalid mode \"{other}\" for {id} at line {}: expected \"off\", \"warn\" or \"fail\"",
                        line(&value.span())
                    )))
                }
            };
            config.checks.insert(id.clone(), mode);
        }

        Ok(config)
    }

    /// Load the config from `explicit` (must exist), or from
    /// `$XDG_CONFIG_HOME/osdoctor/config.toml` (defaults if it does not exist).
    pub fn load(explicit: Option<&str>) -> Result<Config, ConfigError> {
        match explicit {
            Some(p) => Self::read(p, false),
            None => Self::read(&Self::default_path(), true),
        }
    }

    /// The file `load(explicit)` reads, as shown in messages.
    pub fn source_path(explicit: Option<&str>) -> String {
        display_path(&explicit.map_or_else(Self::default_path, str::to_string))
    }

    fn default_path() -> String {
        join_path(&config_home(), "osdoctor/config.toml")
    }

    /// Read and parse `path`. With `missing_ok`, a file that does not exist
    /// means defaults; any other failure (permissions, a directory, bad
    /// UTF-8, a file that is not a regular file or is too large) is always an
    /// error, so a config is never silently ignored.
    fn read(path: &str, missing_ok: bool) -> Result<Config, ConfigError> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let fail = |e: &dyn fmt::Display| ConfigError(format!("{}: {e}", display_path(path)));
        let check_kind = |meta: &std::fs::Metadata| {
            use std::os::unix::fs::FileTypeExt;
            let t = meta.file_type();
            // /dev/null is the documented way to force the defaults.
            if t.is_file() || t.is_char_device() {
                Ok(())
            } else {
                Err(fail(&"not a regular file"))
            }
        };

        // Stat before opening: opening a FIFO for reading blocks until a
        // writer appears, which would hang the run.
        match std::fs::metadata(path) {
            Ok(meta) => check_kind(&meta)?,
            Err(e) if missing_ok && e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Config::default())
            }
            Err(e) => return Err(fail(&e)),
        }
        // O_NONBLOCK keeps a file swapped for a FIFO after the stat from
        // blocking the open; the descriptor is checked again below.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| fail(&e))?;
        check_kind(&file.metadata().map_err(|e| fail(&e))?)?;

        let mut bytes = Vec::new();
        file.take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| fail(&e))?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err(fail(&"larger than 1 MiB"));
        }
        let text = String::from_utf8(bytes).map_err(|e| fail(&e))?;
        Self::parse(&text, path)
    }

    /// Whether the check `id` should run: it is not `off`, and it is one of
    /// the checks `restrict_to` was given, if it was called.
    pub fn enabled(&self, id: &str) -> bool {
        let selected = self.only.as_ref().is_none_or(|only| only.contains(id));
        selected && self.checks.get(id) != Some(&Mode::Off)
    }

    /// Run only the checks in `ids` (from `--only`). A check that the config
    /// turns off stays off.
    pub fn restrict_to(&mut self, ids: BTreeSet<String>) {
        self.only = Some(ids);
    }

    /// The ids in `ids` that the config turns `off`, in order.
    pub fn turned_off<'a>(&self, ids: &'a BTreeSet<String>) -> Vec<&'a str> {
        ids.iter()
            .filter(|id| self.checks.get(id.as_str()) == Some(&Mode::Off))
            .map(String::as_str)
            .collect()
    }

    /// Rewrite WARN/FAIL results whose check has a `warn` or `fail` mode.
    /// OK and SKIP results are never changed.
    pub fn apply_overrides(&self, results: &mut [CheckResult]) {
        for r in results {
            if !matches!(r.status, CheckStatus::Warn | CheckStatus::Fail) {
                continue;
            }
            match self.checks.get(r.id) {
                Some(Mode::Warn) => r.status = CheckStatus::Warn,
                Some(Mode::Fail) => r.status = CheckStatus::Fail,
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "/cfg/config.toml";

    #[test]
    fn empty_file_is_defaults() {
        assert_eq!(Config::parse("", P).unwrap(), Config::default());
        assert_eq!(
            Config::parse("# only a comment\n", P).unwrap(),
            Config::default()
        );
        assert_eq!(
            Config::default().thresholds,
            Thresholds {
                disk_warn_gb: 10,
                disk_fail_gb: 2,
                boot_warn_mb: 300,
                boot_fail_mb: 100,
                memory_warn_percent: 10,
                upgrade_warn_days: 30
            }
        );
    }

    #[test]
    fn thresholds_parse() {
        let c = Config::parse(
            "[thresholds]\ndisk_warn_gb = 50\ndisk_fail_gb = 5\nboot_warn_mb = 500\nboot_fail_mb = 0\nmemory_warn_percent = 20\nupgrade_warn_days = 7\n",
            P,
        )
        .unwrap();
        assert_eq!(
            c.thresholds,
            Thresholds {
                disk_warn_gb: 50,
                disk_fail_gb: 5,
                boot_warn_mb: 500,
                boot_fail_mb: 0,
                memory_warn_percent: 20,
                upgrade_warn_days: 7
            }
        );
        // Partial tables keep the other defaults.
        assert_eq!(
            Config::parse("[thresholds]\ndisk_fail_gb = 1\n", P)
                .unwrap()
                .thresholds
                .disk_warn_gb,
            10
        );
    }

    #[test]
    fn modes_parse() {
        let c = Config::parse(
            "[checks]\nwaybar-scripts = \"warn\"\npacman-log = \"off\"\nhyprland-binds = \"fail\"\n",
            P,
        )
        .unwrap();
        assert_eq!(c.checks.get("waybar-scripts"), Some(&Mode::Warn));
        assert_eq!(c.checks.get("pacman-log"), Some(&Mode::Off));
        assert_eq!(c.checks.get("hyprland-binds"), Some(&Mode::Fail));
    }

    #[test]
    fn syntax_error_has_path_and_line() {
        let e = Config::parse("[thresholds\n", P).unwrap_err().0;
        assert!(e.starts_with("/cfg/config.toml: "), "{e}");
        assert!(e.contains("line 1"), "{e}");
        assert!(!e.ends_with('\n'), "{e:?}");
    }

    #[test]
    fn unknown_table_or_key_is_error() {
        assert!(Config::parse("[treshold]\n", P)
            .unwrap_err()
            .0
            .contains("treshold"));
        assert!(Config::parse("[thresholds]\ndisk_warn = 3\n", P)
            .unwrap_err()
            .0
            .contains("disk_warn"));
    }

    #[test]
    fn wrong_type_or_negative_is_error() {
        assert!(Config::parse("[thresholds]\ndisk_warn_gb = \"ten\"\n", P).is_err());
        assert!(Config::parse("[thresholds]\ndisk_warn_gb = -1\n", P).is_err());
        assert!(Config::parse("[thresholds]\ndisk_warn_gb = 1.5\n", P).is_err());
    }

    #[test]
    fn unknown_check_id_names_line_and_how_to_list_checks() {
        let e = Config::parse("[checks]\n\nwaybar-script = \"off\"\n", P)
            .unwrap_err()
            .0;
        assert!(
            e.contains("unknown check \"waybar-script\" at line 3"),
            "{e}"
        );
        assert!(
            e.ends_with("(run 'osdoctor checks' to list the known checks)"),
            "{e}"
        );
    }

    #[test]
    fn bad_mode_names_line_and_choices() {
        let e = Config::parse("[checks]\npacman-log = \"disabled\"\n", P)
            .unwrap_err()
            .0;
        assert!(e.contains("line 2"), "{e}");
        assert!(e.contains("\"off\", \"warn\" or \"fail\""), "{e}");
    }

    #[test]
    fn threshold_ranges_validated() {
        let e = Config::parse("[thresholds]\ndisk_warn_gb = 5\ndisk_fail_gb = 8\n", P)
            .unwrap_err()
            .0;
        assert!(
            e.contains("disk_fail_gb (8) must not exceed disk_warn_gb (5)"),
            "{e}"
        );
        let e = Config::parse("[thresholds]\nboot_warn_mb = 50\n\nboot_fail_mb = 80\n", P)
            .unwrap_err()
            .0;
        assert!(
            e.contains("boot_fail_mb (80) must not exceed boot_warn_mb (50) at line 4"),
            "{e}"
        );
        // Lowering only boot_warn_mb below the default fail points at it.
        let e = Config::parse("[thresholds]\nboot_warn_mb = 50\n", P)
            .unwrap_err()
            .0;
        assert!(
            e.contains("boot_fail_mb (100) must not exceed boot_warn_mb (50) at line 2"),
            "{e}"
        );
        assert!(Config::parse("[thresholds]\nboot_mb = 1\n", P)
            .unwrap_err()
            .0
            .contains("boot_mb"));
        let e = Config::parse("[thresholds]\nmemory_warn_percent = 101\n", P)
            .unwrap_err()
            .0;
        assert!(
            e.contains("memory_warn_percent") && e.contains("line 2"),
            "{e}"
        );
    }

    #[test]
    fn restrict_to_runs_only_the_named_checks_and_keeps_off() {
        let mut c = Config::parse("[checks]\npacman-log = \"off\"\n", P).unwrap();
        c.restrict_to(["pacman-log", "tmp-writable"].map(String::from).into());
        assert!(c.enabled("tmp-writable"));
        assert!(!c.enabled("pacman-log"), "off in the config stays off");
        assert!(!c.enabled("kernel-version"), "not named");
    }

    #[test]
    fn turned_off_lists_only_the_named_ids_the_config_disables() {
        let c = Config::parse(
            "[checks]\ntime-sync = \"off\"\nmemory-info = \"warn\"\nkernel-version = \"off\"\n",
            "c.toml",
        )
        .unwrap();
        let ids: BTreeSet<String> = ["time-sync", "memory-info", "tmp-writable"]
            .map(String::from)
            .into();
        assert_eq!(c.turned_off(&ids), ["time-sync"]);
    }

    #[test]
    fn enabled_and_overrides() {
        let c = Config::parse(
            "[checks]\npacman-log = \"off\"\nwaybar-scripts = \"warn\"\nhyprland-binds = \"fail\"\n",
            P,
        )
        .unwrap();
        assert!(!c.enabled("pacman-log"));
        assert!(c.enabled("waybar-scripts") && c.enabled("kernel-version"));
        let mut r = vec![
            CheckResult::problem(
                "waybar-scripts",
                "Desktop",
                CheckStatus::Fail,
                "m",
                "",
                "E.",
            ),
            CheckResult::problem(
                "hyprland-binds",
                "Desktop",
                CheckStatus::Warn,
                "m",
                "",
                "E.",
            ),
            CheckResult::new("hyprland-binds", "Desktop", CheckStatus::Ok, "m", ""),
            CheckResult::new("waybar-scripts", "Desktop", CheckStatus::Skip, "m", ""),
            CheckResult::problem("tmp-writable", "System", CheckStatus::Fail, "m", "", "E."),
        ];
        c.apply_overrides(&mut r);
        let s: Vec<_> = r.iter().map(|x| x.status).collect();
        assert_eq!(
            s,
            [
                CheckStatus::Warn,
                CheckStatus::Fail,
                CheckStatus::Ok,
                CheckStatus::Skip,
                CheckStatus::Fail
            ]
        );
    }

    #[test]
    fn overrides_keep_explanation() {
        let c = Config::parse("[checks]\nwaybar-scripts = \"warn\"\n", P).unwrap();
        let mut r = vec![CheckResult::problem(
            "waybar-scripts",
            "Desktop",
            CheckStatus::Fail,
            "m",
            "",
            "Because.",
        )];
        c.apply_overrides(&mut r);
        assert_eq!((r[0].status, r[0].explain), (CheckStatus::Warn, "Because."));
    }

    #[test]
    fn example_config_is_valid() {
        let c = Config::parse(
            include_str!("../examples/config.toml"),
            "examples/config.toml",
        )
        .unwrap();
        assert_eq!(c.checks.get("waybar-scripts"), Some(&Mode::Warn));
        // The example documents the defaults.
        assert_eq!(c.thresholds, Thresholds::default());
    }

    #[test]
    fn load_explicit_missing_is_error() {
        let e = Config::load(Some("/nonexistent/osdoctor.toml"))
            .unwrap_err()
            .0;
        assert!(e.starts_with("/nonexistent/osdoctor.toml: "), "{e}");
    }

    #[test]
    fn load_unreadable_path_is_error() {
        // A directory is unreadable as a file, even as root.
        let dir = crate::unique_dir("cfg_dir");
        assert!(Config::load(Some(dir.to_str().unwrap())).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_refuses_a_fifo_without_blocking() {
        let dir = crate::unique_dir("cfg_fifo");
        let fifo = dir.join("config.toml");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: c is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let e = Config::load(Some(fifo.to_str().unwrap())).unwrap_err().0;
        assert!(e.ends_with(": not a regular file"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_refuses_a_directory_and_a_socket() {
        let dir = crate::unique_dir("cfg_kind");
        let sock = dir.join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        for p in [&dir, &sock] {
            let e = Config::load(Some(p.to_str().unwrap())).unwrap_err().0;
            assert!(e.starts_with(&format!("{}: ", p.display())), "{e}");
        }
        let e = Config::load(Some(sock.to_str().unwrap())).unwrap_err().0;
        assert!(e.ends_with(": not a regular file"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_dev_null_is_the_defaults() {
        assert_eq!(Config::load(Some("/dev/null")), Ok(Config::default()));
    }

    #[test]
    fn load_size_limit_is_one_mib() {
        let dir = crate::unique_dir("cfg_big");
        let f = dir.join("config.toml");
        let path = f.to_str().unwrap();
        let comment = |n: usize| format!("{}\n", "#".repeat(n - 1));
        std::fs::write(&f, comment(1024 * 1024)).unwrap();
        assert_eq!(Config::load(Some(path)), Ok(Config::default()));
        std::fs::write(&f, comment(1024 * 1024 + 1)).unwrap();
        let e = Config::load(Some(path)).unwrap_err().0;
        assert!(e.ends_with(": larger than 1 MiB"), "{e}");
        // An endless character device is cut off, not read to the end.
        let e = Config::load(Some("/dev/zero")).unwrap_err().0;
        assert!(e.ends_with(": larger than 1 MiB"), "{e}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_non_utf8_is_error() {
        let dir = crate::unique_dir("cfg_utf8");
        let f = dir.join("config.toml");
        std::fs::write(&f, b"[checks]\n\xff\xfe = \"off\"\n").unwrap();
        assert!(Config::load(Some(f.to_str().unwrap())).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_default_path() {
        let _env = crate::ENV_MUTEX.lock().unwrap();
        let saved = std::env::var_os("XDG_CONFIG_HOME");
        let dir = crate::unique_dir("cfg_xdg");
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let file = dir.join("osdoctor/config.toml");

        let missing = Config::load(None);

        std::fs::create_dir_all(dir.join("osdoctor")).unwrap();
        std::fs::write(&file, "[checks]\npacman-log = \"off\"\n").unwrap();
        let present = Config::load(None);

        // A directory that cannot be searched hides whether the file exists;
        // that is an error, not "no config" (root bypasses permissions).
        let perms = |mode| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("osdoctor"), std::fs::Permissions::from_mode(mode))
                .unwrap()
        };
        perms(0o000);
        // SAFETY: geteuid has no preconditions.
        let is_root = unsafe { libc::geteuid() } == 0;
        let hidden = Config::load(None);
        perms(0o755);

        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        let unreadable = Config::load(None);

        match saved {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
        std::fs::remove_dir_all(&dir).ok();

        assert_eq!(missing, Ok(Config::default()));
        assert_eq!(present.unwrap().checks.get("pacman-log"), Some(&Mode::Off));
        assert!(is_root || hidden.is_err(), "{hidden:?}");
        assert!(unreadable.is_err());
    }
}
