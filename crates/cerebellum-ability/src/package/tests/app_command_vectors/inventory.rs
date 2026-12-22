use std::{collections::BTreeMap, fs};

use super::corpus;

fn inventory() -> BTreeMap<String, (String, String)> {
    let readme = fs::read_to_string(corpus().join("README.md")).unwrap();
    let mut tables = readme.split("\n| case | kind | control |\n");
    tables.next().unwrap();
    let mut rows = tables.next().expect("missing case inventory table").lines();
    assert!(tables.next().is_none(), "duplicate case inventory table");
    assert_eq!(rows.next(), Some("| --- | --- | --- |"));

    let mut cases = BTreeMap::new();
    for row in rows.take_while(|line| line.starts_with('|')) {
        let cells = row.trim_matches('|').split('|').map(str::trim);
        let [case, kind, control]: [&str; 3] = cells.collect::<Vec<_>>().try_into().unwrap();
        assert!(
            case.starts_with("valid-") || case.starts_with("invalid-"),
            "{case}: expected a valid-* or invalid-* case"
        );
        assert!(
            matches!(kind, "manifest" | "draft" | "join"),
            "{case}: kind"
        );
        let old = cases.insert(case.to_owned(), (kind.to_owned(), control.to_owned()));
        assert!(old.is_none(), "{case}: duplicate inventory row");
    }
    cases
}

pub(super) fn cases(kind: &str) -> BTreeMap<String, String> {
    inventory()
        .into_iter()
        .filter_map(|(case, (row_kind, control))| (row_kind == kind).then_some((case, control)))
        .collect()
}

pub(super) fn check_controls(cases: &BTreeMap<String, String>, accepted: &[&str]) {
    for (case, control) in cases {
        if case.starts_with("valid-") {
            assert!(control.is_empty(), "{case}: valid cases have no control");
            assert!(accepted.contains(&case.as_str()), "{case}: not accepted");
        } else {
            assert!(!accepted.contains(&case.as_str()), "{case}: not refused");
            assert!(
                cases.contains_key(control) && accepted.contains(&control.as_str()),
                "{case}: expected an accepted control of the same kind, got {control:?}"
            );
        }
    }
}

#[test]
fn inventory_lists_exactly_the_case_directories() {
    let cases = inventory();
    let mut dirs = Vec::new();
    for entry in fs::read_dir(corpus()).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            dirs.push(entry.file_name().into_string().unwrap());
        }
    }
    dirs.sort_unstable();
    assert_eq!(dirs, cases.into_keys().collect::<Vec<_>>());
}
