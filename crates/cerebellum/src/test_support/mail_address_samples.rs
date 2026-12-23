//! The recorded replies of Mail to one address, in
//! `tests/vectors/mail-address-v1/`. The README there says how to record them.

use std::{fs, path::PathBuf};

use super::mail_vectors::{check_sums, vectors};

const SET: &str = "mail-address-v1";
const RECORD: &str = "CEREBELLUM_RECORD_MAIL_ADDRESS_SAMPLES";

/// Compares a frame body with the recorded file `<name>.json`, or writes the
/// file while recording.
pub(crate) fn sample(name: &str, body: &[u8]) {
    // The files end in a newline for editors; it is not part of the frame body.
    let body = [body, b"\n"].concat();
    let file = format!("{name}.json");
    if let Some(folder) = std::env::var_os(RECORD) {
        let folder = PathBuf::from(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(file), body).unwrap();
        return;
    }
    let recorded = fs::read(vectors(SET).join(file)).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(
        String::from_utf8_lossy(&recorded),
        String::from_utf8_lossy(&body),
        "{name}"
    );
}

/// The recording tests need the ability's release key. This one runs in every
/// build.
#[test]
fn the_recorded_files_match_their_checksums() {
    check_sums(SET, None);
}
