//! Owner-only rehearsal for `ck-cerebellum-pim` and `ck-cerebellum-fda`.
//! It does not open the module's normal journal or grant store.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    cerebellum::macos_abilities_desk::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
