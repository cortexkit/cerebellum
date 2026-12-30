#![forbid(unsafe_code)]

#[cfg(refuse_test_support)]
compile_error!("test-support serves synthetic stores and must not be used in a release build");

use std::process::ExitCode;

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    ExitCode::from(2)
}

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    use cerebellum_macos::{apply_helper_sandbox, HelperSandbox};

    if asks_for_version(std::env::args_os().skip(1)) {
        let version = version();
        cortexkit_cli_output::outln!("{version}");
        return ExitCode::SUCCESS;
    }
    std::panic::set_hook(Box::new(|_| {}));
    // After Ctrl-C the desk driver still asks this process to remove the test
    // items, which only this process knows.
    #[cfg(feature = "desk-probe")]
    if cerebellum_macos::start_own_process_group().is_err() {
        return ExitCode::from(2);
    }
    // The launcher gives the helper an empty environment, so choose the
    // no-write test mode at build time and never enable it in installed builds.
    let profile =
        if cfg!(feature = "desk-probe") && option_env!("CK_DESK_PIM_NO_WRITES") == Some("1") {
            HelperSandbox::PimNoWrites
        } else {
            HelperSandbox::Pim
        };
    after_helper_sandbox(|| apply_helper_sandbox(profile), serve)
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
    use cerebellum_ability_pim::open_store;
    use cerebellum_macos::{
        inherited_socket::open_helper_socket, parent_peer_satisfies_requirement,
    };
    use std::time::Duration;

    const SIGNING_LIMIT: Duration = Duration::from_secs(2);

    let Ok(transport) = open_helper_socket().and_then(UnixTransport::new) else {
        return ExitCode::from(2);
    };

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
    fn authorization_status_only_works_under_seatbelt() {
        use cerebellum_macos::ability_store::{ContactsStore, EventStore};

        let exit = after_helper_sandbox(
            || cerebellum_macos::apply_helper_sandbox(cerebellum_macos::HelperSandbox::Pim),
            || {
                assert!(matches!(EventStore::event_authorization_status(), 0..=4));
                assert!(matches!(EventStore::reminder_authorization_status(), 0..=4));
                assert!(matches!(ContactsStore::authorization_status(), 0..=4));
                ExitCode::SUCCESS
            },
        );
        assert_eq!(exit, ExitCode::SUCCESS);
    }

    #[test]
    fn provenance_discloses_only_a_known_clean_revision() {
        assert_eq!(build_commit("clean", "abcdef"), "abcdef");
        assert_eq!(build_commit("dirty", "abcdef"), "unknown");
        assert_eq!(build_commit("clean", "unknown"), "unknown");
    }
}
