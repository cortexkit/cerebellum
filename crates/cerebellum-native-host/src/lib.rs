//! A silent native-messaging relay that authenticates its Chrome parent and the
//! local cerebellum server. Cerebellum separately authenticates the host.
//!
//! The host never interprets action payloads. The cerebellum browser bridge owns
//! action admission, epochs, deadlines, cancellation and chunking.

use std::ffi::OsString;
use std::io;

pub mod browsers;
#[cfg(all(feature = "bridge-test-identities", any(target_os = "linux", windows)))]
mod ci_diagnostics;
#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
mod framing;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
pub mod registration;
#[cfg(any(
    windows,
    all(unix, any(target_os = "linux", target_os = "macos", test))
))]
mod relay;
#[cfg(any(
    windows,
    all(unix, any(target_os = "linux", target_os = "macos", test))
))]
mod transport;
#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
mod windows_check;

/// Check whether this build can enable the native-messaging bridge.
pub fn check_build_gate() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let enabled = cerebellum_bridge_protocol::bridge_enabled(option_env!(
        "CEREBELLUM_LINUX_USER_BROWSER_REVIEW_REVISION"
    ));
    #[cfg(windows)]
    let enabled = cerebellum_bridge_protocol::bridge_enabled(option_env!(
        "CEREBELLUM_WINDOWS_USER_BROWSER_REVIEW_REVISION"
    ));
    #[cfg(target_os = "macos")]
    let enabled = true;
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let enabled = false;
    if !enabled {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native messaging is not enabled in this build",
        ));
    }
    Ok(())
}

/// Close the connection in both directions once the server's signing key is
/// withdrawn. The relay then ends as if the server had closed it.
#[cfg(any(target_os = "linux", windows))]
fn close_when_withdrawn(
    server: &cerebellum_bridge_protocol::peer_trust::OpenPeer,
    connection: &impl transport::Transport,
) -> io::Result<()> {
    let connection = connection.try_clone()?;
    server.on_withdrawn(move || {
        let _ = connection.disconnect();
    });
    Ok(())
}

fn extension_origin(mut args: impl Iterator<Item = OsString>) -> io::Result<String> {
    args.nth(1)
        .and_then(|origin| origin.into_string().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing extension origin"))
}

pub fn run() -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        check_build_gate()?;
        linux::run()
    }
    #[cfg(target_os = "macos")]
    {
        macos::run()
    }
    #[cfg(windows)]
    {
        check_build_gate()?;
        windows::run()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        check_build_gate()?;
        let _ = extension_origin(std::env::args_os())?;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native messaging transport is unavailable on this platform",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_bridge_protocol::EXTENSION_ORIGIN;

    #[test]
    fn uses_argv_one_even_with_chromes_trailing_window_argument() {
        let args = [
            "ck-cerebellum-native-host",
            EXTENSION_ORIGIN,
            "--parent-window=1234",
        ];
        assert_eq!(
            extension_origin(args.into_iter().map(OsString::from)).unwrap(),
            EXTENSION_ORIGIN
        );
    }

    #[test]
    fn rejects_a_missing_origin() {
        assert_eq!(
            extension_origin([OsString::from("ck-cerebellum-native-host")].into_iter())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
