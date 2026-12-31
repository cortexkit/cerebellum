use super::*;

use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use std::fs;

const EXAMPLE: &str = r#"{"version":1,"decisions":[{"agent_id":"synthetic-a","restriction_revision":"2","restricted":true}],"sha256":"3447ba1f8bd58bf95973355243235bb2fd27027c36389ffef52b819f60ad78e3"}"#;
const LARGE: &str = r#"{"version":1,"decisions":[{"agent_id":"synthetic-a","restriction_revision":"9007199254740993","restricted":true}],"sha256":"651aa20e6871741786aa293f893de55709ab191567f4759cb7a0a0732001b9b9"}"#;

fn row(agent_id: &str, revision: u64) -> Decision {
    Decision {
        agent_id: agent_id.into(),
        restriction_revision: NonZeroU64::new(revision).unwrap(),
        restricted: true,
    }
}

fn path(home: &Path) -> std::path::PathBuf {
    module_directory(home)
        .join(MAIL_RESTRICTIONS_TREE)
        .join(FILE)
}

#[test]
fn documented_limits_and_a_revision_above_2_pow_53_round_trip() {
    let home = ScratchDir::new("mail-limits-codec");
    let file = path(&home);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    for (revision, expected) in [(2, EXAMPLE), (9_007_199_254_740_993, LARGE)] {
        let decisions = vec![row("synthetic-a", revision)];
        let bytes = encode(decisions.clone()).unwrap();
        assert_eq!(bytes, expected.as_bytes());
        fs::write(&file, bytes).unwrap();
        assert_eq!(read(&home), FileState::Valid(decisions));
    }
    let mut reordered: Value = serde_json::from_str(LARGE).unwrap();
    let pretty = serde_json::to_string_pretty(&reordered).unwrap();
    assert_eq!(
        decode(pretty.as_bytes()),
        FileState::Valid(vec![row("synthetic-a", 9_007_199_254_740_993)])
    );
    reordered["decisions"][0]["restricted"] = json!(false);
    assert_eq!(
        decode(&serde_json::to_vec(&reordered).unwrap()),
        FileState::Damaged
    );
    let max = vec![row("synthetic-a", u64::MAX)];
    assert_eq!(decode(&encode(max.clone()).unwrap()), FileState::Valid(max));
    assert_eq!(decode(&encode(vec![]).unwrap()), FileState::Valid(vec![]));
}

#[test]
fn limits_reject_damage_and_duplicates_before_considering_the_version() {
    for bytes in [
        b"".as_slice(),
        b"\xFF",
        br#"{}"#,
        br#"[2]"#,
        br#"{"version":2,"version":1}"#,
        br#"{"version":1,"\u0076ersion":2}"#,
        br#"{"version":2,"schema":[{"x":0,"x":1}]}"#,
        br#"{"version":true}"#,
        br#"{"version":null}"#,
        br#"{"version":0}"#,
        br#"{"version":-2}"#,
        br#"{"version":2.0}"#,
        br#"{"version":2e0}"#,
        br#"{"version":"2"}"#,
        br#"{"version":1, "decisions":[]}"#,
        br#"{"version":1, "sha256":"none"}"#,
    ] {
        assert_eq!(decode(bytes), FileState::Damaged, "{bytes:?}");
    }
    for changed in [
        format!("{EXAMPLE} trailing"),
        EXAMPLE.replace(r#""decisions":["#, r#""later":null,"decisions":["#),
        EXAMPLE.replace(
            r#""restricted":true"#,
            r#""restricted":false,"restricted":true"#,
        ),
        EXAMPLE.replace(r#""restricted":true"#, r#""extra":null,"restricted":true"#),
        EXAMPLE.replace(r#","restricted":true"#, ""),
        EXAMPLE.replace(r#""agent_id":"synthetic-a","#, ""),
        EXAMPLE.replace(r#""restriction_revision":"2","#, ""),
        EXAMPLE.replace(r#""restricted":true"#, r#""restricted":"true""#),
        EXAMPLE.replace(r#""agent_id":"synthetic-a""#, r#""agent_id":7"#),
        EXAMPLE.replace(
            r#""restriction_revision":"2""#,
            r#""restriction_revision":2"#,
        ),
        EXAMPLE.replace(
            r#""restriction_revision":"2""#,
            r#""restriction_revision":null"#,
        ),
        EXAMPLE.replace(r#""sha256":"3447"#, r#""sha256":"3447FF"#),
        EXAMPLE.replace(
            r#"{"agent_id":"synthetic-a","restriction_revision":"2","restricted":true}"#,
            r#"["synthetic-a","2",true]"#,
        ),
    ] {
        assert_ne!(changed, EXAMPLE);
        assert_eq!(decode(changed.as_bytes()), FileState::Damaged, "{changed}");
    }
    for revision in [
        "0",
        "02",
        "+2",
        "-2",
        " 2",
        "2 ",
        "2e0",
        "18446744073709551616",
    ] {
        let changed = EXAMPLE.replace(r#""2""#, &format!("\"{revision}\""));
        assert_eq!(decode(changed.as_bytes()), FileState::Damaged, "{revision}");
    }
    for decisions in [
        vec![row("", 2)],
        vec![row("b", 2), row("a", 2)],
        vec![row("a", 2), row("a", 3)],
    ] {
        // A genuine checksum must not make an invalid row order acceptable.
        let bytes = serde_json::to_vec(&Document {
            version: 1,
            sha256: checksum(&decisions),
            decisions: decisions.clone(),
        })
        .unwrap();
        assert_eq!(decode(&bytes), FileState::Damaged);
        assert!(encode(decisions).is_err());
    }
}

#[test]
fn limits_distinguish_newer_writers_and_absence_from_damage() {
    let home = ScratchDir::new("mail-limits-newer");
    let file = path(&home);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    assert_eq!(read(&home), FileState::Absent);
    for bytes in [
        br#"{"version":2,"unrecognized_shape":{}}"#.as_slice(),
        br#"{"version":18446744073709551616}"#,
        br#"{"version":2,"unrecognized_number":1e1000}"#,
    ] {
        fs::write(&file, bytes).unwrap();
        assert_eq!(read(&home), FileState::Newer);
        assert_eq!(fs::read(&file).unwrap(), bytes);
    }
    fs::write(&file, []).unwrap();
    assert_eq!(read(&home), FileState::Damaged);
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    assert_eq!(read(&home), FileState::Damaged);
    fs::remove_dir(&file).unwrap();
    assert_eq!(read(&home), FileState::Absent);
}

#[cfg(unix)]
#[test]
fn limits_never_read_a_link_even_if_the_target_is_valid_or_missing() {
    use std::os::unix::fs::symlink;

    let home = ScratchDir::new("mail-limits-linked");
    let target = ScratchDir::new("mail-limits-link-target");
    let file = path(&home);
    let tree = file.parent().unwrap();
    fs::create_dir_all(tree.parent().unwrap()).unwrap();
    fs::write(target.join(FILE), EXAMPLE).unwrap();
    for link in [&*target, &target.join("missing")] {
        symlink(link, tree).unwrap();
        assert_eq!(read(&home), FileState::Damaged);
        assert_eq!(fs::read_to_string(target.join(FILE)).unwrap(), EXAMPLE);
        fs::remove_file(tree).unwrap();
    }
    fs::create_dir(tree).unwrap();
    for link in [target.join(FILE), target.join("missing")] {
        symlink(link, &file).unwrap();
        assert_eq!(read(&home), FileState::Damaged);
        assert_eq!(fs::read_to_string(target.join(FILE)).unwrap(), EXAMPLE);
        fs::remove_file(&file).unwrap();
    }
    fs::write(&file, EXAMPLE).unwrap();
    let alias = target.join("linked-data-home");
    symlink(&*home, &alias).unwrap();
    assert_eq!(read(&alias), FileState::Valid(vec![row("synthetic-a", 2)]));
}
