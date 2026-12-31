//! Older builds could raise the floor for this file, so its format must still
//! be listed as readable even though the file itself is removed at startup.

use cerebellum_core::format_floor::DurableFormat;

pub const FORMAT: DurableFormat = DurableFormat::new("mail-replies", 1);
pub const FILE: &str = "mail-replies.json";

/// A retired file must not keep the service from starting if it cannot be removed.
pub fn remove_retired_file(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
}

#[cfg(test)]
#[test]
fn startup_removes_only_the_retired_replies_file() {
    use std::fs;

    let home = cortexkit_test_support::ScratchDir::new("retired-mail-replies");
    let retired = home.join(FILE);
    let rules = home.join("email-rules.json");
    fs::write(&retired, b"retired").unwrap();
    fs::write(&rules, b"kept").unwrap();
    remove_retired_file(&retired);
    remove_retired_file(&retired);
    assert!(!retired.exists());
    assert_eq!(fs::read(rules).unwrap(), b"kept");
}
