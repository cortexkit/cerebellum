use std::{fs, os::unix::fs::PermissionsExt};

use cerebellum_core::format_floor::FORMAT_FLOOR_FILE;
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};

use super::*;

const NOW_MS: u64 = 1_800_000_000_000;
const ACCOUNT: &str = "private-account";

/// An email received this many seconds before (or after) `NOW_MS`.
fn email(id: &str, seconds: i64) -> Answered<'_> {
    Answered {
        account: ACCOUNT,
        message_id: Some(id),
        number: 7,
        received_second: (NOW_MS / 1_000) as i64 + seconds,
    }
}

struct Disk(ScratchDir);

impl Disk {
    fn new() -> Self {
        let home = ScratchDir::new("mail-replies");
        cerebellum_core::private_fs::create_dir_all_durable(&home.join("journal")).unwrap();
        Self(home)
    }

    fn at(&self, name: &str) -> PathBuf {
        self.0.join("journal").join(name)
    }

    /// The store as the next run of the module opens it.
    fn open(&self) -> MailReplies {
        let floor = FormatFloor::at(self.at(FORMAT_FLOOR_FILE));
        MailReplies::beside(&self.at("email-rules.json"), floor)
    }

    fn file(&self) -> PathBuf {
        self.at(FILE)
    }

    fn stored(&self) -> Value {
        serde_json::from_slice(&fs::read(self.file()).unwrap()).unwrap()
    }
}

#[test]
fn the_keyed_hash_is_hmac_sha_256() {
    // RFC 4231, test case 2.
    let hash = keyed_hash(b"Jefe", b"what do ya want for nothing?");
    assert_eq!(
        hex(&hash),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
}

#[test]
fn an_answered_email_is_known_after_a_restart_and_the_file_names_nothing() {
    let disk = Disk::new();
    let replies = disk.open();
    let first = email("<first-private-id@example.com>", -60);
    assert_eq!(replies.answered(first), Some(false));
    assert!(replies.can_note());
    assert!(!disk.file().exists(), "asking writes nothing");

    replies.note(first, NOW_MS).unwrap();
    let replies = disk.open();
    assert_eq!(replies.answered(first), Some(true));
    let elsewhere = Answered {
        account: "other-account",
        ..first
    };
    let numbered = Answered {
        message_id: None,
        ..first
    };
    for other in [email("<second@example.com>", -60), elsewhere, numbered] {
        assert_eq!(replies.answered(other), Some(false));
    }
    replies.note(numbered, NOW_MS + 1).unwrap();
    assert_eq!(replies.answered(numbered), Some(true));

    let text = fs::read_to_string(disk.file()).unwrap();
    for private in ["private", "example.com", "account"] {
        assert!(!text.contains(private), "{private} in {text}");
    }
    let stored = disk.stored();
    let members: Vec<_> = stored.as_object().unwrap().keys().collect();
    assert_eq!(members, ["key", "replies", "version"]);
    assert_eq!(stored["version"], 1);
    assert_eq!(stored["replies"][0]["at_ms"], NOW_MS);
    let mode = fs::metadata(disk.file()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_note_is_taken_back_only_for_the_reply_that_never_left() {
    let disk = Disk::new();
    let replies = disk.open();
    let (left, stayed) = (email("left", -9), email("stayed", -9));
    replies.note(left, NOW_MS).unwrap();
    let noted = replies.note(stayed, NOW_MS).unwrap();
    replies.never_left(noted);
    let replies = disk.open();
    assert_eq!(replies.answered(left), Some(true));
    assert_eq!(replies.answered(stayed), Some(false));
}

#[test]
fn a_lost_or_damaged_file_never_says_that_an_older_email_was_not_answered() {
    let damages: [fn(&Path); 6] = [
        |file| fs::remove_file(file).unwrap(),
        |file| fs::write(file, "").unwrap(),
        |file| fs::write(file, r#"{"version":1,"key":"#).unwrap(),
        // Another program's file.
        |file| fs::write(file, r#"{"replies":[]}"#).unwrap(),
        |file| {
            let mut stored: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            stored["key"] = json!("short");
            fs::write(file, stored.to_string()).unwrap();
        },
        |file| {
            let mut stored: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
            stored["replies"][0]["email"] = json!("<an-id@example.com>");
            fs::write(file, stored.to_string()).unwrap();
        },
    ];
    for (case, damage) in damages.into_iter().enumerate() {
        let disk = Disk::new();
        let (answered, other) = (email("answered", -60), email("other", -60));
        disk.open().note(answered, NOW_MS).unwrap();
        damage(&disk.file());

        let replies = disk.open();
        assert_eq!(replies.answered(answered), None, "{case}");
        assert_eq!(replies.answered(other), None, "{case}");
        assert!(replies.can_note(), "{case}");
        let later_ms = NOW_MS + 5_000;
        replies.note(other, later_ms).unwrap();
        assert_eq!(disk.stored()["unknown_before_ms"], later_ms, "{case}");

        // Later writes keep the time, also after another restart.
        let replies = disk.open();
        replies.note(email("third", 9), later_ms + 9_000).unwrap();
        let replies = disk.open();
        assert_eq!(disk.stored()["unknown_before_ms"], later_ms, "{case}");
        assert_eq!(replies.answered(other), Some(true), "{case}");
        assert_eq!(replies.answered(answered), None, "{case}");
        assert_eq!(replies.answered(email("new", 5)), Some(false), "{case}");
        assert_eq!(replies.answered(email("new", 4)), None, "{case}");
    }
}

#[test]
fn a_newer_or_foreign_file_is_never_replaced_and_no_reply_can_be_noted() {
    let newer: fn(&Disk) = |disk| {
        fs::write(disk.file(), r#"{"version":2,"something":"new"}"#).unwrap();
    };
    let newer_floor: fn(&Disk) = |disk| {
        let floor = r#"{"version":1,"floors":{"mail-replies":2}}"#;
        fs::write(disk.at(FORMAT_FLOOR_FILE), floor).unwrap();
    };
    // Every account on this computer can change it.
    let open: fn(&Disk) = |disk| {
        fs::set_permissions(disk.file(), fs::Permissions::from_mode(0o666)).unwrap();
    };
    for (case, change) in [newer, newer_floor, open].into_iter().enumerate() {
        let disk = Disk::new();
        let answered = email("answered", -60);
        disk.open().note(answered, NOW_MS).unwrap();
        change(&disk);
        let before = fs::read(disk.file()).unwrap();

        let replies = disk.open();
        assert_eq!(replies.answered(answered), None, "{case}");
        assert!(!replies.can_note(), "{case}");
        assert!(replies.note(email("other", 0), NOW_MS).is_err(), "{case}");
        assert_eq!(fs::read(disk.file()).unwrap(), before, "{case}");
    }
    let nowhere = MailReplies::unavailable();
    assert_eq!(nowhere.answered(email("any", 0)), None);
    assert!(!nowhere.can_note());
    assert!(nowhere.note(email("any", 0), NOW_MS).is_err());
}

#[test]
fn the_oldest_entries_go_first_and_their_time_becomes_unknown() {
    let disk = Disk::new();
    let replies = disk.open();
    let ids: Vec<_> = (0..=MOST_REPLIES).map(|n| format!("id-{n}")).collect();
    replies.note(email(&ids[0], -60), NOW_MS).unwrap();
    let mut document: Document = serde_json::from_value(disk.stored()).unwrap();
    for (n, id) in ids.iter().enumerate().skip(1).take(MOST_REPLIES - 1) {
        let entry = Entry {
            at_ms: NOW_MS + n as u64,
            email: document.hash(email(id, 0)),
        };
        document.push(entry);
    }
    write(&disk.file(), &document).unwrap();
    assert_eq!(replies.answered(email(&ids[0], -60)), Some(true));
    assert_eq!(disk.stored().get("unknown_before_ms"), None);

    replies
        .note(email(&ids[MOST_REPLIES], 0), NOW_MS + 9_000)
        .unwrap();
    let stored = disk.stored();
    assert_eq!(stored["replies"].as_array().unwrap().len(), MOST_REPLIES);
    assert_eq!(stored["unknown_before_ms"], NOW_MS);
    assert_eq!(replies.answered(email(&ids[0], -60)), None);
    assert_eq!(replies.answered(email(&ids[1], 0)), Some(true));
    assert_eq!(replies.answered(email("never", 0)), Some(false));
}
