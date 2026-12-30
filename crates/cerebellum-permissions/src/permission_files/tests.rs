//! What a start finds, closes and remembers.

use super::*;
use cortexkit_test_support::ScratchDir;
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};

const GRANTS: &str = "journal/agent-grants.json";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

struct Data {
    _scratch: ScratchDir,
    root: PathBuf,
}

impl Data {
    /// A private data folder with saved permissions.
    fn new() -> Self {
        let data = Self::without_permissions();
        fs::write(data.root.join(GRANTS), b"permissions").unwrap();
        data.set_mode(GRANTS, 0o600);
        data
    }

    fn without_permissions() -> Self {
        let scratch = ScratchDir::new("permission-files-start");
        let root = scratch.path().join("cortexkit/cerebellum");
        cerebellum_core::private_fs::create_dir_all(&root.join("journal")).unwrap();
        Self {
            _scratch: scratch,
            root,
        }
    }

    fn set_mode(&self, relative: &str, bits: u32) {
        fs::set_permissions(self.root.join(relative), fs::Permissions::from_mode(bits)).unwrap();
    }

    /// Start the module at `now`: what the person is told was open, relative
    /// to the data folder.
    fn start_at(&self, now: SystemTime) -> Option<String> {
        let (failures, told) = close(&self.root, now);
        assert_eq!(failures, 0);
        // Health and doctor say the same.
        assert_eq!(told, recently_open(&self.root));
        assert_eq!(untrusted_entries(&self.root), Vec::<PathBuf>::new());
        told.map(|entry| {
            let entry = entry.strip_prefix(&self.root).unwrap();
            entry.to_str().unwrap().to_owned()
        })
    }

    fn start(&self) -> Option<String> {
        self.start_at(SystemTime::now())
    }

    fn marker(&self) -> PathBuf {
        self.root.join(WERE_OPEN_FILE)
    }
}

#[test]
fn a_start_closes_what_other_accounts_could_change_and_says_what_it_was() {
    for (open, told) in [
        (&[("", 0o775)][..], ""),
        (&[("journal", 0o777)], "journal"),
        (&[(GRANTS, 0o666)], GRANTS),
        (&[("journal", 0o777), (GRANTS, 0o666)], "journal"),
        // More than one file: the folder they are in.
        (
            &[(GRANTS, 0o666), ("journal/email-rules.json", 0o660)],
            "journal",
        ),
    ] {
        let data = Data::new();
        fs::write(data.root.join("journal/email-rules.json"), b"rules").unwrap();
        for (relative, bits) in open {
            data.set_mode(relative, *bits);
        }
        assert_eq!(data.start().as_deref(), Some(told), "{open:?}");
        // The permissions are kept and usable.
        assert_eq!(
            permission_file::read(&data.root, &data.root.join(GRANTS)).unwrap(),
            b"permissions"
        );
        let marker = fs::metadata(data.marker()).unwrap();
        assert_eq!(marker.permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn a_private_or_only_readable_folder_and_a_first_start_say_nothing() {
    let data = Data::new();
    assert_eq!(data.start(), None);
    data.set_mode("journal", 0o755);
    data.set_mode(GRANTS, 0o644);
    assert_eq!(data.start(), None);

    // Nothing was saved yet, so there is nothing to look through.
    let data = Data::without_permissions();
    data.set_mode("journal", 0o777);
    assert_eq!(data.start(), None);
    assert!(!data.marker().exists());
}

#[test]
fn the_person_is_told_for_seven_days_after_everything_was_closed() {
    let data = Data::new();
    data.set_mode(GRANTS, 0o666);
    let now = SystemTime::now();
    assert_eq!(data.start_at(now).as_deref(), Some(GRANTS));
    for days in [0, 1, 6] {
        assert_eq!(
            data.start_at(now + days * DAY).as_deref(),
            Some(GRANTS),
            "day {days}"
        );
    }
    assert_eq!(data.start_at(now + 8 * DAY), None);
    assert!(!data.marker().exists());
}

#[test]
fn a_folder_that_is_open_again_is_told_anew() {
    let data = Data::new();
    data.set_mode(GRANTS, 0o666);
    assert_eq!(data.start().as_deref(), Some(GRANTS));
    let old = SystemTime::now() - 8 * DAY;
    let marker = fs::File::options().write(true).open(data.marker()).unwrap();
    marker.set_modified(old).unwrap();
    data.set_mode("journal", 0o777);
    assert_eq!(data.start().as_deref(), Some("journal"));
    assert_eq!(data.start().as_deref(), Some("journal"), "seven new days");
}

#[test]
fn a_link_in_place_of_the_record_is_replaced_and_not_followed() {
    let data = Data::new();
    let other = data.root.join("other");
    fs::write(&other, b"kept").unwrap();
    symlink(&other, data.marker()).unwrap();
    data.set_mode("journal", 0o777);
    assert_eq!(data.start().as_deref(), Some("journal"));
    assert_eq!(fs::read(&other).unwrap(), b"kept");
    assert!(!data.marker().symlink_metadata().unwrap().is_symlink());
}

#[test]
fn a_record_that_cannot_be_written_does_not_stop_the_start() {
    let data = Data::new();
    fs::create_dir(data.marker()).unwrap();
    fs::write(data.marker().join("in-the-way"), b"").unwrap();
    data.set_mode("journal", 0o777);
    let (failures, told) = close(&data.root, SystemTime::now());
    assert_eq!(failures, 0);
    assert_eq!(told, Some(data.root.join("journal")));
}

/// The account that could write here fills the names it can guess with folders,
/// to keep the person from being told.
#[test]
fn folders_in_the_place_of_the_records_temporary_file_do_not_stop_it() {
    let data = Data::new();
    for name in [std::process::id(), 0, 1] {
        let folder = data.root.join(format!(".{WERE_OPEN_FILE}.{name}.tmp"));
        fs::create_dir_all(folder.join("in-the-way")).unwrap();
    }
    data.set_mode("journal", 0o777);
    assert_eq!(data.start().as_deref(), Some("journal"));
    assert_eq!(data.start().as_deref(), Some("journal"), "the next start");
}

/// Closing leaves no other trace, so a start that stops right after it must
/// already have written down what was open.
#[test]
fn a_start_that_stops_after_closing_is_told_by_the_next_one() {
    for earlier in [None, Some("journal/email-rules.json")] {
        let data = Data::new();
        if let Some(earlier) = earlier {
            remember_open(&data.root, &data.root.join(earlier)).unwrap();
        }
        data.set_mode(GRANTS, 0o666);
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            close_with(&data.root, SystemTime::now(), |root| {
                cerebellum_core::private_fs::tighten_data_tree(root);
                panic!("the computer stops here");
            })
        }));
        assert!(stopped.is_err());
        assert_eq!(data.start().as_deref(), Some(GRANTS), "{earlier:?}");
        assert!(!data.root.join(EARLIER_WERE_OPEN_FILE).exists());
    }
}

#[test]
fn a_start_that_closes_nothing_leaves_the_record_as_it_was() {
    let data = Data::new();
    data.set_mode(GRANTS, 0o666);
    let close_nothing = || {
        let (_, told) = close_with(&data.root, SystemTime::now(), |root| {
            // The record is there while the closing is tried.
            assert_eq!(recently_open(root), Some(root.join(GRANTS)));
            1
        });
        assert!(!data.root.join(EARLIER_WERE_OPEN_FILE).exists());
        told
    };
    assert_eq!(close_nothing(), None);
    assert!(!data.marker().exists());

    let earlier = data.root.join("journal/email-rules.json");
    remember_open(&data.root, &earlier).unwrap();
    let written = SystemTime::UNIX_EPOCH + DAY;
    fs::File::options()
        .write(true)
        .open(data.marker())
        .unwrap()
        .set_modified(written)
        .unwrap();
    assert_eq!(close_nothing(), Some(earlier));
    assert_eq!(
        fs::read(data.marker()).unwrap(),
        b"journal/email-rules.json"
    );
    let kept = fs::metadata(data.marker()).unwrap().modified().unwrap();
    assert_eq!(kept, written, "the person is not told for longer");
}

#[test]
fn health_names_the_place_and_what_to_do() {
    let message = were_open_message(Path::new("/data/journal"));
    for expected in [
        "Other accounts on this computer could change",
        "/data/journal",
        "closed now",
        "Look through the permissions",
    ] {
        assert!(message.contains(expected), "{message}");
    }
}
