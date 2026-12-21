use osdoctor::checks::CHECKS;
use osdoctor::util::strings::json_escape;
use std::process::Command;

// Issue #61: the CLI listing must expose every registry entry in report order.
#[test]
fn listing_matches_registry() {
    let output = Command::new(env!("CARGO_BIN_EXE_osdoctor"))
        .args(["checks", "--json"])
        .env("HOME", "/nonexistent")
        .env("XDG_CONFIG_HOME", "/nonexistent")
        .output()
        .unwrap();
    assert!(output.status.success());
    let entries: Vec<_> = CHECKS
        .iter()
        .map(|info| {
            format!(
                "    {{\n      \"id\": \"{}\",\n      \"group\": \"{}\",\n      \"description\": \"{}\"\n    }}",
                json_escape(info.id),
                json_escape(info.group),
                json_escape(info.description)
            )
        })
        .collect();
    let expected = format!("{{\n  \"checks\": [\n{}\n  ]\n}}\n", entries.join(",\n"));
    assert_eq!(output.stdout, expected.as_bytes());
}
