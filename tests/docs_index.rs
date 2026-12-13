//! `docs/README.md` lists every page under `docs/`, one `- `page.md`: ...`
//! line each, so an agent reading the index finds every page.

use std::collections::BTreeSet;
use std::path::Path;

const DOCS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/docs");

/// Pages named by the index's `- `page.md`: ...` lines.
fn listed_pages(index: &str) -> BTreeSet<String> {
    index
        .lines()
        .filter_map(|l| l.strip_prefix("- `"))
        .filter_map(|l| l.split_once("`:"))
        .map(|(page, _)| page.to_string())
        .collect()
}

/// Markdown pages in `docs/`, without the index itself.
fn pages_on_disk() -> BTreeSet<String> {
    std::fs::read_dir(DOCS)
        .expect("read docs/")
        .map(|e| e.expect("docs/ entry").file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".md") && name != "README.md")
        .collect()
}

#[test]
fn index_lists_exactly_the_pages_in_docs() {
    let index = std::fs::read_to_string(Path::new(DOCS).join("README.md")).expect("read index");
    let listed = listed_pages(&index);
    let on_disk = pages_on_disk();

    let unlisted: Vec<_> = on_disk.difference(&listed).collect();
    let missing: Vec<_> = listed.difference(&on_disk).collect();
    assert!(
        unlisted.is_empty(),
        "pages in docs/ that docs/README.md does not list: {unlisted:?}"
    );
    assert!(
        missing.is_empty(),
        "pages docs/README.md lists that do not exist in docs/: {missing:?}"
    );
}

#[test]
fn listed_pages_parses_index_lines_only() {
    let index = "# Title\n\nProse with `x.md`: inline.\n- `a.md`: one.\n- `b.md`: two.\n";
    let expected: BTreeSet<String> = ["a.md", "b.md"].map(String::from).into();
    assert_eq!(listed_pages(index), expected);
}
