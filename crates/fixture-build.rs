//! Bind a crate's test fixtures only in an unoptimized development build without a real review key.

#[path = "cerebellum-permissions/fixture_request.rs"]
mod fixture_request;

use std::ffi::OsString;

pub fn bind_fixtures(package: &str, cfg: &str, feature_env: &str) {
    println!("cargo:rustc-check-cfg=cfg({cfg})");
    if std::env::var_os(feature_env).is_none() {
        return;
    }
    let script = fixture_request::REVIEW_INPUTS;
    println!("cargo:rerun-if-changed={script}");
    let text = std::fs::read_to_string(script)
        .unwrap_or_else(|error| panic!("{script} can't be read: {error}"));
    let names =
        fixture_request::review_inputs(&text).unwrap_or_else(|error| panic!("{script}: {error}"));
    // Watch every input before looking at one, so that a warm build sees a key
    // that is set later.
    for name in &names {
        println!("cargo:rerun-if-env-changed={name}");
    }
    let values: Vec<Option<OsString>> = names.iter().map(std::env::var_os).collect();
    let decision = fixture_request::allowed(
        std::env::var("PROFILE").ok().as_deref(),
        std::env::var("OPT_LEVEL").ok().as_deref(),
        names
            .iter()
            .copied()
            .zip(values.iter().map(Option::as_deref)),
    );
    match decision {
        Ok(()) => println!("cargo:rustc-cfg={cfg}"),
        Err(reason) => println!("cargo:warning=the fixtures of {package} are left out: {reason}"),
    }
}
