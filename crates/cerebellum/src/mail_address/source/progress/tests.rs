use std::{
    fs,
    sync::atomic::{AtomicU64, Ordering},
};

use super::*;
use crate::mail_address::batches::{Handoff, Item, NotNow, Observation, Reply, Request, Scan};
use crate::mail_address::progress_directory;
use cerebellum_core::format_floor::{self, MAIL_SOURCE_FORMAT};

const NOW: u64 = 20_000;
const ASSIGNMENT: &str = "group-1";
const BINDING: [u8; 32] = [7; 32];

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "mail-progress-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }

    fn file(&self) -> ProgressFile {
        ProgressFile::new(&self.0, ASSIGNMENT, BINDING).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ready(file: &ProgressFile, has_position: bool) -> Progress {
    let Loaded::Ready(progress) = file.load(1, has_position, NOW).unwrap() else {
        panic!("expected a known state or first use");
    };
    progress
}

fn item(id: u8) -> Item {
    Item {
        identity: [id; 32],
        evidence: [0; 32],
        received_at_ms: NOW - 1,
    }
}

fn scan(items: &[Item], at: u64) -> Scan<'_> {
    Scan {
        oldest_undecided: None,
        eligible: items,
        checked_at_ms: at,
    }
}

fn step(
    scope: Scope,
    before: &Progress,
    position: Option<&str>,
    observation: Observation<'_>,
    at: u64,
) -> Handoff {
    before
        .next_batch(
            scope,
            Request {
                revision: scope.revision,
                accepted_position: position,
                discard_batch_ref: None,
                settle_previous: None,
            },
            observation,
            at,
        )
        .unwrap()
}

fn proposed(handoff: Handoff) -> Proposal<Reply> {
    let Handoff::Proposed(proposal) = handoff else {
        panic!("expected a changed image");
    };
    *proposal
}

fn reply_after_save(file: &ProgressFile, handoff: Handoff) -> Reply {
    match handoff {
        Handoff::Unchanged(reply) => reply,
        Handoff::Proposed(proposal) => proposal.commit(file).unwrap().1,
    }
}

#[test]
fn a_restart_at_each_notice_handoff_can_reproduce_a_reply_that_never_left() {
    let home = Sandbox::new();
    let file = home.file();
    let scope = file.scope(1);
    let items = [item(1), item(2)];
    let initial = ready(&file, false);
    let first = || Observation::Complete(scan(&items[..1], NOW));
    drop(proposed(step(scope, &initial, None, first(), NOW)));
    assert!(!file.tree.exists());

    let (_, unsent) = proposed(step(scope, &initial, None, first(), NOW))
        .commit(&file)
        .unwrap();
    drop(file);
    let file = home.file();
    let restored = ready(&file, false);
    let retry = reply_after_save(&file, step(scope, &restored, None, first(), NOW));
    assert!(retry == unsent);
    let Reply::Batch {
        position: base,
        batch_ref: first_ref,
        ..
    } = retry
    else {
        panic!("expected the saved group");
    };

    let both = || Observation::Complete(scan(&items, NOW + 1));
    let (progress, unsent) = proposed(step(scope, &restored, Some(&base), both(), NOW + 1))
        .commit(&file)
        .unwrap();
    assert_eq!(
        progress.members(&first_ref, NOW + 1),
        Some(vec![items[0].identity])
    );
    drop((file, progress));
    let file = home.file();
    let restored = ready(&file, true);
    let retry = reply_after_save(&file, step(scope, &restored, Some(&base), both(), NOW + 1));
    assert!(retry == unsent);
    let Reply::Batch {
        position,
        batch_ref: second_ref,
        ..
    } = retry
    else {
        panic!("expected the second group");
    };

    let accept = step(scope, &restored, Some(&position), both(), NOW + 1);
    let (_, unsent) = proposed(accept).commit(&file).unwrap();
    drop(file);
    let file = home.file();
    let restored = ready(&file, true);
    let retry = reply_after_save(
        &file,
        step(scope, &restored, Some(&position), both(), NOW + 1),
    );
    assert!(retry == unsent);
    assert_eq!(
        restored.members(&first_ref, NOW + 1),
        Some(vec![items[0].identity])
    );
    assert_eq!(
        restored.members(&second_ref, NOW + 1),
        Some(vec![items[1].identity])
    );

    restored
        .revise(file.scope(2))
        .unwrap()
        .commit(&file)
        .unwrap();
    let restored = home.file().read().unwrap().unwrap();
    assert_eq!(restored.revision(), 2);
    assert!(restored.members(&first_ref, NOW + 1).is_none());
    assert!(restored.members(&second_ref, NOW + 1).is_none());
}

#[test]
fn losing_the_file_with_a_position_requires_a_baseline_and_keeps_a_gap_across_restarts() {
    let home = Sandbox::new();
    let file = home.file();
    let scope = file.scope(1);
    let items = [item(1)];
    let initial = ready(&file, false);
    let checked = || Observation::Complete(scan(&items, NOW));
    let _ = reply_after_save(&file, step(scope, &initial, None, checked(), NOW));
    fs::remove_file(file.tree.join(&file.name)).unwrap();

    let Loaded::LostPosition(proposal) = file.load(1, true, NOW).unwrap() else {
        panic!("a lost image must not start from first use");
    };
    assert!(file.read().unwrap().is_none());
    proposal.commit(&file).unwrap();
    let restored = ready(&home.file(), true);
    assert!(restored.needs_baseline());
    let warning = restored.warning(scope).unwrap().unwrap();
    let denied = step(scope, &restored, None, checked(), NOW);
    assert!(matches!(
        denied,
        Handoff::Unchanged(Reply::NotNow(NotNow::PositionReset))
    ));
    let reconciled = step(
        scope,
        &restored,
        None,
        Observation::Reconciled(scan(&items, NOW)),
        NOW,
    );
    assert!(matches!(
        reply_after_save(&file, reconciled),
        Reply::Nothing {
            position: None,
            more: false
        }
    ));
    let restored = ready(&home.file(), false);
    assert!(!restored.needs_baseline());
    assert_eq!(
        restored.warning(scope).unwrap().unwrap().gap_id,
        warning.gap_id
    );
    let recount = step(
        scope,
        &restored,
        None,
        Observation::Complete(scan(&items, NOW + 1)),
        NOW + 1,
    );
    assert!(matches!(
        reply_after_save(&file, recount),
        Reply::Nothing {
            position: None,
            more: false
        }
    ));
    restored
        .acknowledge_gap(scope, &warning.gap_id)
        .unwrap()
        .unwrap()
        .commit(&file)
        .unwrap();
    assert!(ready(&home.file(), false).warning(scope).unwrap().is_none());
}

#[test]
fn a_failed_replacement_never_returns_a_proposed_reply_or_destroys_the_old_image() {
    let home = Sandbox::new();
    let file = home.file();
    let scope = file.scope(1);
    let initial = ready(&file, false);
    let started = step(
        scope,
        &initial,
        None,
        Observation::Complete(scan(&[], NOW)),
        NOW,
    );
    let _ = reply_after_save(&file, started);
    let before = home.file().read().unwrap().unwrap();
    let bytes = fs::read(file.tree.join(&file.name)).unwrap();
    let items = [item(1)];
    let proposal = || {
        proposed(step(
            scope,
            &before,
            None,
            Observation::Complete(scan(&items, NOW + 1)),
            NOW + 1,
        ))
    };

    progress_directory::FAIL_REPLACE.set(true);
    assert!(matches!(proposal().commit(&file), Err(Fault::Write)));
    assert_eq!(fs::read(file.tree.join(&file.name)).unwrap(), bytes);
    assert!(home.file().read().unwrap().unwrap() == before);
    assert!(matches!(
        proposal().commit(&file).unwrap().1,
        Reply::Batch { count: 1, .. }
    ));
}

#[test]
fn damaged_newer_and_foreign_images_are_not_replaced() {
    let home = Sandbox::new();
    let file = home.file();
    let initial = ready(&file, false);
    let other = ProgressFile::new(&home.0, "group-2", BINDING).unwrap();
    let first = |file: &ProgressFile, progress: &Progress| {
        proposed(step(
            file.scope(1),
            progress,
            None,
            Observation::Complete(scan(&[], NOW)),
            NOW,
        ))
    };
    first(&other, &ready(&other, false)).commit(&other).unwrap();
    let foreign = fs::read(other.tree.join(&other.name)).unwrap();
    let path = file.tree.join(&file.name);
    for (bytes, fault) in [
        (b"{\"version\":1".to_vec(), Fault::Damaged),
        (
            br#"{"version":2,"unknown_to_this_reader":true}"#.to_vec(),
            Fault::Newer,
        ),
        (foreign, Fault::Foreign),
    ] {
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(file.read(), Err(error) if error == fault));
        assert!(matches!(first(&file, &initial).commit(&file), Err(error) if error == fault));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        ProgressFile::remove(&home.0, ASSIGNMENT).unwrap();
        assert!(!path.exists());
        assert!(other.read().unwrap().is_some());
    }
    assert!(matches!(
        first(&file, &initial).commit(&other),
        Err(Fault::Foreign)
    ));
}

#[test]
fn missing_floor_is_raised_again_but_a_damaged_or_newer_floor_closes_every_image() {
    let home = Sandbox::new();
    let file = home.file();
    let scope = file.scope(1);
    let initial = ready(&file, false);
    let checked = |at| Observation::Complete(scan(&[], at));
    let _ = reply_after_save(&file, step(scope, &initial, None, checked(NOW), NOW));
    let path = file.tree.join(FORMAT_FLOOR_FILE);
    let floor_bytes = fs::read(&path).unwrap();
    assert_eq!(
        format_floor::read_floors(&path)
            .unwrap()
            .get(MAIL_SOURCE_FORMAT.name),
        Some(&1)
    );
    fs::remove_file(&path).unwrap();
    let existing = file.read().unwrap().unwrap();
    let retry = step(scope, &existing, None, checked(NOW + 1), NOW + 1);
    let _ = reply_after_save(&file, retry);
    assert_eq!(fs::read(&path).unwrap(), floor_bytes);

    for (contents, expected) in [
        (&b"cut floor"[..], Fault::Damaged),
        (
            &br#"{"version":1,"floors":{"mail-source":2}}"#[..],
            Fault::Newer,
        ),
    ] {
        fs::write(&path, contents).unwrap();
        let other = ProgressFile::new(&home.0, "group-2", BINDING).unwrap();
        assert!(matches!(file.read(), Err(error) if error == expected));
        assert!(matches!(other.read(), Err(error) if error == expected));
        assert!(
            matches!(proposed(step(scope, &existing, None, checked(NOW + 2), NOW + 2)).commit(&file), Err(error) if error == expected)
        );
        assert_eq!(fs::read(&path).unwrap(), contents);
    }
    ProgressFile::remove(&home.0, ASSIGNMENT).unwrap();
    assert!(!file.tree.join(&file.name).exists());
    assert!(path.exists());
}

#[test]
fn file_names_use_only_verified_assignment_digests_and_do_not_alias() {
    let home = Sandbox::new();
    for id in ["", "../group", "a/b", "a\\b", "a:b", "group.json", "grouπ"] {
        assert!(matches!(
            ProgressFile::new(&home.0, id, BINDING),
            Err(Fault::InvalidAssignment)
        ));
        assert_eq!(
            ProgressFile::remove(&home.0, id),
            Err(Fault::InvalidAssignment)
        );
    }
    assert!(!home.file().tree.exists());
    let reserved = ProgressFile::new(&home.0, "NUL", BINDING).unwrap();
    let other_case = ProgressFile::new(&home.0, "nul", BINDING).unwrap();
    assert_ne!(reserved.name, other_case.name);
    let name = reserved.name.strip_suffix(".json").unwrap();
    assert_eq!(name.len(), 64);
    assert!(name
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
}

#[test]
fn planted_address_and_subject_are_detected_but_the_image_contains_only_digests() {
    let home = Sandbox::new();
    let file = home.file();
    let address = b"planted-address@example.invalid";
    let subject = b"planted subject: the brass telescope";
    let contains =
        |bytes: &[u8], needle: &[u8]| bytes.windows(needle.len()).any(|part| part == needle);
    let plant = [address.as_slice(), subject.as_slice()].concat();
    assert!(contains(&plant, address) && contains(&plant, subject));

    let item = Item {
        identity: Sha256::digest(address).into(),
        evidence: Sha256::digest(subject).into(),
        received_at_ms: NOW - 1,
    };
    let started = step(
        file.scope(1),
        &ready(&file, false),
        None,
        Observation::Complete(scan(&[item], NOW)),
        NOW,
    );
    assert!(matches!(
        reply_after_save(&file, started),
        Reply::Batch { count: 1, .. }
    ));
    for entry in fs::read_dir(&file.tree).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        assert!(!contains(&bytes, address));
        assert!(!contains(&bytes, subject));
        assert!(!contains(&bytes, ASSIGNMENT.as_bytes()));
    }
}

#[cfg(unix)]
#[test]
fn private_mode_and_no_follow_hold_for_the_tree_and_each_assignment_file() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let home = Sandbox::new();
    let file = home.file();
    let started = step(
        file.scope(1),
        &ready(&file, false),
        None,
        Observation::Complete(scan(&[], NOW)),
        NOW,
    );
    let _ = reply_after_save(&file, started);
    let image = file.tree.join(&file.name);
    assert_eq!(
        fs::metadata(&file.tree).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for name in [&image, &file.tree.join(FORMAT_FLOOR_FILE)] {
        assert_eq!(
            fs::metadata(name).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let outside = home.0.join("untouched");
    fs::rename(&image, &outside).unwrap();
    symlink(&outside, &image).unwrap();
    assert!(matches!(file.read(), Err(Fault::Damaged)));
    ProgressFile::remove(&home.0, ASSIGNMENT).unwrap();
    assert!(outside.exists());
    assert!(fs::symlink_metadata(&image).is_err());

    let moved = home.0.join("moved-tree");
    fs::rename(&file.tree, &moved).unwrap();
    symlink(&moved, &file.tree).unwrap();
    assert!(matches!(file.read(), Err(Fault::Damaged)));
    assert_eq!(ProgressFile::remove(&home.0, ASSIGNMENT), Err(Fault::Write));
}
