#![forbid(unsafe_code)]

use std::process::ExitCode;

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    ExitCode::from(2)
}

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    use cerebellum_ability::helper_server::{Server, SystemClock, UnixTransport};
    use cerebellum_ability_pim::PimStore;
    use cerebellum_macos::{
        apply_network_sandbox, current_process_leaf_sha1, inherited_socket::open_helper_socket,
        peer_satisfies_requirement,
    };
    use std::{fmt::Write, time::Duration};

    const SIGNING_LIMIT: Duration = Duration::from_secs(2);

    std::panic::set_hook(Box::new(|_| {}));
    let Ok(transport) = open_helper_socket().and_then(UnixTransport::new) else {
        return ExitCode::from(2);
    };
    if apply_network_sandbox().is_err() {
        return ExitCode::from(2);
    }

    Server::new(
        transport,
        SystemClock,
        build_commit(env!("CEREBELLUM_BUILD_TREE"), env!("CEREBELLUM_BUILD_REV")).to_owned(),
        PimStore::default,
        || current_process_leaf_sha1(SIGNING_LIMIT).ok(),
        |transport, leaf| {
            let mut requirement = String::from(
                "identifier \"ck-cerebellum\" and anchor apple generic and certificate leaf = H\"",
            );
            for byte in leaf {
                write!(requirement, "{byte:02x}").expect("writing to String cannot fail");
            }
            requirement.push('"');
            peer_satisfies_requirement(transport.stream(), &requirement, SIGNING_LIMIT).is_ok()
        },
    )
    .serve();
    ExitCode::SUCCESS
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
    use super::build_commit;

    #[test]
    fn provenance_discloses_only_a_known_clean_revision() {
        assert_eq!(build_commit("clean", "abcdef"), "abcdef");
        assert_eq!(build_commit("dirty", "abcdef"), "unknown");
        assert_eq!(build_commit("clean", "unknown"), "unknown");
    }
}
