//! Packages checks: pacman db lock, log, orphan packages, and pending
//! .pacnew/.pacsave files under /etc.
//!
//! The orphan-package lookup sits behind a small backend seam. `query_pacman`
//! runs `pacman -Qdtq`; when built with the `libalpm` feature,
//! `packages_alpm::query` reads the local pacman database directly and is
//! tried first, falling back to pacman only on a hard error. `emit` turns
//! either backend's result into the check output, so both share wording.

use crate::config::Config;
use crate::model::{CheckResult, CheckStatus};
use crate::util::exec::{run_capture, Exit, DEFAULT_TIMEOUT};
use crate::util::fs::{file_exists, file_readable, is_executable_in_path};
use crate::util::strings::Detail;
use std::path::Path;

const GROUP: &str = "Packages";
pub(crate) const DETAIL_CAP: usize = 1024;
const PACNEW_ROOT: &str = "/etc";
/// How many directory levels below the root are searched.
const PACNEW_MAX_DEPTH: usize = 16;
/// How many paths the pacnew-files detail lists before "and N more".
const PACNEW_DETAIL_PATHS: usize = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QueryStatus {
    /// Authoritative answer: `count` and `detail` are filled.
    Ok,
    /// The backend cannot run (pacman not installed, libalpm init failed).
    Unavailable,
    /// pacman ran but failed; `detail` holds its first error line.
    Failed,
}

pub struct Query {
    pub status: QueryStatus,
    pub count: i32,
    pub detail: String,
}

pub fn emit(results: &mut Vec<CheckResult>, q: &Query) {
    if q.status == QueryStatus::Failed {
        results.push(CheckResult::new(
            "orphan-packages",
            GROUP,
            CheckStatus::Skip,
            "Could not query orphan packages",
            q.detail.clone(),
        ));
        return;
    }
    if q.status == QueryStatus::Unavailable {
        results.push(CheckResult::new(
            "orphan-packages",
            GROUP,
            CheckStatus::Skip,
            "pacman not available",
            "",
        ));
        return;
    }
    if q.count <= 0 {
        results.push(CheckResult::new(
            "orphan-packages",
            GROUP,
            CheckStatus::Ok,
            "No orphan packages",
            "",
        ));
        return;
    }
    let plural = if q.count == 1 { "" } else { "s" };
    results.push(CheckResult::problem(
        "orphan-packages",
        GROUP,
        CheckStatus::Warn,
        format!("{} orphan package{plural} detected", q.count),
        q.detail.clone(),
        "These packages were installed as dependencies and no installed package needs them \
anymore. Review the list before removing any: some may be tools you use directly.",
    ));
}

/// Turn a `pacman -Qdtq` result into a Query. pacman exits 0 and lists the
/// orphans, or exits 1 silently when there are none. Any other outcome (a
/// non-zero exit with an error on stderr, another exit code, or no exit code)
/// is a failure, not "no orphans", and so is a timeout.
fn classify(exit: Exit, stdout: &str, stderr: &str) -> Query {
    if exit == Exit::TimedOut {
        return Query {
            status: QueryStatus::Failed,
            count: 0,
            detail: format!(
                "pacman -Qdtq did not finish within {}s",
                DEFAULT_TIMEOUT.as_secs()
            ),
        };
    }
    let clean_none = exit == Exit::Code(1) && stdout.trim().is_empty() && stderr.trim().is_empty();
    if exit != Exit::Code(0) && !clean_none {
        // Prefer pacman's "error: ..." line over any preceding warnings.
        let mut lines = stderr.lines().map(str::trim).filter(|l| !l.is_empty());
        let reason = lines
            .clone()
            .find(|l| l.starts_with("error:"))
            .or_else(|| lines.next())
            .map(str::to_string)
            .unwrap_or_else(|| match exit {
                Exit::Code(c) => format!("pacman -Qdtq exited with status {c}"),
                _ => "pacman -Qdtq was terminated".to_string(),
            });
        return Query {
            status: QueryStatus::Failed,
            count: 0,
            detail: reason,
        };
    }
    let mut detail = Detail::new(DETAIL_CAP);
    let mut n = 0;
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        n += 1;
        detail.append(line);
    }
    Query {
        status: QueryStatus::Ok,
        count: n,
        detail: detail.into_string(),
    }
}

fn query_pacman() -> Query {
    if !is_executable_in_path("pacman") {
        return Query {
            status: QueryStatus::Unavailable,
            count: 0,
            detail: String::new(),
        };
    }
    let c = run_capture("pacman", &["-Qdtq"]);
    classify(c.exit, &c.stdout, &c.stderr)
}

/// Enumerate orphans, preferring libalpm when compiled in. An Ok result is
/// authoritative; only a hard error (Unavailable) falls back to pacman.
fn query_orphans() -> Query {
    #[cfg(feature = "libalpm")]
    {
        let q = super::packages_alpm::query();
        if q.status != QueryStatus::Unavailable {
            return q;
        }
    }
    query_pacman()
}

pub fn run(results: &mut Vec<CheckResult>, cfg: &Config) {
    if cfg.enabled("pacman-lock") {
        check_lock(results);
    }
    if cfg.enabled("pacman-log") {
        check_log(results);
    }
    if cfg.enabled("orphan-packages") {
        emit(results, &query_orphans());
    }
    if cfg.enabled("pacnew-files") {
        check_pacnew(results);
    }
}

fn check_lock(results: &mut Vec<CheckResult>) {
    results.push(lock_result(file_exists("/var/lib/pacman/db.lck")));
}

/// The pacman-lock row for whether /var/lib/pacman/db.lck exists.
fn lock_result(locked: bool) -> CheckResult {
    if locked {
        CheckResult::problem(
            "pacman-lock",
            GROUP,
            CheckStatus::Fail,
            "pacman database is locked (db.lck present)",
            "",
            "A package manager is running right now, or pacman crashed or was interrupted and \
left its lock file /var/lib/pacman/db.lck behind. If no pacman, yay or other package manager \
is running, the lock is stale and can be removed as root. Never remove it while one is running.",
        )
    } else {
        CheckResult::new(
            "pacman-lock",
            GROUP,
            CheckStatus::Ok,
            "pacman database is unlocked",
            "",
        )
    }
}

fn check_log(results: &mut Vec<CheckResult>) {
    results.push(log_result(file_readable("/var/log/pacman.log")));
}

/// The pacman-log row for whether /var/log/pacman.log is readable.
fn log_result(readable: bool) -> CheckResult {
    if readable {
        CheckResult::new(
            "pacman-log",
            GROUP,
            CheckStatus::Ok,
            "pacman log exists",
            "",
        )
    } else {
        CheckResult::problem(
            "pacman-log",
            GROUP,
            CheckStatus::Warn,
            "pacman log missing or unreadable",
            "",
            "pacman records every install, upgrade and removal in /var/log/pacman.log, which \
is useful when tracking down what changed. Check whether the file was deleted, lost its read \
permission, or whether LogFile in /etc/pacman.conf points somewhere else.",
        )
    }
}

fn check_pacnew(results: &mut Vec<CheckResult>) {
    results.push(pacnew_result(
        is_executable_in_path("pacman"),
        Path::new(PACNEW_ROOT),
    ));
}

/// Every `*.pacnew` / `*.pacsave` file under `root`, sorted, or None when
/// `root` itself cannot be read.
///
/// Symlinks are never followed (a link named `*.pacnew` is still reported, a
/// linked directory is not entered), at most `PACNEW_MAX_DEPTH` levels are
/// searched, and subdirectories that cannot be read are skipped silently:
/// many directories under /etc are readable by root only.
fn find_pacnew(root: &Path) -> Option<Vec<std::path::PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), std::fs::read_dir(root).ok()?, 0)];
    while let Some((dir, entries, depth)) = pending.pop() {
        for entry in entries.filter_map(Result::ok) {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            if kind.is_dir() {
                if depth + 1 < PACNEW_MAX_DEPTH {
                    let sub = dir.join(&name);
                    if let Ok(sub_entries) = std::fs::read_dir(&sub) {
                        pending.push((sub, sub_entries, depth + 1));
                    }
                }
            } else if name.as_encoded_bytes().ends_with(b".pacnew")
                || name.as_encoded_bytes().ends_with(b".pacsave")
            {
                found.push(dir.join(&name));
            }
        }
    }
    found.sort();
    Some(found)
}

/// `path` for display, with control characters replaced by '?' so a crafted
/// file name cannot inject terminal escapes or extra lines into the report.
fn printable(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// The pacnew-files row, given whether pacman is installed and the directory
/// to search (/etc outside tests).
fn pacnew_result(pacman: bool, root: &Path) -> CheckResult {
    const ID: &str = "pacnew-files";
    let skip = |message: String| CheckResult::new(ID, GROUP, CheckStatus::Skip, message, "");
    if !pacman {
        return skip("Skipped .pacnew/.pacsave scan: pacman not available".to_string());
    }
    let Some(found) = find_pacnew(root) else {
        return skip(format!(
            "Skipped .pacnew/.pacsave scan: {} not readable",
            root.display()
        ));
    };
    if found.is_empty() {
        return CheckResult::new(
            ID,
            GROUP,
            CheckStatus::Ok,
            "No pending .pacnew/.pacsave files",
            "",
        );
    }
    let mut detail: Vec<String> = found
        .iter()
        .take(PACNEW_DETAIL_PATHS)
        .map(|p| printable(p))
        .collect();
    if found.len() > PACNEW_DETAIL_PATHS {
        detail.push(format!("and {} more", found.len() - PACNEW_DETAIL_PATHS));
    }
    let plural = if found.len() == 1 { "" } else { "s" };
    CheckResult::problem(
        ID,
        GROUP,
        CheckStatus::Warn,
        format!("{} pending .pacnew/.pacsave file{plural}", found.len()),
        detail.join(", "),
        EXPLAIN_PACNEW,
    )
}

const EXPLAIN_PACNEW: &str = "When an upgrade ships a new version of a config file you have \
modified, pacman keeps your file and writes the packaged one next to it as .pacnew. When a \
package with a modified config file is removed or replaced, your file is kept as .pacsave. \
Until they are reviewed, the active config may be missing new options or defaults that the \
updated package expects, or changes you made may no longer be in effect. Compare each file \
with the one it belongs to and merge the differences; pacdiff from pacman-contrib walks \
through them one by one.";

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp tree holding an empty file at each relative path in `files`.
    fn etc_tree(files: &[&str]) -> std::path::PathBuf {
        let root = crate::unique_dir("pacnew");
        for f in files {
            let path = root.join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        root
    }

    #[test]
    fn pacnew_ok_when_none_found() {
        let root = etc_tree(&["pacman.conf", "a/b/c.conf", "x.pacnew.bak", "pacnew"]);
        let r = pacnew_result(true, &root);
        assert_eq!(r.id, "pacnew-files");
        assert_eq!(r.group, "Packages");
        assert_eq!((r.status, r.explain), (CheckStatus::Ok, ""));
        assert_eq!(r.message, "No pending .pacnew/.pacsave files");
        assert_eq!(r.detail, "");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_warn_lists_sorted_paths() {
        let root = etc_tree(&[
            "pacman.conf.pacnew",
            "ssh/sshd_config.pacsave",
            "a/deep/er/x.conf.pacnew",
            "ssh/sshd_config",
        ]);
        // A directory with a matching name is not a pending file.
        std::fs::create_dir(root.join("dir.pacnew")).unwrap();
        let r = pacnew_result(true, &root);
        assert_eq!(r.status, CheckStatus::Warn);
        assert_eq!(r.message, "3 pending .pacnew/.pacsave files");
        let d = root.display();
        assert_eq!(
            r.detail,
            format!(
                "{d}/a/deep/er/x.conf.pacnew, {d}/pacman.conf.pacnew, {d}/ssh/sshd_config.pacsave"
            )
        );
        assert!(r.explain.contains("pacdiff"), "{}", r.explain);

        let one = etc_tree(&["only.pacsave"]);
        let r = pacnew_result(true, &one);
        assert_eq!(r.message, "1 pending .pacnew/.pacsave file");
        assert_eq!(r.detail, format!("{}/only.pacsave", one.display()));
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(one).unwrap();
    }

    #[test]
    fn pacnew_detail_is_capped() {
        let names: Vec<String> = (0..13).map(|i| format!("f{i:02}.pacnew")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let root = etc_tree(&refs);
        let r = pacnew_result(true, &root);
        assert_eq!(r.message, "13 pending .pacnew/.pacsave files");
        let d = root.display();
        let shown: Vec<String> = (0..10).map(|i| format!("{d}/f{i:02}.pacnew")).collect();
        assert_eq!(r.detail, format!("{}, and 3 more", shown.join(", ")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_does_not_follow_symlinks() {
        let outside = etc_tree(&["leak.conf.pacnew"]);
        let root = etc_tree(&[]);
        std::os::unix::fs::symlink(&outside, root.join("linked-dir")).unwrap();
        // A loop must not hang or recurse.
        std::os::unix::fs::symlink(&root, root.join("loop")).unwrap();
        let r = pacnew_result(true, &root);
        assert_eq!(r.status, CheckStatus::Ok, "{}", r.detail);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn pacnew_depth_is_bounded() {
        let deep = format!("{}x.pacnew", "d/".repeat(PACNEW_MAX_DEPTH + 1));
        let shallow = format!("{}y.pacnew", "d/".repeat(PACNEW_MAX_DEPTH - 1));
        let root = etc_tree(&[&deep, &shallow]);
        let r = pacnew_result(true, &root);
        assert_eq!(r.message, "1 pending .pacnew/.pacsave file");
        assert!(r.detail.ends_with("/y.pacnew"), "{}", r.detail);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_skips_unreadable_subdirs() {
        use std::os::unix::fs::PermissionsExt;
        let root = etc_tree(&["ok.pacnew", "secret/hidden.pacnew"]);
        let secret = root.join("secret");
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
        let r = pacnew_result(true, &root);
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(r.status, CheckStatus::Warn);
        // root can read anything, so only assert the skip as a normal user.
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(r.message, "1 pending .pacnew/.pacsave file");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_skip_without_pacman_or_root() {
        let root = etc_tree(&["a.pacnew"]);
        let r = pacnew_result(false, &root);
        assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
        assert_eq!(
            r.message,
            "Skipped .pacnew/.pacsave scan: pacman not available"
        );

        let missing = root.join("nope");
        let r = pacnew_result(true, &missing);
        assert_eq!((r.status, r.explain), (CheckStatus::Skip, ""));
        assert_eq!(
            r.message,
            format!(
                "Skipped .pacnew/.pacsave scan: {} not readable",
                missing.display()
            )
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pacnew_paths_are_printable() {
        let root = etc_tree(&["bad\x1b[31m\nname.pacnew"]);
        let r = pacnew_result(true, &root);
        assert_eq!(r.status, CheckStatus::Warn);
        assert!(!r.detail.chars().any(char::is_control), "{:?}", r.detail);
        assert!(r.detail.ends_with("/bad?[31m?name.pacnew"), "{}", r.detail);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn last(r: &[CheckResult]) -> &CheckResult {
        r.last().unwrap()
    }

    #[test]
    fn emit_ok_zero() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Ok,
                count: 0,
                detail: String::new(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Ok);
        assert_eq!(last(&r).id, "orphan-packages");
        assert_eq!(last(&r).group, "Packages");
        assert_eq!(last(&r).message, "No orphan packages");
    }

    #[test]
    fn emit_counts_and_plural() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Ok,
                count: 3,
                detail: "a, b, c".into(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Warn);
        assert_eq!(last(&r).message, "3 orphan packages detected");
        assert_eq!(last(&r).detail, "a, b, c");

        emit(
            &mut r,
            &Query {
                status: QueryStatus::Ok,
                count: 1,
                detail: "only".into(),
            },
        );
        assert_eq!(last(&r).message, "1 orphan package detected");
    }

    #[test]
    fn emit_unavailable() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Unavailable,
                count: 0,
                detail: String::new(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Skip);
        assert_eq!(last(&r).message, "pacman not available");
    }

    #[test]
    fn emit_failed_is_skip_with_reason() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Failed,
                count: 0,
                detail: "error: database broken".into(),
            },
        );
        assert_eq!(last(&r).status, CheckStatus::Skip);
        assert_eq!(last(&r).message, "Could not query orphan packages");
        assert_eq!(last(&r).detail, "error: database broken");
    }

    #[test]
    fn pacman_lock_advice_is_an_explanation() {
        let r = lock_result(true);
        assert_eq!(r.status, CheckStatus::Fail);
        assert_eq!(r.detail, "");
        assert!(r.explain.contains("Never remove it while"), "{}", r.explain);
        assert_eq!(lock_result(false).status, CheckStatus::Ok);
    }

    #[test]
    fn warnings_carry_explanations() {
        let mut r = Vec::new();
        emit(
            &mut r,
            &Query {
                status: QueryStatus::Ok,
                count: 2,
                detail: "a, b".into(),
            },
        );
        assert!(last(&r).explain.contains("Review the list"));
        let r = log_result(false);
        assert_eq!(r.status, CheckStatus::Warn);
        assert!(r.explain.contains("/var/log/pacman.log"), "{}", r.explain);
    }

    #[test]
    fn classify_pacman_outcomes() {
        // Orphans listed (exit 0).
        let q = classify(Exit::Code(0), "a\n\nb\n", "");
        assert_eq!(
            (q.status, q.count, q.detail.as_str()),
            (QueryStatus::Ok, 2, "a, b")
        );

        // No orphans: pacman exits 1 without output.
        let q = classify(Exit::Code(1), "", "");
        assert_eq!((q.status, q.count), (QueryStatus::Ok, 0));

        // Failures are not "no orphans".
        let q = classify(Exit::Code(1), "", "warning: x\nerror: database broken\n");
        assert_eq!(q.status, QueryStatus::Failed);
        assert_eq!(q.detail, "error: database broken");
        let q = classify(Exit::Code(2), "", "");
        assert_eq!(q.status, QueryStatus::Failed);
        assert_eq!(q.detail, "pacman -Qdtq exited with status 2");
        let q = classify(Exit::Signaled, "", "");
        assert_eq!(q.status, QueryStatus::Failed);
        assert_eq!(q.detail, "pacman -Qdtq was terminated");

        // A hung pacman is reported, not mistaken for "no orphans".
        let q = classify(Exit::TimedOut, "", "");
        assert_eq!(q.status, QueryStatus::Failed);
        assert_eq!(q.detail, "pacman -Qdtq did not finish within 5s");
    }
}
