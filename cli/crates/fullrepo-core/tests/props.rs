//! Property tests: path validation and three-way merge laws (DESIGN §7).

use fullrepo_core::line_merge::merge_labeled;
use fullrepo_core::paths::{to_fs_path, validate_repo_path};
use proptest::prelude::*;
use std::path::{Component, Path};

fn path_strategy() -> impl Strategy<Value = String> {
    let comp = prop_oneof![
        Just("".to_string()),
        Just(".".to_string()),
        Just("..".to_string()),
        Just(".fullrepo".to_string()),
        Just(".VcS".to_string()),
        Just(".git".to_string()),
        Just("C:".to_string()),
        Just("a\\b".to_string()),
        Just("x\0".to_string()),
        "[a-zA-Z0-9._ -]{1,6}",
        any::<String>(),
    ];
    (prop::collection::vec(comp, 1..5), any::<bool>()).prop_map(|(v, lead)| {
        let s = v.join("/");
        if lead {
            format!("/{s}")
        } else {
            s
        }
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(4000))]

    #[test]
    fn valid_paths_never_escape(p in path_strategy()) {
        if validate_repo_path(&p).is_ok() {
            prop_assert!(!p.is_empty());
            prop_assert!(!p.starts_with('/'));
            prop_assert!(!p.contains('\\') && !p.contains('\0'));
            for c in p.split('/') {
                prop_assert!(!c.is_empty() && c != "." && c != "..");
                prop_assert!(!c.eq_ignore_ascii_case(".fullrepo") && !c.eq_ignore_ascii_case(".git"));
            }
            let root = Path::new("/repo/root");
            let fp = to_fs_path(root, &p);
            prop_assert!(fp.starts_with(root));
            for c in fp.strip_prefix(root).unwrap().components() {
                prop_assert!(matches!(c, Component::Normal(_)), "{:?}", c);
            }
        }
    }

    #[test]
    fn arbitrary_strings_validate_without_panic(p in any::<String>()) {
        let _ = validate_repo_path(&p);
    }
}

fn text_strategy() -> impl Strategy<Value = Vec<u8>> {
    (
        prop::collection::vec(
            prop_oneof![Just("a"), Just("b"), Just("c"), Just(""), Just("x\r")],
            0..15,
        ),
        any::<bool>(),
    )
        .prop_map(|(lines, nl)| {
            let mut s = lines.join("\n");
            if nl {
                s.push('\n');
            }
            s.into_bytes()
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3000))]

    #[test]
    fn merge_identical_sides(b in text_strategy(), x in text_strategy()) {
        let r = merge_labeled(&b, &x, &x, "HEAD", "T");
        prop_assert!(!r.has_conflict);
        prop_assert_eq!(r.content.unwrap(), x);
    }

    #[test]
    fn merge_only_theirs_changed(b in text_strategy(), y in text_strategy()) {
        let r = merge_labeled(&b, &b, &y, "HEAD", "T");
        prop_assert!(!r.has_conflict);
        prop_assert_eq!(r.content.unwrap(), y);
    }

    #[test]
    fn merge_only_ours_changed(b in text_strategy(), x in text_strategy()) {
        let r = merge_labeled(&b, &x, &b, "HEAD", "T");
        prop_assert!(!r.has_conflict);
        prop_assert_eq!(r.content.unwrap(), x);
    }

    #[test]
    fn merge_total_and_symmetric_in_conflict_flag(
        b in text_strategy(), x in text_strategy(), y in text_strategy()
    ) {
        let r1 = merge_labeled(&b, &x, &y, "HEAD", "T");
        let r2 = merge_labeled(&b, &y, &x, "HEAD", "T");
        prop_assert!(r1.content.is_some(), "text never yields null content");
        prop_assert_eq!(r1.has_conflict, r2.has_conflict);
        if !r1.has_conflict {
            prop_assert_eq!(r1.content, r2.content);
        }
    }
}
