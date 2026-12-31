const KEY: &str = "CEREBELLUM_NOTES_REVIEW_REVISION";

pub fn bind() {
    println!("cargo:rustc-check-cfg=cfg(notes_reviewed)");
    println!("cargo:rerun-if-env-changed={KEY}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let revision = match std::env::var(KEY) {
        Ok(value) => value,
        Err(std::env::VarError::NotPresent) => return,
        Err(std::env::VarError::NotUnicode(_)) => panic!("{KEY} must be UTF-8"),
    };
    let revision = revision.trim();
    assert!(
        std::env::var("PROFILE").as_deref() != Ok("release")
            || !revision.starts_with("desk-check-only/"),
        "Notes builds cannot use a desk-check-only/ review in release"
    );
    if !revision.is_empty() {
        assert!(
            std::env::var("PROFILE").as_deref() != Ok("release"),
            "Notes' texts aren't in the shared vocabulary yet"
        );
        println!("cargo:rustc-cfg=notes_reviewed");
    }
}
