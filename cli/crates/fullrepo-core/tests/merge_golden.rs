//! Golden merge vectors (DESIGN §5.5). Labels: local = "HEAD", remote = "feature".

use fullrepo_core::line_merge::merge_labeled;
use std::path::Path;

#[test]
fn matches_every_golden_vector() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/merge_vectors");
    let n = check_dir(&dir);
    assert!(n >= 40, "expected at least 40 vectors, found {n}");
    // Optional extra differential corpus (generated outside the repo).
    if let Ok(extra) = std::env::var("FULLREPO_EXTRA_MERGE_VECTORS") {
        check_dir(Path::new(&extra));
    }
}

fn check_dir(dir: &Path) -> usize {
    let mut cases: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    cases.sort();
    let mut failures = Vec::new();
    for c in &cases {
        let read = |n: &str| std::fs::read(c.join(n)).unwrap();
        let meta = String::from_utf8(read("meta")).unwrap();
        let conflict = meta.contains("conflict=true");
        let null_content = meta.contains("content=null");
        let r = merge_labeled(
            &read("base"),
            &read("ours"),
            &read("theirs"),
            "HEAD",
            "feature",
        );
        let ok = r.has_conflict == conflict
            && match (&r.content, null_content) {
                (None, true) => true,
                (Some(got), false) => *got == read("expected"),
                _ => false,
            };
        if !ok {
            failures.push(c.file_name().unwrap().to_string_lossy().to_string());
        }
    }
    assert!(failures.is_empty(), "mismatching vectors: {failures:?}");
    cases.len()
}
