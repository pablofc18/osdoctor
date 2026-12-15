use osdoctor::model::{CheckResult, CheckStatus};

/// The canonical sample report shared by the JSON and text golden tests. Kept
/// in sync with examples/sample-output.{json,txt}.
pub fn sample_results() -> Vec<CheckResult> {
    use CheckStatus::*;
    vec![
        CheckResult::new(
            "kernel-version",
            "System",
            Ok,
            "Kernel detected: 7.0.9-arch2-1",
            "Linux 7.0.9-arch2-1 #1 SMP PREEMPT_DYNAMIC Fri, 22 May 2026 19:25:09 +0000",
        ),
        CheckResult::new(
            "kernel-modules-match",
            "System",
            Ok,
            "Kernel modules match running kernel",
            "",
        ),
        CheckResult::new(
            "root-disk-space",
            "System",
            Ok,
            "Root filesystem has 403 GB free",
            "",
        ),
        CheckResult::new(
            "boot-disk-space",
            "System",
            Ok,
            "Boot partition has 1736 MB free",
            "",
        ),
        CheckResult::new("tmp-writable", "System", Ok, "/tmp is writable", ""),
        CheckResult::new(
            "memory-info",
            "System",
            Ok,
            "Memory: 26792 MB available of 31956 MB",
            "",
        ),
        CheckResult::new(
            "recent-coredumps",
            "System",
            Ok,
            "No crashes in the last 24 hours",
            "",
        ),
        CheckResult::new(
            "failed-system-services",
            "Services",
            Ok,
            "No failed system services",
            "",
        ),
        CheckResult::new(
            "failed-user-services",
            "Services",
            Ok,
            "No failed user services",
            "",
        ),
        CheckResult::new(
            "audio-stack",
            "Services",
            Ok,
            "PipeWire and WirePlumber are running",
            "",
        ),
        CheckResult::new(
            "pacman-lock",
            "Packages",
            Ok,
            "pacman database is unlocked",
            "",
        ),
        CheckResult::new("pacman-log", "Packages", Ok, "pacman log exists", ""),
        CheckResult::new("orphan-packages", "Packages", Ok, "No orphan packages", ""),
        CheckResult::new(
            "pacnew-files",
            "Packages",
            Ok,
            "No pending .pacnew/.pacsave files",
            "",
        ),
        CheckResult::new(
            "last-system-upgrade",
            "Packages",
            Ok,
            "Last full system upgrade 5 days ago",
            "",
        ),
        CheckResult::new(
            "wayland-session",
            "Desktop",
            Ok,
            "Wayland session detected",
            "",
        ),
        CheckResult::new(
            "hyprland-socket",
            "Desktop",
            Ok,
            "Hyprland socket detected",
            "",
        ),
        CheckResult::new(
            "hyprland-config-errors",
            "Desktop",
            Ok,
            "No Hyprland config errors",
            "",
        ),
        CheckResult::problem(
            "hyprland-binds",
            "Desktop",
            Warn,
            "Hyprland bind references missing command: ghostty",
            "",
            "Explanation.",
        ),
        CheckResult::problem(
            "waybar-scripts",
            "Desktop",
            Fail,
            "Waybar config references missing script: ~/.config/waybar/scripts/battery",
            "",
            "Explanation.",
        ),
    ]
}
