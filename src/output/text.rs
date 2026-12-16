//! Human-readable grouped report. `render_text` is
//! pure (color is a parameter) so it can be tested; `print_text` decides color
//! from the TTY + NO_COLOR and writes to stdout.

use crate::checks::CheckInfo;
use crate::model::{overall_status, summarize, CheckResult, CheckStatus};
use crate::util::strings::printable;

fn color_for(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Ok => "\x1b[32m",
        CheckStatus::Warn => "\x1b[33m",
        CheckStatus::Fail => "\x1b[31m",
        CheckStatus::Skip => "\x1b[90m",
    }
}

/// Greedy word wrap on spaces. A word longer than `width` stays whole on its
/// own line.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        match lines.last_mut() {
            Some(l) if l.chars().count() + 1 + word.chars().count() <= width => {
                l.push(' ');
                l.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

/// Width available to an explanation: 80 columns minus the 8-character
/// indentation.
const EXPLAIN_WIDTH: usize = 72;

/// Width available to a detail line: 80 columns minus the 6-character
/// indentation.
const DETAIL_WIDTH: usize = 74;

pub fn render_text(results: &[CheckResult], color: bool, explain: bool) -> String {
    let reset = if color { "\x1b[0m" } else { "" };
    let dim = if color { "\x1b[90m" } else { "" };

    let mut out = String::new();
    let mut prev_group: Option<&str> = None;
    for (i, r) in results.iter().enumerate() {
        if prev_group != Some(r.group) {
            out.push_str(if i == 0 { "" } else { "\n" });
            out.push_str(r.group);
            out.push('\n');
            prev_group = Some(r.group);
        }
        let col = if color { color_for(r.status) } else { "" };
        out.push_str(&format!(
            "  {}{}{} {}\n",
            col,
            r.status.symbol(),
            reset,
            printable(&r.message)
        ));
        // Each line of the detail is wrapped on its own, so line breaks a
        // check put there are kept. Message and detail can carry text from
        // files and programs the user does not control; `printable` is the
        // one place the text report keeps terminal escapes out.
        for line in r
            .detail
            .lines()
            .flat_map(|l| wrap(&printable(l), DETAIL_WIDTH))
        {
            out.push_str(&format!("      {dim}{line}{reset}\n"));
        }
        if explain && !r.explain.is_empty() {
            for (n, line) in wrap(r.explain, EXPLAIN_WIDTH).iter().enumerate() {
                let (indent, marker) = if n == 0 {
                    ("      ", "? ")
                } else {
                    ("        ", "")
                };
                out.push_str(&format!("{indent}{dim}{marker}{line}{reset}\n"));
            }
        }
    }

    let s = summarize(results);
    let overall = overall_status(s);
    let ocol = if color { color_for(overall) } else { "" };

    let mut counts = format!(
        "{} ok, {} warning{}, {} failure{}",
        s.ok,
        s.warn,
        if s.warn == 1 { "" } else { "s" },
        s.fail,
        if s.fail == 1 { "" } else { "s" }
    );
    if s.skip > 0 {
        counts.push_str(&format!(", {} skipped", s.skip));
    }

    out.push_str("\nSummary\n");
    out.push_str(&format!("  Status: {}{}{}\n", ocol, overall.label(), reset));
    out.push_str(&format!("  Checks: {}\n", counts));
    out
}

/// The `osdoctor checks` listing: checks under their group headers, ids
/// padded so the descriptions line up.
pub fn render_checks_text(checks: &[CheckInfo]) -> String {
    let width = checks.iter().map(|c| c.id.len()).max().unwrap_or(0);
    let mut out = String::new();
    let mut prev_group: Option<&str> = None;
    for c in checks {
        if prev_group != Some(c.group) {
            if prev_group.is_some() {
                out.push('\n');
            }
            out.push_str(c.group);
            out.push('\n');
            prev_group = Some(c.group);
        }
        out.push_str(&format!("  {:width$}  {}\n", c.id, c.description));
    }
    out
}

pub fn print_checks_text(checks: &[CheckInfo]) -> std::io::Result<()> {
    super::write_stdout(&render_checks_text(checks))
}

pub fn print_text(results: &[CheckResult], explain: bool) -> std::io::Result<()> {
    super::write_stdout(&render_text(results, use_color(), explain))
}

fn use_color() -> bool {
    use std::io::IsTerminal;
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    std::io::stdout().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_listing_is_grouped_and_aligned() {
        let checks = [
            CheckInfo {
                id: "a",
                group: "System",
                description: "First",
            },
            CheckInfo {
                id: "long-id",
                group: "System",
                description: "Second",
            },
            CheckInfo {
                id: "c",
                group: "Desktop",
                description: "Third",
            },
        ];
        assert_eq!(
            render_checks_text(&checks),
            "System\n  a        First\n  long-id  Second\n\nDesktop\n  c        Third\n"
        );
    }
    use crate::model::{CheckResult, CheckStatus};

    #[test]
    fn plain_render_groups_and_summary() {
        let results = vec![
            CheckResult::new("k", "System", CheckStatus::Ok, "Kernel ok", "Linux x"),
            CheckResult::problem("w", "Desktop", CheckStatus::Warn, "missing thing", "", "E."),
        ];
        let expected = "System\n  ✓ Kernel ok\n      Linux x\n\nDesktop\n  ! missing thing\n\nSummary\n  Status: WARN\n  Checks: 1 ok, 1 warning, 0 failures\n";
        assert_eq!(render_text(&results, false, false), expected);
    }

    #[test]
    fn skipped_count_appended() {
        let results = vec![CheckResult::new(
            "s",
            "System",
            CheckStatus::Skip,
            "skipped",
            "",
        )];
        let out = render_text(&results, false, false);
        assert!(out.contains("  Checks: 0 ok, 0 warnings, 0 failures, 1 skipped\n"));
    }

    const EXPLANATION: &str = "This usually means the package database was left in an unclean state after an interrupted update. Check whether another package manager is running before doing anything, and review the pacman log for the last operation that ran.";

    fn problem_rows() -> Vec<CheckResult> {
        vec![CheckResult::problem(
            "p",
            "Packages",
            CheckStatus::Fail,
            "broken thing",
            "d",
            EXPLANATION,
        )]
    }

    #[test]
    fn explain_renders_after_detail_wrapped_at_80() {
        let rows = problem_rows();
        let out = render_text(&rows, false, true);
        let lines: Vec<&str> = out.lines().collect();
        // group header, row, detail, then the explanation
        assert_eq!(lines[2], "      d");
        assert!(lines[3].starts_with("      ? "));
        let expl: Vec<&str> = lines[3..]
            .iter()
            .take_while(|l| l.starts_with("      ? ") || l.starts_with("        "))
            .copied()
            .collect();
        assert!(expl.len() >= 3);
        assert!(expl.iter().all(|l| l.len() <= 80));
        assert!(expl[1..]
            .iter()
            .all(|l| l.starts_with("        ") && !l.starts_with("         ")));
        let words: Vec<&str> = expl
            .iter()
            .flat_map(|l| l.trim_start().trim_start_matches("? ").split(' '))
            .collect();
        assert_eq!(words.join(" "), EXPLANATION);
    }

    #[test]
    fn explain_hidden_without_flag() {
        let rows = problem_rows();
        assert_eq!(render_text(&rows, false, false).matches("? ").count(), 0);
    }

    #[test]
    fn explain_lines_reset_color() {
        let rows = problem_rows();
        let out = render_text(&rows, true, true);
        let mut n = 0;
        for l in out
            .lines()
            .filter(|l| l.contains("? ") || l.starts_with("        "))
        {
            n += 1;
            assert!(l.ends_with("\x1b[0m"), "{l:?}");
        }
        assert!(n >= 3);
    }

    const LONG_DETAIL: &str = "/etc/conf.d/wireless-regdom.pacnew, /etc/locale.gen.pacnew, /etc/mkinitcpio.conf.d/omarchy_hooks.conf.pacnew, /etc/pacman.d/mirrorlist.pacnew, /etc/sddm.conf.d/10-wayland.conf.pacnew";

    fn detail_row(detail: &str) -> Vec<CheckResult> {
        vec![CheckResult::new(
            "d",
            "Packages",
            CheckStatus::Ok,
            "row",
            detail,
        )]
    }

    /// The detail lines of a single-row plain render: everything between the
    /// row line and the blank line before the summary.
    fn detail_lines(out: &str) -> Vec<&str> {
        out.lines().skip(2).take_while(|l| !l.is_empty()).collect()
    }

    #[test]
    fn long_detail_wraps_at_80_with_indent() {
        let out = render_text(&detail_row(LONG_DETAIL), false, false);
        let lines = detail_lines(&out);
        assert!(lines.len() >= 3, "{lines:?}");
        for l in &lines {
            assert!(l.chars().count() <= 80, "{l:?}");
            assert!(
                l.starts_with("      ") && !l.starts_with("       "),
                "{l:?}"
            );
        }
        let words: Vec<&str> = lines.iter().map(|l| l.trim_start()).collect();
        assert_eq!(words.join(" "), LONG_DETAIL);
    }

    #[test]
    fn short_detail_is_unchanged() {
        let out = render_text(&detail_row("Linux x"), false, false);
        assert_eq!(detail_lines(&out), ["      Linux x"]);
    }

    #[test]
    fn detail_word_longer_than_width_stays_whole() {
        let long = format!("/{}", "a".repeat(100));
        let out = render_text(&detail_row(&format!("x {long} y")), false, false);
        let indented = format!("      {long}");
        assert_eq!(
            detail_lines(&out),
            ["      x", indented.as_str(), "      y"]
        );
    }

    #[test]
    fn detail_keeps_its_own_line_breaks() {
        let out = render_text(&detail_row("first line\nsecond line"), false, false);
        assert_eq!(
            detail_lines(&out),
            ["      first line", "      second line"]
        );
    }

    #[test]
    fn wrapped_detail_lines_each_reset_color() {
        let out = render_text(&detail_row(LONG_DETAIL), true, false);
        let lines: Vec<&str> = out.lines().filter(|l| l.starts_with("      ")).collect();
        assert!(lines.len() >= 3);
        for l in lines {
            assert!(l.starts_with("      \x1b[90m"), "{l:?}");
            assert!(l.ends_with("\x1b[0m"), "{l:?}");
        }
    }

    #[test]
    fn message_and_detail_have_control_characters_replaced() {
        let rows = vec![CheckResult::problem(
            "e",
            "Desktop",
            CheckStatus::Warn,
            "bind \x1b]52;c;QUFB\x07 x",
            "first \x1b[31mred\nsecond \u{9b}31m\x7f",
            "E.",
        )];
        let out = render_text(&rows, false, false);
        assert_eq!(
            out.lines().skip(1).take(3).collect::<Vec<_>>(),
            [
                "  ! bind ?]52;c;QUFB? x",
                "      first ?[31mred",
                "      second ?31m?"
            ]
        );
        assert!(!out.contains('\x1b') && !out.contains('\x07'));
    }

    #[test]
    fn wrap_keeps_long_words_whole() {
        assert_eq!(wrap("a bbbbbbbbbb c", 5), vec!["a", "bbbbbbbbbb", "c"]);
    }
}
