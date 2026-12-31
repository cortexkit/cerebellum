//! Fixtures for tests that exercise the module over its real wire boundary.

#[cfg(chrome_fixtures)]
pub mod policy {
    pub use crate::user_browser::for_tests::*;
}

#[cfg(unix)]
pub mod admission_socket {
    pub use crate::user_browser_bridge::socket::test_fixture::{
        bind_with_test_verifier, connect, PrivateDirectory, ReleaseOnDrop,
    };
}

#[cfg(unix)]
pub mod wire_fixture {
    pub use crate::user_browser_bridge::wire_fixture::{launch, next, reply, Fixture, ROUTE};
}
