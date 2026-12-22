//! The retired Hyprland bind check. Hyprland 0.57 and newer read only
//! `hyprland.lua`, a program osdoctor never runs, so there is no config left
//! whose binds could be judged. The check ID is public and stays.

use crate::model::{CheckResult, CheckStatus};
use crate::util::fs::{config_home, display_path, file_exists, join_path};

const GROUP: &str = "Desktop";

fn skip(message: &str, detail: String) -> CheckResult {
    CheckResult::new("hyprland-binds", GROUP, CheckStatus::Skip, message, detail)
}

pub fn check_binds(results: &mut Vec<CheckResult>) {
    let lua = join_path(&config_home(), "hypr/hyprland.lua");
    let conf = join_path(&config_home(), "hypr/hyprland.conf");
    let (Ok(has_lua), Ok(has_conf)) = (file_exists(&lua), file_exists(&conf)) else {
        results.push(super::super::unanswered_result(
            "hyprland-binds",
            GROUP,
            "Hyprland config",
        ));
        return;
    };
    // Hyprland loads the .lua when both exist, in every version that knows it.
    results.push(if has_lua {
        skip(
            "Hyprland Lua config: bind commands not checked",
            display_path(&lua),
        )
    } else if has_conf {
        skip(
            "Legacy hyprland.conf: bind commands not checked",
            format!(
                "{} (Hyprland 0.57 and newer do not read it)",
                display_path(&conf)
            ),
        )
    } else {
        skip("Hyprland config not found", display_path(&lua))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unique_dir;

    /// The row for a config home whose `hypr` directory holds `files`, after
    /// `prepare` saw that directory.
    fn row_after(files: &[(&str, &str)], prepare: impl FnOnce(&std::path::Path)) -> CheckResult {
        let _g = crate::ENV_MUTEX.lock().unwrap();
        let dir = unique_dir("binds_cfg");
        std::fs::create_dir_all(dir.join("hypr")).unwrap();
        for (name, body) in files {
            std::fs::write(dir.join("hypr").join(name), body).unwrap();
        }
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

    fn row(files: &[(&str, &str)]) -> CheckResult {
        row_after(files, |_| {})
    }

    /// Issue #74: an include that does not exist, which used to end in OK.
    const CONF: &str = "source = binds.conf # my binds\n";
    const LUA: &str = "hl.bind(\"SUPER + X\", hl.dsp.exec_cmd(\"missing_command\"))\n";

    #[test]
    fn lua_config_skips_even_with_a_conf_beside_it() {
        let r = row(&[("hyprland.conf", CONF), ("hyprland.lua", LUA)]);
        assert_eq!(r.status, CheckStatus::Skip);
        assert_eq!(r.message, "Hyprland Lua config: bind commands not checked");
        assert!(r.detail.ends_with("hypr/hyprland.lua"));
    }

    #[test]
    fn lua_only_config_skips() {
        let r = row(&[("hyprland.lua", LUA)]);
        assert_eq!(r.status, CheckStatus::Skip);
    }

    #[test]
    fn conf_only_config_is_not_judged() {
        // Issue #74: the scanner is retired, so a config with an include nobody
        // read is never OK.
        let r = row(&[("hyprland.conf", CONF)]);
        assert_eq!(r.status, CheckStatus::Skip);
        assert_eq!(r.message, "Legacy hyprland.conf: bind commands not checked");
        assert!(
            r.detail
                .ends_with("hypr/hyprland.conf (Hyprland 0.57 and newer do not read it)"),
            "{}",
            r.detail
        );
    }

    #[test]
    fn a_config_path_that_does_not_answer_is_a_warning() {
        // docs/checks.md: a path that did not answer in time is WARN, never SKIP.
        for name in ["hyprland.lua", "hyprland.conf"] {
            let r = row_after(&[], |hypr| {
                crate::util::fs::remember_unanswered(hypr.join(name).to_str().unwrap());
            });
            assert_eq!(r.status, CheckStatus::Warn, "{name}");
            assert_eq!(
                r.message,
                "Could not check Hyprland config: no response in time"
            );
        }
    }
}
