const CHANGES_KEY: &str = "CEREBELLUM_ORGANIZER_CHANGES_REVIEW_REVISION";
const READERS_KEY: &str = "CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION";

pub fn bind() {
    println!("cargo:rustc-check-cfg=cfg(organizer_changes_reviewed)");
    println!("cargo:rerun-if-env-changed={CHANGES_KEY}");
    println!("cargo:rerun-if-env-changed={READERS_KEY}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let read = revision(READERS_KEY);
    let change = revision(CHANGES_KEY);
    assert!(
        std::env::var("PROFILE").as_deref() != Ok("release")
            || (!read.starts_with("desk-check-only/") && !change.starts_with("desk-check-only/")),
        "Organizer change builds cannot use a desk-check-only/ review in release"
    );
    if !read.is_empty() && !change.is_empty() {
        println!("cargo:rustc-cfg=organizer_changes_reviewed");
    }
}

fn revision(key: &str) -> String {
    match std::env::var(key) {
        Ok(value) => value.trim().to_owned(),
        Err(std::env::VarError::NotPresent) => String::new(),
        Err(std::env::VarError::NotUnicode(_)) => panic!("{key} must be UTF-8"),
    }
}
