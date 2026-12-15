#[allow(dead_code, reason = "Preflight does not run as a Cargo build script")]
#[path = "../../crates/release-cargo-config.rs"]
mod release_cargo_config;

fn main() -> std::process::ExitCode {
    let root = std::env::current_dir().expect("read repository directory");
    match release_cargo_config::check_repository_cargo_config(&root) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
