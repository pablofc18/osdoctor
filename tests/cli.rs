use std::os::fd::FromRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

/// A fresh empty directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> TempDir {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "osdoctor-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

/// The binary, isolated from the developer's real config: HOME and
/// XDG_CONFIG_HOME point at a directory that does not exist, so no config
/// file is found. Tests that need a config use `bin_in`.
fn bin() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_osdoctor"));
    cmd.env("HOME", "/nonexistent")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .env_remove("WAYBAR_CONFIG_DIR");
    cmd
}

/// A fresh config home; returns it and the path of its default config file.
fn config_home_with(contents: &str) -> (TempDir, PathBuf) {
    let dir = TempDir::new();
    let cfg_dir = dir.join("osdoctor");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let file = cfg_dir.join("config.toml");
    std::fs::write(&file, contents).unwrap();
    (dir, file)
}

fn bin_in(home: &Path) -> Command {
    let mut cmd = bin();
    cmd.env("HOME", home).env("XDG_CONFIG_HOME", home);
    cmd
}

const SYSTEM_OFF_EXCEPT_TMP: &str =
    "[checks]\nkernel-version = \"off\"\nkernel-modules-match = \"off\"\nroot-disk-space = \"off\"\nboot-disk-space = \"off\"\nmemory-info = \"off\"\nrecent-coredumps = \"off\"\ntime-sync = \"off\"\n";

#[test]
fn version_prints_exact_line() {
    let out = bin().arg("version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("osdoctor {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn short_and_long_aliases_match_commands() {
    for (alias, cmd) in [
        ("-V", "version"),
        ("--version", "version"),
        ("-h", "help"),
        ("--help", "help"),
    ] {
        let a = bin().arg(alias).output().unwrap();
        let c = bin().arg(cmd).output().unwrap();
        assert_eq!(a.status.code(), Some(0), "{alias}");
        assert_eq!(a.stdout, c.stdout, "{alias}");
    }
}

#[test]
fn help_mentions_usage() {
    let out = bin().arg("help").output().unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("Usage:"));
    assert!(s.contains("osdoctor <command> [options]"));
}

#[test]
fn scan_json_is_well_formed() {
    let out = bin().args(["scan", "--json"]).output().unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.starts_with("{\n"));
    assert!(s.contains("\"groups\""));
    assert!(s.trim_end().ends_with('}'));
    // exit code is 0/1/2 depending on host; just require a defined code.
    assert!(matches!(out.status.code(), Some(0) | Some(1) | Some(2)));
}

#[test]
fn usage_errors_exit_three() {
    let cases: [&[&str]; 4] = [
        &[],                 // no command
        &["bogus"],          // unknown command
        &["--nope"],         // unknown option
        &["scan", "system"], // extra argument
    ];
    for args in cases {
        let out = bin().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        assert!(out.stderr.starts_with(b"osdoctor: "), "{args:?}");
    }
}

/// A Stdio whose read end is already closed, so every write fails with EPIPE
/// (Rust ignores SIGPIPE, so the write returns an error instead of killing us).
fn closed_pipe() -> Stdio {
    let mut fds = [0; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    unsafe {
        libc::close(fds[0]);
        Stdio::from_raw_fd(fds[1])
    }
}

#[test]
fn closed_stdout_is_not_a_crash() {
    // `osdoctor scan | head -1` style: the reader goes away. The output is
    // simply unwanted; no panic, and the exit code still reflects the checks.
    for args in [
        &["desktop"][..],
        &["desktop", "--json"],
        &["help"],
        &["version"],
    ] {
        let out = bin()
            .args(args)
            .stdout(closed_pipe())
            .stderr(Stdio::piped())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
        assert!(
            matches!(out.status.code(), Some(0) | Some(1) | Some(2)),
            "{args:?}: {:?}",
            out.status
        );
    }
}

#[test]
fn unwritable_stdout_is_an_internal_error() {
    // Any other write failure (here: a full device) means the report was
    // lost, which is exit code 3 with a message, not a panic.
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let out = bin()
        .arg("version")
        .stdout(full)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(3), "{stderr}");
    assert!(
        stderr.starts_with("osdoctor: cannot write output:"),
        "{stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn config_off_removes_checks_and_overrides_apply() {
    let (home, file) =
        config_home_with(&format!("{SYSTEM_OFF_EXCEPT_TMP}tmp-writable = \"fail\"\n"));
    let out = bin_in(&home)
        .args(["system", "--json", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert_eq!(s.matches("\"id\"").count(), 1, "{s}");
    assert!(s.contains("\"tmp-writable\""));
    let code = out.status.code();
    if s.contains("\"status\": \"ok\"") {
        assert_eq!(code, Some(0));
    } else {
        assert_eq!(code, Some(2), "{s}");
    }
}

#[test]
fn invalid_config_exits_three_with_path() {
    let (home, file) = config_home_with("[checks]\nwaybar-script = \"off\"\n");
    let out = bin_in(&home)
        .args(["scan", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.starts_with("osdoctor: "), "{err}");
    assert!(err.contains("config.toml"), "{err}");
    assert!(
        err.contains("unknown check \"waybar-script\" at line 2"),
        "{err}"
    );
}

#[test]
fn missing_explicit_config_exits_three() {
    let home = TempDir::new();
    let out = bin_in(&home)
        .args(["scan", "--config"])
        .arg(home.join("nope.toml"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("nope.toml"));
}

#[test]
fn default_config_location_is_used() {
    let (home, _) = config_home_with("[checks]\nkernel-version = \"off\"\n");
    let out = bin_in(&home).args(["system", "--json"]).output().unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("\"tmp-writable\""), "{s}");
    assert!(!s.contains("kernel-version"), "{s}");
}

#[test]
fn broken_config_does_not_block_help_or_version() {
    let (home, _) = config_home_with("[[[");
    for arg in ["help", "version", "-h", "-V"] {
        let out = bin_in(&home).arg(arg).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{arg}");
    }
}

#[test]
fn config_flag_without_value_exits_three() {
    let out = bin().args(["scan", "--config"]).output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--config requires a path"));
}

#[test]
fn config_flag_twice_exits_three() {
    let out = bin()
        .args(["scan", "--config", "a", "--config", "b"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--config given more than once"));
}

#[test]
fn strict_applies_after_overrides() {
    let base = "[thresholds]\nmemory_warn_percent = 100\n[checks]\nkernel-version = \"off\"\nkernel-modules-match = \"off\"\nroot-disk-space = \"off\"\nboot-disk-space = \"off\"\ntmp-writable = \"off\"\nrecent-coredumps = \"off\"\ntime-sync = \"off\"\n";
    let run = |extra: &str, strict: bool| {
        let (home, file) = config_home_with(&format!("{base}{extra}"));
        let mut cmd = bin_in(&home);
        cmd.args(["system", "--config"]).arg(&file);
        if strict {
            cmd.arg("--strict");
        }
        cmd.output().unwrap().status.code()
    };
    assert_eq!(run("memory-info = \"fail\"\n", false), Some(2));
    assert_eq!(run("memory-info = \"warn\"\n", false), Some(1));
    assert_eq!(run("memory-info = \"warn\"\n", true), Some(2));
}

#[test]
fn dev_null_config_means_defaults() {
    let (home, _) = config_home_with("[checks]\nkernel-version = \"off\"\n");
    let out = bin_in(&home)
        .args(["system", "--json", "--config", "/dev/null"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("kernel-version"));
}

const MEMORY_WARN_CONFIG: &str = "[checks]\nkernel-version = \"off\"\nkernel-modules-match = \"off\"\nroot-disk-space = \"off\"\nboot-disk-space = \"off\"\ntmp-writable = \"off\"\nrecent-coredumps = \"off\"\ntime-sync = \"off\"\n\n[thresholds]\nmemory_warn_percent = 100\n";

#[test]
fn explain_flag_shows_explanations() {
    let (home, f) = config_home_with(MEMORY_WARN_CONFIG);
    let run = |extra: &[&str]| {
        let out = bin_in(&home)
            .args(["system", "--config"])
            .arg(&f)
            .args(extra)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    assert!(!run(&[]).lines().any(|l| l.starts_with("      ? ")));
    assert!(run(&["--explain"])
        .lines()
        .any(|l| l.starts_with("      ? ")));
    assert!(run(&["--explain", "--json"]).contains("\"explain\": \""));
}

#[test]
fn explain_does_not_change_exit_code() {
    let (home, f) = config_home_with(MEMORY_WARN_CONFIG);
    let code = |extra: &[&str]| {
        bin_in(&home)
            .args(["system", "--config"])
            .arg(&f)
            .args(extra)
            .output()
            .unwrap()
            .status
            .code()
    };
    assert_eq!(code(&["--strict"]), Some(2));
    assert_eq!(code(&["--strict", "--explain"]), Some(2));
    assert_eq!(code(&[]), Some(1));
    assert_eq!(code(&["--explain"]), Some(1));
}

#[test]
fn explain_is_ignored_by_help_and_version() {
    for cmd in ["help", "version"] {
        let out = bin().args([cmd, "--explain"]).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{cmd}");
    }
}

/// A hung systemctl (stuck D-Bus, ...) must not hang the scan: the call is
/// killed after the subprocess time limit and reported as a warning. The
/// libsystemd build asks sd-bus first and never runs systemctl here.
#[cfg(not(feature = "libsystemd"))]
#[test]
fn hung_systemctl_times_out_instead_of_hanging() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let bin_dir = TempDir::new();
    let fake = bin_dir.join("systemctl");
    std::fs::write(&fake, "#!/bin/sh\nexec sleep 60\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());

    let (home, file) =
        config_home_with("[checks]\nfailed-user-services = \"off\"\naudio-stack = \"off\"\n");
    let start = Instant::now();
    let out = bin_in(&home)
        .env("PATH", path)
        .args(["services", "--json", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    let elapsed = start.elapsed();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
    assert!(s.contains("\"failed-system-services\""), "{s}");
    assert!(
        s.contains("Could not check system services: systemctl did not respond within 5s"),
        "{s}"
    );
    assert!(s.contains("\"status\": \"warn\""), "{s}");
    assert_eq!(out.status.code(), Some(1), "{s}");
}

#[cfg(not(feature = "libalpm"))]
fn package_sandbox_supported() -> bool {
    // SAFETY: this unused descriptor range probes flag support without changing an open fd.
    if unsafe {
        libc::syscall(
            libc::SYS_close_range,
            u32::MAX,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } != 0
    {
        return false;
    }
    Command::new("/usr/bin/bwrap")
        .args([
            "--unshare-all",
            "--unshare-user",
            "--disable-userns",
            "--die-with-parent",
            "--cap-drop",
            "ALL",
            "--ro-bind",
            "/",
            "/",
            "--proc",
            "/proc",
            "--remount-ro",
            "/proc",
            "--",
            "/usr/bin/awk",
            "BEGIN { root = 0 } { if ($5 == \"/\") root = 1; if ($6 !~ /(^|,)ro(,|$)/) exit 1 } END { if (!root) exit 1 }",
            "/proc/self/mountinfo",
        ])
        .output()
        .is_ok_and(|o| o.status.success())
}

// The read-only package worker must not inherit any caller-owned writable files.
#[cfg(not(feature = "libalpm"))]
#[test]
fn sandboxed_package_query_does_not_inherit_extra_descriptors() {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new();
    let fake = home.join("pacman");
    std::fs::write(
        &fake,
        "#!/bin/sh\nif test -e /proc/self/fd/8; then exit 8; fi\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let protected = package_sandbox_supported();
    let out = Command::new("/bin/sh")
        .args([
            "-c",
            "exec 8>\"$HOME/disposable-log\"; exec \"$@\"",
            "sh",
            env!("CARGO_BIN_EXE_osdoctor"),
        ])
        .args(["packages", "--only", "orphan-packages", "--json"])
        .env("HOME", &*home)
        .env("XDG_CONFIG_HOME", &*home)
        .env("PATH", &*home)
        .output()
        .unwrap();
    let stdout = stdout_of(&out);
    let (exit, message) = if protected {
        (0, "No orphan packages")
    } else {
        (1, "read-only sandbox unavailable")
    };
    assert_eq!(out.status.code(), Some(exit), "{stdout}");
    assert!(stdout.contains(message), "{stdout}");
}

/// A pacman that never answers is a WARN, not a skipped check and not an OK
/// scan. If sandbox setup is unavailable, the fail-closed warning takes precedence.
#[cfg(not(feature = "libalpm"))]
#[test]
fn hung_pacman_is_a_warning_instead_of_a_skip() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let bin_dir = TempDir::new();
    let fake = bin_dir.join("pacman");
    std::fs::write(&fake, "#!/bin/sh\nexec sleep 60\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());

    let protected = package_sandbox_supported();
    let (home, file) = config_home_with("");
    let start = Instant::now();
    let out = bin_in(&home)
        .env("PATH", path)
        .args(["scan", "--only", "orphan-packages", "--json", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    let elapsed = start.elapsed();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
    let expected = if protected {
        "Could not query orphan packages: pacman did not respond within 5s"
    } else {
        "Could not query orphan packages: read-only sandbox unavailable"
    };
    assert!(s.contains(expected), "{s}");
    assert!(s.contains("\"status\": \"warn\""), "{s}");
    assert_eq!(out.status.code(), Some(1), "{s}");
}

/// Without pacman on PATH the pacman checks do not apply: every one is SKIP.
#[test]
fn pacman_checks_skip_without_pacman() {
    let empty = TempDir::new();
    let (home, file) = config_home_with("");
    // libalpm does not depend on a PATH entry, so select only checks that do.
    let mut ids = vec![
        "pacman-lock",
        "pacman-log",
        "pacnew-files",
        "last-system-upgrade",
    ];
    if !cfg!(feature = "libalpm") {
        ids.push("orphan-packages");
    }
    let out = bin_in(&home)
        .env("PATH", &*empty)
        .args(["packages", "--json", "--only", &ids.join(","), "--config"])
        .arg(&file)
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    for id in ids {
        let at = s
            .find(&format!("\"id\": \"{id}\""))
            .unwrap_or_else(|| panic!("{id} missing: {s}"));
        let row = &s[at..];
        let row = &row[..row.find('}').unwrap()];
        assert!(row.contains("\"status\": \"skip\""), "{id}: {row}");
        assert!(row.contains("pacman not available"), "{id}: {row}");
    }
    assert_eq!(out.status.code(), Some(0), "{s}");
}

/// audio-stack asks the user manager about the PipeWire units with a fixed
/// argument list and reports the ones that are not running.
#[test]
fn audio_stack_reports_units_not_running() {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = TempDir::new();
    let fake = bin_dir.join("systemctl");
    std::fs::write(
        &fake,
        "#!/bin/sh\n\
         [ \"$*\" = '--user show --property=Id,LoadState,ActiveState pipewire.socket pipewire.service wireplumber.service pipewire-pulse.socket pipewire-pulse.service' ] || exit 9\n\
         printf 'Id=pipewire.socket\\nLoadState=loaded\\nActiveState=active\\n\\n'\n\
         printf 'Id=pipewire.service\\nLoadState=loaded\\nActiveState=active\\n\\n'\n\
         printf 'Id=wireplumber.service\\nLoadState=loaded\\nActiveState=failed\\n\\n'\n\
         printf 'Id=pipewire-pulse.socket\\nLoadState=loaded\\nActiveState=active\\n\\n'\n\
         printf 'Id=pipewire-pulse.service\\nLoadState=loaded\\nActiveState=active\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());

    let (home, file) = config_home_with(
        "[checks]\nfailed-system-services = \"off\"\nfailed-user-services = \"off\"\n",
    );
    let out = bin_in(&home)
        .env("PATH", path)
        .args(["services", "--json", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert_eq!(json_ids(&s), ["audio-stack"], "{s}");
    assert!(
        s.contains("\"message\": \"1 audio service not running\""),
        "{s}"
    );
    assert!(
        s.contains("\"detail\": \"wireplumber.service (failed)\""),
        "{s}"
    );
    assert_eq!(out.status.code(), Some(1), "{s}");
}

/// recent-coredumps lists the last 24 hours with a fixed argument list and
/// warns about each crashed program.
#[test]
fn recent_coredumps_reports_crashes() {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = TempDir::new();
    let fake = bin_dir.join("coredumpctl");
    std::fs::write(
        &fake,
        "#!/bin/sh\n\
         [ \"$*\" = '--no-pager --no-legend --since=-24h list' ] || exit 9\n\
         echo 'Mon 2026-12-14 18:27:27 CET 27089 1000 1000 SIGSEGV present /usr/bin/waybar 2.1M'\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());

    let (home, file) = config_home_with(
        "[checks]\nkernel-version = \"off\"\nkernel-modules-match = \"off\"\nroot-disk-space = \"off\"\nboot-disk-space = \"off\"\ntmp-writable = \"off\"\nmemory-info = \"off\"\ntime-sync = \"off\"\n",
    );
    let out = bin_in(&home)
        .env("PATH", path)
        .args(["system", "--json", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert_eq!(json_ids(&s), ["recent-coredumps"], "{s}");
    assert!(
        s.contains("\"message\": \"1 crash in the last 24 hours\""),
        "{s}"
    );
    assert!(s.contains("\"detail\": \"/usr/bin/waybar\""), "{s}");
    assert_eq!(out.status.code(), Some(1), "{s}");
}

/// Desktop checks other than hyprland-config-errors, turned off so the
/// result does not depend on the host's session or configs.
const ONLY_CONFIG_ERRORS: &str = "[checks]\nwayland-session = \"off\"\nhyprland-socket = \"off\"\nhyprland-binds = \"off\"\nwaybar-scripts = \"off\"\nxdg-portal = \"off\"\n";

/// Run `osdoctor desktop --json` with a fake `hyprctl` whose body is
/// `script`, under a Hyprland instance signature. Returns the output and how
/// long the run took.
fn desktop_with_fake_hyprctl(script: &str) -> (std::process::Output, std::time::Duration) {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = TempDir::new();
    let fake = bin_dir.join("hyprctl");
    std::fs::write(&fake, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());

    let (home, file) = config_home_with(ONLY_CONFIG_ERRORS);
    let start = std::time::Instant::now();
    let out = bin_in(&home)
        .env("PATH", path)
        .env("HYPRLAND_INSTANCE_SIGNATURE", "osd_test_sig")
        .args(["desktop", "--json", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    (out, start.elapsed())
}

#[test]
fn hyprland_config_errors_are_a_failure() {
    let (out, _) = desktop_with_fake_hyprctl(
        "[ \"$*\" = configerrors ] || exit 9\n\
         echo 'Config error in file /h/a.conf at line 3: bad'\n\
         echo 'Config error in file /h/b.conf at line 9: worse'",
    );
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("\"hyprland-config-errors\""), "{s}");
    assert!(s.contains("\"status\": \"fail\""), "{s}");
    assert!(s.contains("Hyprland config has 2 errors"), "{s}");
    assert!(
        s.contains("at line 3: bad\\nConfig error in file /h/b.conf at line 9: worse"),
        "{s}"
    );
    assert_eq!(out.status.code(), Some(2), "{s}");
}

#[test]
fn clean_hyprland_config_is_ok() {
    let (out, _) = desktop_with_fake_hyprctl("printf '\\n\\n'");
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("No Hyprland config errors"), "{s}");
    assert_eq!(out.status.code(), Some(0), "{s}");
}

// The hardening request must not let oversized tool output become an OK or a parse result.
#[test]
fn oversized_hyprland_response_is_a_warning() {
    use std::os::unix::fs::PermissionsExt;

    let home = TempDir::new();
    let helper = home.join("hyprctl");
    let errors = home.join("configerrors");
    std::fs::write(
        &errors,
        "hyprland.conf: invalid monitor setting\n".repeat(30_000),
    )
    .unwrap();
    std::fs::write(
        &helper,
        "#!/bin/sh\nexec /usr/bin/cat \"$HOME/configerrors\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = bin_in(&home)
        .env("PATH", &*home)
        .env("HYPRLAND_INSTANCE_SIGNATURE", "isolated")
        .args(["desktop", "--only", "hyprland-config-errors", "--json"])
        .output()
        .unwrap();
    let stdout = stdout_of(&out);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("hyprctl output exceeded 1 MiB"), "{stdout}");
    assert!(!stdout.contains("invalid monitor setting"), "{stdout}");
}

/// A frozen compositor must not hang the scan.
#[test]
fn hung_hyprctl_times_out_instead_of_hanging() {
    let (out, elapsed) = desktop_with_fake_hyprctl("exec sleep 60");
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "took {elapsed:?}"
    );
    assert!(
        s.contains("Could not check Hyprland config: hyprctl did not respond within 5s"),
        "{s}"
    );
    assert_eq!(out.status.code(), Some(1), "{s}");
}

#[test]
fn hyprland_config_errors_skip_outside_hyprland() {
    let (home, file) = config_home_with(ONLY_CONFIG_ERRORS);
    let out = bin_in(&home)
        .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
        .args(["desktop", "--json", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(
        s.contains("Hyprland config errors not checked (Hyprland not running)"),
        "{s}"
    );
    assert!(s.contains("\"status\": \"skip\""), "{s}");
    assert_eq!(out.status.code(), Some(0), "{s}");
}

fn stdout_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The `"id"` values of a JSON report or listing, in order.
fn json_ids(s: &str) -> Vec<String> {
    s.lines()
        .filter_map(|l| l.trim().strip_prefix("\"id\": \""))
        .map(|rest| {
            rest.trim_end_matches("\",")
                .trim_end_matches('"')
                .to_string()
        })
        .collect()
}

#[test]
fn checks_lists_every_check_by_group() {
    let out = bin().arg("checks").output().unwrap();
    let s = stdout_of(&out);
    assert_eq!(out.status.code(), Some(0), "{s}");
    assert!(s.starts_with("System\n  kernel-version "), "{s}");
    assert!(s.contains("\n\nDesktop\n"), "{s}");
    assert!(
        s.contains("\n  hyprland-config-errors  Hyprland reports no config errors\n"),
        "{s}"
    );
    let lines = s.lines().filter(|l| l.starts_with("  ")).count();
    assert_eq!(lines, 22, "{s}");
}

#[test]
fn checks_json_lists_id_group_and_description() {
    let out = bin().args(["checks", "--json"]).output().unwrap();
    let s = stdout_of(&out);
    assert_eq!(out.status.code(), Some(0), "{s}");
    assert!(s.starts_with("{\n  \"checks\": [\n"), "{s}");
    assert!(
        s.contains(
            "\"id\": \"pacnew-files\",\n      \"group\": \"Packages\",\n      \"description\": \""
        ),
        "{s}"
    );
    assert_eq!(json_ids(&s).len(), 22, "{s}");
}

/// Listing the checks is how a user fixes a config with a bad check id, so
/// a broken config must not block it.
#[test]
fn checks_works_with_a_broken_config() {
    let (home, _) = config_home_with("[checks]\nno-such-check = \"off\"\n");
    let out = bin_in(&home).arg("checks").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
}

#[test]
fn only_runs_the_named_checks() {
    let comma = bin()
        .args(["scan", "--json", "--only", "tmp-writable,kernel-version"])
        .output()
        .unwrap();
    assert_eq!(
        json_ids(&stdout_of(&comma)),
        ["kernel-version", "tmp-writable"]
    );

    let repeated = bin()
        .args([
            "scan",
            "--only",
            "tmp-writable",
            "--json",
            "--only",
            "kernel-version",
        ])
        .output()
        .unwrap();
    assert_eq!(stdout_of(&repeated), stdout_of(&comma));

    let group = bin()
        .args(["system", "--json", "--only", "tmp-writable,tmp-writable"])
        .output()
        .unwrap();
    assert_eq!(json_ids(&stdout_of(&group)), ["tmp-writable"]);
}

#[test]
fn only_with_an_unknown_check_is_a_usage_error() {
    let out = bin()
        .args(["scan", "--only", "tmp-writable,waybar-script"])
        .output()
        .unwrap();
    let e = stderr_of(&out);
    assert_eq!(out.status.code(), Some(3), "{e}");
    assert!(
        e.contains("unknown check \"waybar-script\" in --only"),
        "{e}"
    );
    assert!(e.contains("osdoctor checks"), "{e}");
    assert!(stdout_of(&out).is_empty());
}

#[test]
fn stderr_keeps_its_line_breaks_while_dropping_escapes() {
    let out = bin().arg("--nope\x1bx").output().unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(!out.stderr.contains(&0x1b), "{:?}", out.stderr);
    assert!(out.stderr.ends_with(b"\n"), "{:?}", out.stderr);
    let e = stderr_of(&out);
    assert!(e.lines().any(|l| l == "Usage:"), "{e}");
}

#[test]
fn stderr_never_carries_the_escape_byte_of_an_argument() {
    let out = bin()
        .args(["scan", "--only", "bad\x1b]52;c;QUFB\x07id"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(!out.stderr.contains(&0x1b), "{:?}", out.stderr);
    assert!(stderr_of(&out).contains("unknown check \"bad?]52;c;QUFB?id\" in --only"));
}

#[test]
fn only_with_an_empty_or_missing_value_is_a_usage_error() {
    for args in [
        &["scan", "--only"][..],
        &["scan", "--only", ""],
        &["scan", "--only", "tmp-writable,,kernel-version"],
        &["scan", "--only", "tmp-writable,"],
    ] {
        let out = bin().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(3), "{args:?}");
        assert!(stderr_of(&out).contains("--only"), "{args:?}");
    }
}

#[test]
fn only_with_a_check_from_another_group_is_a_usage_error() {
    let out = bin()
        .args(["system", "--only", "waybar-scripts"])
        .output()
        .unwrap();
    let e = stderr_of(&out);
    assert_eq!(out.status.code(), Some(3), "{e}");
    assert!(
        e.contains("check \"waybar-scripts\" is in the Desktop group, not System"),
        "{e}"
    );
}

#[test]
fn only_keeps_checks_that_the_config_turns_off() {
    let (home, file) = config_home_with("[checks]\ntmp-writable = \"off\"\n");
    let out = bin_in(&home)
        .args([
            "scan",
            "--json",
            "--only",
            "tmp-writable,kernel-version",
            "--config",
        ])
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(json_ids(&stdout_of(&out)), ["kernel-version"]);
}

#[test]
fn only_composes_with_strict_and_explain() {
    let (home, file) = config_home_with("[thresholds]\nmemory_warn_percent = 100\n");
    let run = |extra: &[&str]| {
        bin_in(&home)
            .args(["scan", "--only", "memory-info", "--config"])
            .arg(&file)
            .args(extra)
            .output()
            .unwrap()
    };
    assert_eq!(run(&[]).status.code(), Some(1));
    assert_eq!(run(&["--strict"]).status.code(), Some(2));
    let explained = stdout_of(&run(&["--explain"]));
    assert!(
        explained.lines().any(|l| l.starts_with("      ? ")),
        "{explained}"
    );
    assert!(
        explained.starts_with("System\n  ! Low available memory"),
        "{explained}"
    );
}

/// xdg-portal asks the user manager about both portal units with a fixed
/// argument list and warns when the Hyprland backend is missing.
#[test]
fn xdg_portal_reports_a_missing_hyprland_backend() {
    use std::os::unix::fs::PermissionsExt;

    let bin_dir = TempDir::new();
    let fake = bin_dir.join("systemctl");
    std::fs::write(
        &fake,
        "#!/bin/sh\n\
         [ \"$*\" = '--user show --property=Id,LoadState,ActiveState,ConditionResult,ConditionTimestampMonotonic xdg-desktop-portal.service xdg-desktop-portal-hyprland.service' ] || exit 9\n\
         printf 'Id=xdg-desktop-portal.service\\nLoadState=loaded\\nActiveState=active\\nConditionResult=yes\\nConditionTimestampMonotonic=22380776\\n\\n'\n\
         printf 'Id=xdg-desktop-portal-hyprland.service\\nLoadState=not-found\\nActiveState=inactive\\nConditionResult=no\\nConditionTimestampMonotonic=0\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", bin_dir.display());

    let (home, file) = config_home_with(
        "[checks]\nwayland-session = \"off\"\nhyprland-socket = \"off\"\nhyprland-config-errors = \"off\"\nhyprland-binds = \"off\"\nwaybar-scripts = \"off\"\n",
    );
    let out = bin_in(&home)
        .env("PATH", path)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("HYPRLAND_INSTANCE_SIGNATURE", "osd_test_sig")
        .args(["desktop", "--json", "--config"])
        .arg(&file)
        .output()
        .unwrap();
    let s = String::from_utf8_lossy(&out.stdout);
    assert_eq!(json_ids(&s), ["xdg-portal"], "{s}");
    assert!(
        s.contains("\"message\": \"xdg-desktop-portal-hyprland is not available\""),
        "{s}"
    );
    assert!(
        s.contains("\"detail\": \"xdg-desktop-portal-hyprland.service (not installed)\""),
        "{s}"
    );
    assert_eq!(out.status.code(), Some(1), "{s}");
}

// A non-UTF-8 argument used to panic with exit 101 (OSDO-19 B2).
#[test]
fn a_non_utf8_argument_is_a_usage_error() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let bad = OsStr::from_bytes(b"\xff");
    for args in [
        vec![OsStr::new("scan"), OsStr::new("--config"), bad],
        vec![OsStr::new("scan"), OsStr::new("--only"), bad],
        vec![bad],
    ] {
        let out = bin().args(&args).output().unwrap();
        let e = stderr_of(&out);
        assert_eq!(out.status.code(), Some(3), "{args:?}: {e}");
        assert!(e.contains("is not valid UTF-8"), "{e}");
        assert!(!e.contains("panicked"), "{e}");
        assert_eq!(stdout_of(&out), "", "{args:?}");
    }
}

// `--only` naming a check the config turns off used to print an empty OK
// report (OSDO-19 B3).
#[test]
fn only_naming_only_turned_off_checks_is_a_usage_error() {
    // The file lives outside any config home, so only the explicit path can
    // be the one the message names.
    let dir = TempDir::new();
    let file = dir.join("elsewhere.toml");
    std::fs::write(&file, "[checks]\ntime-sync = \"off\"\n").unwrap();
    for json in [false, true] {
        let mut cmd = bin();
        cmd.args(["scan", "--only", "time-sync", "--config"])
            .arg(&file);
        if json {
            cmd.arg("--json");
        }
        let out = cmd.output().unwrap();
        let e = stderr_of(&out);
        assert_eq!(out.status.code(), Some(3), "{e}");
        assert_eq!(stdout_of(&out), "");
        assert!(
            e.contains("check \"time-sync\" is turned off in ") && e.contains("is not run"),
            "{e}"
        );
        assert!(
            e.contains(&format!("turned off in {} and", file.display())),
            "{e}"
        );
    }
}

#[test]
fn only_with_a_turned_off_check_runs_the_others_and_says_so() {
    let (home, file) = config_home_with("[checks]\ntime-sync = \"off\"\n");
    let out = bin_in(&home)
        .args([
            "scan",
            "--json",
            "--only",
            "time-sync,tmp-writable",
            "--config",
        ])
        .arg(&file)
        .output()
        .unwrap();
    assert_eq!(json_ids(&stdout_of(&out)), ["tmp-writable"]);
    assert!(stderr_of(&out).contains("check \"time-sync\" is turned off in "));
    assert!(!stderr_of(&out).contains("tmp-writable"));
}

#[test]
fn only_names_the_default_config_file_that_turns_a_check_off() {
    let (home, _file) = config_home_with("[checks]\ntime-sync = \"off\"\n");
    let out = bin_in(&home)
        .args(["system", "--only", "time-sync"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    // HOME is the config home here, so the shown path is `~/osdoctor/...`.
    assert!(
        stderr_of(&out).contains("turned off in ~/osdoctor/config.toml and"),
        "{}",
        stderr_of(&out)
    );
}

// A FIFO as --config used to hang the run, and a huge file was read whole
// (OSDO-19 B5).
#[test]
fn a_config_that_is_a_fifo_or_too_large_is_refused_and_dev_null_still_works() {
    let dir = TempDir::new();
    let fifo = dir.join("fifo.toml");
    let status = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(status.success());
    let big = dir.join("big.toml");
    std::fs::write(&big, "#".repeat(1024 * 1024 + 1)).unwrap();
    for (file, reason) in [(&fifo, "not a regular file"), (&big, "larger than 1 MiB")] {
        let out = bin().args(["scan", "--config"]).arg(file).output().unwrap();
        let e = stderr_of(&out);
        assert_eq!(out.status.code(), Some(3), "{e}");
        assert_eq!(stdout_of(&out), "");
        assert!(e.contains(reason), "{e}");
    }
    let out = bin()
        .args([
            "scan",
            "--json",
            "--only",
            "tmp-writable",
            "--config",
            "/dev/null",
        ])
        .output()
        .unwrap();
    assert_eq!(json_ids(&stdout_of(&out)), ["tmp-writable"]);
}

// A program path that is not UTF-8 is never read, so it must not stop a run.
#[test]
fn a_non_utf8_program_path_does_not_stop_a_run() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;
    let out = bin()
        .arg0(std::ffi::OsStr::from_bytes(b"/tmp/\xff/osdoctor"))
        .arg("version")
        .output()
        .unwrap();
    assert_eq!(
        stdout_of(&out),
        format!("osdoctor {}\n", env!("CARGO_PKG_VERSION"))
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
}

#[test]
fn hyprland_socket_endpoint_type_issue_58() {
    use std::os::unix::net::UnixListener;
    let dir = TempDir::new();
    let parent = dir.join("hypr/test-instance");
    std::fs::create_dir_all(&parent).unwrap();
    let endpoint = parent.join(".socket.sock");
    let run = || {
        bin_in(&dir)
            .env("XDG_RUNTIME_DIR", &*dir)
            .env("HYPRLAND_INSTANCE_SIGNATURE", "test-instance")
            .args(["scan", "--only", "hyprland-socket", "--json"])
            .output()
            .unwrap()
    };
    let missing = run();
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stdout).contains("Hyprland socket not found"));
    std::fs::write(&endpoint, "not a socket").unwrap();
    let file = run();
    assert_eq!(file.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&file.stdout).contains("Hyprland endpoint is not a socket"));
    std::fs::remove_file(&endpoint).unwrap();
    let _listener = UnixListener::bind(&endpoint).unwrap();
    let socket = run();
    assert_eq!(socket.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&socket.stdout).contains("Hyprland socket detected"));
}

#[test]
fn issue_55_empty_group_and_scan_are_errors() {
    let dir = TempDir::new();
    let group = dir.join("services.toml");
    std::fs::write(&group, "[checks]\nfailed-system-services = \"off\"\nfailed-user-services = \"off\"\naudio-stack = \"off\"\n").unwrap();
    let scan = dir.join("all.toml");
    let mut config = String::from("[checks]\n");
    for check in osdoctor::checks::CHECKS {
        config.push_str(&format!("{} = \"off\"\n", check.id));
    }
    std::fs::write(&scan, config).unwrap();
    for (command, config) in [("services", &group), ("scan", &scan)] {
        for extra in [&[][..], &["--json", "--strict"][..]] {
            let out = bin()
                .arg(command)
                .args(extra)
                .arg("--config")
                .arg(config)
                .output()
                .unwrap();
            assert_eq!(
                out.status.code(),
                Some(3),
                "{command} {extra:?}: {}",
                stdout_of(&out)
            );
            assert!(out.stdout.is_empty(), "{command} {extra:?}");
            assert!(
                stderr_of(&out).contains("no checks ran"),
                "{}",
                stderr_of(&out)
            );
        }
    }
}

#[test]
fn issue_55_skip_is_a_real_check_result() {
    let out = bin()
        .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
        .args(["desktop", "--only", "hyprland-socket", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr_of(&out));
    assert!(stderr_of(&out).is_empty());
    let text = stdout_of(&out);
    assert!(text.contains("\"id\": \"hyprland-socket\""), "{text}");
    assert!(text.contains("\"status\": \"skip\""), "{text}");
}

/// The bug: systemctl 257 and newer words this error differently, so a scan
/// from cron or over SSH warned that the query had failed.
#[test]
fn no_user_session_is_a_skip_with_the_newer_systemctl_message() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    let path = dir.join("systemctl");
    std::fs::write(&path, "#!/bin/sh\necho 'Failed to connect to user scope bus via local transport: No medium found' >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = bin_in(&dir)
        .env("PATH", &*dir)
        .env("XDG_SESSION_TYPE", "wayland")
        .env_remove("HYPRLAND_INSTANCE_SIGNATURE")
        .args(["scan", "--strict", "--only", "audio-stack,xdg-portal"])
        .output()
        .unwrap();
    let text = stdout_of(&out);
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert_eq!(
        text.matches("- No systemd user session available").count(),
        2,
        "{text}"
    );
}

#[test]
fn issue_57_unexpected_query_errors_are_warnings() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    for tool in ["systemctl", "hyprctl"] {
        let path = dir.join(tool);
        std::fs::write(
            &path,
            "#!/bin/sh\nprintf 'I/O error\\033[31m\\n' >&2\nexit 2\n",
        )
        .unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let only = if cfg!(feature = "libsystemd") {
        "audio-stack,xdg-portal,hyprland-config-errors"
    } else {
        "failed-system-services,failed-user-services,audio-stack,xdg-portal,hyprland-config-errors"
    };
    let out = bin_in(&dir)
        .env("PATH", &*dir)
        .env("HYPRLAND_INSTANCE_SIGNATURE", "test")
        .env("XDG_SESSION_TYPE", "wayland")
        .args(["scan", "--only", only, "--json", "--explain"])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{text}");
    let checks = if cfg!(feature = "libsystemd") { 3 } else { 5 };
    assert_eq!(
        text.matches("\"status\": \"warn\"").count(),
        checks + 1,
        "{text}"
    );
    assert_eq!(text.matches("I/O error?[31m").count(), checks, "{text}");
    assert!(!text.contains('\u{1b}'));

    std::fs::write(
        dir.join("systemctl"),
        "#!/bin/sh\nprintf 'Failed to connect to bus: No medium found\\n' >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::write(dir.join("hyprctl"), "#!/bin/sh\nprintf \"Couldn't connect to /run/user/1000/hypr/test/.socket.sock. (4)\\n\"\nexit 4\n").unwrap();
    let skipped = bin_in(&dir)
        .env("PATH", &*dir)
        .env("HYPRLAND_INSTANCE_SIGNATURE", "test")
        .env("XDG_SESSION_TYPE", "wayland")
        .args(["scan", "--only", only, "--json"])
        .output()
        .unwrap();
    let text = String::from_utf8(skipped.stdout).unwrap();
    assert_eq!(skipped.status.code(), Some(0), "{text}");
    assert_eq!(
        text.matches("\"status\": \"skip\"").count(),
        checks,
        "{text}"
    );

    std::fs::remove_file(dir.join("systemctl")).unwrap();
    std::fs::remove_file(dir.join("hyprctl")).unwrap();
    let absent = bin_in(&dir)
        .env("PATH", &*dir)
        .env("HYPRLAND_INSTANCE_SIGNATURE", "test")
        .env("XDG_SESSION_TYPE", "wayland")
        .args(["scan", "--only", only, "--json"])
        .output()
        .unwrap();
    let text = String::from_utf8(absent.stdout).unwrap();
    assert_eq!(absent.status.code(), Some(0), "{text}");
    assert_eq!(
        text.matches("\"status\": \"skip\"").count(),
        checks,
        "{text}"
    );
}

#[test]
fn issue_59_waybar_unicode_escape_matches_literal_path() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    std::fs::create_dir_all(home.join("scripts")).unwrap();
    std::fs::write(home.join("scripts/present"), "#!/bin/sh\n").unwrap();
    let run = |config: &str| {
        std::fs::write(waybar.join("config.jsonc"), config).unwrap();
        bin_in(&home)
            .args(["desktop", "--only", "waybar-scripts", "--json"])
            .output()
            .unwrap()
    };
    let literal = run(r#"{"custom/a":{"exec":"scripts/present"}}"#);
    let escaped = run(r#"{"custom/a":{"exec":"scripts/\u0070resent"}}"#);
    assert_eq!(literal.status.code(), Some(0));
    assert_eq!(escaped.status.code(), Some(0));
    assert_eq!(literal.stdout, escaped.stdout);
}

#[test]
fn issue_59_waybar_include_finds_missing_script_in_one_row() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    std::fs::write(
        waybar.join("config.jsonc"),
        r#"{"include":"included.jsonc"}"#,
    )
    .unwrap();
    std::fs::write(
        waybar.join("included.jsonc"),
        r#"{"custom/a":{"exec":"scripts/missing"}}"#,
    )
    .unwrap();
    let out = bin_in(&home)
        .args(["desktop", "--only", "waybar-scripts", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(2), "{stdout}");
    assert_eq!(stdout.matches("\"id\": \"waybar-scripts\"").count(), 1);
    assert!(stdout.contains("scripts/missing"), "{stdout}");
}

#[test]
fn issue_59_waybar_include_precedence_and_per_bar_scope() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    std::fs::create_dir_all(home.join("scripts")).unwrap();
    std::fs::write(home.join("scripts/present"), "#!/bin/sh\n").unwrap();
    std::fs::write(
        waybar.join("config.jsonc"),
        r#"[
      {"include":["first.jsonc","second.jsonc"],"custom/a":{"exec":"scripts/present"}},
      {"include":"second.jsonc","custom/b":{"exec":"scripts/present"}}
    ]"#,
    )
    .unwrap();
    std::fs::write(waybar.join("first.jsonc"), r#"{"include":"nested.jsonc","custom/a":{"exec":"scripts/shadowed"},"custom/b":{"exec":"scripts/present"}}"#).unwrap();
    std::fs::write(
        waybar.join("nested.jsonc"),
        r#"{"custom/b":{"exec":"scripts/nested-shadowed"}}"#,
    )
    .unwrap();
    std::fs::write(
        waybar.join("second.jsonc"),
        r#"{"custom/b":{"exec":"scripts/second-shadowed"},"custom/c":{"exec":"scripts/missing"}}"#,
    )
    .unwrap();
    let out = bin_in(&home)
        .args(["desktop", "--only", "waybar-scripts", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(2), "{stdout}");
    assert!(
        stdout.contains("\"detail\": \"scripts/missing\""),
        "{stdout}"
    );
    assert_eq!(stdout.matches("\"id\": \"waybar-scripts\"").count(), 1);
}

#[test]
fn issue_59_waybar_cycle_warns_and_never_executes_scripts() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(waybar.join("scripts")).unwrap();
    let marker = home.join("executed");
    std::fs::write(
        waybar.join("scripts/present"),
        format!("#!/bin/sh\ntouch {}\n", marker.display()),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(
        waybar.join("scripts/present"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::fs::write(
        waybar.join("config.jsonc"),
        format!(
            r#"{{"include":"included.jsonc","custom/a":{{"exec":"{}"}}}}"#,
            waybar.join("scripts/present").display()
        ),
    )
    .unwrap();
    std::fs::write(
        waybar.join("included.jsonc"),
        r#"{"include":"config.jsonc"}"#,
    )
    .unwrap();
    let out = bin_in(&home)
        .args(["desktop", "--only", "waybar-scripts", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("Could not fully inspect Waybar config"),
        "{stdout}"
    );
    assert_eq!(stdout.matches("\"id\": \"waybar-scripts\"").count(), 1);
    assert!(!marker.exists());
}

#[test]
fn issue_59_waybar_surrogate_pair_matches_literal_path() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    std::fs::create_dir_all(home.join("scripts")).unwrap();
    std::fs::write(home.join("scripts/🔋"), "#!/bin/sh\n").unwrap();
    std::fs::write(
        waybar.join("config.jsonc"),
        r#"{"custom/a":{"exec":"scripts/\ud83d\udd0b"}}"#,
    )
    .unwrap();
    let out = bin_in(&home)
        .args(["desktop", "--only", "waybar-scripts", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn issue_59_waybar_include_depth_limit_warns() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    std::fs::write(waybar.join("config.jsonc"), r#"{"include":"0.jsonc"}"#).unwrap();
    for i in 0..34 {
        std::fs::write(
            waybar.join(format!("{i}.jsonc")),
            format!(r#"{{"include":"{}.jsonc"}}"#, i + 1),
        )
        .unwrap();
    }
    let out = bin_in(&home)
        .args(["desktop", "--only", "waybar-scripts", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("Could not fully inspect Waybar config"),
        "{stdout}"
    );
    assert_eq!(stdout.matches("\"id\": \"waybar-scripts\"").count(), 1);
}

#[test]
fn issue_59_waybar_rejects_shell_substitution_in_include() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    let marker = home.join("executed");
    std::fs::write(
        waybar.join("config.jsonc"),
        format!(r#"{{"include":"$(touch {})"}}"#, marker.display()),
    )
    .unwrap();
    let out = bin_in(&home)
        .args(["desktop", "--only", "waybar-scripts", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("Could not fully inspect Waybar config"),
        "{stdout}"
    );
    assert!(!marker.exists());
}

#[test]
fn issue_59_waybar_file_count_limit_warns() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    std::fs::write(waybar.join("shared.jsonc"), "{}").unwrap();
    let includes = vec!["\"shared.jsonc\""; 64].join(",");
    std::fs::write(
        waybar.join("config.jsonc"),
        format!("{{\"include\":[{includes}]}}"),
    )
    .unwrap();
    let out = bin_in(&home)
        .args(["desktop", "--only", "waybar-scripts", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(
        stdout.contains("Could not fully inspect Waybar config"),
        "{stdout}"
    );
}

#[test]
fn issue_59_waybar_missing_script_and_incomplete_scan_share_row() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    std::fs::write(
        waybar.join("config.jsonc"),
        format!(
            r#"{{"include":"{}","custom/a":{{"exec":"scripts/missing"}}}}"#,
            home.join("absent.jsonc").display()
        ),
    )
    .unwrap();
    let out = bin_in(&home)
        .args(["desktop", "--only", "waybar-scripts", "--json"])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(2), "{stdout}");
    assert!(stdout.contains("scripts/missing"), "{stdout}");
    assert!(stdout.contains("scan incomplete"), "{stdout}");
    assert_eq!(stdout.matches("\"id\": \"waybar-scripts\"").count(), 1);
}

/// The exit code and JSON of the Waybar check for a config home whose
/// `waybar/` directory exists. It runs from that directory, so a path that
/// osdoctor resolved against its own working directory would be found there.
fn waybar_scripts(home: &Path, config_dir: Option<&str>) -> (Option<i32>, String) {
    let mut cmd = bin_in(home);
    if let Some(dir) = config_dir {
        cmd.env("WAYBAR_CONFIG_DIR", dir);
    }
    let out = cmd
        .args(["desktop", "--only", "waybar-scripts", "--json"])
        .current_dir(home.join("waybar"))
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8(out.stdout).unwrap())
}

const RUNS_A_MISSING_SCRIPT: &str = r#"{"custom/a":{"exec":"~/scripts/missing.sh"}}"#;

#[test]
fn issue_73_waybar_config_wins_over_config_jsonc() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    std::fs::write(waybar.join("config"), RUNS_A_MISSING_SCRIPT).unwrap();
    std::fs::write(waybar.join("config.jsonc"), r#"{"clock":{}}"#).unwrap();
    let (code, stdout) = waybar_scripts(&home, None);
    assert_eq!(code, Some(2), "{stdout}");
    assert!(stdout.contains("~/scripts/missing.sh"), "{stdout}");
}

#[test]
fn issue_73_waybar_config_dir_wins_over_the_config_home() {
    let home = TempDir::new();
    for dir in ["waybar", "bar"] {
        std::fs::create_dir_all(home.join(dir)).unwrap();
    }
    std::fs::write(home.join("waybar/config"), r#"{"clock":{}}"#).unwrap();
    std::fs::write(home.join("bar/config.jsonc"), RUNS_A_MISSING_SCRIPT).unwrap();
    let (code, stdout) = waybar_scripts(&home, Some("~/bar"));
    assert_eq!(code, Some(2), "{stdout}");
    assert!(stdout.contains("~/scripts/missing.sh"), "{stdout}");
}

#[test]
fn issue_73_waybar_relative_script_is_looked_up_in_the_home_directory() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(waybar.join("scripts")).unwrap();
    std::fs::write(waybar.join("scripts/x.sh"), "#!/bin/sh\n").unwrap();
    std::fs::write(
        waybar.join("config"),
        r#"{"custom/a":{"exec":"./scripts/x.sh"}}"#,
    )
    .unwrap();
    let (code, stdout) = waybar_scripts(&home, None);
    assert_eq!(code, Some(2), "{stdout}");
    assert!(stdout.contains("./scripts/x.sh"), "{stdout}");

    std::fs::rename(waybar.join("scripts"), home.join("scripts")).unwrap();
    let (code, stdout) = waybar_scripts(&home, None);
    assert_eq!(code, Some(0), "{stdout}");
    assert!(
        stdout.contains("Waybar scripts resolved (1 checked)"),
        "{stdout}"
    );
}

#[test]
fn issue_73_waybar_relative_include_is_looked_up_in_the_home_directory_first() {
    let home = TempDir::new();
    let waybar = home.join("waybar");
    std::fs::create_dir_all(&waybar).unwrap();
    std::fs::write(waybar.join("config"), r#"{"include":"extra.jsonc"}"#).unwrap();
    std::fs::write(waybar.join("extra.jsonc"), r#"{"clock":{}}"#).unwrap();
    std::fs::write(home.join("extra.jsonc"), RUNS_A_MISSING_SCRIPT).unwrap();
    let (code, stdout) = waybar_scripts(&home, None);
    assert_eq!(code, Some(2), "{stdout}");
    assert!(stdout.contains("~/scripts/missing.sh"), "{stdout}");
}
