//! Opt-in readings from the real-browser fixture. Never write to the native
//! port or log a relay error: it can arise from extension message contents.

use std::io::{self, Write};

pub(super) fn record(name: &str, data: impl FnOnce() -> serde_json::Value) {
    let Some(dir) = std::env::var_os("CK_BRIDGE_CI_HOST_DIAGNOSTICS") else {
        return;
    };
    let path = std::path::PathBuf::from(dir);
    if !path.is_absolute() || !path.is_dir() {
        return;
    }
    let path = path.join(name);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        let _ = writeln!(file, "{}", data());
    }
}

pub(super) fn parent_refusal(error: &io::Error) {
    // The parent verifier runs before any connection or protocol message.
    record("parent-refusal.json", || {
        serde_json::json!({"kind": format!("{:?}", error.kind()), "os_error": error.raw_os_error(),
            "reason": error.to_string()})
    });
}

pub(super) fn handshake_failure(error: &io::Error) {
    record(
        "handshake-failure.json",
        || serde_json::json!({"kind": format!("{:?}", error.kind()), "os_error": error.raw_os_error()}),
    );
}
