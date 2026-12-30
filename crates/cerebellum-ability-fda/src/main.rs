#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    ExitCode::from(2)
}

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    if asks_for_version(std::env::args_os().skip(1)) {
        let version = version();
        cortexkit_cli_output::outln!("{version}");
        return ExitCode::SUCCESS;
    }
    std::panic::set_hook(Box::new(|_| {}));
    after_helper_sandbox(
        || cerebellum_macos::apply_helper_sandbox(cerebellum_macos::HelperSandbox::Fda),
        serve,
    )
}

/// The release starts each finished program once and compares its version.
#[cfg(any(target_os = "macos", test))]
fn asks_for_version(arguments: impl Iterator<Item = std::ffi::OsString>) -> bool {
    arguments.eq(["--version"])
}

#[cfg(any(target_os = "macos", test))]
fn after_helper_sandbox(
    install: impl FnOnce() -> std::io::Result<()>,
    serve: impl FnOnce() -> ExitCode,
) -> ExitCode {
    if install().is_err() {
        return ExitCode::from(2);
    }
    serve()
}

/// The module this helper serves, under the names it can be signed with: its own
/// as a plain program, and that of the app when a release packs it as one. A
/// desk build pairs only with the desk driver, which no installed helper accepts.
#[cfg(target_os = "macos")]
const PEER: &str = if cfg!(feature = "desk-probe") {
    "identifier \"ckdev-cerebellum-desk\""
} else {
    "(identifier \"ck-cerebellum\" or identifier \"io.cortexkit.cerebellum\")"
};

#[cfg(target_os = "macos")]
fn serve() -> ExitCode {
    use cerebellum_ability::helper_server::{Server, SystemClock, UnixTransport};
    use cerebellum_ability_fda::open_store;
    use cerebellum_macos::{
        inherited_socket::open_helper_socket, parent_peer_satisfies_requirement,
    };
    use std::time::Duration;

    const SIGNING_LIMIT: Duration = Duration::from_secs(2);

    let Ok(transport) = open_helper_socket().and_then(UnixTransport::new) else {
        return ExitCode::from(2);
    };

    cerebellum_macos::ability_store::initialize_fda_sqlite();
    Server::new(
        transport,
        SystemClock,
        build_commit(env!("CEREBELLUM_BUILD_TREE"), env!("CEREBELLUM_BUILD_REV")).to_owned(),
        open_store,
        || Some(()),
        |transport, ()| {
            parent_peer_satisfies_requirement(
                transport.stream(),
                || requirement(SIGNING_LIMIT),
                SIGNING_LIMIT,
            )
            .is_ok()
        },
    )
    .serve();
    ExitCode::SUCCESS
}

#[cfg(target_os = "macos")]
fn requirement(limit: std::time::Duration) -> Result<String, cerebellum_macos::CodeSigningError> {
    use cerebellum_macos::current_process_leaf_sha1;
    use std::fmt::Write;

    let leaf = current_process_leaf_sha1(limit)?;
    let mut requirement = format!("{PEER} and anchor apple generic and certificate leaf = H\"");
    for byte in leaf {
        write!(requirement, "{byte:02x}").expect("writing to String cannot fail");
    }
    requirement.push('"');
    Ok(requirement)
}

/// Program, version and commit, as `ck-cerebellum --version` prints them.
#[cfg(target_os = "macos")]
fn version() -> String {
    format!(
        "{} {} ({})",
        env!("CARGO_BIN_NAME"),
        env!("CARGO_PKG_VERSION"),
        build_commit(env!("CEREBELLUM_BUILD_TREE"), env!("CEREBELLUM_BUILD_REV"))
    )
}

#[cfg(any(target_os = "macos", test))]
fn build_commit<'a>(tree: &str, revision: &'a str) -> &'a str {
    if tree == "clean" && revision != "unknown" {
        revision
    } else {
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::{after_helper_sandbox, asks_for_version, build_commit, ExitCode};

    #[test]
    fn only_a_lone_version_option_asks_for_the_version() {
        let asks = |arguments: &[&str]| asks_for_version(arguments.iter().map(Into::into));
        assert!(asks(&["--version"]));
        for other in [&[][..], &["--version", "x"], &["x", "--version"], &["-V"]] {
            assert!(!asks(other), "{other:?}");
        }
    }

    #[test]
    fn sandbox_failure_exits_before_hello_or_request() {
        let exit = after_helper_sandbox(
            || Err(std::io::Error::other("profile did not install")),
            || panic!("the helper started serving without Seatbelt"),
        );
        assert_eq!(exit, ExitCode::from(2));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "manual: installs a process-wide Seatbelt profile; run alone with --ignored --exact"]
    fn synthetic_files_are_readable_under_seatbelt() {
        use cerebellum_macos::ability_store::StoreDirectory;
        use std::{fs, io::Read, os::unix::fs::DirBuilderExt, path::Path};

        let home = std::env::temp_dir().join(format!("ability-fda-probe-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let file = Path::new("synthetic.emlx");
        fs::write(home.join(file), b"5\nhello").unwrap();

        let exit = after_helper_sandbox(
            || cerebellum_macos::apply_helper_sandbox(cerebellum_macos::HelperSandbox::Fda),
            || {
                let result = StoreDirectory::fixture_home(&home)
                    .and_then(|root| root.open_file(file))
                    .and_then(|mut source| {
                        let mut data = Vec::new();
                        source.read_to_end(&mut data)?;
                        Ok(data)
                    });
                fs::remove_dir_all(&home).unwrap();
                assert_eq!(result.unwrap(), b"5\nhello");
                ExitCode::SUCCESS
            },
        );
        if exit != ExitCode::SUCCESS {
            fs::remove_dir_all(&home).unwrap();
        }
        assert_eq!(exit, ExitCode::SUCCESS);
    }

    #[test]
    fn provenance_discloses_only_a_known_clean_revision() {
        assert_eq!(build_commit("clean", "abcdef"), "abcdef");
        assert_eq!(build_commit("dirty", "abcdef"), "unknown");
        assert_eq!(build_commit("clean", "unknown"), "unknown");
    }
}
