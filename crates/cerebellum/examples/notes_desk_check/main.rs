//! Attended Apple Notes check for an empty test account. See the run script.

#[cfg(target_os = "macos")]
mod desk;
#[cfg(target_os = "macos")]
mod run;

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    run::main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
