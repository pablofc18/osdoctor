use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "osdoctor-package-db-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(path.join("etc")).unwrap();
        std::fs::create_dir_all(path.join("var-lib/pacman/local")).unwrap();
        std::fs::create_dir_all(path.join("custom/local")).unwrap();
        std::fs::write(path.join("var-lib/pacman/local/ALPM_DB_VERSION"), "9\n").unwrap();
        std::fs::write(path.join("custom/local/ALPM_DB_VERSION"), "9\n").unwrap();
        std::fs::write(
            path.join("etc/pacman.conf"),
            format!("[options]\nInclude = {}/options.conf\n", path.display()),
        )
        .unwrap();
        std::fs::write(
            path.join("options.conf"),
            format!("DBPath = {}/custom\n", path.display()),
        )
        .unwrap();
        Self(path)
    }

    fn run(&self, program: &Path, args: &[&str]) -> Output {
        self.run_with_path(program, args, None)
    }

    fn run_with_path(&self, program: &Path, args: &[&str], path: Option<&Path>) -> Output {
        let mut command = Command::new("/usr/bin/bwrap");
        command
            .args([
                "--unshare-user",
                "--ro-bind",
                "/",
                "/",
                "--dev-bind",
                "/dev/null",
                "/dev/null",
                "--ro-bind",
            ])
            .arg(self.0.join("etc"))
            .arg("/etc")
            .arg("--ro-bind")
            .arg(self.0.join("var-lib"))
            .arg("/var/lib")
            .args(["--proc", "/proc", "--"])
            .arg(program)
            .args(args)
            .env("HOME", "/nonexistent")
            .env("XDG_CONFIG_HOME", "/nonexistent");
        if let Some(path) = path {
            command.env("PATH", format!("{}:/usr/bin", path.display()));
        }
        command.output().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

// Issue #60: both builds must use pacman's selected database and distinguish errors from no orphans.
#[test]
fn configured_database_matches_pacman_and_errors_are_not_empty() {
    if !Path::new("/usr/bin/pacman").is_file() || !Path::new("/usr/bin/bwrap").is_file() {
        return;
    }
    let fixture = Fixture::new();
    if !fixture.run(Path::new("/bin/true"), &[]).status.success() {
        return;
    }
    let pkg = fixture.0.join("custom/local/example-orphan-1.0-1");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(pkg.join("desc"), "%NAME%\nexample-orphan\n\n%VERSION%\n1.0-1\n\n%REASON%\n1\n\n%DESC%\nDisposable fixture\n\n%ARCH%\nany\n\n").unwrap();
    let cli = Path::new(env!("CARGO_BIN_EXE_osdoctor"));
    let args = ["packages", "--only", "orphan-packages", "--json"];
    let answer = fixture.run(cli, &args);
    let text = String::from_utf8_lossy(&answer.stdout);
    if text.contains("read-only sandbox unavailable") {
        assert_eq!(answer.status.code(), Some(1), "{text}");
        return;
    }
    let pacman = fixture.run(Path::new("/usr/bin/pacman"), &["-Qdtq"]);
    assert!(
        pacman.status.success(),
        "{}",
        String::from_utf8_lossy(&pacman.stderr)
    );
    assert_eq!(pacman.stdout, b"example-orphan\n");
    assert_eq!(answer.status.code(), Some(1), "{text}");
    assert!(
        text.contains("1 orphan package detected") && text.contains("example-orphan"),
        "{text}"
    );

    #[cfg(feature = "libalpm")]
    if Path::new("/usr/bin/pacman-conf").is_file() {
        use std::os::unix::fs::PermissionsExt;
        let fake_bin = fixture.0.join("bin");
        std::fs::create_dir(&fake_bin).unwrap();
        let fake_pacman = fake_bin.join("pacman");
        std::fs::write(&fake_pacman, "#!/bin/sh\nexit 42\n").unwrap();
        std::fs::set_permissions(&fake_pacman, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = fixture.run_with_path(cli, &args, Some(&fake_bin));
        let native = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(1), "{native}");
        assert!(
            native.contains("1 orphan package detected") && native.contains("example-orphan"),
            "{native}"
        );

        std::fs::remove_file(fake_pacman).unwrap();
        let fake_conf = fake_bin.join("pacman-conf");
        std::fs::write(&fake_conf, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&fake_conf, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = fixture.run_with_path(cli, &args, Some(&fake_bin));
        let fallback = String::from_utf8_lossy(&output.stdout);
        assert_eq!(output.status.code(), Some(1), "{fallback}");
        assert!(
            fallback.contains("1 orphan package detected") && fallback.contains("example-orphan"),
            "{fallback}"
        );
    }

    std::fs::remove_dir_all(pkg).unwrap();
    let pacman = fixture.run(Path::new("/usr/bin/pacman"), &["-Qdtq"]);
    assert_eq!(pacman.status.code(), Some(1));
    assert!(pacman.stdout.is_empty() && pacman.stderr.is_empty());
    let answer = fixture.run(cli, &args);
    let text = String::from_utf8_lossy(&answer.stdout);
    assert_eq!(answer.status.code(), Some(0), "{text}");
    assert!(text.contains("No orphan packages"), "{text}");

    std::fs::write(fixture.0.join("custom/local/ALPM_DB_VERSION"), "0\n").unwrap();
    let pacman = fixture.run(Path::new("/usr/bin/pacman"), &["-Qdtq"]);
    assert!(!pacman.status.success() && !pacman.stderr.is_empty());
    let answer = fixture.run(cli, &args);
    let text = String::from_utf8_lossy(&answer.stdout);
    assert_eq!(answer.status.code(), Some(1), "{text}");
    assert!(
        text.contains("Could not query orphan packages") && !text.contains("No orphan packages"),
        "{text}"
    );
}
